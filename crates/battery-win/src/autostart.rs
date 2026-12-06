//! Управление автозапуском приложения через `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_SZ,
};

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("EgoistBattery");

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Проверяет, прописан ли текущий `exe` в автозапуск текущего пользователя.
pub fn is_enabled() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let expected = format!("\"{}\"", exe.display());

    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_QUERY_VALUE, &mut key) };
    if status.is_err() {
        return false;
    }
    let _guard = RegKeyGuard(key);

    let mut kind = REG_SZ;
    let mut buf = vec![0u16; 520];
    let mut bytes = (buf.len() * 2) as u32;
    let q = unsafe {
        RegQueryValueExW(
            key,
            VALUE_NAME,
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if q.is_err() || bytes < 2 {
        return false;
    }
    let len = (bytes as usize / 2).saturating_sub(1);
    let actual = String::from_utf16_lossy(&buf[..len]);
    actual.eq_ignore_ascii_case(&expected)
}

/// Включает или отключает автозапуск для текущего исполняемого файла.
pub fn set_enabled(enable: bool) -> bool {
    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_SET_VALUE, &mut key) };
    if status.is_err() {
        return false;
    }
    let _guard = RegKeyGuard(key);

    if !enable {
        let del = unsafe { RegDeleteValueW(key, VALUE_NAME) };
        return del.is_ok();
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let value = format!("\"{}\"\0", exe.display());
    let wide: Vec<u16> = value.encode_utf16().collect();
    let byte_slice = unsafe {
        std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2)
    };
    unsafe { RegSetValueExW(key, VALUE_NAME, Some(0), REG_SZ, Some(byte_slice)) }.is_ok()
}
