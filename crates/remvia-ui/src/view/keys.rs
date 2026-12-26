//! Tastatur: egui-Tasten → `KeyboardEvent.code`-Namen, wie sie der Agent
//! erwartet (siehe `remvia-input/src/keymap.rs`).
//!
//! Es zählt die physische Taste (US-Belegung); die Tastaturbelegung des
//! fernen Systems bestimmt, welches Zeichen entsteht.

use eframe::egui::Key;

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
        F13 => "F13", F14 => "F14", F15 => "F15", F16 => "F16", F17 => "F17", F18 => "F18",
        F19 => "F19", F20 => "F20", F21 => "F21", F22 => "F22", F23 => "F23", F24 => "F24",
        ArrowDown => "ArrowDown", ArrowLeft => "ArrowLeft", ArrowRight => "ArrowRight", ArrowUp => "ArrowUp",
        Escape => "Escape", Tab => "Tab", Backspace => "Backspace", Enter => "Enter", Space => "Space",
        Insert => "Insert", Delete => "Delete", Home => "Home", End => "End", PageUp => "PageUp",
        PageDown => "PageDown",
        Minus => "Minus", Equals | Plus => "Equal", Comma => "Comma", Period => "Period", Slash => "Slash",
        Backslash | Pipe => "Backslash", Semicolon | Colon => "Semicolon", Quote => "Quote",
        OpenBracket | OpenCurlyBracket => "BracketLeft", CloseBracket | CloseCurlyBracket => "BracketRight",
        Backtick => "Backquote",
        IntlBackslash => "IntlBackslash",
        ShiftLeft => "ShiftLeft",
        ShiftRight => "ShiftRight",
        ControlLeft => "ControlLeft",
        ControlRight => "ControlRight",
        AltLeft => "AltLeft",
        AltRight => "AltRight",
        SuperLeft => "MetaLeft",
        SuperRight => "MetaRight",
        CapsLock => "CapsLock",
        NumLock => "NumLock",
        ScrollLock => "ScrollLock",
        PrintScreen => "PrintScreen",
        Pause => "Pause",
        Menu => "ContextMenu",
        AudioVolumeMute => "AudioVolumeMute",
        AudioVolumeDown => "AudioVolumeDown",
        AudioVolumeUp => "AudioVolumeUp",
        _ => return None,
    })
}

/// Modifikatortasten (kein Key-Repeat weiterleiten).
pub fn is_modifier(code: &str) -> bool {
    matches!(
        code,
        "ShiftLeft"
            | "ShiftRight"
            | "ControlLeft"
            | "ControlRight"
            | "AltLeft"
            | "AltRight"
            | "MetaLeft"
            | "MetaRight"
    )
}

/// Tasten, die ein Zeichen erzeugen (abhängig von der Belegung).
pub fn printable(code: &str) -> bool {
    code.starts_with("Key")
        || code.starts_with("Digit")
        || matches!(
            code,
            "Space"
                | "Minus"
                | "Equal"
                | "Comma"
                | "Period"
                | "Slash"
                | "Backslash"
                | "IntlBackslash"
                | "Semicolon"
                | "Quote"
                | "BracketLeft"
                | "BracketRight"
                | "Backquote"
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_modifiers_and_iso_keys() {
        assert_eq!(code(Key::ControlLeft), Some("ControlLeft"));
        assert_eq!(code(Key::ControlRight), Some("ControlRight"));
        assert_eq!(code(Key::AltLeft), Some("AltLeft"));
        assert_eq!(code(Key::AltRight), Some("AltRight"));
        assert_eq!(code(Key::ShiftLeft), Some("ShiftLeft"));
        assert_eq!(code(Key::ShiftRight), Some("ShiftRight"));
        assert_eq!(code(Key::SuperLeft), Some("MetaLeft"));
        assert_eq!(code(Key::SuperRight), Some("MetaRight"));
        assert_eq!(code(Key::IntlBackslash), Some("IntlBackslash"));
        assert_eq!(code(Key::CapsLock), Some("CapsLock"));
        assert_eq!(code(Key::PrintScreen), Some("PrintScreen"));
        assert_eq!(code(Key::Menu), Some("ContextMenu"));
        assert!(is_modifier("ControlLeft"));
        assert!(is_modifier("AltRight"));
        assert!(!is_modifier("KeyC"));
    }
}
