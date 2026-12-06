//! Цветовая палитра Egoist (минималистичный графит + лайм + чистый белый).

use battery_core::BatteryTone;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

pub const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

/// Единая чистая графитовая поверхность без двойных коробок.
pub const BG_SURFACE: D2D1_COLOR_F = rgba(16, 18, 22, 0.98);
pub const BG_HOVER: D2D1_COLOR_F = rgba(255, 255, 255, 0.06);
pub const BG_CHIP: D2D1_COLOR_F = rgba(255, 255, 255, 0.045);
pub const DIVIDER: D2D1_COLOR_F = rgba(255, 255, 255, 0.065);
pub const TRACK_BG: D2D1_COLOR_F = rgba(255, 255, 255, 0.08);
pub const ICON_BADGE_BG: D2D1_COLOR_F = rgb(24, 28, 35);

pub const TEXT_PRIMARY: D2D1_COLOR_F = rgb(242, 244, 247);
pub const TEXT_SECONDARY: D2D1_COLOR_F = rgb(156, 163, 175);
pub const TEXT_MUTED: D2D1_COLOR_F = rgb(110, 118, 130);

pub const LIME: D2D1_COLOR_F = rgb(184, 255, 44);
pub const LIME_SOFT: D2D1_COLOR_F = rgba(184, 255, 44, 0.14);

pub const AMBER: D2D1_COLOR_F = rgb(255, 176, 32);
pub const RED: D2D1_COLOR_F = rgb(255, 90, 78);

/// Цвет DWM-рамки окна Win11 в формате `0x00BBGGRR`.
pub const DWM_BORDER_COLORREF: u32 = 0x002E2824;

/// Возвращает цвет акцента по состоянию батареи для тёмного интерфейса.
pub fn tone_color_dark(tone: BatteryTone) -> D2D1_COLOR_F {
    match tone {
        BatteryTone::Charging => LIME,
        BatteryTone::Low => RED,
        BatteryTone::Medium => AMBER,
        BatteryTone::Normal => TEXT_PRIMARY,
        BatteryTone::Muted => TEXT_MUTED,
    }
}

/// Возвращает контрастный цвет текста/иконки на панели задач с учётом светлой или тёмной темы Windows.
pub fn taskbar_fg(light_taskbar: bool) -> D2D1_COLOR_F {
    if light_taskbar {
        rgb(24, 27, 32)
    } else {
        TEXT_PRIMARY
    }
}

/// Возвращает цвет акцента на панели задач.
pub fn taskbar_tone_color(tone: BatteryTone, light_taskbar: bool) -> D2D1_COLOR_F {
    match tone {
        BatteryTone::Charging => {
            if light_taskbar {
                rgb(28, 138, 18)
            } else {
                LIME
            }
        }
        BatteryTone::Low => {
            if light_taskbar {
                rgb(204, 34, 34)
            } else {
                RED
            }
        }
        BatteryTone::Medium => {
            if light_taskbar {
                rgb(194, 112, 0)
            } else {
                AMBER
            }
        }
        BatteryTone::Normal => taskbar_fg(light_taskbar),
        BatteryTone::Muted => {
            if light_taskbar {
                rgba(24, 27, 32, 0.55)
            } else {
                rgba(242, 244, 247, 0.55)
            }
        }
    }
}
