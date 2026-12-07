//! Встроенный виджет на панели задач Windows (`Shell_TrayWnd`), слева от системного трея (`TrayNotifyWnd`).
//!
//! Отрисован через Direct2D + DirectWrite (с прозрачным 32-bit слоем `UpdateLayeredWindow`),
//! поддерживает Per-Monitor DPI, смену светлой/тёмной темы Windows, восстановление после перезапуска
//! Explorer (`TaskbarCreated`) и автоматический резерв в системный трей.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon};
use crate::ui::theme::{rgba, taskbar_fg, taskbar_tone_color};
use battery_core::{tone_for_device, DeviceKind, DeviceSnapshot, RectI};
use battery_win::logging::log_line;
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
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
    GetClientRect, GetWindow, GetWindowLongPtrW, GetWindowRect, IsWindow, LoadCursorW,
    MoveWindow, PostMessageW, RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow,
    UpdateLayeredWindow, CREATESTRUCTW, GWLP_USERDATA, GW_HWNDPREV, HWND_TOP, IDC_ARROW,
    MA_NOACTIVATE, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, ULW_ALPHA, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCREATE, WM_RBUTTONUP, WM_SIZE, WNDCLASSEXW, WS_CHILD,
    WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
};

const MAX_VISIBLE_ITEMS: usize = 4;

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
    last_bar_rect: RECT,
    last_pos_width: i32,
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
            last_bar_rect: RECT::default(),
            last_pos_width: -1,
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
        log_line(&format!("Виджет прикреплён к Shell_TrayWnd (DPI={dpi})"));
        Some(widget)
    }

    pub fn alive(&self) -> bool {
        let taskbar = self.state.borrow().taskbar;
        unsafe { IsWindow(Some(self.hwnd)).as_bool() && IsWindow(Some(taskbar)).as_bool() }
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
            st.items = devices
                .iter()
                .filter(|d| !d.hidden)
                .take(MAX_VISIBLE_ITEMS)
                .cloned()
                .collect();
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

    let mut render_key = format!("dpi={dpi};h={bar_h};hov={};lt={};low={};", st.hover, st.light_theme, st.low_threshold);
    for d in &st.items {
        render_key.push_str(&format!(
            "{}={:?}:{}:{}:{};",
            d.key, d.percent, d.charging, d.asleep, d.updated_age_secs > 180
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

    // Считаем требуемую ширину виджета.
    struct ItemLayout {
        w_text: f32,
        text: String,
    }

    let mut layouts = Vec::new();
    let mut total_w = pad_x * 2.0;

    if st.items.is_empty() {
        total_w += icon_sz + px(14.0, dpi);
    } else {
        for (i, d) in st.items.iter().enumerate() {
            let text = d.short_percent_text();
            let (tw, _) = st.d2d.measure_text_tabular(&text, &fmt_pct);
            total_w += icon_sz + icon_gap + tw.ceil();
            if d.charging {
                total_w += px(2.0, dpi) + bolt_w;
            }
            if i + 1 < st.items.len() {
                total_w += item_gap;
            }
            layouts.push(ItemLayout {
                w_text: tw.ceil(),
                text,
            });
        }
    }

    let w_px = (total_w.ceil() as i32).max(24);
    let Ok(mut surf) = Surface::new_transparent(&st.d2d, w_px, bar_h) else {
        return false;
    };

    surf.begin(rgba(0, 0, 0, 0.0));

    // Мягкая подложка при наведении курсора (деликатная, без лишнего воздуха)
    if st.hover {
        let inset_y = px(4.5, dpi);
        let pill_bg = if st.light_theme {
            rgba(0, 0, 0, 0.06)
        } else {
            rgba(255, 255, 255, 0.08)
        };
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
    if st.items.is_empty() {
        let mut fg = taskbar_fg(st.light_theme);
        fg.a = 0.5;
        let ir = D2D_RECT_F {
            left: pad_x,
            top: mid_y - icon_sz * 0.5,
            right: pad_x + icon_sz,
            bottom: mid_y + icon_sz * 0.5,
        };
        draw_device_icon(&st.d2d, &surf, DeviceKind::Other, ir, fg);
    } else {
        let mut x = pad_x;
        for (i, d) in st.items.iter().enumerate() {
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

            let lay = &layouts[i];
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
    if dpi != st.last_dpi {
        st.last_dpi = dpi;
        paint_widget(hwnd, st);
    }

    let Ok(tray) = (unsafe { FindWindowExW(Some(st.taskbar), None, w!("TrayNotifyWnd"), None) }) else {
        return true;
    };
    if tray.0.is_null() {
        return true;
    }

    let mut tr = RECT::default();
    let mut bar = RECT::default();
    let _ = unsafe { GetWindowRect(tray, &mut tr) };
    let _ = unsafe { GetWindowRect(st.taskbar, &mut bar) };

    let mut pt = POINT {
        x: tr.left,
        y: bar.top,
    };
    let _ = unsafe { windows::Win32::Graphics::Gdi::ScreenToClient(st.taskbar, &mut pt) };
    let left = pt.x - st.width_px - px(1.0, dpi).round() as i32;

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

    let mut covered = false;
    let mut cur = hwnd;
    while let Ok(prev) = unsafe { GetWindow(cur, GW_HWNDPREV) } {
        if prev.0.is_null() {
            break;
        }
        let mut cls = [0u16; 64];
        let len = unsafe { GetClassNameW(prev, &mut cls) } as usize;
        let name = String::from_utf16_lossy(&cls[..len]);
        if name == "EgoistBattery_TaskbarWidget" || name == "EgoistDisplay_TaskbarWidget" {
            cur = prev;
            continue;
        }
        covered = true;
        break;
    }

    if !covered
        && tr == st.last_tray_rect
        && bar == st.last_bar_rect
        && st.last_pos_width == st.width_px
    {
        return true;
    }

    st.last_tray_rect = tr;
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
        WM_LBUTTONUP | WM_RBUTTONUP => {
            if let Some(cell) = ptr.as_ref() {
                let st = cell.borrow();
                let _ = PostMessageW(Some(st.notify_hwnd), st.click_msg, WPARAM(0), LPARAM(0));
            }
            LRESULT(0)
        }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
