//! Компактная минималистичная всплывающая подсказка в стиле Egoist без лишних рамок и подложек.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon};
use crate::ui::theme::{
    tone_color_dark, BG_GLASS_TINT, BG_SURFACE, DIVIDER, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::ui::{apply_win11_card_chrome, monitor_work_area};
use battery_core::{clamp_popup_rect, format_age_ru, tone_for_device, DeviceSnapshot, RectI, SizeI};
use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, IsWindowVisible, LoadCursorW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND, WM_NCCREATE, WM_PAINT,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

struct TooltipState {
    d2d: std::rc::Rc<D2DContext>,
    devices: Vec<DeviceSnapshot>,
    low_threshold: u8,
    dpi: u32,
    anchor: Option<RectI>,
    acrylic: bool,
}

pub struct TooltipWindow {
    hwnd: HWND,
    state: Box<RefCell<TooltipState>>,
}

impl TooltipWindow {
    pub fn new(d2d: std::rc::Rc<D2DContext>, dpi: u32) -> windows::core::Result<Self> {
        let hinst = unsafe { GetModuleHandleW(None)? };
        let class_name = w!("EgoistBattery_Tooltip");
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

        let mut state = Box::new(RefCell::new(TooltipState {
            d2d,
            devices: Vec::new(),
            low_threshold: 15,
            dpi: dpi.max(96),
            anchor: None,
            acrylic: false,
        }));

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                class_name,
                w!(""),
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

    pub fn show(&self, anchor: RectI, devices: &[DeviceSnapshot], low_threshold: u8, dpi: u32) {
        let (w_px, h_px) = {
            let mut st = self.state.borrow_mut();
            st.devices = devices.iter().filter(|d| !d.hidden).cloned().collect();
            if st.devices.is_empty() {
                st.devices = devices.to_vec();
            }
            st.low_threshold = low_threshold;
            st.anchor = Some(anchor);
            st.dpi = dpi.max(96);
            calc_size(&st)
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
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn update_if_visible(&self, devices: &[DeviceSnapshot], threshold: u8) {
        if unsafe { IsWindowVisible(self.hwnd) }.as_bool() {
            let (anchor, dpi) = {
                let st = self.state.borrow();
                (st.anchor, st.dpi)
            };
            if let Some(anchor) = anchor {
                self.show(anchor, devices, threshold, dpi);
            }
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for TooltipWindow {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

fn px(v: f32, dpi: u32) -> f32 {
    v * (dpi as f32 / 96.0)
}

fn calc_size(st: &TooltipState) -> (i32, i32) {
    let dpi = st.dpi;
    let w = px(if st.devices.iter().any(|d| d.airpods.is_some()) { 320.0 } else { 276.0 }, dpi);
    if st.devices.is_empty() {
        return (px(226.0, dpi).round() as i32, px(46.0, dpi).round() as i32);
    }
    let pad_y = px(12.0, dpi);
    let row_h = px(38.0, dpi);
    let gap = px(10.0, dpi);
    let h = pad_y * 2.0 + (st.devices.len() as f32) * row_h + ((st.devices.len() - 1) as f32) * gap;
    (w.round() as i32, h.round() as i32)
}

fn format_tooltip_subtitle(d: &DeviceSnapshot) -> String {
    if let Some(ref ap) = d.airpods {

        if [&ap.left, &ap.right, &ap.case].iter().all(|p| p.percent.is_none()) {
            return if ap.hfp_fallback { "Общий заряд Windows · HFP".into() }
                else { "Подключено · ждём данные о заряде".into() };
        }
        let via = if ap.hfp_fallback { " · HFP" } else { "" };
        return format!("Л {}   П {}   Кейс {}{via}", ap.left.display_ru(), ap.right.display_ru(), ap.case.display_ru());
    }

    if d.percent.is_none() && d.level_text.is_none() { return "Подключено · заряд недоступен".into(); }
    let mut parts = vec![d.connection.label_ru().to_string()];
    if let Some(badge) = d.accuracy.badge_ru() {
        parts.push(badge.to_string());
    }
    if let Some(mv) = d.millivolts {
        parts.push(format!("{mv} мВ"));
    }
    if d.battery_cached() && d.updated_age_secs < 20 && !d.asleep {
        parts.push(format!("{} с назад", d.updated_age_secs));
    } else if d.updated_age_secs >= 20 || d.asleep {
        parts.push(format_age_ru(d.updated_age_secs, d.asleep));
    }
    parts.join(" · ")
}

fn paint_tooltip(hwnd: HWND, st: &TooltipState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut cr = windows::Win32::Foundation::RECT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut cr) };
    let w = (cr.right - cr.left).max(1);
    let h = (cr.bottom - cr.top).max(1);
    let dpi = st.dpi;

    let surf_res = if st.acrylic {
        Surface::new_transparent(&st.d2d, w, h)
    } else {
        Surface::new_opaque(&st.d2d, w, h)
    };
    if let Ok(surf) = surf_res {
        surf.begin(if st.acrylic { BG_GLASS_TINT } else { BG_SURFACE });

        let pad_x = px(14.0, dpi);
        let pad_y = px(12.0, dpi);
        let row_h = px(38.0, dpi);
        let gap = px(10.0, dpi);
        let ui_fam = st.d2d.ui_font_family();

        let fmt_name = st.d2d.text_format(ui_fam, px(13.0, dpi), Weight::Medium, TextAlign::Left).ok();
        let fmt_sub = st.d2d.text_format(ui_fam, px(11.5, dpi), Weight::Regular, TextAlign::Left).ok();
        let fmt_pct = st.d2d.text_format(ui_fam, px(13.5, dpi), Weight::SemiBold, TextAlign::Right).ok();

        if st.devices.is_empty() {
            if let Some(ref fnm) = fmt_name {
                surf.draw_text(
                    "Нет подключённых устройств",
                    fnm,
                    D2D_RECT_F {
                        left: pad_x,
                        top: 0.0,
                        right: w as f32 - pad_x,
                        bottom: h as f32,
                    },
                    TEXT_SECONDARY,
                );
            }
        } else {
            let mut y = pad_y;
            for (i, d) in st.devices.iter().enumerate() {
                if i > 0 {
                    let div_y = (y - gap * 0.5).round();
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

                let tone = tone_for_device(d, st.low_threshold);
                let accent = tone_color_dark(tone);

                let icon_sz = px(14.0, dpi);
                let icon_rect = D2D_RECT_F {
                    left: pad_x,
                    top: y + px(2.0, dpi),
                    right: pad_x + icon_sz,
                    bottom: y + px(2.0, dpi) + icon_sz,
                };
                draw_device_icon(&st.d2d, &surf, d.kind, icon_rect, TEXT_PRIMARY);

                let pct_w = px(44.0, dpi);
                let bolt_reserve = if d.charging { px(13.0, dpi) } else { 0.0 };
                let name_right = w as f32 - pad_x - pct_w - bolt_reserve - px(8.0, dpi);

                if let Some(ref fnm) = fmt_name {
                    surf.draw_text(
                        &d.name,
                        fnm,
                        D2D_RECT_F {
                            left: icon_rect.right + px(8.0, dpi),
                            top: y,
                            right: name_right,
                            bottom: y + px(18.0, dpi),
                        },
                        TEXT_PRIMARY,
                    );
                }

                if d.charging {
                    draw_bolt(
                        &st.d2d,
                        &surf,
                        D2D_RECT_F {
                            left: w as f32 - pad_x - pct_w - px(10.0, dpi),
                            top: y + px(3.5, dpi),
                            right: w as f32 - pad_x - pct_w,
                            bottom: y + px(14.5, dpi),
                        },
                        accent,
                    );
                }

                if let Some(ref fpct) = fmt_pct {
                    surf.draw_text_tabular(
                        &st.d2d,
                        &d.short_percent_text(),
                        fpct,
                        D2D_RECT_F {
                            left: w as f32 - pad_x - pct_w,
                            top: y,
                            right: w as f32 - pad_x,
                            bottom: y + px(18.0, dpi),
                        },
                        accent,
                    );
                }

                let sub_text = format_tooltip_subtitle(d);
                if let Some(ref fsub) = fmt_sub {
                    surf.draw_text_tabular(
                        &st.d2d,
                        &sub_text,
                        fsub,
                        D2D_RECT_F {
                            left: icon_rect.right + px(8.0, dpi),
                            top: y + px(19.0, dpi),
                            right: w as f32 - pad_x,
                            bottom: y + row_h,
                        },
                        TEXT_MUTED,
                    );
                }

                y += row_h + gap;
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
    match msg {
        WM_NCCREATE => {
            let cs = lp.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
            if !cs.is_null() {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
            }
            LRESULT(1)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<TooltipState>;
            if let Some(cell) = ptr.as_ref() {
                paint_tooltip(hwnd, &cell.borrow());
                return LRESULT(0);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::format_tooltip_subtitle;
    use battery_core::model::{AirPodsDetails, AirPodsPart, BatteryAccuracy, ConnectionKind, DeviceKind, DeviceSnapshot};

    #[test]
    fn tooltip_subtitle_formats_airpods_buds_and_case() {
        let snap = DeviceSnapshot {
            key: "airpods:1234".to_string(),
            name: "AirPods Pro".to_string(),
            kind: DeviceKind::Earbuds,
            connection: ConnectionKind::BluetoothLe,
            percent: Some(30),
            level_text: None,
            accuracy: BatteryAccuracy::CoarseStep10,
            charging: false,
            asleep: false,
            connected: true,
            millivolts: None,
            updated_age_secs: 0,
            airpods: Some(AirPodsDetails {
                left: AirPodsPart { percent: Some(80), charging: false, last_seen_secs: 0, cached: false },
                right: AirPodsPart { percent: Some(30), charging: true, last_seen_secs: 0, cached: false },
                case: AirPodsPart { percent: Some(70), charging: false, last_seen_secs: 120, cached: true },
                model_name: "AirPods Pro (2 USB-C)".to_string(),
                rssi: -52,
                hfp_fallback: false,
            }),
            hidden: false,
        };
        let s = format_tooltip_subtitle(&snap);
        assert_eq!(s, "Л 80%   П 30%+   Кейс 70% · 2м");
        let mut fallback = snap;
        let ap = fallback.airpods.as_mut().unwrap();
        ap.left = Default::default();
        ap.right = Default::default();
        ap.hfp_fallback = true;
        assert_eq!(format_tooltip_subtitle(&fallback), "Л —   П —   Кейс 70% · 2м · HFP");
    }
}
