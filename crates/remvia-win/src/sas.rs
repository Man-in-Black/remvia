//! Strg+Alt+Entf (Secure Attention Sequence) per `SendSAS`.
//!
//! Funktioniert nur aus einem Dienst und nur, wenn die Richtlinie
//! `SoftwareSASGeneration` Diensten das erlaubt (setzt der Installer:
//! `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System`,
//! Wert 1 oder 3).

use anyhow::{Context, Result};
use windows::{
    core::{s, w},
    Win32::{
        Foundation::{BOOL, HANDLE},
        System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32},
    },
};

type SendSas = unsafe extern "system" fn(as_user_app: BOOL);

pub fn send_sas() -> Result<()> {
    unsafe {
        // Nur aus System32, nie aus dem Programmordner.
        let lib = LoadLibraryExW(w!("sas.dll"), HANDLE::default(), LOAD_LIBRARY_SEARCH_SYSTEM32)
            .context("sas.dll laden")?;
        let f = GetProcAddress(lib, s!("SendSAS")).context("SendSAS nicht gefunden")?;
        let f: SendSas = std::mem::transmute(f);
        // FALSE: Aufrufer ist ein Dienst.
        f(BOOL(0));
    }
    Ok(())
}
