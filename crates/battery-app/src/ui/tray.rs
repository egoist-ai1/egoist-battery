//! Значок в области уведомлений Windows (трей) и системные оповещения о низком заряде.

use crate::ui::d2d::{D2DContext, Surface, TextAlign, Weight};
use crate::ui::theme::{
    rgba, tone_color_dark, BG_SURFACE, ICON_BADGE_BG, LINE_STRONG, SUCCESS, TEXT_PRIMARY,
};
use battery_core::{tone_for_device, BatteryTone, DeviceSnapshot, RectI};
use std::collections::BTreeSet;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconGetRect, Shell_NotifyIconW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP,
    NIIF_WARNING, NIM_ADD, NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW,
    NOTIFYICONIDENTIFIER, NOTIFYICON_VERSION_4,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};

const TRAY_UID: u32 = 1;

fn copy_wide(dst: &mut [u16], text: &str) {
    dst.fill(0);
    let max_len = dst.len().saturating_sub(1);
    for (i, ch) in text.encode_utf16().take(max_len).enumerate() {
        dst[i] = ch;
    }
}

/// Строит минималистичную 32×32 иконку трея: графитовая капсула с яркой полосой и цифрой заряда.
pub fn build_tray_icon(
    d2d: &D2DContext,
    percent: Option<u8>,
    tone: BatteryTone,
) -> Option<HICON> {
    let surf = Surface::new_transparent(d2d, 32, 32).ok()?;
    surf.begin(rgba(0, 0, 0, 0.0));

    let col = tone_color_dark(tone);
    let outer = D2D_RECT_F {
        left: 2.0,
        top: 2.0,
        right: 30.0,
        bottom: 30.0,
    };
    surf.fill_rounded_rect(outer, 8.0, ICON_BADGE_BG);
    surf.stroke_rounded_rect(outer, 8.0, col, 1.8);

    // Акцентная полоса заряда снизу внутри значка
    if let Some(p) = percent {
        let fill_w = (20.0 * (p as f32 / 100.0)).max(2.0);
        surf.fill_rounded_rect(
            D2D_RECT_F {
                left: 6.0,
                top: 23.0,
                right: 6.0 + fill_w,
                bottom: 26.0,
            },
            1.5,
            col,
        );
    }

    let label = percent.map_or_else(|| "—".to_string(), |p| p.to_string());
    let font_px = if label.chars().count() >= 3 { 10.5 } else { 13.0 };
    if let Ok(fmt) = d2d.text_format(d2d.ui_font_family(), font_px, Weight::Bold, TextAlign::Center)
    {
        surf.draw_text_tabular(
            d2d,
            &label,
            &fmt,
            D2D_RECT_F {
                left: 2.0,
                top: 4.0,
                right: 30.0,
                bottom: 22.0,
            },
            if matches!(tone, BatteryTone::Charging) { SUCCESS } else { TEXT_PRIMARY },
        );
    }

    surf.end();
    surf.to_icon()
}

/// Генерирует фирменную 64×64 иконку приложения Egoist Battery в стиле Lagom.
pub fn build_app_icon(d2d: &D2DContext) -> Option<HICON> {
    let surf = Surface::new_transparent(d2d, 64, 64).ok()?;
    surf.begin(rgba(0, 0, 0, 0.0));
    surf.fill_rounded_rect(
        D2D_RECT_F {
            left: 4.0,
            top: 4.0,
            right: 60.0,
            bottom: 60.0,
        },
        16.0,
        BG_SURFACE,
    );
    surf.stroke_rounded_rect(
        D2D_RECT_F {
            left: 4.0,
            top: 4.0,
            right: 60.0,
            bottom: 60.0,
        },
        16.0,
        LINE_STRONG,
        2.0,
    );
    crate::ui::icons::draw_bolt(
        d2d,
        &surf,
        D2D_RECT_F {
            left: 16.0,
            top: 14.0,
            right: 48.0,
            bottom: 50.0,
        },
        TEXT_PRIMARY,
    );
    surf.end();
    surf.to_icon()
}

pub struct TrayController {
    hwnd: HWND,
    callback_msg: u32,
    added: bool,
    current_icon: Option<HICON>,
    warned_low: BTreeSet<String>,
    last_sig: Option<(Option<u8>, BatteryTone, String)>,
}

impl TrayController {
    pub fn new(hwnd: HWND, callback_msg: u32) -> Self {
        Self {
            hwnd,
            callback_msg,
            added: false,
            current_icon: None,
            warned_low: BTreeSet::new(),
            last_sig: None,
        }
    }

    pub fn is_added(&self) -> bool {
        self.added
    }

    pub fn set_visible(&mut self, visible: bool, d2d: &D2DContext, devices: &[DeviceSnapshot], low_threshold: u8) {
        if !visible {
            self.remove();
            return;
        }

        // Выбираем устройство с самым низким зарядом для значка трея
        let best = devices
            .iter()
            .filter(|d| !d.hidden)
            .min_by_key(|d| d.percent.unwrap_or(200))
            .or_else(|| devices.first());

        let (pct, tone, tip) = if let Some(d) = best {
            let t = tone_for_device(d, low_threshold);
            let mut tip_lines: Vec<String> = devices
                .iter()
                .take(4)
                .map(|dev| format!("{}: {}", dev.name, dev.short_percent_text()))
                .collect();
            if tip_lines.is_empty() {
                tip_lines.push("Egoist Battery".to_string());
            }
            (d.percent, t, tip_lines.join("\n"))
        } else {
            (None, BatteryTone::Muted, "Egoist Battery — нет устройств".to_string())
        };

        let sig = (pct, tone, tip.clone());
        if self.added && self.last_sig.as_ref() == Some(&sig) {
            return;
        }

        let new_icon = build_tray_icon(d2d, pct, tone);
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_MESSAGE | NIF_TIP | if new_icon.is_some() { NIF_ICON } else { Default::default() },
            uCallbackMessage: self.callback_msg,
            hIcon: new_icon.unwrap_or_default(),
            Anonymous: windows::Win32::UI::Shell::NOTIFYICONDATAW_0 {
                uVersion: NOTIFYICON_VERSION_4,
            },
            ..Default::default()
        };
        copy_wide(&mut nid.szTip, &tip);

        let ok = if self.added {
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) }.as_bool()
        } else {
            let added = unsafe { Shell_NotifyIconW(NIM_ADD, &nid) }.as_bool();
            if added {
                let _ = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &nid) };
                self.added = true;
            }
            added
        };

        if ok {
            if let Some(old) = self.current_icon.take() {
                unsafe {
                    let _ = DestroyIcon(old);
                }
            }
            self.current_icon = new_icon;
            self.last_sig = Some(sig);
        } else if let Some(ico) = new_icon {
            unsafe {
                let _ = DestroyIcon(ico);
            }
        }
    }

    /// Проверяет и отправляет системное уведомление при падении заряда ≤ `low_threshold` (с гистерезисом +5%).
    pub fn check_low_battery_alerts(&mut self, devices: &[DeviceSnapshot], threshold: u8) {
        if !self.added {
            return;
        }
        for d in devices {
            if let Some(p) = d.percent {
                if p > threshold.saturating_add(5) || d.charging {
                    self.warned_low.remove(&d.key);
                    continue;
                }
                if d.is_low(threshold) && !self.warned_low.contains(&d.key) {
                    self.warned_low.insert(d.key.clone());
                    self.show_balloon("Низкий заряд", &format!("{}: осталось {p}%", d.name));
                }
            }
        }
    }

    fn show_balloon(&self, title: &str, body: &str) {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            uFlags: NIF_INFO,
            dwInfoFlags: NIIF_WARNING,
            ..Default::default()
        };
        copy_wide(&mut nid.szInfoTitle, title);
        copy_wide(&mut nid.szInfo, body);
        let _ = unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid) };
    }

    pub fn icon_rect(&self) -> Option<RectI> {
        if !self.added {
            return None;
        }
        let nid = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_UID,
            ..Default::default()
        };
        let r = unsafe { Shell_NotifyIconGetRect(&nid) }.ok()?;
        Some(RectI {
            left: r.left,
            top: r.top,
            right: r.right,
            bottom: r.bottom,
        })
    }

    pub fn remove(&mut self) {
        if self.added {
            let nid = NOTIFYICONDATAW {
                cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                hWnd: self.hwnd,
                uID: TRAY_UID,
                ..Default::default()
            };
            let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid) };
            self.added = false;
        }
        if let Some(old) = self.current_icon.take() {
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
        self.last_sig = None;
    }
}

impl Drop for TrayController {
    fn drop(&mut self) {
        self.remove();
    }
}
