//! Autostart für den aktuellen Benutzer über die Windows-Registry
//! (`HKCU\Software\Microsoft\Windows\CurrentVersion\Run`, Wert `Remvia`).
//!
//! Verwendet denselben Schlüssel und Wertnamen wie der Windows-Installer
//! (`packaging/windows/remvia.iss`), sodass Installer und Einstellungen
//! zusammenpassen.

use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path};

use anyhow::{Context, Result};
use windows::{
    core::w,
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS},
        System::Registry::{
            RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
            RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE,
            REG_OPTION_NON_VOLATILE, REG_SZ,
        },
    },
};

const RUN_KEY: windows::core::PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: windows::core::PCWSTR = w!("Remvia");

struct KeyGuard(HKEY);

impl Drop for KeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn is_enabled() -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS
        {
            return false;
        }
        let _guard = KeyGuard(key);
        RegQueryValueExW(key, VALUE_NAME, None, None, None, None) == ERROR_SUCCESS
    }
}

pub fn set_enabled(enable: bool, exe: &Path) -> Result<()> {
    if enable {
        let mut key = HKEY::default();
        unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                0,
                None,
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .ok()
            .context("Registry-Schlüssel für Autostart öffnen")?;
        }
        let _guard = KeyGuard(key);

        let mut value = std::ffi::OsString::from("\"");
        value.push(exe.as_os_str());
        value.push("\"");
        let wide: Vec<u16> = OsStr::new(&value).encode_wide().chain(Some(0)).collect();
        let bytes: Vec<u8> = wide.iter().flat_map(|u| u.to_le_bytes()).collect();

        unsafe {
            RegSetValueExW(key, VALUE_NAME, 0, REG_SZ, Some(&bytes))
                .ok()
                .context("Autostart-Eintrag in der Registry schreiben")?;
        }
        Ok(())
    } else {
        let mut key = HKEY::default();
        let res = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, 0, KEY_SET_VALUE, &mut key) };
        if res == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        res.ok().context("Registry-Schlüssel für Autostart öffnen")?;
        let _guard = KeyGuard(key);
        let del = unsafe { RegDeleteValueW(key, VALUE_NAME) };
        if del == ERROR_SUCCESS || del == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            del.ok().context("Autostart-Eintrag aus der Registry entfernen")
        }
    }
}
