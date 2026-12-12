//! Tastatur: egui-Tasten → `KeyboardEvent.code`-Namen, wie sie der Agent
//! erwartet (siehe `remvia-agent/src/keymap.rs`).
//!
//! Es zählt die physische Taste (US-Belegung); die Tastaturbelegung des
//! fernen Systems bestimmt, welches Zeichen entsteht.

use eframe::egui::{Key, Modifiers};

pub fn code(key: Key) -> Option<&'static str> {
    use Key::*;
    Some(match key {
        A => "KeyA", B => "KeyB", C => "KeyC", D => "KeyD", E => "KeyE", F => "KeyF", G => "KeyG",
        H => "KeyH", I => "KeyI", J => "KeyJ", K => "KeyK", L => "KeyL", M => "KeyM", N => "KeyN",
        O => "KeyO", P => "KeyP", Q => "KeyQ", R => "KeyR", S => "KeyS", T => "KeyT", U => "KeyU",
        V => "KeyV", W => "KeyW", X => "KeyX", Y => "KeyY", Z => "KeyZ",
        Num0 => "Digit0", Num1 => "Digit1", Num2 => "Digit2", Num3 => "Digit3", Num4 => "Digit4",
        Num5 => "Digit5", Num6 => "Digit6", Num7 => "Digit7", Num8 => "Digit8", Num9 => "Digit9",
        F1 => "F1", F2 => "F2", F3 => "F3", F4 => "F4", F5 => "F5", F6 => "F6", F7 => "F7", F8 => "F8",
        F9 => "F9", F10 => "F10", F11 => "F11", F12 => "F12",
        ArrowDown => "ArrowDown", ArrowLeft => "ArrowLeft", ArrowRight => "ArrowRight", ArrowUp => "ArrowUp",
        Escape => "Escape", Tab => "Tab", Backspace => "Backspace", Enter => "Enter", Space => "Space",
        Insert => "Insert", Delete => "Delete", Home => "Home", End => "End", PageUp => "PageUp",
        PageDown => "PageDown",
        Minus => "Minus", Equals | Plus => "Equal", Comma => "Comma", Period => "Period", Slash => "Slash",
        Backslash | Pipe => "Backslash", Semicolon | Colon => "Semicolon", Quote => "Quote",
        OpenBracket | OpenCurlyBracket => "BracketLeft", CloseBracket | CloseCurlyBracket => "BracketRight",
        Backtick => "Backquote",
        _ => return None,
    })
}

/// Tasten, die ein Zeichen erzeugen (abhängig von der Belegung).
pub fn printable(code: &str) -> bool {
    code.starts_with("Key")
        || code.starts_with("Digit")
        || matches!(
            code,
            "Space" | "Minus" | "Equal" | "Comma" | "Period" | "Slash" | "Backslash" | "Semicolon" | "Quote"
                | "BracketLeft" | "BracketRight" | "Backquote"
        )
}

/// Modifikatortasten: egui meldet sie nicht als Tastenereignis, nur als
/// Zustand. Änderungen werden in Drücken/Loslassen übersetzt.
type ModifierTest = fn(&Modifiers) -> bool;

pub const MODIFIERS: [(&str, ModifierTest); 4] = [
    ("ControlLeft", |m| m.ctrl),
    ("ShiftLeft", |m| m.shift),
    ("AltLeft", |m| m.alt),
    // Super/Windows-Taste meldet egui nur unter macOS (Cmd); sonst über das Tasten-Menü.
    ("MetaLeft", |m| m.mac_cmd),
];
