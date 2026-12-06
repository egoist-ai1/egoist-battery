//! Кастомная всплывающая подсказка в стиле Egoist Dark Glass (никогда не обрезается у края экрана).

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon};
use crate::ui::theme::{
    tone_color_dark, BG_CARD, BG_SURFACE, BORDER_SUBTLE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    TRACK_BG,
};
use crate::ui::{apply_win11_card_chrome, monitor_work_area};
use battery_core::{clamp_popup_rect, format_age_ru, tone_for_device, DeviceSnapshot, RectI, SizeI};
use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, EndPaint, InvalidateRect, PAINTSTRUCT, SRCCOPY,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, LoadCursorW,
    RegisterClassExW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND, WM_NCCREATE, WM_PAINT,
    WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

struct TooltipState {
    d2d: std::rc::Rc<D2DContext>,
    devices: Vec<DeviceSnapshot>,
    low_threshold: u8,
    dpi: u32,
}

pub struct TooltipWindow {
    hwnd: HWND,
    state: Box<RefCell<TooltipState>>,
}

impl TooltipWindow {
    pub fn new(d2d: std::rc::Rc<D2DContext>, dpi: u32) -> windows::core::Result<Self> {
        let hinst = unsafe { GetModuleHandleW(None)? };
        let class_name = w!("EgoistBattery_Tooltip");

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };

        let mut state = Box::new(RefCell::new(TooltipState {
            d2d,
            devices: Vec::new(),
            low_threshold: 15,
            dpi: dpi.max(96),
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

        apply_win11_card_chrome(hwnd);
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

fn row_height(d: &DeviceSnapshot, dpi: u32) -> f32 {
    if d.airpods.is_some() {
        px(54.0, dpi)
    } else {
        px(40.0, dpi)
    }
}

fn calc_size(st: &TooltipState) -> (i32, i32) {
    let dpi = st.dpi;
    let w = px(320.0, dpi);
    if st.devices.is_empty() {
        return (px(240.0, dpi).round() as i32, px(54.0, dpi).round() as i32);
    }
    let mut h = px(12.0, dpi) * 2.0;
    for (i, d) in st.devices.iter().enumerate() {
        h += row_height(d, dpi);
        if i + 1 < st.devices.len() {
            h += px(6.0, dpi);
        }
    }
    (w.round() as i32, h.round() as i32)
}

fn paint_tooltip(hwnd: HWND, st: &TooltipState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
    let mut cr = windows::Win32::Foundation::RECT::default();
    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut cr) };
    let w = (cr.right - cr.left).max(1);
    let h = (cr.bottom - cr.top).max(1);
    let dpi = st.dpi;

    if let Ok(surf) = Surface::new(&st.d2d, w, h) {
        surf.begin(BG_SURFACE);

        let pad = px(12.0, dpi);
        let ui_fam = st.d2d.ui_font_family();
        let disp_fam = st.d2d.display_font_family();

        let fmt_name = st.d2d.text_format(ui_fam, px(12.5, dpi), Weight::Medium, TextAlign::Left).ok();
        let fmt_sub = st.d2d.text_format(ui_fam, px(10.5, dpi), Weight::Regular, TextAlign::Left).ok();
        let fmt_pct = st.d2d.text_format(disp_fam, px(12.5, dpi), Weight::SemiBold, TextAlign::Right).ok();

        if st.devices.is_empty() {
            if let Some(ref fnm) = fmt_name {
                surf.draw_text(
                    "Нет активных беспроводных устройств",
                    fnm,
                    D2D_RECT_F {
                        left: pad,
                        top: 0.0,
                        right: w as f32 - pad,
                        bottom: h as f32,
                    },
                    TEXT_SECONDARY,
                );
            }
        } else {
            let mut y = pad;
            for d in &st.devices {
                let rh = row_height(d, dpi);
                let card = D2D_RECT_F {
                    left: pad,
                    top: y,
                    right: w as f32 - pad,
                    bottom: y + rh,
                };
                surf.fill_rounded_rect(card, px(8.0, dpi), BG_CARD);
                surf.stroke_rounded_rect(card, px(8.0, dpi), BORDER_SUBTLE, 1.0);

                let tone = tone_for_device(d, st.low_threshold);
                let accent = tone_color_dark(tone);

                let icon_rect = D2D_RECT_F {
                    left: card.left + px(10.0, dpi),
                    top: card.top + px(11.0, dpi),
                    right: card.left + px(26.0, dpi),
                    bottom: card.top + px(27.0, dpi),
                };
                draw_device_icon(&st.d2d, &surf, d.kind, icon_rect, TEXT_PRIMARY);

                let pct_w = px(58.0, dpi);
                if let Some(ref fnm) = fmt_name {
                    surf.draw_text(
                        &d.name,
                        fnm,
                        D2D_RECT_F {
                            left: icon_rect.right + px(8.0, dpi),
                            top: card.top + px(6.0, dpi),
                            right: card.right - pct_w - px(10.0, dpi),
                            bottom: card.top + px(24.0, dpi),
                        },
                        TEXT_PRIMARY,
                    );
                }

                if d.charging {
                    draw_bolt(
                        &st.d2d,
                        &surf,
                        D2D_RECT_F {
                            left: card.right - pct_w - px(4.0, dpi),
                            top: card.top + px(9.0, dpi),
                            right: card.right - pct_w + px(8.0, dpi),
                            bottom: card.top + px(21.0, dpi),
                        },
                        accent,
                    );
                }

                if let Some(ref fpct) = fmt_pct {
                    surf.draw_text(
                        &d.short_percent_text(),
                        fpct,
                        D2D_RECT_F {
                            left: card.right - pct_w,
                            top: card.top + px(6.0, dpi),
                            right: card.right - px(10.0, dpi),
                            bottom: card.top + px(24.0, dpi),
                        },
                        accent,
                    );
                }

                // Подпись (AirPods детали или транспорт + возраст + мВ)
                let sub_text = if let Some(ref ap) = d.airpods {
                    let fmt_p = |p: Option<u8>, ch: bool| -> String {
                        match p {
                            Some(v) if ch => format!("{v}% ⚡"),
                            Some(v) => format!("{v}%"),
                            None => "—".to_string(),
                        }
                    };
                    format!(
                        "Л {} · П {} · Кейс {}  ·  шаг 10%",
                        fmt_p(ap.left.percent, ap.left.charging),
                        fmt_p(ap.right.percent, ap.right.charging),
                        fmt_p(ap.case.percent, ap.case.charging),
                    )
                } else {
                    let mut parts = vec![d.connection.label_ru().to_string()];
                    if let Some(badge) = d.accuracy.badge_ru() {
                        parts.push(badge.to_string());
                    }
                    if let Some(mv) = d.millivolts {
                        parts.push(format!("{mv} мВ"));
                    }
                    if d.updated_age_secs >= 20 || d.asleep {
                        parts.push(format_age_ru(d.updated_age_secs, d.asleep));
                    }
                    parts.join(" · ")
                };

                if let Some(ref fsub) = fmt_sub {
                    surf.draw_text(
                        &sub_text,
                        fsub,
                        D2D_RECT_F {
                            left: icon_rect.right + px(8.0, dpi),
                            top: card.top + px(23.0, dpi),
                            right: card.right - px(10.0, dpi),
                            bottom: card.bottom - px(7.0, dpi),
                        },
                        TEXT_MUTED,
                    );
                }

                // Мини-прогресс-бар у нижнего края карточки
                if let Some(pct) = d.percent {
                    let bar_top = card.bottom - px(4.0, dpi);
                    let bar_rect = D2D_RECT_F {
                        left: card.left + px(10.0, dpi),
                        top: bar_top,
                        right: card.right - px(10.0, dpi),
                        bottom: bar_top + px(2.0, dpi),
                    };
                    surf.fill_rounded_rect(bar_rect, 1.0, TRACK_BG);
                    let fill_w = (bar_rect.right - bar_rect.left) * (pct as f32 / 100.0);
                    if fill_w > 1.0 {
                        surf.fill_rounded_rect(
                            D2D_RECT_F {
                                left: bar_rect.left,
                                top: bar_rect.top,
                                right: bar_rect.left + fill_w,
                                bottom: bar_rect.bottom,
                            },
                            1.0,
                            accent,
                        );
                    }
                }

                y += rh + px(6.0, dpi);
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
