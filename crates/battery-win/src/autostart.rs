//! Управление автозапуском приложения через `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`
//! и учёт системного статуса `Explorer\StartupApproved\Run`.

use windows::core::{w, PCWSTR};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY,
    REG_OPTION_NON_VOLATILE, REG_SAM_FLAGS, REG_SZ,
};

const RUN_SUBKEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const STARTUP_APPROVED_SUBKEY: PCWSTR =
    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run");
const VALUE_NAME: PCWSTR = w!("EgoistBattery");

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

/// Нормализует путь исполняемого файла (снимает внешние кавычки и префикс `\\?\`).
pub(crate) fn normalize_exe_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let unquoted = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next().unwrap_or(rest)
    } else {
        trimmed
    };
    unquoted
        .trim()
        .strip_prefix(r"\\?\")
        .unwrap_or(unquoted.trim())
        .to_string()
}

/// Проверяет флаг Windows `StartupApproved\Run`: чётный первый байт (`0x02`/`0x06`) или отсутствие записи = включено.
pub(crate) fn is_startup_approved_bytes(data: &[u8]) -> bool {
    data.first().is_none_or(|&b| (b & 1) == 0)
}

fn is_approved_in_explorer() -> bool {
    let mut key = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            STARTUP_APPROVED_SUBKEY,
            Some(0),
            KEY_QUERY_VALUE,
            &mut key,
        )
    };
    if status.is_err() {
        return true;
    }
    let _guard = RegKeyGuard(key);

    let mut kind = REG_BINARY;
    let mut buf = [0u8; 32];
    let mut bytes = buf.len() as u32;
    let q = unsafe {
        RegQueryValueExW(
            key,
            VALUE_NAME,
            None,
            Some(&mut kind),
            Some(buf.as_mut_ptr()),
            Some(&mut bytes),
        )
    };
    if q.is_err() {
        return true;
    }
    let len = (bytes as usize).min(buf.len());
    is_startup_approved_bytes(&buf[..len])
}

/// Проверяет, прописан ли текущий `exe` в автозапуск текущего пользователя и не отключён ли он в Windows.
pub fn is_enabled() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let expected = normalize_exe_path(&exe.display().to_string());

    let mut key = HKEY::default();
    let status =
        unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_SUBKEY, Some(0), KEY_QUERY_VALUE, &mut key) };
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
    let actual = normalize_exe_path(&String::from_utf16_lossy(&buf[..len]));
    actual.eq_ignore_ascii_case(&expected) && is_approved_in_explorer()
}

/// Включает или отключает автозапуск для текущего исполняемого файла.
pub fn set_enabled(enable: bool) -> bool {
    let mut key = HKEY::default();
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            Some(0),
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE | REG_SAM_FLAGS(0),
            None,
            &mut key,
            None,
        )
    };
    if status.is_err() {
        return false;
    }
    let _guard = RegKeyGuard(key);

    if !enable {
        let del = unsafe { RegDeleteValueW(key, VALUE_NAME) };
        return del.is_ok() || del == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
    }

    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let clean = normalize_exe_path(&exe.display().to_string());
    let value = format!("\"{clean}\"\0");
    let wide: Vec<u16> = value.encode_utf16().collect();
    let byte_slice =
        unsafe { std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2) };
    let ok = unsafe { RegSetValueExW(key, VALUE_NAME, Some(0), REG_SZ, Some(byte_slice)) }.is_ok();

    if ok {
        // Снимаем возможную блокировку в Диспетчере задач / Параметрах Windows («Автозагрузка»).
        let mut approved = HKEY::default();
        if unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                STARTUP_APPROVED_SUBKEY,
                Some(0),
                KEY_SET_VALUE,
                &mut approved,
            )
        }
        .is_ok()
        {
            let _approved_guard = RegKeyGuard(approved);
            let _ = unsafe { RegDeleteValueW(approved, VALUE_NAME) };
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::{is_startup_approved_bytes, normalize_exe_path};

    #[test]
    fn normalize_exe_path_strips_quotes_and_unc() {
        assert_eq!(
            normalize_exe_path(r#""\\?\C:\Users\User\AppData\Local\Programs\EgoistBattery\EgoistBattery.exe""#),
            r"C:\Users\User\AppData\Local\Programs\EgoistBattery\EgoistBattery.exe"
        );
        assert_eq!(
            normalize_exe_path(r#""C:\App\EgoistBattery.exe" --minimized"#),
            r"C:\App\EgoistBattery.exe"
        );
    }

    #[test]
    fn startup_approved_flag_decoding() {
        assert!(is_startup_approved_bytes(&[]));
        assert!(is_startup_approved_bytes(&[0x02, 0x00, 0x00, 0x00]));
        assert!(is_startup_approved_bytes(&[0x06, 0x00, 0x00, 0x00]));
        assert!(!is_startup_approved_bytes(&[0x03, 0x00, 0x00, 0x00]));
        assert!(!is_startup_approved_bytes(&[0x07, 0x00, 0x00, 0x00]));
    }
}
