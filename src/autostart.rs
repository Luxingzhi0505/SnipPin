use std::os::windows::ffi::OsStrExt;

use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, WIN32_ERROR};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE_NAME: PCWSTR = w!("SnipPin");

struct RegistryKey(HKEY);

impl Drop for RegistryKey {
    fn drop(&mut self) {
        unsafe { let _ = RegCloseKey(self.0); }
    }
}

fn missing(error: WIN32_ERROR) -> bool {
    error == ERROR_FILE_NOT_FOUND || error == ERROR_PATH_NOT_FOUND
}

pub fn is_enabled() -> Result<bool, String> {
    let mut key = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_QUERY_VALUE, &mut key) };
    if missing(status) {
        return Ok(false);
    }
    status.ok().map_err(|e| format!("Failed to open startup registry key: {e}"))?;
    let key = RegistryKey(key);
    let status = unsafe { RegQueryValueExW(key.0, VALUE_NAME, None, None, None, None) };
    if missing(status) {
        return Ok(false);
    }
    status.ok().map_err(|e| format!("Failed to query startup registry value: {e}"))?;
    Ok(true)
}

pub fn set_enabled(enabled: bool) -> Result<(), String> {
    let mut key = HKEY::default();
    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("Failed to locate executable: {e}"))?;
        let value: Vec<u8> = std::iter::once(b'"' as u16)
            .chain(exe.as_os_str().encode_wide())
            .chain([b'"' as u16, 0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let status = unsafe {
            RegCreateKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None)
        };
        status.ok().map_err(|e| format!("Failed to create startup registry key: {e}"))?;
        let key = RegistryKey(key);
        unsafe { RegSetValueExW(key.0, VALUE_NAME, None, REG_SZ, Some(&value)) }
            .ok().map_err(|e| format!("Failed to set startup registry value: {e}"))
    } else {
        let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, None, KEY_SET_VALUE, &mut key) };
        if missing(status) {
            return Ok(());
        }
        status.ok().map_err(|e| format!("Failed to open startup registry key: {e}"))?;
        let key = RegistryKey(key);
        let status = unsafe { RegDeleteValueW(key.0, VALUE_NAME) };
        if missing(status) {
            return Ok(());
        }
        status.ok().map_err(|e| format!("Failed to delete startup registry value: {e}"))
    }
}
