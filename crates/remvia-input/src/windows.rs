//! Windows: Bildschirme über `EnumDisplayMonitors`, Eingaben über `SendInput`.
//!
//! Hinweise:
//! - Der Prozess muss „per Monitor DPI-aware“ sein ([`prepare_process`]),
//!   sonst sind Monitor-Koordinaten skaliert und die Maus landet daneben.
//! - Eingaben in Fenster mit höheren Rechten (z. B. UAC-Dialog, Task-Manager
//!   als Admin) blockiert Windows bei einem normalen Benutzerprozess.
//!   Strg+Alt+Entf (SAS) lässt sich per `SendInput` nicht auslösen.
//! - Sperrbildschirm, Anmeldung und UAC-Abfrage laufen auf dem gesicherten
//!   Desktop („Winlogon“). Den erreicht nur ein Prozess als SYSTEM; solange
//!   er aktiv ist, verpuffen Eingaben ([`secure_desktop_active`]).

use std::collections::HashSet;

use remvia_proto::MouseButton;
use tracing::debug;
use windows::Win32::{
    Foundation::{BOOL, HANDLE, LPARAM, RECT, TRUE},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW},
    System::{
        Console::{AttachConsole, ATTACH_PARENT_PROCESS},
        StationsAndDesktops::{
            CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
            UOI_NAME,
        },
    },
    UI::{
        HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2},
        Input::KeyboardAndMouse::{
            SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYBD_EVENT_FLAGS,
            KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MOUSEEVENTF_ABSOLUTE,
            MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN,
            MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP,
            MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
            MOUSE_EVENT_FLAGS, VIRTUAL_KEY, VK_PAUSE, VK_RETURN, VK_TAB,
        },
        WindowsAndMessaging::{
            AllowSetForegroundWindow, GetSystemMetrics, ASFW_ANY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        },
    },
};

use crate::{
    keymap::{code_to_evdev, evdev_to_win_scancode, mouse_button_to_evdev},
    Monitor, WheelAccumulator,
};

const WHEEL_DELTA: i32 = 120;
const MONITORINFOF_PRIMARY: u32 = 1;
const XBUTTON1: i32 = 1;
const XBUTTON2: i32 = 2;
/// evdev-Code der Pause-Taste (kein einfacher Scancode).
const EVDEV_PAUSE: i32 = 119;

/// Einmal beim Start aufrufen: physische Pixel statt DPI-skalierter Werte.
pub fn prepare_process() {
    unsafe {
        if let Err(e) = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) {
            debug!("DPI-Awareness nicht gesetzt: {e}");
        }
    }
}

/// Für Programme ohne eigene Konsole (`windows_subsystem = "windows"`):
/// Ausgaben in die Konsole des Aufrufers schreiben, falls es eine gibt.
pub fn attach_parent_console() -> bool {
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS).is_ok() }
}

/// Erlaubt einem anderen Prozess, sein Fenster in den Vordergrund zu holen.
/// Nur der Prozess im Vordergrund (z. B. gerade vom Benutzer gestartet) darf
/// das weitergeben; sonst blinkt das Fenster nur in der Taskleiste.
pub fn allow_foreground() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Unter Windows ist keine besondere Freigabe für Eingaben nötig.
pub fn control_permission(_prompt: bool) -> bool {
    true
}

/// `true`, solange nicht der normale Desktop des Benutzers die Eingaben
/// bekommt, sondern der gesicherte (Sperrbildschirm, Anmeldung, UAC).
/// Ein Benutzerprozess darf den gesicherten Desktop nicht öffnen; das
/// Scheitern von `OpenInputDesktop` ist daher selbst das Zeichen.
pub fn secure_desktop_active() -> bool {
    unsafe {
        let Ok(desk) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS) else {
            return true;
        };
        let mut name = [0u16; 64];
        let ok = GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(name.as_mut_ptr().cast()),
            std::mem::size_of_val(&name) as u32,
            None,
        )
        .is_ok();
        let _ = CloseDesktop(desk);
        if !ok {
            return false; // Name unbekannt: lieber als normal behandeln
        }
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        !String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case("Default")
    }
}

unsafe extern "system" fn collect(hmon: HMONITOR, _hdc: HDC, _rect: *mut RECT, data: LPARAM) -> BOOL {
    let list = &mut *(data.0 as *mut Vec<Monitor>);
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if GetMonitorInfoW(hmon, &mut info as *mut MONITORINFOEXW as *mut MONITORINFO).as_bool() {
        let r = info.monitorInfo.rcMonitor;
        let len = info.szDevice.iter().position(|&c| c == 0).unwrap_or(info.szDevice.len());
        let device = String::from_utf16_lossy(&info.szDevice[..len]);
        let name = device.trim_start_matches(r"\\.\").to_string();
        list.push(Monitor {
            id: hmon.0 as usize as u64,
            name,
            primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            x: r.left as f64,
            y: r.top as f64,
            width: (r.right - r.left) as f64,
            height: (r.bottom - r.top) as f64,
        });
    }
    TRUE
}

/// Alle Bildschirme, der Hauptbildschirm zuerst.
pub fn monitors() -> Vec<Monitor> {
    let mut list: Vec<Monitor> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(HDC::default(), None, Some(collect), LPARAM(&mut list as *mut Vec<Monitor> as isize));
    }
    list.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.x.total_cmp(&b.x)).then(a.y.total_cmp(&b.y)));
    list
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as _, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn keyboard(vk: VIRTUAL_KEY, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

fn send(inputs: &[INPUT]) {
    let n = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if (n as usize) < inputs.len() {
        debug!("SendInput: nur {n} von {} Eingaben ausgeführt (blockiert?)", inputs.len());
    }
}

/// Führt Eingaben aus und merkt sich gedrückte Tasten, damit beim Ende
/// nichts hängen bleibt.
#[derive(Default)]
pub struct Injector {
    keys: HashSet<i32>,
    buttons: HashSet<i32>,
    wheel: WheelAccumulator,
}

impl Injector {
    pub fn new() -> Self {
        Self::default()
    }

    /// Absolute Position in globalen Desktop-Koordinaten (physische Pixel).
    pub fn move_to(&mut self, x: f64, y: f64) {
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2),
                GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2),
            )
        };
        let nx = ((x - vx as f64) * 65535.0 / (vw - 1) as f64).round() as i32;
        let ny = ((y - vy as f64) * 65535.0 / (vh - 1) as f64).round() as i32;
        send(&[mouse(MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK, nx, ny, 0)]);
    }

    /// Relative Mausbewegung in Pixeln (für Mausfang / 3D / Spiele).
    pub fn move_rel(&mut self, dx: f64, dy: f64) {
        let ix = dx.round() as i32;
        let iy = dy.round() as i32;
        if ix != 0 || iy != 0 {
            send(&[mouse(MOUSEEVENTF_MOVE, ix, iy, 0)]);
        }
    }

    pub fn button(&mut self, button: MouseButton, down: bool) {
        let code = mouse_button_to_evdev(button);
        if down {
            self.buttons.insert(code);
        } else if !self.buttons.remove(&code) {
            return; // nie gedrückt
        }
        send(&[button_input(button, down)]);
    }

    pub fn wheel(&mut self, dx: f32, dy: f32) {
        let (v, h) = self.wheel.push(dx, dy);
        // Windows: positiv = vom Benutzer weg (nach oben) bzw. nach rechts.
        if v != 0 {
            send(&[mouse(MOUSEEVENTF_WHEEL, 0, 0, -v * WHEEL_DELTA)]);
        }
        if h != 0 {
            send(&[mouse(MOUSEEVENTF_HWHEEL, 0, 0, h * WHEEL_DELTA)]);
        }
    }

    /// `code` wie `KeyboardEvent.code` im Browser.
    pub fn key(&mut self, code: &str, down: bool) {
        let Some(evdev) = code_to_evdev(code) else {
            debug!("Unbekannte Taste: {code}");
            return;
        };
        if down {
            self.keys.insert(evdev);
        } else if !self.keys.remove(&evdev) {
            return;
        }
        send_evdev(evdev, down);
    }

    /// Tippt Text unabhängig vom Tastaturlayout (Unicode-Eingabe).
    pub fn text(&mut self, text: &str) {
        let mut inputs = Vec::new();
        for ch in text.chars() {
            match ch {
                '\r' => continue,
                '\n' | '\t' => {
                    let vk = if ch == '\n' { VK_RETURN } else { VK_TAB };
                    inputs.push(keyboard(vk, 0, KEYBD_EVENT_FLAGS(0)));
                    inputs.push(keyboard(vk, 0, KEYEVENTF_KEYUP));
                }
                c => {
                    let mut buf = [0u16; 2];
                    for unit in c.encode_utf16(&mut buf) {
                        inputs.push(keyboard(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE));
                        inputs.push(keyboard(VIRTUAL_KEY(0), *unit, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                    }
                }
            }
        }
        // In Blöcken senden, damit lange Texte die Eingabe-Warteschlange nicht fluten.
        for chunk in inputs.chunks(64) {
            send(chunk);
        }
    }

    /// Lässt alle noch gedrückten Tasten und Maustasten los.
    pub fn release_all(&mut self) {
        for evdev in std::mem::take(&mut self.keys) {
            send_evdev(evdev, false);
        }
        for code in std::mem::take(&mut self.buttons) {
            let button = match code {
                0x110 => MouseButton::Left,
                0x111 => MouseButton::Right,
                0x112 => MouseButton::Middle,
                0x113 => MouseButton::Back,
                _ => MouseButton::Forward,
            };
            send(&[button_input(button, false)]);
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn button_input(button: MouseButton, down: bool) -> INPUT {
    let (flags, data) = match (button, down) {
        (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, XBUTTON1),
        (MouseButton::Back, false) => (MOUSEEVENTF_XUP, XBUTTON1),
        (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, XBUTTON2),
        (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, XBUTTON2),
    };
    mouse(flags, 0, 0, data)
}

fn send_evdev(evdev: i32, down: bool) {
    let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
    if evdev == EVDEV_PAUSE {
        send(&[keyboard(VK_PAUSE, 0, up)]);
        return;
    }
    let Some((scan, extended)) = evdev_to_win_scancode(evdev) else { return };
    let mut flags = KEYEVENTF_SCANCODE | up;
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    send(&[keyboard(VIRTUAL_KEY(0), scan, flags)]);
}
