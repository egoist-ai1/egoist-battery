//! Встроенный виджет на панели задач Windows (`Shell_TrayWnd`), слева от системного трея (`TrayNotifyWnd`).
//!
//! Отрисован через Direct2D + DirectWrite (с прозрачным 32-bit слоем `UpdateLayeredWindow`),
//! поддерживает Per-Monitor DPI, смену светлой/тёмной темы Windows, восстановление после перезапуска
//! Explorer (`TaskbarCreated`) и автоматический резерв в системный трей.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon};
use crate::ui::theme::{
    rgba, taskbar_fg, taskbar_hover_bg, taskbar_muted, taskbar_tone_color,
};
use battery_core::{
    calc_taskbar_left, fit_visible_device_count, tone_for_device, DeviceKind, DeviceSnapshot, RectI,
};
use battery_win::logging::log_line;
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{GetDC, ReleaseDC, AC_SRC_ALPHA, AC_SRC_OVER, BLENDFUNCTION};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{WM_MOUSEHOVER, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_HOVER, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, FindWindowW, GetClassNameW,
    GetClientRect, GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindow, IsWindowVisible,
    LoadCursorW, MoveWindow, PostMessageW, RegisterClassExW, RegisterWindowMessageW,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, UpdateLayeredWindow, CREATESTRUCTW, GWLP_USERDATA,
    GW_HWNDPREV, HWND_TOP, IDC_ARROW, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW,
    SW_SHOWNOACTIVATE, ULW_ALPHA, WM_CONTEXTMENU, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE, WM_NCCREATE, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SIZE, WNDCLASSEXW, WS_CHILD,
    WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
};

const MAX_VISIBLE_ITEMS: usize = 6;

fn dock_sync_msg() -> u32 {
    static MSG: OnceLock<u32> = OnceLock::new();
    *MSG.get_or_init(|| unsafe { RegisterWindowMessageW(w!("EgoistTrayDock_LayoutSync")) })
}

struct DockAnchorInfo {
    hwnd: HWND,
    rect: RECT,
    max_widgets_px: i32,
}

fn find_dock_anchor_info(taskbar: HWND) -> Option<DockAnchorInfo> {
    let anchor = unsafe { FindWindowExW(Some(taskbar), None, w!("EgoistTrayDock_Anchor"), None) }.ok()?;
    if anchor.0.is_null() || !unsafe { IsWindowVisible(anchor) }.as_bool() {
        return None;
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(anchor, &mut rect) }.ok()?;
    let max_raw = unsafe { GetWindowLongPtrW(anchor, GWLP_USERDATA) };
    let max_widgets_px = if max_raw > 0 && max_raw < 16_384 {
        max_raw as i32
    } else {
        0
    };
    Some(DockAnchorInfo {
        hwnd: anchor,
        rect,
        max_widgets_px,
    })
}

fn find_display_widget_width(taskbar: HWND) -> i32 {
    let Ok(disp) = (unsafe { FindWindowExW(Some(taskbar), None, w!("EgoistDisplay_TaskbarWidget"), None) }) else {
        return 0;
    };
    if disp.0.is_null() || !unsafe { IsWindowVisible(disp) }.as_bool() {
        return 0;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(disp, &mut r) }.is_err() {
        return 0;
    }
    (r.right - r.left).max(0)
}

fn compute_battery_budget_px(taskbar: HWND, dpi: u32, anchor_max_widgets_px: i32) -> i32 {
    let disp_w = find_display_widget_width(taskbar);
    let gap = if disp_w > 0 {
        px(4.0, dpi).round() as i32
    } else {
        0
    };
    let min_budget = px(96.0, dpi).round() as i32;
    if anchor_max_widgets_px > 0 {
        return (anchor_max_widgets_px - disp_w - gap).max(min_budget);
    }
    let mut bar = RECT::default();
    let bar_w = if unsafe { GetClientRect(taskbar, &mut bar) }.is_ok() {
        (bar.right - bar.left).max(0)
    } else {
        0
    };
    if bar_w > 0 {
        let fallback_total = ((bar_w as f32) * 0.42).round() as i32;
        (fallback_total - disp_w - gap).max(min_budget)
    } else {
        0
    }
}

fn notify_dock_peers(taskbar: HWND) {
    if !unsafe { IsWindow(Some(taskbar)) }.as_bool() {
        return;
    }
    let msg = dock_sync_msg();
    if msg == 0 {
        return;
    }
    // Уведомляем и EgoistDisplay (чтобы мгновенно сдвинулся при росте ширины), и якорь Windhawk-капсулы (даже если он временно скрыт).
    for cls in [w!("EgoistDisplay_TaskbarWidget"), w!("EgoistTrayDock_Anchor")] {
        if let Ok(target) = unsafe { FindWindowExW(Some(taskbar), None, cls, None) } {
            if !target.0.is_null() {
                let _ = unsafe { PostMessageW(Some(target), msg, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

struct TaskbarState {
    d2d: Rc<D2DContext>,
    taskbar: HWND,
    rebar: Option<HWND>,
    notify_hwnd: HWND,
    click_msg: u32,
    hover_msg: u32,
    leave_msg: u32,
    light_theme: bool,
    low_threshold: u8,
    hover: bool,
    items: Vec<DeviceSnapshot>,
    width_px: i32,
    height_px: i32,
    last_dpi: u32,
    last_tray_rect: RECT,
    last_anchor_rect: RECT,
    last_anchor_hwnd: HWND,
    last_bar_rect: RECT,
    last_pos_width: i32,
    last_budget_px: i32,
    last_notified_left: i32,
    last_notified_width: i32,
    docked: bool,
    last_render_key: String,
}

pub struct TaskbarWidget {
    hwnd: HWND,
    state: Box<RefCell<TaskbarState>>,
}

impl TaskbarWidget {
    pub fn try_create(
        d2d: Rc<D2DContext>,
        notify_hwnd: HWND,
        click_msg: u32,
        hover_msg: u32,
        leave_msg: u32,
        light_theme: bool,
    ) -> Option<Self> {
        let taskbar = match unsafe { FindWindowW(w!("Shell_TrayWnd"), None) } {
            Ok(h) if !h.0.is_null() => h,
            other => {
                log_line(&format!("TaskbarWidget: Shell_TrayWnd не найден ({other:?})"));
                return None;
            }
        };
        let tray_notify =
            match unsafe { FindWindowExW(Some(taskbar), None, w!("TrayNotifyWnd"), None) } {
                Ok(h) if !h.0.is_null() => h,
                other => {
                    log_line(&format!("TaskbarWidget: TrayNotifyWnd не найден ({other:?})"));
                    return None;
                }
            };
        let _ = tray_notify;

        let mut tb_rect = RECT::default();
        if unsafe { GetWindowRect(taskbar, &mut tb_rect) }.is_err() {
            return None;
        }
        // Вертикальная панель задач — уходим в трей.
        if (tb_rect.bottom - tb_rect.top) > (tb_rect.right - tb_rect.left) {
            return None;
        }

        let is_win11_xaml = unsafe {
            FindWindowExW(
                Some(taskbar),
                None,
                w!("Windows.UI.Composition.DesktopWindowContentBridge"),
                None,
            )
        }
        .map(|h| !h.0.is_null())
        .unwrap_or(false);

        let rebar = if is_win11_xaml {
            None
        } else {
            unsafe { FindWindowExW(Some(taskbar), None, w!("ReBarWindow32"), None) }
                .ok()
                .filter(|h| !h.0.is_null())
        };

        let hinst = unsafe { GetModuleHandleW(None) }.ok()?;
        let class_name = w!("EgoistBattery_TaskbarWidget");
        static REGISTERED: AtomicBool = AtomicBool::new(false);
        if !REGISTERED.swap(true, Ordering::SeqCst) {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinst.into(),
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            unsafe { RegisterClassExW(&wc) };
        }

        let dpi = unsafe { GetDpiForWindow(taskbar) }.max(96);
        let mut state = Box::new(RefCell::new(TaskbarState {
            d2d,
            taskbar,
            rebar,
            notify_hwnd,
            click_msg,
            hover_msg,
            leave_msg,
            light_theme,
            low_threshold: 15,
            hover: false,
            items: Vec::new(),
            width_px: 36,
            height_px: (tb_rect.bottom - tb_rect.top).max(32),
            last_dpi: dpi,
            last_tray_rect: RECT::default(),
            last_anchor_rect: RECT::default(),
            last_anchor_hwnd: HWND::default(),
            last_bar_rect: RECT::default(),
            last_pos_width: -1,
            last_budget_px: -1,
            last_notified_left: i32::MIN,
            last_notified_width: -1,
            docked: find_dock_anchor_info(taskbar).is_some(),
            last_render_key: String::new(),
        }));

        let hwnd = match unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE,
                class_name,
                w!(""),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                Some(taskbar),
                None,
                Some(hinst.into()),
                Some(std::ptr::from_mut(&mut *state).cast::<c_void>()),
            )
        } {
            Ok(h) if !h.0.is_null() => h,
            Err(e) => {
                log_line(&format!("TaskbarWidget: CreateWindowExW не удался ({e})"));
                return None;
            }
            Ok(_) => {
                log_line("TaskbarWidget: CreateWindowExW вернул NULL");
                return None;
            }
        };

        let widget = Self { hwnd, state };
        if !widget.paint() {
            log_line("UpdateLayeredWindow на Shell_TrayWnd не удался — переключаемся в трей");
            return None;
        }
        widget.reposition();
        unsafe {
            let _ = ShowWindow(widget.hwnd, SW_SHOWNOACTIVATE);
        }
        notify_dock_peers(taskbar);
        log_line(&format!("Виджет прикреплён к Shell_TrayWnd (DPI={dpi})"));
        Some(widget)
    }

    pub fn alive(&self) -> bool {
        let taskbar = self.state.borrow().taskbar;
        if !unsafe { IsWindow(Some(self.hwnd)).as_bool() && IsWindow(Some(taskbar)).as_bool() } {
            return false;
        }
        let mut bar = RECT::default();
        if unsafe { GetWindowRect(taskbar, &mut bar) }.is_err() {
            return false;
        }
        (bar.bottom - bar.top) <= (bar.right - bar.left)
    }

    pub fn dpi(&self) -> u32 {
        let taskbar = self.state.borrow().taskbar;
        let d = unsafe { GetDpiForWindow(taskbar) };
        if d == 0 { 96 } else { d }
    }

    pub fn screen_rect(&self) -> RectI {
        let mut r = RECT::default();
        let _ = unsafe { GetWindowRect(self.hwnd, &mut r) };
        RectI {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        }
    }

    pub fn set_items(&self, devices: &[DeviceSnapshot], low_threshold: u8) {
        {
            let mut st = self.state.borrow_mut();
            st.items = devices.iter().filter(|d| !d.hidden).cloned().collect();
            st.low_threshold = low_threshold;
        }
        self.paint();
        self.reposition();
    }

    pub fn set_light_theme(&self, light: bool) {
        {
            let mut st = self.state.borrow_mut();
            if st.light_theme == light {
                return;
            }
            st.light_theme = light;
        }
        self.paint();
    }

    pub fn paint(&self) -> bool {
        paint_widget(self.hwnd, &mut self.state.borrow_mut())
    }

    pub fn reposition(&self) -> bool {
        reposition_widget(self.hwnd, &mut self.state.borrow_mut())
    }
}

impl Drop for TaskbarWidget {
    fn drop(&mut self) {
        let (taskbar, rebar) = {
            let st = self.state.borrow();
            (st.taskbar, st.rebar)
        };
        if let Some(rb) = rebar {
            if unsafe { IsWindow(Some(rb)).as_bool() && IsWindow(Some(taskbar)).as_bool() } {
                let mut r = RECT::default();
                let _ = unsafe { GetClientRect(taskbar, &mut r) };
                let lp = ((r.bottom & 0xFFFF) << 16) | (r.right & 0xFFFF);
                let _ = unsafe { PostMessageW(Some(taskbar), WM_SIZE, WPARAM(0), LPARAM(lp as isize)) };
            }
        }
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
        notify_dock_peers(taskbar);
    }
}

fn px(v: f32, dpi: u32) -> f32 {
    v * (dpi as f32 / 96.0)
}

fn paint_widget(hwnd: HWND, st: &mut TaskbarState) -> bool {
    let mut bar_rect = RECT::default();
    if unsafe { GetClientRect(st.taskbar, &mut bar_rect) }.is_err() {
        return false;
    }
    let bar_h = (bar_rect.bottom - bar_rect.top).max(1);
    let dpi = {
        let d = unsafe { GetDpiForWindow(st.taskbar) };
        if d == 0 { st.last_dpi } else { d }
    };
    st.last_dpi = dpi;

    let anchor_max = find_dock_anchor_info(st.taskbar)
        .map(|a| a.max_widgets_px)
        .unwrap_or(0);
    let budget_px = compute_battery_budget_px(st.taskbar, dpi, anchor_max);
    st.last_budget_px = budget_px;

    let mut render_key = format!(
        "dpi={dpi};h={bar_h};hov={};lt={};low={};dk={};bdg={budget_px};",
        st.hover, st.light_theme, st.low_threshold, st.docked
    );
    for d in &st.items {
        render_key.push_str(&format!(
            "{}={:?}:{:?}:{}:{}:{};",
            d.key, d.kind, d.percent, d.charging, d.asleep, d.updated_age_secs > 180
        ));
    }
    if render_key == st.last_render_key {
        return true;
    }

    let pad_x = px(8.0, dpi);
    let icon_sz = px(15.0, dpi);
    let icon_gap = px(5.0, dpi);
    let bolt_w = px(9.0, dpi);
    let item_gap = px(11.0, dpi);

    let ui_fam = st.d2d.ui_font_family();
    let Ok(fmt_pct) = st.d2d.text_format(ui_fam, px(12.5, dpi), Weight::Regular, TextAlign::Left) else {
        return false;
    };

    // Считаем требуемую ширину каждого устройства и подбираем сколько поместится в бюджет капсулы.
    struct ItemLayout {
        w_text: f32,
        w_total: f32,
        text: String,
    }

    let mut all_layouts = Vec::with_capacity(st.items.len());
    let mut item_widths_px = Vec::with_capacity(st.items.len());
    for d in &st.items {
        let text = d.short_percent_text();
        let (tw, _) = st.d2d.measure_text_tabular(&text, &fmt_pct);
        let w_text = tw.ceil();
        let mut w_total = icon_sz + icon_gap + w_text;
        if d.charging {
            w_total += px(2.0, dpi) + bolt_w;
        }
        item_widths_px.push(w_total.ceil() as i32);
        all_layouts.push(ItemLayout {
            w_text,
            w_total,
            text,
        });
    }

    let sample_overflow_text = format!("+{}", st.items.len().saturating_sub(1).max(1));
    let (ov_w_sample, _) = st.d2d.measure_text_tabular(&sample_overflow_text, &fmt_pct);
    let (shown_count, overflow_count) = fit_visible_device_count(
        &item_widths_px,
        item_gap.ceil() as i32,
        (pad_x * 2.0).ceil() as i32,
        ov_w_sample.ceil() as i32,
        MAX_VISIBLE_ITEMS,
        budget_px,
    );

    let overflow_label = if overflow_count > 0 {
        let lbl = format!("+{overflow_count}");
        let (w, _) = st.d2d.measure_text_tabular(&lbl, &fmt_pct);
        Some((lbl, w.ceil()))
    } else {
        None
    };

    let mut total_w = pad_x * 2.0;
    if shown_count == 0 {
        total_w += icon_sz;
    } else {
        for (i, lay) in all_layouts.iter().take(shown_count).enumerate() {
            total_w += lay.w_total;
            if i + 1 < shown_count {
                total_w += item_gap;
            }
        }
        if let Some((_, ov_w)) = overflow_label {
            total_w += item_gap + ov_w;
        }
    }

    let w_px = (total_w.ceil() as i32).max(24);
    let Ok(mut surf) = Surface::new_transparent(&st.d2d, w_px, bar_h) else {
        return false;
    };

    surf.begin(rgba(0, 0, 0, 0.0));

    // Мягкая подложка при наведении курсора (внутри капсулы DockLike — чуть компактнее по вертикали)
    if st.hover {
        let inset_y = if st.docked {
            px(6.0, dpi)
        } else {
            px(4.5, dpi)
        };
        let pill_bg = taskbar_hover_bg(st.light_theme);
        surf.fill_rounded_rect(
            D2D_RECT_F {
                left: 1.0,
                top: inset_y,
                right: w_px as f32 - 1.0,
                bottom: bar_h as f32 - inset_y,
            },
            px(6.0, dpi),
            pill_bg,
        );
    }

    let mid_y = bar_h as f32 * 0.5;
    if shown_count == 0 {
        let fg = taskbar_muted(st.light_theme);
        let ir = D2D_RECT_F {
            left: pad_x,
            top: mid_y - icon_sz * 0.5,
            right: pad_x + icon_sz,
            bottom: mid_y + icon_sz * 0.5,
        };
        draw_device_icon(&st.d2d, &surf, DeviceKind::Other, ir, fg);
    } else {
        let mut x = pad_x;
        for (i, d) in st.items.iter().take(shown_count).enumerate() {
            let tone = tone_for_device(d, st.low_threshold);
            let mut txt_col = taskbar_tone_color(tone, st.light_theme);
            let mut ico_col = taskbar_fg(st.light_theme);
            if d.asleep || d.updated_age_secs > 180 {
                txt_col.a *= 0.6;
                ico_col.a *= 0.6;
            }

            let ir = D2D_RECT_F {
                left: x,
                top: mid_y - icon_sz * 0.5,
                right: x + icon_sz,
                bottom: mid_y + icon_sz * 0.5,
            };
            draw_device_icon(&st.d2d, &surf, d.kind, ir, ico_col);
            x += icon_sz + icon_gap;

            let lay = &all_layouts[i];
            surf.draw_text_tabular(
                &st.d2d,
                &lay.text,
                &fmt_pct,
                D2D_RECT_F {
                    left: x,
                    top: 0.0,
                    right: x + lay.w_text + 4.0,
                    bottom: bar_h as f32,
                },
                txt_col,
            );
            x += lay.w_text;

            if d.charging {
                x += px(2.0, dpi);
                let bolt_h = px(11.0, dpi);
                draw_bolt(
                    &st.d2d,
                    &surf,
                    D2D_RECT_F {
                        left: x,
                        top: mid_y - bolt_h * 0.5,
                        right: x + bolt_w,
                        bottom: mid_y + bolt_h * 0.5,
                    },
                    taskbar_tone_color(battery_core::BatteryTone::Charging, st.light_theme),
                );
                x += bolt_w;
            }
            x += item_gap;
        }
        if let Some((ref lbl, ov_w)) = overflow_label {
            let ov_col = taskbar_muted(st.light_theme);
            surf.draw_text_tabular(
                &st.d2d,
                lbl,
                &fmt_pct,
                D2D_RECT_F {
                    left: x,
                    top: 0.0,
                    right: x + ov_w + 4.0,
                    bottom: bar_h as f32,
                },
                ov_col,
            );
        }
    }

    surf.end();
    surf.ensure_hit_testable();

    let (sz, src) = surf.layer_params();
    let bf = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let screen = unsafe { GetDC(None) };
    let ok = unsafe {
        UpdateLayeredWindow(
            hwnd,
            Some(screen),
            None,
            Some(&sz),
            Some(surf.hdc),
            Some(&src),
            COLORREF(0),
            Some(&bf),
            ULW_ALPHA,
        )
    };
    unsafe {
        ReleaseDC(None, screen);
    }

    st.width_px = w_px;
    st.height_px = bar_h;
    st.last_pos_width = -1;
    if ok.is_ok() {
        st.last_render_key = render_key;
    }
    ok.is_ok()
}

fn reposition_widget(hwnd: HWND, st: &mut TaskbarState) -> bool {
    if !unsafe { IsWindow(Some(hwnd)).as_bool() && IsWindow(Some(st.taskbar)).as_bool() } {
        return false;
    }
    let dpi = {
        let d = unsafe { GetDpiForWindow(st.taskbar) };
        if d == 0 { st.last_dpi } else { d }
    };

    let mut bar = RECT::default();
    if unsafe { GetWindowRect(st.taskbar, &mut bar) }.is_err() {
        return false;
    }
    // Если панель задач стала вертикальной — открепляемся и уходим в трей.
    if (bar.bottom - bar.top) > (bar.right - bar.left) {
        return false;
    }

    let mut bar_client = RECT::default();
    let bar_client_h = if unsafe { GetClientRect(st.taskbar, &mut bar_client) }.is_ok() {
        (bar_client.bottom - bar_client.top).max(1)
    } else {
        st.height_px
    };

    let Ok(tray) = (unsafe { FindWindowExW(Some(st.taskbar), None, w!("TrayNotifyWnd"), None) }) else {
        return true;
    };
    if tray.0.is_null() {
        return true;
    }

    let mut tr = RECT::default();
    let _ = unsafe { GetWindowRect(tray, &mut tr) };

    let anchor_info = find_dock_anchor_info(st.taskbar);
    let docked = anchor_info.is_some();
    let anchor_hwnd = anchor_info.as_ref().map(|a| a.hwnd).unwrap_or_default();
    let anchor_rect = anchor_info.as_ref().map(|a| a.rect);
    let anchor_max = anchor_info.as_ref().map(|a| a.max_widgets_px).unwrap_or(0);
    let ar_cmp = anchor_rect.unwrap_or_default();
    let budget_px = compute_battery_budget_px(st.taskbar, dpi, anchor_max);

    if dpi != st.last_dpi
        || bar_client_h != st.height_px
        || st.docked != docked
        || budget_px != st.last_budget_px
    {
        st.last_dpi = dpi;
        st.docked = docked;
        paint_widget(hwnd, st);
    }

    let mut pt_tray = POINT {
        x: tr.left,
        y: bar.top,
    };
    let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(st.taskbar, &mut pt_tray) };

    let anchor_left_client = anchor_rect.map(|ar| {
        let mut pt = POINT {
            x: ar.left,
            y: bar.top,
        };
        let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(st.taskbar, &mut pt) };
        pt.x
    });

    let left = calc_taskbar_left(
        pt_tray.x,
        anchor_left_client,
        st.width_px,
        px(1.0, dpi).round() as i32,
    );

    if !docked {
        if let Some(rb) = st.rebar {
            if unsafe { IsWindow(Some(rb)).as_bool() } {
                let mut rr = RECT::default();
                let _ = unsafe { GetWindowRect(rb, &mut rr) };
                let mut tl = POINT {
                    x: rr.left,
                    y: rr.top,
                };
                let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(st.taskbar, &mut tl) };
                if tl.x + (rr.right - rr.left) > left && left > tl.x {
                    let _ = unsafe { MoveWindow(rb, tl.x, tl.y, left - tl.x, rr.bottom - rr.top, true) };
                }
            }
        }
    }

    let mut covered = false;
    let mut cur = hwnd;
    while let Ok(prev) = unsafe { GetWindow(cur, GW_HWNDPREV) } {
        if prev.0.is_null() {
            break;
        }
        let mut cls = [0u16; 64];
        let len = unsafe { GetClassNameW(prev, &mut cls) } as usize;
        let name = String::from_utf16_lossy(&cls[..len]);
        if name == "EgoistBattery_TaskbarWidget"
            || name == "EgoistDisplay_TaskbarWidget"
            || name == "EgoistTrayDock_Anchor"
        {
            cur = prev;
            continue;
        }
        covered = true;
        break;
    }

    let anchor_changed = anchor_hwnd != st.last_anchor_hwnd;
    if !covered
        && !anchor_changed
        && tr == st.last_tray_rect
        && ar_cmp == st.last_anchor_rect
        && bar == st.last_bar_rect
        && st.last_pos_width == st.width_px
    {
        return true;
    }

    st.last_tray_rect = tr;
    st.last_anchor_rect = ar_cmp;
    st.last_anchor_hwnd = anchor_hwnd;
    st.last_bar_rect = bar;
    st.last_pos_width = st.width_px;

    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOP),
            left,
            0,
            st.width_px,
            st.height_px,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        )
    };
    if anchor_changed || left != st.last_notified_left || st.width_px != st.last_notified_width {
        st.last_notified_left = left;
        st.last_notified_width = st.width_px;
        notify_dock_peers(st.taskbar);
    }
    true
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TaskbarState>;
    match msg {
        WM_NCCREATE => {
            let cs = lp.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
            LRESULT(1)
        }
        WM_MOUSEMOVE => {
            if let Some(cell) = ptr.as_ref() {
                let mut st = cell.borrow_mut();
                if !st.hover {
                    st.hover = true;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE | TME_HOVER,
                        hwndTrack: hwnd,
                        dwHoverTime: 220,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    paint_widget(hwnd, &mut st);
                    reposition_widget(hwnd, &mut st);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEHOVER => {
            if let Some(cell) = ptr.as_ref() {
                let st = cell.borrow();
                let _ = PostMessageW(Some(st.notify_hwnd), st.hover_msg, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(cell) = ptr.as_ref() {
                let mut st = cell.borrow_mut();
                st.hover = false;
                let notify = st.notify_hwnd;
                let leave_msg = st.leave_msg;
                paint_widget(hwnd, &mut st);
                reposition_widget(hwnd, &mut st);
                let _ = PostMessageW(Some(notify), leave_msg, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_CONTEXTMENU => LRESULT(0),
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if let Some(cell) = ptr.as_ref() {
                let st = cell.borrow();
                let _ = PostMessageW(Some(st.notify_hwnd), st.click_msg, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        other if other != 0 && other == dock_sync_msg() => {
            if let Some(cell) = ptr.as_ref() {
                let mut st = cell.borrow_mut();
                reposition_widget(hwnd, &mut st);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
