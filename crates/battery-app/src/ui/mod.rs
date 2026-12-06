//! Графические компоненты Egoist Battery на Direct2D / DirectWrite / Win32.

pub mod d2d;
pub mod flyout;
pub mod icons;
pub mod taskbar;
pub mod theme;
pub mod tooltip;
pub mod tray;

use battery_core::RectI;
use std::ffi::c_void;
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};

/// Включает в Windows 11 скругление углов DWM, тёмный режим и тонкую тёмную рамку.
pub fn apply_win11_card_chrome(hwnd: HWND) {
    let dark = 1i32;
    let round = DWMWCP_ROUND.0;
    let border = theme::DWM_BORDER_COLORREF;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            std::ptr::from_ref(&dark).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            std::ptr::from_ref(&round).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            std::ptr::from_ref(&border).cast::<c_void>(),
            std::mem::size_of::<u32>() as u32,
        );
    }
}

/// Возвращает рабочую область (`rcWork`) монитора, на котором находится `anchor`.
pub fn monitor_work_area(anchor: RectI) -> RectI {
    let pt = POINT {
        x: anchor.left + (anchor.right - anchor.left) / 2,
        y: anchor.top + (anchor.bottom - anchor.top) / 2,
    };
    let hmon = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
    let mut mi = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
        RectI {
            left: mi.rcWork.left,
            top: mi.rcWork.top,
            right: mi.rcWork.right,
            bottom: mi.rcWork.bottom,
        }
    } else {
        RectI {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1032,
        }
    }
}
