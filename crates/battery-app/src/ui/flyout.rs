//! Тёмное стеклянное меню Egoist Battery в стиле Egoist DS (Lagom),
//! визуально и типографически унифицированное с Egoist Display.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon, draw_eye, draw_refresh};
use crate::ui::theme::{
    tone_color_dark, AMBER, BG_GLASS_TINT, BG_HOVER, BG_SURFACE, DIVIDER, LINE, LINE_STRONG, RED,
    RED_SOFT, SUCCESS, SURFACE_2, SURFACE_3, TEXT_FAINT, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    TRACK_BG,
};
use crate::ui::{apply_win11_card_chrome, monitor_work_area, trim_working_set};
use battery_core::{
    clamp_popup_rect, format_age_ru, tone_for_device, AppConfig, DeviceSnapshot, DisplayMode,
    RectI, SizeI,
};
use battery_win::history::{recent_history, HistoryRow};
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetWindowLongPtrW,
    IsWindowVisible, LoadCursorW, PostMessageW, RegisterClassExW, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, CREATESTRUCTW, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE, WA_INACTIVE, WM_ACTIVATE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCREATE, WM_PAINT,
    WNDCLASSEXW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows_numerics::Vector2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlyoutAction {
    History,
    Refresh,
    ToggleHidden(String),
    ToggleDisplayMode,
    ToggleAutostart,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HitTarget {
    History,
    Refresh,
    ToggleEye(String),
    DisplayMode,
    Autostart,
    Quit,
}

#[derive(Debug, Clone)]
struct HitZone {
    rect: D2D_RECT_F,
    target: HitTarget,
}

struct FlyoutState {
    d2d: Rc<D2DContext>,
    notify_hwnd: HWND,
    action_msg: u32,
    devices: Vec<DeviceSnapshot>,
    history: Option<Vec<HistoryRow>>,
    config: AppConfig,
    autostart_on: bool,
    dpi: u32,
    acrylic: bool,
    hover_idx: Option<usize>,
    scroll_y: f32,
    max_scroll_y: f32,
    zones: Vec<HitZone>,
    last_anchor: Option<RectI>,
    last_closed_at: Option<Instant>,
    pending_actions: Vec<FlyoutAction>,
}

pub struct FlyoutWindow {
    hwnd: HWND,
    state: Box<RefCell<FlyoutState>>,
}

impl FlyoutWindow {
    pub fn new(
        d2d: Rc<D2DContext>,
        notify_hwnd: HWND,
        action_msg: u32,
        dpi: u32,
    ) -> windows::core::Result<Self> {
        let hinst = unsafe { GetModuleHandleW(None)? };
        let class_name = w!("EgoistBattery_Flyout");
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

        let mut state = Box::new(RefCell::new(FlyoutState {
            d2d,
            notify_hwnd,
            action_msg,
            devices: Vec::new(),
            history: None,
            config: AppConfig::default(),
            autostart_on: false,
            dpi: dpi.max(96),
            acrylic: false,
            hover_idx: None,
            scroll_y: 0.0,
            max_scroll_y: 0.0,
            zones: Vec::new(),
            last_anchor: None,
            last_closed_at: None,
            pending_actions: Vec::new(),
        }));

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                w!("Egoist Battery"),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(hinst.into()),
                Some(std::ptr::from_mut(&mut *state).cast::<c_void>()),
            )
        }?;

        state.borrow_mut().acrylic = apply_win11_card_chrome(hwnd);
        Ok(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) }.as_bool()
    }

    pub fn just_closed(&self) -> bool {
        self.state
            .borrow()
            .last_closed_at
            .is_some_and(|t| t.elapsed().as_millis() < 260)
    }

    pub fn show(
        &self,
        anchor: RectI,
        devices: &[DeviceSnapshot],
        config: &AppConfig,
        autostart_on: bool,
        dpi: u32,
    ) {
        let (w_px, h_px) = {
            let mut st = self.state.borrow_mut();
            st.devices = devices.to_vec();
            st.config = config.clone();
            st.autostart_on = autostart_on;
            st.dpi = dpi.max(96);
            st.hover_idx = None;
            st.scroll_y = 0.0;
            st.last_anchor = Some(anchor);
            st.history = None;
            let (w, h, content_h, body_h) = calc_flyout_layout(&st.devices, st.dpi);
            st.max_scroll_y = (content_h - body_h).max(0.0);
            (w, h)
        };

        let work = monitor_work_area(anchor);
        let margin = (12 * dpi as i32) / 96;
        let rect = clamp_popup_rect(
            anchor,
            SizeI {
                width: w_px,
                height: h_px,
            },
            work,
            margin,
        );

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.x,
                rect.y,
                rect.width,
                rect.height,
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn toggle_history(&self) {
        let mut st = self.state.borrow_mut();
        st.history = st.history.is_none().then(Vec::new);
        st.scroll_y = 0.0;
        st.hover_idx = None;
        st.zones.clear();
    }

    pub fn update_data(
        &self,
        devices: &[DeviceSnapshot],
        config: &AppConfig,
        autostart_on: bool,
    ) {
        if !self.is_visible() {
            return;
        }
        let resize_rect = {
            let mut st = self.state.borrow_mut();
            st.devices = devices.to_vec();
            st.config = config.clone();
            st.autostart_on = autostart_on;
            if st.history.is_some() { st.history = Some(recent_history()); }
            let (w_px, h_px, content_h, body_h) = layout_for_height(content_height(&st), st.dpi);
            st.max_scroll_y = (content_h - body_h).max(0.0);
            st.scroll_y = st.scroll_y.clamp(0.0, st.max_scroll_y);

            let mut cr = RECT::default();
            let _ = unsafe { GetClientRect(self.hwnd, &mut cr) };
            let cur_w = cr.right - cr.left;
            let cur_h = cr.bottom - cr.top;
            if let Some(anc) = st.last_anchor.filter(|_| cur_w != w_px || cur_h != h_px) {
                let work = monitor_work_area(anc);
                let margin = (12 * st.dpi as i32) / 96;
                Some(clamp_popup_rect(
                    anc,
                    SizeI {
                        width: w_px,
                        height: h_px,
                    },
                    work,
                    margin,
                ))
            } else {
                None
            }
        };
        unsafe {
            if let Some(rect) = resize_rect {
                let _ = SetWindowPos(
                    self.hwnd,
                    None,
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    SWP_NOACTIVATE | SWP_NOZORDER,
                );
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.state.borrow_mut().last_closed_at = Some(Instant::now());
        trim_working_set();
    }

    pub fn take_actions(&self) -> Vec<FlyoutAction> {
        std::mem::take(&mut self.state.borrow_mut().pending_actions)
    }
}

impl Drop for FlyoutWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

const FLYOUT_W_DP: f32 = 320.0;
const PAD_X_DP: f32 = 16.0;
const PAD_Y_DP: f32 = 14.0;
const HEADER_H_DP: f32 = 28.0;
const FOOTER_H_DP: f32 = 30.0;
const ROW_GAP_DP: f32 = 12.0;

fn px(v: f32, dpi: u32) -> f32 {
    v * (dpi as f32 / 96.0)
}

fn row_height(d: &DeviceSnapshot, dpi: u32) -> f32 {
    if d.airpods.is_some() {
        px(98.0, dpi)
    } else {
        px(48.0, dpi)
    }
}

fn calc_content_height(devices: &[DeviceSnapshot], dpi: u32) -> f32 {
    if devices.is_empty() {
        return px(54.0, dpi);
    }
    let gap = px(ROW_GAP_DP, dpi);
    let mut sum = 0.0;
    for (i, d) in devices.iter().enumerate() {
        sum += row_height(d, dpi);
        if i + 1 < devices.len() {
            sum += gap;
        }
    }
    sum
}

/// Возвращает `(ширина_px, высота_px, высота_контента, высота_видимого_списка)`.
fn calc_flyout_layout(devices: &[DeviceSnapshot], dpi: u32) -> (i32, i32, f32, f32) {
    layout_for_height(calc_content_height(devices, dpi), dpi)
}

fn content_height(st: &FlyoutState) -> f32 {
    if let Some(rows) = &st.history {
        px(22.0 + 46.0 * rows.len().max(1) as f32, st.dpi)
    } else {
        calc_content_height(&st.devices, st.dpi)
    }
}

fn layout_for_height(content_h: f32, dpi: u32) -> (i32, i32, f32, f32) {
    let width = px(FLYOUT_W_DP, dpi);
    let pad_y = px(PAD_Y_DP, dpi);
    let header_h = px(HEADER_H_DP, dpi);
    let footer_h = px(FOOTER_H_DP, dpi);

    let body_h = content_h.min(px(360.0, dpi));

    let total_h = pad_y
        + header_h
        + px(12.0, dpi)
        + body_h
        + px(14.0, dpi)
        + footer_h
        + pad_y;
    (width.round() as i32, total_h.round() as i32, content_h, body_h)
}

fn inset_rect(r: D2D_RECT_F, d: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.left + d,
        top: r.top + d,
        right: r.right - d,
        bottom: r.bottom - d,
    }
}

/// Рисует карточку/кнопку Lagom с ровной 1px внутренней обводкой без выхода за границы.
fn draw_outlined_surface(
    surf: &Surface,
    rect: D2D_RECT_F,
    radius: f32,
    fill: D2D1_COLOR_F,
    border: Option<D2D1_COLOR_F>,
) {
    surf.fill_rounded_rect(rect, radius, fill);
    if let Some(stroke) = border {
        surf.stroke_rounded_rect(inset_rect(rect, 0.5), (radius - 0.5).max(1.0), stroke, 1.0);
    }
}

struct DotLabel<'a> {
    text: &'a str,
    fmt: &'a IDWriteTextFormat,
    text_color: D2D1_COLOR_F,
    dot_color: Option<D2D1_COLOR_F>,
}

/// Рисует по центру кнопки аккуратную связку `● Текст` (или только `Текст`).
fn draw_centered_dot_label(
    d2d: &D2DContext,
    surf: &Surface,
    rect: D2D_RECT_F,
    label: DotLabel<'_>,
    dpi: u32,
) {
    let Some(dot) = label.dot_color else {
        surf.draw_text_tabular(d2d, label.text, label.fmt, rect, label.text_color);
        return;
    };
    let dot_r = px(2.5, dpi);
    let dot_d = dot_r * 2.0;
    let gap = px(6.0, dpi);
    let pad = px(6.0, dpi);
    let avail_w = (rect.right - rect.left - pad * 2.0).max(1.0);
    let (tw, _) = d2d.measure_text_tabular(label.text, label.fmt);
    let text_w = tw.ceil().min((avail_w - dot_d - gap).max(1.0));
    let group_w = dot_d + gap + text_w;
    let start_x = rect.left + pad + ((avail_w - group_w) * 0.5).max(0.0);
    let cy = (rect.top + rect.bottom) * 0.5;

    surf.fill_ellipse(
        Vector2 {
            X: start_x + dot_r,
            Y: cy,
        },
        dot_r,
        dot_r,
        dot,
    );
    let text_left = start_x + dot_d + gap;
    let text_right = (text_left + text_w + 2.0)
        .min(rect.right - px(2.0, dpi))
        .max(text_left + 1.0);
    surf.draw_text_tabular(
        d2d,
        label.text,
        label.fmt,
        D2D_RECT_F {
            left: text_left,
            top: rect.top,
            right: text_right,
            bottom: rect.bottom,
        },
        label.text_color,
    );
}

fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

fn format_device_meta(d: &DeviceSnapshot, is_hidden: bool) -> String {
    if d.percent.is_none() && d.level_text.is_none() {
        return if d.airpods.is_some() {
            "Подключено · ждём данные о заряде".into()
        } else { "Подключено · заряд недоступен".into() };
    }
    let hfp = d.airpods.as_ref().is_some_and(|a| a.hfp_fallback);
    let mut parts = vec![if hfp { "Общий заряд · HFP".into() } else { d.connection.label_ru().to_string() }];
    if let Some(badge) = d.accuracy.badge_ru().filter(|_| !hfp) {
        parts.push(badge.to_string());
    }
    if let Some(mv) = d.millivolts {
        parts.push(format!("{mv} мВ"));
    }
    if d.updated_age_secs >= 20 || d.asleep {
        parts.push(format_age_ru(d.updated_age_secs, d.asleep));
    }
    if d.battery_cached() && !d.asleep && d.updated_age_secs < 20 {
        parts.push(format!("{} с назад", d.updated_age_secs));
    }
    if is_hidden {
        parts.push("скрыто".to_string());
    }
    parts.join(" · ")
}

fn paint_flyout(hwnd: HWND, st: &mut FlyoutState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut cr = windows::Win32::Foundation::RECT::default();
    let _ = unsafe { GetClientRect(hwnd, &mut cr) };
    let w = (cr.right - cr.left).max(1);
    let h = (cr.bottom - cr.top).max(1);
    let dpi = st.dpi;

    st.zones.clear();

    let surf_res = if st.acrylic {
        Surface::new_transparent(&st.d2d, w, h)
    } else {
        Surface::new_opaque(&st.d2d, w, h)
    };
    if let Ok(surf) = surf_res {
        surf.begin(if st.acrylic { BG_GLASS_TINT } else { BG_SURFACE });

        let pad_x = px(PAD_X_DP, dpi);
        let pad_y = px(PAD_Y_DP, dpi);
        let disp = st.d2d.display_font_family();
        let ui = st.d2d.ui_font_family();

        let fmt_title = st.d2d.text_format(disp, px(14.5, dpi), Weight::SemiBold, TextAlign::Left).ok();
        let fmt_count = st.d2d.text_format(ui, px(12.0, dpi), Weight::Regular, TextAlign::Right).ok();
        let fmt_name = st.d2d.text_format(ui, px(13.5, dpi), Weight::Medium, TextAlign::Left).ok();
        let fmt_meta = st.d2d.text_format(ui, px(11.5, dpi), Weight::Regular, TextAlign::Left).ok();
        let fmt_pct = st.d2d.text_format(disp, px(15.0, dpi), Weight::SemiBold, TextAlign::Right).ok();
        let fmt_chip_lbl = st.d2d.text_format(ui, px(11.0, dpi), Weight::Medium, TextAlign::Center).ok();
        let fmt_chip_val = st.d2d.text_format(ui, px(13.0, dpi), Weight::SemiBold, TextAlign::Center).ok();
        let fmt_btn = st.d2d.text_format(ui, px(12.0, dpi), Weight::Medium, TextAlign::Center).ok();

        // Шапка (единая геометрия с Egoist Display)
        let header_h = px(HEADER_H_DP, dpi);
        let btn_sz = px(26.0, dpi);
        let btn_top_hdr = pad_y + (header_h - btn_sz) * 0.5;
        let ref_btn = D2D_RECT_F {
            left: w as f32 - pad_x - btn_sz,
            top: btn_top_hdr,
            right: w as f32 - pad_x,
            bottom: btn_top_hdr + btn_sz,
        };
        if let Some(ref ft) = fmt_title {
            surf.draw_text(
                if st.history.is_some() { "История" } else { "Egoist Battery" },
                ft,
                D2D_RECT_F {
                    left: pad_x,
                    top: pad_y,
                    right: pad_x + px(136.0, dpi),
                    bottom: pad_y + header_h,
                },
                TEXT_PRIMARY,
            );
        }
        let toggle = D2D_RECT_F {
            left: ref_btn.left - px(88.0, dpi), top: btn_top_hdr,
            right: ref_btn.left - px(4.0, dpi), bottom: btn_top_hdr + btn_sz,
        };
        let hovered = st.hover_idx == Some(st.zones.len());
        st.zones.push(HitZone { rect: toggle, target: HitTarget::History });
        if hovered { surf.fill_rounded_rect(toggle, px(7.0, dpi), BG_HOVER); }
        if let Some(ref fmt) = fmt_btn {
            surf.draw_text(if st.history.is_some() { "Устройства" } else { "История" },
                fmt, toggle, if hovered { TEXT_PRIMARY } else { TEXT_SECONDARY });
        }
        let count_text = if let Some(rows) = &st.history { rows.len().to_string() }
            else { format!("{} устр.", st.devices.len()) };
        if let Some(ref fc) = fmt_count {
            surf.draw_text_tabular(
                &st.d2d,
                &count_text,
                fc,
                D2D_RECT_F {
                    left: pad_x + px(115.0, dpi),
                    top: pad_y,
                    right: toggle.left - px(2.0, dpi),
                    bottom: pad_y + header_h,
                },
                TEXT_MUTED,
            );
        }

        let ref_idx = st.zones.len();
        st.zones.push(HitZone {
            rect: ref_btn,
            target: HitTarget::Refresh,
        });
        let ref_hovered = st.hover_idx == Some(ref_idx);
        if ref_hovered {
            surf.fill_rounded_rect(ref_btn, px(7.0, dpi), BG_HOVER);
        }
        draw_refresh(
            &st.d2d,
            &surf,
            D2D_RECT_F {
                left: ref_btn.left + px(5.5, dpi),
                top: ref_btn.top + px(5.5, dpi),
                right: ref_btn.right - px(5.5, dpi),
                bottom: ref_btn.bottom - px(5.5, dpi),
            },
            if ref_hovered { TEXT_PRIMARY } else { TEXT_SECONDARY },
        );

        let head_div_y = (pad_y + header_h + px(4.0, dpi)).round();
        surf.fill_rect(
            D2D_RECT_F {
                left: pad_x,
                top: head_div_y,
                right: w as f32 - pad_x,
                bottom: head_div_y + 1.0,
            },
            DIVIDER,
        );

        // Список устройств без двойных карточек (с поддержкой прокрутки колесом мыши)
        let body_top = head_div_y + px(8.0, dpi);
        let gap = px(ROW_GAP_DP, dpi);
        let footer_btn_h = px(FOOTER_H_DP, dpi);
        let footer_div_y = (h as f32 - pad_y - footer_btn_h - px(7.0, dpi)).round();
        let body_bottom = (footer_div_y - px(7.0, dpi)).max(body_top + 1.0);
        let body_h = body_bottom - body_top;
        let content_h = content_height(st);
        let max_scroll = (content_h - body_h).max(0.0);
        st.max_scroll_y = max_scroll;
        st.scroll_y = st.scroll_y.clamp(0.0, max_scroll);

        let body_clip = D2D_RECT_F {
            left: 0.0,
            top: body_top,
            right: w as f32,
            bottom: body_bottom,
        };
        surf.push_clip(body_clip);

        let mut y = body_top - st.scroll_y;

        if let Some(rows) = &st.history {
            if let (Some(name), Some(meta), Some(count)) = (&fmt_name, &fmt_meta, &fmt_count) {
                let right = w as f32 - pad_x;
                surf.draw_text(if rows.is_empty() { "Пока нет событий" } else { "* сохранено     + зарядка" },
                    meta, D2D_RECT_F { left: pad_x, right, top: y, bottom: y + px(18.0, dpi) }, TEXT_MUTED);
                y += px(22.0, dpi);
                for row in rows {
                    if y >= body_bottom { break; }
                    let sep = right - px(94.0, dpi);
                    if y + px(44.0, dpi) >= body_top {
                        surf.draw_text(&row.name, name, D2D_RECT_F {
                            left: pad_x, right: sep - px(6.0, dpi), top: y, bottom: y + px(20.0, dpi)
                        }, TEXT_PRIMARY);
                        surf.draw_text_tabular(&st.d2d, &row.time, count, D2D_RECT_F {
                            left: sep, right, top: y, bottom: y + px(20.0, dpi)
                        }, TEXT_MUTED);
                        surf.draw_text_tabular(&st.d2d, &row.detail, meta, D2D_RECT_F {
                            left: pad_x, right, top: y + px(20.0, dpi), bottom: y + px(38.0, dpi)
                        }, TEXT_SECONDARY);
                    }
                    y += px(46.0, dpi);
                }
            }
        } else if st.devices.is_empty() {
            if let Some(ref fnm) = fmt_name {
                surf.draw_text(
                    "Устройства не найдены",
                    fnm,
                    D2D_RECT_F {
                        left: pad_x,
                        top: y + px(4.0, dpi),
                        right: w as f32 - pad_x,
                        bottom: y + px(24.0, dpi),
                    },
                    TEXT_SECONDARY,
                );
            }
            if let Some(ref fm) = fmt_meta {
                surf.draw_text(
                    "Включите мышь или наушники и нажмите ↻",
                    fm,
                    D2D_RECT_F {
                        left: pad_x,
                        top: y + px(24.0, dpi),
                        right: w as f32 - pad_x,
                        bottom: y + px(44.0, dpi),
                    },
                    TEXT_MUTED,
                );
            }
        } else {
            for (i, d) in st.devices.iter().enumerate() {
                let rh = row_height(d, dpi);
                if y + rh < body_top {
                    y += rh + gap;
                    continue;
                }
                if y > body_bottom {
                    break;
                }
                if i > 0 {
                    let div_y = (y - gap * 0.5).round();
                    if div_y >= body_top && div_y <= body_bottom {
                        surf.fill_rect(
                            D2D_RECT_F {
                                left: pad_x,
                                top: div_y,
                                right: w as f32 - pad_x,
                                bottom: div_y + 1.0,
                            },
                            DIVIDER,
                        );
                    }
                }

                let is_hidden = st.config.hidden_keys.contains(&d.key);
                let tone = tone_for_device(d, st.config.low_battery_threshold);
                let accent = tone_color_dark(tone);

                // Кнопка-глаз (1 клик: скрыть/показать на панели; хит-зона обрезана по области списка)
                let eye_rect = D2D_RECT_F {
                    left: pad_x - px(2.0, dpi),
                    top: y + px(2.0, dpi),
                    right: pad_x + px(23.0, dpi),
                    bottom: y + px(27.0, dpi),
                };
                let hit_top = eye_rect.top.max(body_top);
                let hit_bottom = eye_rect.bottom.min(body_bottom);
                let eye_hovered = if hit_bottom - hit_top >= px(6.0, dpi) {
                    let eye_idx = st.zones.len();
                    st.zones.push(HitZone {
                        rect: D2D_RECT_F {
                            left: eye_rect.left,
                            top: hit_top,
                            right: eye_rect.right,
                            bottom: hit_bottom,
                        },
                        target: HitTarget::ToggleEye(d.key.clone()),
                    });
                    st.hover_idx == Some(eye_idx)
                } else {
                    false
                };
                if eye_hovered {
                    surf.fill_rounded_rect(eye_rect, px(7.0, dpi), BG_HOVER);
                }

                let glyph_box = D2D_RECT_F {
                    left: eye_rect.left + px(4.5, dpi),
                    top: eye_rect.top + px(4.5, dpi),
                    right: eye_rect.right - px(4.5, dpi),
                    bottom: eye_rect.bottom - px(4.5, dpi),
                };
                if eye_hovered || is_hidden {
                    draw_eye(
                        &st.d2d,
                        &surf,
                        glyph_box,
                        is_hidden,
                        if is_hidden { TEXT_MUTED } else { TEXT_PRIMARY },
                    );
                } else {
                    draw_device_icon(
                        &st.d2d,
                        &surf,
                        d.kind,
                        glyph_box,
                        if d.charging { SUCCESS } else { TEXT_PRIMARY },
                    );
                }

                // Правый блок с процентом + молнией
                let pct_w = px(50.0, dpi);
                let bolt_reserve = if d.charging { px(13.0, dpi) } else { 0.0 };
                let name_left = eye_rect.right + px(7.0, dpi);
                let name_right = w as f32 - pad_x - pct_w - bolt_reserve - px(8.0, dpi);

                if d.charging {
                    draw_bolt(
                        &st.d2d,
                        &surf,
                        D2D_RECT_F {
                            left: w as f32 - pad_x - pct_w - px(11.0, dpi),
                            top: y + px(5.0, dpi),
                            right: w as f32 - pad_x - pct_w,
                            bottom: y + px(17.0, dpi),
                        },
                        SUCCESS,
                    );
                }
                if let Some(ref fp) = fmt_pct {
                    surf.draw_text_tabular(
                        &st.d2d,
                        &d.short_percent_text(),
                        fp,
                        D2D_RECT_F {
                            left: w as f32 - pad_x - pct_w,
                            top: y,
                            right: w as f32 - pad_x,
                            bottom: y + px(22.0, dpi),
                        },
                        if is_hidden { TEXT_MUTED } else { accent },
                    );
                }

                // Имя устройства (с CLIP и многоточием)
                if let Some(ref fnm) = fmt_name {
                    surf.draw_text(
                        &d.name,
                        fnm,
                        D2D_RECT_F {
                            left: name_left,
                            top: y,
                            right: name_right,
                            bottom: y + px(21.0, dpi),
                        },
                        if is_hidden { TEXT_SECONDARY } else { TEXT_PRIMARY },
                    );
                }

                // Строка метаданных с табличными цифрами (мВ, возраст)
                if let Some(ref fm) = fmt_meta {
                    surf.draw_text_tabular(
                        &st.d2d,
                        &format_device_meta(d, is_hidden),
                        fm,
                        D2D_RECT_F {
                            left: name_left,
                            top: y + px(21.0, dpi),
                            right: w as f32 - pad_x,
                            bottom: y + px(37.0, dpi),
                        },
                        TEXT_MUTED,
                    );
                }

                // Полоса заряда Lagom (3.5px трек #26262A + контрастная заливка)
                let bar_top = y + px(42.0, dpi);
                let bar_h = px(3.5, dpi);
                let bar_rect = D2D_RECT_F {
                    left: pad_x,
                    top: bar_top,
                    right: w as f32 - pad_x,
                    bottom: bar_top + bar_h,
                };
                if let Some(pct) = d.percent {
                    surf.fill_rounded_rect(bar_rect, bar_h * 0.5, TRACK_BG);
                    let fill_w = (bar_rect.right - bar_rect.left) * (pct as f32 / 100.0);
                    if fill_w > 2.0 {
                        surf.fill_rounded_rect(
                            D2D_RECT_F {
                                left: bar_rect.left,
                                top: bar_rect.top,
                                right: bar_rect.left + fill_w,
                                bottom: bar_rect.bottom,
                            },
                            bar_h * 0.5,
                            if is_hidden { TEXT_FAINT } else { accent },
                        );
                    }
                }

                // Компактная 3-колоночная сетка AirPods: Левый / Правый / Кейс (--surface-2 + --line)
                if let Some(ref ap) = d.airpods {
                    let chip_top = bar_rect.bottom + px(8.0, dpi);
                    let chip_h = px(42.0, dpi);
                    let chip_bottom = chip_top + chip_h;
                    let inner_w = w as f32 - pad_x * 2.0;
                    let chip_gap = px(6.0, dpi);
                    let chip_w = (inner_w - chip_gap * 2.0) / 3.0;

                    let items = [
                        ("Левый", &ap.left, false),
                        ("Правый", &ap.right, false),
                        ("Кейс", &ap.case, true),
                    ];
                    for (idx_p, (label, part, is_case)) in items.iter().enumerate() {
                        let cl = pad_x + (chip_w + chip_gap) * idx_p as f32;
                        let cr_rect = D2D_RECT_F {
                            left: cl,
                            top: chip_top,
                            right: cl + chip_w,
                            bottom: chip_bottom,
                        };
                        draw_outlined_surface(&surf, cr_rect, px(8.0, dpi), SURFACE_2, Some(LINE));

                        if let Some(ref fl) = fmt_chip_lbl {
                            surf.draw_text(
                                label,
                                fl,
                                D2D_RECT_F {
                                    left: cr_rect.left + px(4.0, dpi),
                                    top: cr_rect.top + px(3.0, dpi),
                                    right: cr_rect.right - px(4.0, dpi),
                                    bottom: cr_rect.top + px(19.0, dpi),
                                },
                                TEXT_MUTED,
                            );
                        }

                        let (val_txt, val_col) = match part.percent {
                            Some(_) if part.cached => (part.display_ru(), TEXT_SECONDARY),
                            Some(p) if part.charging => (format!("{p}%"), SUCCESS),
                            Some(p) if p <= st.config.low_battery_threshold => {
                                (format!("{p}%"), RED)
                            }
                            Some(p) if p <= 35 => (format!("{p}%"), AMBER),
                            Some(p) => (format!("{p}%"), TEXT_PRIMARY),
                            None => (
                                if *is_case { "откройте" } else { "нет данных" }.to_string(),
                                TEXT_MUTED,
                            ),
                        };

                        let val_rect = D2D_RECT_F {
                            left: cr_rect.left + px(4.0, dpi),
                            top: cr_rect.top + px(19.0, dpi),
                            right: cr_rect.right - px(4.0, dpi),
                            bottom: cr_rect.bottom - px(3.0, dpi),
                        };
                        if let Some(ref fv) = fmt_chip_val {
                            if part.percent.is_some() && part.charging {
                                let (tw, _) = st.d2d.measure_text_tabular(&val_txt, fv);
                                let bolt_w = px(9.0, dpi);
                                let bolt_gap = px(2.0, dpi);
                                let avail_w = (val_rect.right - val_rect.left).max(1.0);
                                let group_w = (tw + bolt_gap + bolt_w).min(avail_w);
                                let start_x = val_rect.left + ((avail_w - group_w) * 0.5).max(0.0);
                                let text_w = (group_w - bolt_gap - bolt_w).max(1.0);
                                surf.draw_text_tabular(
                                    &st.d2d,
                                    &val_txt,
                                    fv,
                                    D2D_RECT_F {
                                        left: start_x,
                                        top: val_rect.top,
                                        right: start_x + text_w + 1.0,
                                        bottom: val_rect.bottom,
                                    },
                                    val_col,
                                );
                                let cy = (val_rect.top + val_rect.bottom) * 0.5;
                                let bolt_h = px(10.0, dpi);
                                let bx = start_x + text_w + bolt_gap;
                                draw_bolt(
                                    &st.d2d,
                                    &surf,
                                    D2D_RECT_F {
                                        left: bx,
                                        top: cy - bolt_h * 0.5,
                                        right: (bx + bolt_w).min(cr_rect.right - px(2.0, dpi)),
                                        bottom: cy + bolt_h * 0.5,
                                    },
                                    SUCCESS,
                                );
                            } else {
                                surf.draw_text_tabular(&st.d2d, &val_txt, fv, val_rect, val_col);
                            }
                        }
                    }
                }

                y += rh + gap;
            }
        }

        if max_scroll > 0.5 {
            let thumb_h = ((body_h / content_h) * body_h).max(px(20.0, dpi)).min(body_h);
            let thumb_top = body_top + (st.scroll_y / max_scroll) * (body_h - thumb_h);
            let sb_x = w as f32 - px(5.0, dpi);
            surf.fill_rounded_rect(
                D2D_RECT_F {
                    left: sb_x,
                    top: thumb_top,
                    right: sb_x + px(2.5, dpi),
                    bottom: thumb_top + thumb_h,
                },
                px(1.25, dpi),
                TEXT_MUTED,
            );
        }

        surf.pop_clip();

        // Нижняя строка действий (единый вид с Egoist Display: Lagom --surface-2 + --line)
        surf.fill_rect(
            D2D_RECT_F {
                left: pad_x,
                top: footer_div_y,
                right: w as f32 - pad_x,
                bottom: footer_div_y + 1.0,
            },
            DIVIDER,
        );

        let btn_top = footer_div_y + px(7.0, dpi);
        let inner_w = w as f32 - pad_x * 2.0;
        let btn_gap = px(6.0, dpi);
        let w_mode = (inner_w - btn_gap * 2.0) * 0.34;
        let w_auto = (inner_w - btn_gap * 2.0) * 0.40;
        let w_quit = inner_w - btn_gap * 2.0 - w_mode - w_auto;

        let mode_lbl = match st.config.display_mode {
            DisplayMode::TaskbarWidget => "Панель",
            DisplayMode::TrayOnly => "Трей",
        };
        let buttons = [
            (
                D2D_RECT_F {
                    left: pad_x,
                    top: btn_top,
                    right: pad_x + w_mode,
                    bottom: btn_top + footer_btn_h,
                },
                mode_lbl,
                st.config.display_mode == DisplayMode::TaskbarWidget,
                HitTarget::DisplayMode,
                false,
            ),
            (
                D2D_RECT_F {
                    left: pad_x + w_mode + btn_gap,
                    top: btn_top,
                    right: pad_x + w_mode + btn_gap + w_auto,
                    bottom: btn_top + footer_btn_h,
                },
                "Автозапуск",
                st.autostart_on,
                HitTarget::Autostart,
                false,
            ),
            (
                D2D_RECT_F {
                    left: pad_x + w_mode + btn_gap + w_auto + btn_gap,
                    top: btn_top,
                    right: pad_x + w_mode + btn_gap + w_auto + btn_gap + w_quit,
                    bottom: btn_top + footer_btn_h,
                },
                "Выход",
                false,
                HitTarget::Quit,
                true,
            ),
        ];

        for (rect, label, active, target, is_quit) in buttons {
            let b_idx = st.zones.len();
            st.zones.push(HitZone { rect, target });
            let hovered = st.hover_idx == Some(b_idx);
            if is_quit {
                if hovered {
                    surf.fill_rounded_rect(rect, px(8.0, dpi), RED_SOFT);
                }
            } else if active {
                let fill = if hovered { SURFACE_3 } else { SURFACE_2 };
                let border = if hovered { LINE_STRONG } else { LINE };
                draw_outlined_surface(&surf, rect, px(8.0, dpi), fill, Some(border));
            } else if hovered {
                surf.fill_rounded_rect(rect, px(8.0, dpi), BG_HOVER);
            }

            let txt_col = if is_quit {
                if hovered { RED } else { TEXT_MUTED }
            } else if active || hovered {
                TEXT_PRIMARY
            } else {
                TEXT_MUTED
            };
            if let Some(ref fb) = fmt_btn {
                draw_centered_dot_label(
                    &st.d2d,
                    &surf,
                    rect,
                    DotLabel {
                        text: label,
                        fmt: fb,
                        text_color: txt_col,
                        dot_color: active.then_some(SUCCESS),
                    },
                    dpi,
                );
            }
        }

        surf.end();
        unsafe {
            let _ = BitBlt(hdc, 0, 0, w, h, Some(surf.hdc), 0, 0, SRCCOPY);
        }
    }

    unsafe {
        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<FlyoutState>;
    match msg {
        WM_NCCREATE => {
            let cs = lp.0 as *const CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
            LRESULT(1)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            if let Some(cell) = ptr.as_ref() {
                paint_flyout(hwnd, &mut cell.borrow_mut());
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) as u32 == WA_INACTIVE {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(cell) = ptr.as_ref() {
                    cell.borrow_mut().last_closed_at = Some(Instant::now());
                }
                trim_working_set();
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(cell) = ptr.as_ref() {
                    cell.borrow_mut().last_closed_at = Some(Instant::now());
                }
                trim_working_set();
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_MOUSEMOVE => {
            if let Some(cell) = ptr.as_ref() {
                let x = (lp.0 & 0xFFFF) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
                let mut st = cell.borrow_mut();
                let found = st.zones.iter().position(|z| contains(z.rect, x, y));
                if found != st.hover_idx {
                    st.hover_idx = found;
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Some(cell) = ptr.as_ref() {
                let mut st = cell.borrow_mut();
                if st.hover_idx.take().is_some() {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if let Some(cell) = ptr.as_ref() {
                let delta = ((wp.0 >> 16) as i16) as f32;
                let mut st = cell.borrow_mut();
                if st.max_scroll_y > 0.5 {
                    let step = px(36.0, st.dpi);
                    let next = (st.scroll_y - (delta / 120.0) * step).clamp(0.0, st.max_scroll_y);
                    if (next - st.scroll_y).abs() > 0.1 {
                        st.scroll_y = next;
                        st.hover_idx = None;
                        let _ = InvalidateRect(Some(hwnd), None, false);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if let Some(cell) = ptr.as_ref() {
                let x = (lp.0 & 0xFFFF) as i16 as f32;
                let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
                let (notify, action_msg, action) = {
                    let mut st = cell.borrow_mut();
                    let target = st
                        .zones
                        .iter()
                        .find(|z| contains(z.rect, x, y))
                        .map(|z| z.target.clone());
                    let action = target.map(|t| match t {
                        HitTarget::History => FlyoutAction::History,
                        HitTarget::Refresh => FlyoutAction::Refresh,
                        HitTarget::ToggleEye(k) => FlyoutAction::ToggleHidden(k),
                        HitTarget::DisplayMode => FlyoutAction::ToggleDisplayMode,
                        HitTarget::Autostart => FlyoutAction::ToggleAutostart,
                        HitTarget::Quit => FlyoutAction::Quit,
                    });
                    if let Some(ref act) = action {
                        st.pending_actions.push(act.clone());
                    }
                    (st.notify_hwnd, st.action_msg, action)
                };
                if let Some(act) = action {
                    if matches!(act, FlyoutAction::Quit) {
                        let _ = ShowWindow(hwnd, SW_HIDE);
                    }
                    let _ = PostMessageW(Some(notify), action_msg, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::calc_flyout_layout;
    use battery_core::model::{BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};

    fn dummy_mouse(idx: usize) -> DeviceSnapshot {
        DeviceSnapshot {
            key: format!("mouse:{idx}"),
            name: format!("Mouse {idx}"),
            kind: DeviceKind::Mouse,
            connection: ConnectionKind::Wireless24Ghz,
            percent: Some(80),
            level_text: None,
            accuracy: BatteryAccuracy::Exact,
            charging: false,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: None,
            hidden: false,
        }
    }

    #[test]
    fn native_hidden_flyout_switches_and_scrolls_history_at_two_scales() {
        use super::*;
        use windows::Win32::UI::WindowsAndMessaging::SendMessageW;
        let context = Rc::new(D2DContext::new().unwrap());
        let flyout = FlyoutWindow::new(context, HWND::default(), 0, 96).unwrap();
        let mut headphones = dummy_mouse(0);
        headphones.name = "AirPods Pro (тест)".into();
        headphones.kind = DeviceKind::Earbuds;
        headphones.airpods = Some(Default::default());
        headphones.percent = None;
        assert!(format_device_meta(&headphones, false).contains("ждём"));
        for dpi in [96, 144] {
            let (width, height, _, _) = {
                let mut st = flyout.state.borrow_mut();
                st.dpi = dpi;
                st.devices = vec![headphones.clone(), dummy_mouse(1)];
                layout_for_height(content_height(&st), dpi)
            };
            unsafe {
                SetWindowPos(flyout.hwnd, None, 0, 0, width, height, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
                let _ = SendMessageW(flyout.hwnd, WM_PAINT, None, None);
            }
            let rect = flyout.state.borrow().zones.iter().find(|z| z.target == HitTarget::History).unwrap().rect;
            let point = LPARAM(((rect.top as isize + 3) << 16) | (rect.left as isize + 3));
            unsafe { let _ = SendMessageW(flyout.hwnd, WM_LBUTTONUP, None, Some(point)); }
            assert_eq!(flyout.take_actions(), [FlyoutAction::History]);
            flyout.toggle_history();
            flyout.state.borrow_mut().history = Some(vec![HistoryRow {
                time: "21.12 12:30:00".into(), name: "Яндекс Станция Миди".into(),
                detail: "Подключено · заряд недоступен".into()
            }; 14]);
            unsafe {
                let _ = SendMessageW(flyout.hwnd, WM_PAINT, None, None);
                let _ = SendMessageW(flyout.hwnd, WM_MOUSEWHEEL, Some(WPARAM(0xff88_0000)), None);
            }
            assert!(flyout.state.borrow().scroll_y > 0.0);
            assert!(!flyout.is_visible());
            flyout.toggle_history();
            assert_eq!(flyout.state.borrow().scroll_y, 0.0);
            assert!(flyout.state.borrow().history.is_none());
        }
    }

    #[test]
    fn flyout_enables_scroll_when_many_devices_exceed_max_height() {
        let two = vec![dummy_mouse(1), dummy_mouse(2)];
        let (_, _, content_two, body_two) = calc_flyout_layout(&two, 96);
        assert!(content_two <= body_two);

        let ten: Vec<DeviceSnapshot> = (0..10).map(dummy_mouse).collect();
        let (w, h, content_ten, body_ten) = calc_flyout_layout(&ten, 96);
        assert_eq!(w, 320);
        assert!(content_ten > body_ten);
        assert!(h < 500);
    }
}
