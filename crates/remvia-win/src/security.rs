//! Sicherheitsbeschreibungen (SDDL), Datei-ACLs und Identitätswechsel.

use std::{os::windows::io::OwnedHandle, path::Path};

use anyhow::{bail, Context, Result};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{HLOCAL, LocalFree, TRUE},
        Security::{
            Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
            ImpersonateLoggedOnUser, RevertToSelf, SetFileSecurityW, DACL_SECURITY_INFORMATION,
            PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
        },
    },
};

use crate::token::raw;

/// Nur SYSTEM und Administratoren, an Unterordner und Dateien vererbt.
pub const ADMIN_ONLY_SDDL: &str = "D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// `SECURITY_ATTRIBUTES` aus einem SDDL-String.
pub struct SecurityAttributes {
    sa: SECURITY_ATTRIBUTES,
    sd: PSECURITY_DESCRIPTOR,
}

// SAFETY: Der Deskriptor gehört allein dieser Struktur.
unsafe impl Send for SecurityAttributes {}

impl SecurityAttributes {
    pub fn from_sddl(sddl: &str, inherit: bool) -> Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(&HSTRING::from(sddl), SDDL_REVISION_1, &mut sd, None)
        }
        .with_context(|| format!("SDDL „{sddl}“"))?;
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: inherit.into(),
        };
        Ok(Self { sa, sd })
    }

    pub fn as_mut_ptr(&mut self) -> *mut SECURITY_ATTRIBUTES {
        &mut self.sa
    }

    pub fn descriptor(&self) -> PSECURITY_DESCRIPTOR {
        self.sd
    }
}

impl Drop for SecurityAttributes {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(HLOCAL(self.sd.0));
        }
    }
}

/// Setzt die Zugriffsrechte von `path` (Datei oder Ordner) auf `sddl`
/// und unterbricht die Vererbung vom übergeordneten Ordner.
pub fn protect_path(path: &Path, sddl: &str) -> Result<()> {
    let sa = SecurityAttributes::from_sddl(sddl, false)?;
    let ok = unsafe {
        SetFileSecurityW(
            &HSTRING::from(path.as_os_str()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            sa.descriptor(),
        )
    };
    if ok != TRUE {
        bail!("Rechte von {} setzen: {}", path.display(), windows::core::Error::from_win32());
    }
    Ok(())
}

/// Führt `f` im aktuellen Thread mit der Identität von `token` aus.
/// Nur für kurze, blockierende Arbeit (z. B. in `spawn_blocking`). Die
/// Rückkehr zur eigenen Identität ist auch bei einem Panic in `f` sicher.
pub fn impersonate<T>(token: &OwnedHandle, f: impl FnOnce() -> T) -> Result<T> {
    struct Revert;
    impl Drop for Revert {
        fn drop(&mut self) {
            if unsafe { RevertToSelf() }.is_err() {
                // Sonst liefe der (wiederverwendete) Thread als Benutzer weiter.
                std::process::abort();
            }
        }
    }
    unsafe { ImpersonateLoggedOnUser(raw(token)) }.context("ImpersonateLoggedOnUser")?;
    let _revert = Revert;
    Ok(f())
}

/// Legt einen Ordner für SYSTEM/Administratoren an bzw. sichert ihn ab.
///
/// Unter `C:\ProgramData` darf jeder Benutzer Ordner anlegen und ist dann
/// deren Besitzer (und könnte sich Rechte zurückholen oder Dateien wie eine
/// `agent.json` mit eigenem Kennwort unterschieben). Ein vorhandener Ordner
/// wird daher nur übernommen, wenn er kein Reparse-Punkt (Junction) ist und
/// SYSTEM oder den Administratoren gehört; sonst wird er beiseite
/// geschoben und neu angelegt – atomar mit den richtigen Rechten.
pub fn secure_dir(path: &Path, sddl: &str) -> Result<()> {
    use windows::Win32::Storage::FileSystem::{
        CreateDirectoryW, GetFileAttributesW, MoveFileExW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        INVALID_FILE_ATTRIBUTES, MOVE_FILE_FLAGS,
    };
    let wide = HSTRING::from(path.as_os_str());
    let attrs = unsafe { GetFileAttributesW(&wide) };
    if attrs != INVALID_FILE_ATTRIBUTES {
        let is_dir = attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0;
        let reparse = attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
        if is_dir && !reparse && owned_by_admins(path)? {
            return protect_path(path, sddl);
        }
        let aside = path.with_extension(format!(
            "unsicher-{}",
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
        ));
        tracing::warn!("{} gehört nicht SYSTEM/Administratoren – verschoben nach {}", path.display(), aside.display());
        unsafe { MoveFileExW(&wide, &HSTRING::from(aside.as_os_str()), MOVE_FILE_FLAGS(0)) }
            .with_context(|| format!("{} beiseite schieben", path.display()))?;
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut sa = SecurityAttributes::from_sddl(sddl, false)?;
    unsafe { CreateDirectoryW(&wide, Some(sa.as_mut_ptr())) }.with_context(|| format!("{} anlegen", path.display()))
}

/// Besitzer von `path` ist SYSTEM oder die Gruppe Administratoren.
fn owned_by_admins(path: &Path) -> Result<bool> {
    use windows::Win32::Security::{
        Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
        IsWellKnownSid, WinBuiltinAdministratorsSid, WinLocalSystemSid, OWNER_SECURITY_INFORMATION, PSID,
    };
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let err = unsafe {
        GetNamedSecurityInfoW(
            &HSTRING::from(path.as_os_str()),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            &mut sd,
        )
    };
    if err.is_err() {
        bail!("Besitzer von {} unbekannt: {err:?}", path.display());
    }
    let ok = unsafe {
        IsWellKnownSid(owner, WinLocalSystemSid).as_bool() || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
    };
    unsafe {
        let _ = LocalFree(HLOCAL(sd.0));
    }
    Ok(ok)
}
