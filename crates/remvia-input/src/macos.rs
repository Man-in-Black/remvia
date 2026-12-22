//! macOS: Bildschirme über CoreGraphics, Eingaben über `CGEvent`.
//!
//! Eingaben brauchen die Freigabe unter „Datenschutz & Sicherheit →
//! Bedienungshilfen“ ([`control_permission`]). Koordinaten sind globale
//! Punkte (bei Retina also halbe Pixel).

use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use core_foundation::{
    base::TCFType,
    boolean::CFBoolean,
    dictionary::{CFDictionary, CFDictionaryRef},
    string::{CFString, CFStringRef},
};
use core_graphics::{
    display::CGDisplay,
    event::{CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField, ScrollEventUnit},
    event_source::{CGEventSource, CGEventSourceStateID},
    geometry::CGPoint,
};
use remvia_proto::MouseButton;
use tracing::{debug, warn};

use crate::{
    keymap::{code_to_evdev, evdev_to_mac, mouse_button_to_evdev},
    Monitor, WheelAccumulator,
};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXIsProcessTrustedWithOptions(options: CFDictionaryRef) -> bool;
    static kAXTrustedCheckOptionPrompt: CFStringRef;
}

/// Pixel pro Raste beim Mausrad (macOS scrollt pixelgenau).
const SCROLL_PIXELS: i32 = 40;
/// Zeitfenster für Doppel- und Dreifachklicks.
const MULTI_CLICK: Duration = Duration::from_millis(500);

pub fn prepare_process() {}

/// Darf der Prozess Eingaben ausführen? Mit `prompt` öffnet macOS einmalig
/// den Dialog, der zu den Bedienungshilfen-Einstellungen führt.
pub fn control_permission(prompt: bool) -> bool {
    unsafe {
        let key = CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt);
        let value = if prompt { CFBoolean::true_value() } else { CFBoolean::false_value() };
        let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), value.as_CFType())]);
        AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef())
    }
}

/// Alle Bildschirme, der Hauptbildschirm zuerst.
pub fn monitors() -> Vec<Monitor> {
    let ids = CGDisplay::active_displays().unwrap_or_default();
    let mut list: Vec<Monitor> = ids
        .into_iter()
        .enumerate()
        .map(|(i, id)| {
            let d = CGDisplay::new(id);
            let b = d.bounds();
            Monitor {
                id: id as u64,
                name: if d.is_main() { "Hauptbildschirm".into() } else { format!("Bildschirm {}", i + 1) },
                primary: d.is_main(),
                x: b.origin.x,
                y: b.origin.y,
                width: b.size.width,
                height: b.size.height,
            }
        })
        .collect();
    list.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.x.total_cmp(&b.x)).then(a.y.total_cmp(&b.y)));
    list
}

/// Modifier-Bits für die gedrückten Tasten (macOS-Keycodes).
fn flags_for(keys: &HashSet<u16>) -> CGEventFlags {
    let mut f = CGEventFlags::CGEventFlagNull;
    for k in keys {
        f |= match k {
            0x38 | 0x3C => CGEventFlags::CGEventFlagShift,
            0x3B | 0x3E => CGEventFlags::CGEventFlagControl,
            0x3A | 0x3D => CGEventFlags::CGEventFlagAlternate,
            0x37 | 0x36 => CGEventFlags::CGEventFlagCommand,
            _ => CGEventFlags::CGEventFlagNull,
        };
    }
    f
}

struct Click {
    button: i32,
    at: Instant,
    pos: CGPoint,
    count: i64,
}

pub struct Injector {
    source: Option<CGEventSource>,
    /// Gedrückte Tasten als macOS-Keycodes.
    keys: HashSet<u16>,
    /// Gedrückte Maustasten als evdev-Codes.
    buttons: HashSet<i32>,
    pos: CGPoint,
    wheel: WheelAccumulator,
    last_click: Option<Click>,
}

impl Default for Injector {
    fn default() -> Self {
        Self::new()
    }
}

impl Injector {
    pub fn new() -> Self {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok();
        if source.is_none() {
            warn!("CGEventSource nicht verfügbar – Eingaben werden nicht ausgeführt");
        }
        let main = CGDisplay::main().bounds();
        Self {
            source,
            keys: HashSet::new(),
            buttons: HashSet::new(),
            pos: CGPoint::new(main.size.width / 2.0, main.size.height / 2.0),
            wheel: WheelAccumulator::default(),
            last_click: None,
        }
    }

    fn post(&self, ev: Result<CGEvent, ()>) {
        match ev {
            Ok(ev) => ev.post(CGEventTapLocation::HID),
            Err(()) => debug!("CGEvent konnte nicht erzeugt werden"),
        }
    }

    fn mouse_event(&self, ty: CGEventType, button: CGMouseButton, number: Option<i64>, clicks: i64) -> Result<CGEvent, ()> {
        let source = self.source.clone().ok_or(())?;
        let ev = CGEvent::new_mouse_event(source, ty, self.pos, button)?;
        if let Some(n) = number {
            ev.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, n);
        }
        if clicks > 0 {
            ev.set_integer_value_field(EventField::MOUSE_EVENT_CLICK_STATE, clicks);
        }
        ev.set_flags(flags_for(&self.keys));
        Ok(ev)
    }

    /// Absolute Position in globalen Punkten.
    pub fn move_to(&mut self, x: f64, y: f64) {
        self.pos = CGPoint::new(x, y);
        // Bei gedrückter Taste muss es ein „Dragged“-Ereignis sein, sonst
        // funktioniert Ziehen (Markieren, Fenster verschieben) nicht.
        let (ty, button) = if self.buttons.contains(&0x110) {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.buttons.contains(&0x111) {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if !self.buttons.is_empty() {
            (CGEventType::OtherMouseDragged, CGMouseButton::Center)
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        self.post(self.mouse_event(ty, button, None, 0));
    }

    /// Relative Mausbewegung in Punkten (für Mausfang / 3D / Spiele).
    pub fn move_rel(&mut self, dx: f64, dy: f64) {
        self.pos = CGPoint::new(self.pos.x + dx, self.pos.y + dy);
        let (ty, button) = if self.buttons.contains(&0x110) {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.buttons.contains(&0x111) {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if !self.buttons.is_empty() {
            (CGEventType::OtherMouseDragged, CGMouseButton::Center)
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        if let Ok(ev) = self.mouse_event(ty, button, None, 0) {
            ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, dx.round() as i64);
            ev.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, dy.round() as i64);
            self.post(Ok(ev));
        }
    }

    pub fn button(&mut self, button: MouseButton, down: bool) {
        let code = mouse_button_to_evdev(button);
        if down {
            self.buttons.insert(code);
        } else if !self.buttons.remove(&code) {
            return;
        }
        // Mehrfachklicks erkennen: macOS wertet nur das Feld „click state“ aus.
        let clicks = if down {
            let n = match &self.last_click {
                Some(c)
                    if c.button == code
                        && c.at.elapsed() < MULTI_CLICK
                        && (c.pos.x - self.pos.x).abs() < 5.0
                        && (c.pos.y - self.pos.y).abs() < 5.0 =>
                {
                    c.count + 1
                }
                _ => 1,
            };
            self.last_click = Some(Click { button: code, at: Instant::now(), pos: self.pos, count: n });
            n
        } else {
            self.last_click.as_ref().filter(|c| c.button == code).map_or(1, |c| c.count)
        };
        self.post(button_event(self, button, down, clicks));
    }

    pub fn wheel(&mut self, dx: f32, dy: f32) {
        let (v, h) = self.wheel.push(dx, dy);
        if v == 0 && h == 0 {
            return;
        }
        let Some(source) = self.source.clone() else { return };
        // macOS: positiv = nach oben bzw. links.
        self.post(CGEvent::new_scroll_event(source, ScrollEventUnit::PIXEL, 2, -v * SCROLL_PIXELS, -h * SCROLL_PIXELS, 0));
    }

    pub fn key(&mut self, code: &str, down: bool) {
        let Some(mac) = code_to_evdev(code).and_then(evdev_to_mac) else {
            debug!("Unbekannte Taste: {code}");
            return;
        };
        let repeat = if down {
            !self.keys.insert(mac)
        } else if !self.keys.remove(&mac) {
            return;
        } else {
            false
        };
        self.send_key(mac, down, repeat);
    }

    fn send_key(&self, mac: u16, down: bool, repeat: bool) {
        let Some(source) = self.source.clone() else { return };
        let ev = CGEvent::new_keyboard_event(source, mac, down);
        if let Ok(e) = &ev {
            e.set_flags(flags_for(&self.keys));
            if repeat {
                e.set_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT, 1);
            }
        }
        self.post(ev);
    }

    /// Tippt Text unabhängig vom Tastaturlayout.
    pub fn text(&mut self, text: &str) {
        let Some(source) = self.source.clone() else { return };
        let units: Vec<u16> = text.replace("\r\n", "\n").encode_utf16().collect();
        // CGEventKeyboardSetUnicodeString nimmt höchstens 20 Zeichen je Ereignis.
        for chunk in units.chunks(20) {
            for down in [true, false] {
                if let Ok(ev) = CGEvent::new_keyboard_event(source.clone(), 0, down) {
                    ev.set_string_from_utf16_unchecked(chunk);
                    ev.post(CGEventTapLocation::HID);
                }
            }
        }
    }

    pub fn release_all(&mut self) {
        for mac in std::mem::take(&mut self.keys) {
            self.send_key(mac, false, false);
        }
        for code in std::mem::take(&mut self.buttons) {
            let button = match code {
                0x110 => MouseButton::Left,
                0x111 => MouseButton::Right,
                0x112 => MouseButton::Middle,
                0x113 => MouseButton::Back,
                _ => MouseButton::Forward,
            };
            self.post(button_event(self, button, false, 1));
        }
    }
}

impl Drop for Injector {
    fn drop(&mut self) {
        self.release_all();
    }
}

fn button_event(inj: &Injector, button: MouseButton, down: bool, clicks: i64) -> Result<CGEvent, ()> {
    use CGEventType::*;
    let (ty, cg, number): (CGEventType, CGMouseButton, Option<i64>) = match (button, down) {
        (MouseButton::Left, true) => (LeftMouseDown, CGMouseButton::Left, None),
        (MouseButton::Left, false) => (LeftMouseUp, CGMouseButton::Left, None),
        (MouseButton::Right, true) => (RightMouseDown, CGMouseButton::Right, None),
        (MouseButton::Right, false) => (RightMouseUp, CGMouseButton::Right, None),
        (MouseButton::Middle, d) => (if d { OtherMouseDown } else { OtherMouseUp }, CGMouseButton::Center, Some(2)),
        (MouseButton::Back, d) => (if d { OtherMouseDown } else { OtherMouseUp }, CGMouseButton::Center, Some(3)),
        (MouseButton::Forward, d) => (if d { OtherMouseDown } else { OtherMouseUp }, CGMouseButton::Center, Some(4)),
    };
    inj.mouse_event(ty, cg, number, clicks)
}
