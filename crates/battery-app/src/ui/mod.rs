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
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMSBT_TRANSIENTWINDOW,
    DWMWA_BORDER_COLOR, DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Controls::MARGINS;

/// Сжимает рабочий набор памяти процесса после закрытия всплывающего окна.
pub fn trim_working_set() {
    unsafe {
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }
}

/// Включает в Windows 11 скругление углов DWM, полупрозрачный Acrylic-фон и тонкую стеклянную рамку.
/// Возвращает `true`, если системный Acrylic успешно включён.
pub fn apply_win11_card_chrome(hwnd: HWND) -> bool {
    let dark = 1i32;
    let round = DWMWCP_ROUND.0;
    let border = theme::DWM_BORDER_COLORREF;
    let backdrop = DWMSBT_TRANSIENTWINDOW.0;
    let margins = MARGINS {
        cxLeftWidth: -1,
        cxRightWidth: -1,
        cyTopHeight: -1,
        cyBottomHeight: -1,
    };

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
        let backdrop_ok = DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            std::ptr::from_ref(&backdrop).cast::<c_void>(),
            std::mem::size_of::<i32>() as u32,
        )
        .is_ok();
        if backdrop_ok && DwmExtendFrameIntoClientArea(hwnd, &margins).is_ok() {
            return true;
        }
    }
    false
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
