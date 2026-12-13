//! Bekannte Ordner, auch für einen anderen Benutzer.

use std::{os::windows::io::OwnedHandle, path::PathBuf};

use windows::{
    core::GUID,
    Win32::{
        Foundation::HANDLE,
        System::Com::CoTaskMemFree,
        UI::Shell::{FOLDERID_Downloads, FOLDERID_Profile, FOLDERID_ProgramData, SHGetKnownFolderPath, KF_FLAG_DEFAULT},
    },
};

use crate::token::raw;

fn known(id: &GUID, token: Option<&OwnedHandle>) -> Option<PathBuf> {
    let h = token.map_or(HANDLE::default(), raw);
    let p = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, h) }.ok()?;
    let s = unsafe { p.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s.map(PathBuf::from)
}

/// `C:\ProgramData`.
pub fn program_data() -> PathBuf {
    known(&FOLDERID_ProgramData, None)
        .or_else(|| std::env::var_os("ProgramData").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
}

/// Downloads-Ordner des Benutzers von `token`.
pub fn downloads(token: &OwnedHandle) -> Option<PathBuf> {
    known(&FOLDERID_Downloads, Some(token))
}

/// Benutzerordner (`C:\Users\…`) des Benutzers von `token`.
pub fn profile(token: &OwnedHandle) -> Option<PathBuf> {
    known(&FOLDERID_Profile, Some(token))
}
