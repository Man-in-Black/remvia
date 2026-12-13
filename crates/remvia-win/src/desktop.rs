//! Eingabe-Desktop: normaler Desktop („Default“) oder gesicherter Desktop
//! („Winlogon“: Sperrbildschirm, Anmeldung, UAC; „Screen-saver“).
//!
//! Aufnahme und Eingaben wirken nur auf dem Desktop, dem der aufrufende
//! Thread zugeordnet ist. Ein Prozess als SYSTEM in der Konsolen-Sitzung
//! darf jeden Desktop öffnen und hängt seine Threads bei jedem Wechsel um.
//! Der Thread darf dafür keine Fenster oder Hooks besitzen.

use std::cell::Cell;

use anyhow::{Context, Result};
use windows::Win32::{
    Foundation::{GENERIC_ALL, HANDLE},
    System::StationsAndDesktops::{
        CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS, HDESK, UOI_NAME,
    },
};

/// Von uns geöffneter Desktop, dem der Thread zugeordnet ist; wird beim
/// nächsten Wechsel oder beim Ende des Threads geschlossen.
struct Attached(Cell<Option<isize>>);

impl Drop for Attached {
    fn drop(&mut self) {
        if let Some(d) = self.0.take() {
            let _ = unsafe { CloseDesktop(HDESK(d as *mut _)) };
        }
    }
}

thread_local! {
    static ATTACHED: Attached = const { Attached(Cell::new(None)) };
}

fn desktop_name(desk: HDESK) -> Option<String> {
    let mut name = [0u16; 128];
    unsafe {
        GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            None,
        )
    }
    .ok()?;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Some(String::from_utf16_lossy(&name[..len]))
}

/// Name des Desktops, der gerade Eingaben bekommt (`None`, wenn er sich
/// nicht öffnen lässt – als Benutzerprozess beim gesicherten Desktop).
pub fn input_desktop_name() -> Option<String> {
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS).ok()?;
        let name = desktop_name(desk);
        let _ = CloseDesktop(desk);
        name
    }
}

/// Name des Desktops, dem der aktuelle Thread zugeordnet ist.
pub fn thread_desktop_name() -> Option<String> {
    use windows::Win32::System::{StationsAndDesktops::GetThreadDesktop, Threading::GetCurrentThreadId};
    let desk = unsafe { GetThreadDesktop(GetCurrentThreadId()) }.ok()?;
    desktop_name(desk)
}

/// Ordnet den aktuellen Thread dem Eingabe-Desktop zu und liefert dessen
/// Namen. Nichts zu tun, wenn er schon passt.
pub fn attach_input_desktop() -> Result<String> {
    unsafe {
        let desk = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0))
            .context("Eingabe-Desktop öffnen")?;
        let name = desktop_name(desk).unwrap_or_default();
        if thread_desktop_name().is_some_and(|t| t.eq_ignore_ascii_case(&name)) {
            let _ = CloseDesktop(desk);
            return Ok(name);
        }
        if let Err(e) = SetThreadDesktop(desk) {
            let _ = CloseDesktop(desk);
            return Err(e).with_context(|| format!("Thread an Desktop „{name}“ hängen"));
        }
        // Den vorher von uns geöffneten Desktop freigeben (den ursprünglichen
        // des Threads nicht – der gehört dem Prozess).
        if let Some(old) = ATTACHED.with(|a| a.0.replace(Some(desk.0 as isize))) {
            let _ = CloseDesktop(HDESK(old as *mut _));
        }
        Ok(name)
    }
}

/// Ob der Eingabe-Desktop ein anderer ist als der des Threads.
pub fn input_desktop_changed() -> bool {
    match (input_desktop_name(), thread_desktop_name()) {
        (Some(i), Some(t)) => !i.eq_ignore_ascii_case(&t),
        _ => true,
    }
}
