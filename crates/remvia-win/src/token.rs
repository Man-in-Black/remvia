//! Sitzungen und Zugriffstoken.

use std::{
    ffi::c_void,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
};

use anyhow::{Context, Result};
use windows::{
    core::PWSTR,
    Win32::{
        Foundation::HANDLE,
        Security::{
            DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TokenPrimary, TokenSessionId,
            TOKEN_ALL_ACCESS, TOKEN_DUPLICATE, TOKEN_QUERY,
        },
        System::{
            RemoteDesktop::{
                ProcessIdToSessionId, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
                WTSQueryUserToken, WTSUserName,
            },
            Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken},
        },
    },
};

/// Rohes Handle für Win32-Aufrufe (bleibt im Besitz von `h`).
pub(crate) fn raw(h: &OwnedHandle) -> HANDLE {
    HANDLE(h.as_raw_handle())
}

/// Übernimmt ein von Win32 geliefertes Handle.
///
/// # Safety
/// `h` muss ein gültiges, sonst nirgends geschlossenes Handle sein.
pub(crate) unsafe fn own(h: HANDLE) -> OwnedHandle {
    OwnedHandle::from_raw_handle(h.0)
}

/// Sitzung am physischen Bildschirm, `None` während eines Wechsels.
pub fn active_console_session() -> Option<u32> {
    let id = unsafe { WTSGetActiveConsoleSessionId() };
    (id != u32::MAX).then_some(id)
}

/// Sitzung dieses Prozesses (Dienste: 0).
pub fn current_session() -> Option<u32> {
    let mut id = 0u32;
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut id) }.ok().map(|_| id)
}

/// Kopie des eigenen Tokens (SYSTEM), die einer anderen Sitzung zugeordnet
/// ist. Damit gestartete Prozesse laufen als SYSTEM in dieser Sitzung und
/// dürfen auf deren gesicherten Desktop. Braucht `SeTcbPrivilege` (Dienst).
pub fn system_token_for_session(session: u32) -> Result<OwnedHandle> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_DUPLICATE | TOKEN_QUERY, &mut token)
            .context("OpenProcessToken")?;
        let token = own(token);
        let mut dup = HANDLE::default();
        DuplicateTokenEx(raw(&token), TOKEN_ALL_ACCESS, None, SecurityImpersonation, TokenPrimary, &mut dup)
            .context("DuplicateTokenEx")?;
        let dup = own(dup);
        SetTokenInformation(
            raw(&dup),
            TokenSessionId,
            &session as *const u32 as *const c_void,
            std::mem::size_of::<u32>() as u32,
        )
        .context("SetTokenInformation(TokenSessionId)")?;
        Ok(dup)
    }
}

/// Token des in `session` angemeldeten Benutzers; `None`, wenn niemand
/// angemeldet ist (z. B. Anmeldebildschirm nach dem Start).
pub fn user_token(session: u32) -> Option<OwnedHandle> {
    let mut token = HANDLE::default();
    unsafe { WTSQueryUserToken(session, &mut token) }.ok()?;
    Some(unsafe { own(token) })
}

/// Name des in `session` angemeldeten Benutzers.
pub fn session_user(session: u32) -> Option<String> {
    let mut buf = PWSTR::null();
    let mut len = 0u32;
    unsafe { WTSQuerySessionInformationW(HANDLE::default(), session, WTSUserName, &mut buf, &mut len) }.ok()?;
    if buf.is_null() {
        return None;
    }
    let name = unsafe { buf.to_string() }.unwrap_or_default();
    unsafe { WTSFreeMemory(buf.0 as *mut c_void) };
    let name = name.trim().to_string();
    (!name.is_empty()).then_some(name)
}

/// Ob der Benutzer von `token` Administrator ist – auch wenn die
/// Benutzerkontensteuerung sein Token gerade einschränkt (dann zählt das
/// verknüpfte, erhöhte Token).
pub fn is_admin(token: &OwnedHandle) -> bool {
    use windows::Win32::{
        Foundation::BOOL,
        Security::{
            CheckTokenMembership, CreateWellKnownSid, DuplicateToken, GetTokenInformation, SecurityIdentification,
            TokenLinkedToken, WinBuiltinAdministratorsSid, PSID, SECURITY_MAX_SID_SIZE, TOKEN_LINKED_TOKEN,
        },
    };
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut len = sid.len() as u32;
    let psid = PSID(sid.as_mut_ptr().cast());
    if unsafe { CreateWellKnownSid(WinBuiltinAdministratorsSid, PSID::default(), psid, &mut len) }.is_err() {
        return false;
    }
    let member = |t: &OwnedHandle| -> bool {
        // CheckTokenMembership braucht ein Identifizierungs-Token.
        let mut imp = HANDLE::default();
        if unsafe { DuplicateToken(raw(t), SecurityIdentification, &mut imp) }.is_err() {
            return false;
        }
        let imp = unsafe { own(imp) };
        let mut yes = BOOL(0);
        unsafe { CheckTokenMembership(raw(&imp), psid, &mut yes) }.is_ok() && yes.as_bool()
    };
    if member(token) {
        return true;
    }
    let mut linked = TOKEN_LINKED_TOKEN::default();
    let mut got = 0u32;
    let ok = unsafe {
        GetTokenInformation(
            raw(token),
            TokenLinkedToken,
            Some(&mut linked as *mut _ as *mut c_void),
            std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32,
            &mut got,
        )
    }
    .is_ok();
    ok && !linked.LinkedToken.is_invalid() && member(&unsafe { own(linked.LinkedToken) })
}
