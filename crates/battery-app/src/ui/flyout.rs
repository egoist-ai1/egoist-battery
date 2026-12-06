//! Минималистичное всплывающее меню Egoist: все показатели с первого взгляда, 0 лишних кликов.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::icons::{draw_bolt, draw_device_icon, draw_eye, draw_refresh};
use crate::ui::theme::{
    tone_color_dark, BG_CARD, BG_CARD_HOVER, BG_PILL, BG_PILL_HOVER, BG_SURFACE, BORDER_STRONG,
    BORDER_SUBTLE, LIME, LIME_SOFT, LIME_TEXT_DARK, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
    TRACK_BG,
};
use crate::ui::{apply_win11_card_chrome, monitor_work_area};
use battery_core::{
    clamp_popup_rect, format_age_ru, tone_for_device, AppConfig, DeviceSnapshot, DisplayMode,
    RectI, SizeI,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::rc::Rc;
use std::time::Instant;
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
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
    IDC_ARROW, SWP_SHOWWINDOW, SW_HIDE, WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND, WM_KEYDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_PAINT, WNDCLASSEXW, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

/// Команды от flyout-меню к главному координатору окна.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FlyoutAction {
    Refresh,
    ToggleHidden(String),
    ToggleDisplayMode,
    ToggleAutostart,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HitTarget {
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
    config: AppConfig,
    autostart_on: bool,
    dpi: u32,
    hover_idx: Option<usize>,
    zones: Vec<HitZone>,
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

        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst.into(),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe { RegisterClassExW(&wc) };

        let mut state = Box::new(RefCell::new(FlyoutState {
            d2d,
            notify_hwnd,
            action_msg,
            devices: Vec::new(),
            config: AppConfig::default(),
            autostart_on: false,
            dpi: dpi.max(96),
            hover_idx: None,
            zones: Vec::new(),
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

        apply_win11_card_chrome(hwnd);
        Ok(Self { hwnd, state })
    }

    pub fn is_visible(&self) -> bool {
        unsafe { IsWindowVisible(self.hwnd) }.as_bool()
    }

    /// Проверяет, не закрылось ли меню только что по потере фокуса (защита от повторного открытия тем же кликом).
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
            calc_flyout_size(&st)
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

    pub fn update_data(&self, devices: &[DeviceSnapshot], config: &AppConfig, autostart_on: bool) {
        if !self.is_visible() {
            return;
        }
        {
            let mut st = self.state.borrow_mut();
            st.devices = devices.to_vec();
            st.config = config.clone();
            st.autostart_on = autostart_on;
        }
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.state.borrow_mut().last_closed_at = Some(Instant::now());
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

fn px(v: f32, dpi: u32) -> f32 {
    v * (dpi as f32 / 96.0)
}

fn card_height(d: &DeviceSnapshot, dpi: u32) -> f32 {
    if d.airpods.is_some() {
        px(108.0, dpi)
    } else {
        px(72.0, dpi)
    }
}

fn calc_flyout_size(st: &FlyoutState) -> (i32, i32) {
    let dpi = st.dpi;
    let width = px(368.0, dpi);
    let pad = px(16.0, dpi);
    let header_h = px(40.0, dpi);
    let footer_h = px(46.0, dpi);

    let mut body_h = if st.devices.is_empty() {
        px(76.0, dpi)
    } else {
        let mut sum = 0.0;
        for (i, d) in st.devices.iter().enumerate() {
            sum += card_height(d, dpi);
            if i + 1 < st.devices.len() {
                sum += px(8.0, dpi);
            }
        }
        sum
    };

    let max_body = px(640.0, dpi);
    if body_h > max_body {
        body_h = max_body;
    }

    let total_h = pad + header_h + body_h + px(12.0, dpi) + footer_h + pad;
    (width.round() as i32, total_h.round() as i32)
}

fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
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

    if let Ok(surf) = Surface::new(&st.d2d, w, h) {
        surf.begin(BG_SURFACE);

        let pad = px(16.0, dpi);
        let disp = st.d2d.display_font_family();
        let ui = st.d2d.ui_font_family();

        let fmt_brand = st.d2d.text_format(disp, px(12.5, dpi), Weight::Bold, TextAlign::Left).ok();
        let fmt_count = st.d2d.text_format(ui, px(11.5, dpi), Weight::Regular, TextAlign::Right).ok();
        let fmt_name = st.d2d.text_format(ui, px(13.0, dpi), Weight::SemiBold, TextAlign::Left).ok();
        let fmt_badge = st.d2d.text_format(ui, px(10.5, dpi), Weight::Medium, TextAlign::Left).ok();
        let fmt_pct = st.d2d.text_format(disp, px(16.0, dpi), Weight::Bold, TextAlign::Right).ok();
        let fmt_sub = st.d2d.text_format(ui, px(11.0, dpi), Weight::Regular, TextAlign::Left).ok();
        let fmt_pod_lbl = st.d2d.text_format(ui, px(10.0, dpi), Weight::Medium, TextAlign::Left).ok();
        let fmt_pod_val = st.d2d.text_format(disp, px(12.0, dpi), Weight::SemiBold, TextAlign::Right).ok();
        let fmt_btn = st.d2d.text_format(ui, px(11.5, dpi), Weight::Medium, TextAlign::Center).ok();

        // Шапка: бренд + счётчик устройств + кнопка обновления
        let header_top = pad - px(2.0, dpi);
        let header_bottom = header_top + px(28.0, dpi);
        if let Some(ref fb) = fmt_brand {
            surf.draw_text(
                "EGOIST BATTERY",
                fb,
                D2D_RECT_F {
                    left: pad,
                    top: header_top,
                    right: pad + px(210.0, dpi),
                    bottom: header_bottom,
                },
                TEXT_PRIMARY,
            );
        }
        let ref_btn = D2D_RECT_F {
            left: w as f32 - pad - px(28.0, dpi),
            top: header_top,
            right: w as f32 - pad,
            bottom: header_bottom,
        };
        let count_text = if st.devices.is_empty() {
            "нет устройств".to_string()
        } else {
            format!("{} устр.", st.devices.len())
        };
        if let Some(ref fc) = fmt_count {
            surf.draw_text(
                &count_text,
                fc,
                D2D_RECT_F {
                    left: pad + px(190.0, dpi),
                    top: header_top,
                    right: ref_btn.left - px(10.0, dpi),
                    bottom: header_bottom,
                },
                TEXT_MUTED,
            );
        }
        let ref_idx = st.zones.len();
        st.zones.push(HitZone {
            rect: ref_btn,
            target: HitTarget::Refresh,
        });
        let ref_bg = if st.hover_idx == Some(ref_idx) { BG_PILL_HOVER } else { BG_PILL };
        surf.fill_rounded_rect(ref_btn, px(7.0, dpi), ref_bg);
        surf.stroke_rounded_rect(ref_btn, px(7.0, dpi), BORDER_SUBTLE, 1.0);
        draw_refresh(
            &st.d2d,
            &surf,
            D2D_RECT_F {
                left: ref_btn.left + px(7.0, dpi),
                top: ref_btn.top + px(7.0, dpi),
                right: ref_btn.right - px(7.0, dpi),
                bottom: ref_btn.bottom - px(7.0, dpi),
            },
            if st.hover_idx == Some(ref_idx) { LIME } else { TEXT_SECONDARY },
        );

        // Список карточек устройств
        let mut y = pad + px(38.0, dpi);
        let footer_top = h as f32 - pad - px(36.0, dpi);

        if st.devices.is_empty() {
            let empty_card = D2D_RECT_F {
                left: pad,
                top: y,
                right: w as f32 - pad,
                bottom: y + px(74.0, dpi),
            };
            surf.fill_rounded_rect(empty_card, px(10.0, dpi), BG_CARD);
            surf.stroke_rounded_rect(empty_card, px(10.0, dpi), BORDER_SUBTLE, 1.0);
            if let Some(ref fnm) = fmt_name {
                surf.draw_text(
                    "Беспроводные устройства не найдены",
                    fnm,
                    D2D_RECT_F {
                        left: empty_card.left + px(14.0, dpi),
                        top: empty_card.top + px(14.0, dpi),
                        right: empty_card.right - px(14.0, dpi),
                        bottom: empty_card.top + px(36.0, dpi),
                    },
                    TEXT_PRIMARY,
                );
            }
            if let Some(ref fs) = fmt_sub {
                surf.draw_text(
                    "Включите мышь, гарнитуру или AirPods рядом с ПК и нажмите ↻",
                    fs,
                    D2D_RECT_F {
                        left: empty_card.left + px(14.0, dpi),
                        top: empty_card.top + px(36.0, dpi),
                        right: empty_card.right - px(14.0, dpi),
                        bottom: empty_card.bottom - px(12.0, dpi),
                    },
                    TEXT_MUTED,
                );
            }
        } else {
            for d in &st.devices {
                let ch = card_height(d, dpi);
                if y + ch > footer_top - px(8.0, dpi) {
                    break;
                }
                let card = D2D_RECT_F {
                    left: pad,
                    top: y,
                    right: w as f32 - pad,
                    bottom: y + ch,
                };
                let is_hidden = st.config.hidden_keys.contains(&d.key);
                let tone = tone_for_device(d, st.config.low_battery_threshold);
                let accent = tone_color_dark(tone);

                surf.fill_rounded_rect(card, px(10.0, dpi), BG_CARD);
                surf.stroke_rounded_rect(
                    card,
                    px(10.0, dpi),
                    if d.charging { rgba_lime_border() } else { BORDER_SUBTLE },
                    1.0,
                );

                // Кнопка-глаз (показать/скрыть в полосе панели задач)
                let eye_rect = D2D_RECT_F {
                    left: card.left + px(12.0, dpi),
                    top: card.top + px(12.0, dpi),
                    right: card.left + px(34.0, dpi),
                    bottom: card.top + px(34.0, dpi),
                };
                let eye_idx = st.zones.len();
                st.zones.push(HitZone {
                    rect: eye_rect,
                    target: HitTarget::ToggleEye(d.key.clone()),
                });
                if st.hover_idx == Some(eye_idx) {
                    surf.fill_rounded_rect(eye_rect, px(6.0, dpi), BG_PILL_HOVER);
                }

                // В обычном состоянии показываем иконку устройства, при наведении на неё — глаз
                if st.hover_idx == Some(eye_idx) || is_hidden {
                    draw_eye(
                        &st.d2d,
                        &surf,
                        D2D_RECT_F {
                            left: eye_rect.left + px(3.0, dpi),
                            top: eye_rect.top + px(3.0, dpi),
                            right: eye_rect.right - px(3.0, dpi),
                            bottom: eye_rect.bottom - px(3.0, dpi),
                        },
                        is_hidden,
                        if is_hidden { TEXT_MUTED } else { TEXT_PRIMARY },
                    );
                } else {
                    draw_device_icon(
                        &st.d2d,
                        &surf,
                        d.kind,
                        D2D_RECT_F {
                            left: eye_rect.left + px(2.0, dpi),
                            top: eye_rect.top + px(2.0, dpi),
                            right: eye_rect.right - px(2.0, dpi),
                            bottom: eye_rect.bottom - px(2.0, dpi),
                        },
                        if d.charging { LIME } else { TEXT_PRIMARY },
                    );
                }

                // Справа: крупный процент и молния
                let pct_right = card.right - px(14.0, dpi);
                let pct_left = pct_right - px(74.0, dpi);
                if d.charging {
                    draw_bolt(
                        &st.d2d,
                        &surf,
                        D2D_RECT_F {
                            left: pct_left,
                            top: card.top + px(16.0, dpi),
                            right: pct_left + px(13.0, dpi),
                            bottom: card.top + px(29.0, dpi),
                        },
                        LIME,
                    );
                }
                if let Some(ref fp) = fmt_pct {
                    surf.draw_text(
                        &d.short_percent_text(),
                        fp,
                        D2D_RECT_F {
                            left: pct_left + px(12.0, dpi),
                            top: card.top + px(10.0, dpi),
                            right: pct_right,
                            bottom: card.top + px(34.0, dpi),
                        },
                        if is_hidden { TEXT_MUTED } else { accent },
                    );
                }

                // Имя устройства
                if let Some(ref fnm) = fmt_name {
                    surf.draw_text(
                        &d.name,
                        fnm,
                        D2D_RECT_F {
                            left: eye_rect.right + px(8.0, dpi),
                            top: card.top + px(11.0, dpi),
                            right: pct_left - px(6.0, dpi),
                            bottom: card.top + px(31.0, dpi),
                        },
                        if is_hidden { TEXT_SECONDARY } else { TEXT_PRIMARY },
                    );
                }

                // Подпись транспорта + точности + напряжения + возраста
                let mut meta_parts = vec![d.connection.label_ru().to_string()];
                if let Some(badge) = d.accuracy.badge_ru() {
                    meta_parts.push(badge.to_string());
                }
                if let Some(mv) = d.millivolts {
                    meta_parts.push(format!("{mv} мВ"));
                }
                if d.updated_age_secs >= 20 || d.asleep {
                    meta_parts.push(format_age_ru(d.updated_age_secs, d.asleep));
                }
                if is_hidden {
                    meta_parts.push("скрыто на панели".to_string());
                }
                if let Some(ref fbd) = fmt_badge {
                    surf.draw_text(
                        &meta_parts.join(" · "),
                        fbd,
                        D2D_RECT_F {
                            left: eye_rect.right + px(8.0, dpi),
                            top: card.top + px(31.0, dpi),
                            right: card.right - px(14.0, dpi),
                            bottom: card.top + px(48.0, dpi),
                        },
                        TEXT_MUTED,
                    );
                }

                // Полоса уровня заряда
                let bar_top = card.top + px(55.0, dpi);
                let bar_rect = D2D_RECT_F {
                    left: card.left + px(14.0, dpi),
                    top: bar_top,
                    right: card.right - px(14.0, dpi),
                    bottom: bar_top + px(4.0, dpi),
                };
                surf.fill_rounded_rect(bar_rect, px(2.0, dpi), TRACK_BG);
                if let Some(pct) = d.percent {
                    let fill_w = (bar_rect.right - bar_rect.left) * (pct as f32 / 100.0);
                    if fill_w > 2.0 {
                        surf.fill_rounded_rect(
                            D2D_RECT_F {
                                left: bar_rect.left,
                                top: bar_rect.top,
                                right: bar_rect.left + fill_w,
                                bottom: bar_rect.bottom,
                            },
                            px(2.0, dpi),
                            if is_hidden { TEXT_MUTED } else { accent },
                        );
                    }
                }

                // Если это AirPods — 3 понятные мини-плашки: Л / П / Кейс прямо в карточке
                if let Some(ref ap) = d.airpods {
                    let pill_top = bar_rect.bottom + px(10.0, dpi);
                    let pill_bottom = card.bottom - px(10.0, dpi);
                    let total_w = (card.right - px(14.0, dpi)) - (card.left + px(14.0, dpi));
                    let gap = px(6.0, dpi);
                    let pill_w = (total_w - gap * 2.0) / 3.0;

                    let items = [
                        ("Л", &ap.left),
                        ("П", &ap.right),
                        ("Кейс", &ap.case),
                    ];
                    for (idx_p, (label, part)) in items.iter().enumerate() {
                        let pl = card.left + px(14.0, dpi) + (pill_w + gap) * idx_p as f32;
                        let pr = D2D_RECT_F {
                            left: pl,
                            top: pill_top,
                            right: pl + pill_w,
                            bottom: pill_bottom,
                        };
                        surf.fill_rounded_rect(pr, px(6.0, dpi), BG_PILL);
                        surf.stroke_rounded_rect(pr, px(6.0, dpi), BORDER_SUBTLE, 1.0);

                        let lbl_text = if part.percent.is_some() && part.last_seen_secs >= 60 {
                            format!("{label} · {}м", part.last_seen_secs / 60)
                        } else {
                            (*label).to_string()
                        };
                        if let Some(ref fl) = fmt_pod_lbl {
                            surf.draw_text(
                                &lbl_text,
                                fl,
                                D2D_RECT_F {
                                    left: pr.left + px(8.0, dpi),
                                    top: pr.top,
                                    right: pr.left + pill_w * 0.56,
                                    bottom: pr.bottom,
                                },
                                TEXT_SECONDARY,
                            );
                        }

                        let is_case = *label == "Кейс";
                        let (val_str, val_col) = match part.percent {
                            Some(p) if part.charging => (format!("{p}% ⚡"), LIME),
                            Some(p) if p <= st.config.low_battery_threshold => {
                                (format!("{p}%"), crate::ui::theme::RED)
                            }
                            Some(p) => (format!("{p}%"), TEXT_PRIMARY),
                            None => (if is_case { "—" } else { "в кейсе" }.to_string(), TEXT_MUTED),
                        };
                        if let Some(ref fv) = fmt_pod_val {
                            surf.draw_text(
                                &val_str,
                                fv,
                                D2D_RECT_F {
                                    left: pr.left + pill_w * 0.44,
                                    top: pr.top,
                                    right: pr.right - px(8.0, dpi),
                                    bottom: pr.bottom,
                                },
                                val_col,
                            );
                        }
                    }
                }

                y += ch + px(8.0, dpi);
            }
        }

        // Нижняя панель действий: Режим (Панель / Трей), Автозапуск, Выход
        let btn_h = px(34.0, dpi);
        let btn_top = h as f32 - pad - btn_h;
        let inner_w = w as f32 - pad * 2.0;
        let gap = px(8.0, dpi);
        let w_mode = (inner_w - gap * 2.0) * 0.36;
        let w_auto = (inner_w - gap * 2.0) * 0.40;
        let _w_quit = inner_w - gap * 2.0 - w_mode - w_auto;

        let mode_lbl = match st.config.display_mode {
            DisplayMode::TaskbarWidget => "Панель задач",
            DisplayMode::TrayOnly => "Только трей",
        };
        let auto_lbl = if st.autostart_on {
            "Автозапуск ✓"
        } else {
            "Автозапуск"
        };

        let buttons = [
            (
                D2D_RECT_F {
                    left: pad,
                    top: btn_top,
                    right: pad + w_mode,
                    bottom: btn_top + btn_h,
                },
                mode_lbl,
                st.config.display_mode == DisplayMode::TaskbarWidget,
                HitTarget::DisplayMode,
            ),
            (
                D2D_RECT_F {
                    left: pad + w_mode + gap,
                    top: btn_top,
                    right: pad + w_mode + gap + w_auto,
                    bottom: btn_top + btn_h,
                },
                auto_lbl,
                st.autostart_on,
                HitTarget::Autostart,
            ),
            (
                D2D_RECT_F {
                    left: pad + w_mode + gap + w_auto + gap,
                    top: btn_top,
                    right: pad + inner_w,
                    bottom: btn_top + btn_h,
                },
                "Выход",
                false,
                HitTarget::Quit,
            ),
        ];

        for (rect, label, active, target) in buttons {
            let b_idx = st.zones.len();
            st.zones.push(HitZone { rect, target });
            let hovered = st.hover_idx == Some(b_idx);
            let bg = if active {
                if hovered { LIME } else { LIME_SOFT }
            } else if hovered {
                BG_CARD_HOVER
            } else {
                BG_PILL
            };
            let border = if active { LIME } else if hovered { BORDER_STRONG } else { BORDER_SUBTLE };
            let txt_col = if active && hovered {
                LIME_TEXT_DARK
            } else if active {
                LIME
            } else {
                TEXT_SECONDARY
            };
            surf.fill_rounded_rect(rect, px(8.0, dpi), bg);
            surf.stroke_rounded_rect(rect, px(8.0, dpi), border, 1.0);
            if let Some(ref fb) = fmt_btn {
                surf.draw_text(label, fb, rect, txt_col);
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

const fn rgba_lime_border() -> D2D1_COLOR_F {
    crate::ui::theme::rgba(184, 255, 44, 0.35)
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
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wp.0 as u16 == VK_ESCAPE.0 {
                let _ = ShowWindow(hwnd, SW_HIDE);
                if let Some(cell) = ptr.as_ref() {
                    cell.borrow_mut().last_closed_at = Some(Instant::now());
                }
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
