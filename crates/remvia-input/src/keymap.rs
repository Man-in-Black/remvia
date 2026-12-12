//! Abbildung von Browser-Tastencodes (`KeyboardEvent.code`) auf Linux-evdev-
//! Keycodes. Die Codes beschreiben die physische Taste, nicht das Zeichen –
//! das Tastaturlayout des ferngesteuerten Rechners bestimmt das Ergebnis.
//!
//! Die evdev-Codes entsprechen für die meisten Tasten den PC-Scancodes
//! (Set 1) und lassen sich daher auch für Windows weiterverwenden.

/// Liefert den evdev-Keycode (`KEY_*` aus `linux/input-event-codes.h`).
pub fn code_to_evdev(code: &str) -> Option<i32> {
    let k = match code {
        "Escape" => 1,
        "Digit1" => 2,
        "Digit2" => 3,
        "Digit3" => 4,
        "Digit4" => 5,
        "Digit5" => 6,
        "Digit6" => 7,
        "Digit7" => 8,
        "Digit8" => 9,
        "Digit9" => 10,
        "Digit0" => 11,
        "Minus" => 12,
        "Equal" => 13,
        "Backspace" => 14,
        "Tab" => 15,
        "KeyQ" => 16,
        "KeyW" => 17,
        "KeyE" => 18,
        "KeyR" => 19,
        "KeyT" => 20,
        "KeyY" => 21,
        "KeyU" => 22,
        "KeyI" => 23,
        "KeyO" => 24,
        "KeyP" => 25,
        "BracketLeft" => 26,
        "BracketRight" => 27,
        "Enter" => 28,
        "ControlLeft" => 29,
        "KeyA" => 30,
        "KeyS" => 31,
        "KeyD" => 32,
        "KeyF" => 33,
        "KeyG" => 34,
        "KeyH" => 35,
        "KeyJ" => 36,
        "KeyK" => 37,
        "KeyL" => 38,
        "Semicolon" => 39,
        "Quote" => 40,
        "Backquote" => 41,
        "ShiftLeft" => 42,
        "Backslash" => 43,
        "KeyZ" => 44,
        "KeyX" => 45,
        "KeyC" => 46,
        "KeyV" => 47,
        "KeyB" => 48,
        "KeyN" => 49,
        "KeyM" => 50,
        "Comma" => 51,
        "Period" => 52,
        "Slash" => 53,
        "ShiftRight" => 54,
        "NumpadMultiply" => 55,
        "AltLeft" => 56,
        "Space" => 57,
        "CapsLock" => 58,
        "F1" => 59,
        "F2" => 60,
        "F3" => 61,
        "F4" => 62,
        "F5" => 63,
        "F6" => 64,
        "F7" => 65,
        "F8" => 66,
        "F9" => 67,
        "F10" => 68,
        "NumLock" => 69,
        "ScrollLock" => 70,
        "Numpad7" => 71,
        "Numpad8" => 72,
        "Numpad9" => 73,
        "NumpadSubtract" => 74,
        "Numpad4" => 75,
        "Numpad5" => 76,
        "Numpad6" => 77,
        "NumpadAdd" => 78,
        "Numpad1" => 79,
        "Numpad2" => 80,
        "Numpad3" => 81,
        "Numpad0" => 82,
        "NumpadDecimal" => 83,
        "IntlBackslash" => 86, // Taste „< >“ auf deutschen Tastaturen
        "F11" => 87,
        "F12" => 88,
        "IntlRo" => 89,
        "NumpadEnter" => 96,
        "ControlRight" => 97,
        "NumpadDivide" => 98,
        "PrintScreen" => 99,
        "AltRight" => 100, // AltGr
        "Home" => 102,
        "ArrowUp" => 103,
        "PageUp" => 104,
        "ArrowLeft" => 105,
        "ArrowRight" => 106,
        "End" => 107,
        "ArrowDown" => 108,
        "PageDown" => 109,
        "Insert" => 110,
        "Delete" => 111,
        "AudioVolumeMute" => 113,
        "AudioVolumeDown" => 114,
        "AudioVolumeUp" => 115,
        "NumpadEqual" => 117,
        "Pause" => 119,
        "NumpadComma" => 121,
        "IntlYen" => 124,
        "MetaLeft" => 125,
        "MetaRight" => 126,
        "ContextMenu" => 127,
        "F13" => 183,
        "F14" => 184,
        "F15" => 185,
        "F16" => 186,
        "F17" => 187,
        "F18" => 188,
        "F19" => 189,
        "F20" => 190,
        "F21" => 191,
        "F22" => 192,
        "F23" => 193,
        "F24" => 194,
        _ => return None,
    };
    Some(k)
}

/// evdev-Codes der Maustasten (`BTN_*`).
pub fn mouse_button_to_evdev(button: remvia_proto::MouseButton) -> i32 {
    use remvia_proto::MouseButton::*;
    match button {
        Left => 0x110,
        Right => 0x111,
        Middle => 0x112,
        Back => 0x113,
        Forward => 0x114,
    }
}

/// Windows: PC-Scancode (Set 1) und ob die Taste als „erweitert“ (E0-Präfix)
/// gesendet werden muss. Für die meisten Tasten ist der evdev-Code der
/// Scancode. `None` für Tasten ohne einfachen Scancode (z. B. Pause).
pub fn evdev_to_win_scancode(evdev: i32) -> Option<(u16, bool)> {
    let r = match evdev {
        // NumLock braucht unter SendInput das Erweitert-Flag.
        69 => (0x45, true),
        1..=88 => (evdev as u16, false),
        89 => (0x73, false), // IntlRo
        96 => (0x1C, true),  // NumpadEnter
        97 => (0x1D, true),  // ControlRight
        98 => (0x35, true),  // NumpadDivide
        99 => (0x37, true),  // PrintScreen
        100 => (0x38, true), // AltRight / AltGr
        102 => (0x47, true), // Home
        103 => (0x48, true), // ArrowUp
        104 => (0x49, true), // PageUp
        105 => (0x4B, true), // ArrowLeft
        106 => (0x4D, true), // ArrowRight
        107 => (0x4F, true), // End
        108 => (0x50, true), // ArrowDown
        109 => (0x51, true), // PageDown
        110 => (0x52, true), // Insert
        111 => (0x53, true), // Delete
        113 => (0x20, true), // AudioVolumeMute
        114 => (0x2E, true), // AudioVolumeDown
        115 => (0x30, true), // AudioVolumeUp
        117 => (0x59, false), // NumpadEqual
        121 => (0x7E, false), // NumpadComma
        124 => (0x7D, false), // IntlYen
        125 => (0x5B, true), // MetaLeft
        126 => (0x5C, true), // MetaRight
        127 => (0x5D, true), // ContextMenu
        183..=193 => (0x64 + (evdev - 183) as u16, false), // F13–F23
        194 => (0x76, false), // F24
        _ => return None,
    };
    Some(r)
}

/// macOS: virtueller Tastencode (`kVK_*`, Carbon `Events.h`), Zuordnung wie
/// in Chromium (`IntlBackslash` ↔ `kVK_ISO_Section`).
pub fn evdev_to_mac(evdev: i32) -> Option<u16> {
    let k = match evdev {
        1 => 0x35,  // Escape
        2 => 0x12,  // 1
        3 => 0x13,  // 2
        4 => 0x14,  // 3
        5 => 0x15,  // 4
        6 => 0x17,  // 5
        7 => 0x16,  // 6
        8 => 0x1A,  // 7
        9 => 0x1C,  // 8
        10 => 0x19, // 9
        11 => 0x1D, // 0
        12 => 0x1B, // Minus
        13 => 0x18, // Equal
        14 => 0x33, // Backspace
        15 => 0x30, // Tab
        16 => 0x0C, // Q
        17 => 0x0D, // W
        18 => 0x0E, // E
        19 => 0x0F, // R
        20 => 0x11, // T
        21 => 0x10, // Y
        22 => 0x20, // U
        23 => 0x22, // I
        24 => 0x1F, // O
        25 => 0x23, // P
        26 => 0x21, // BracketLeft
        27 => 0x1E, // BracketRight
        28 => 0x24, // Enter
        29 => 0x3B, // ControlLeft
        30 => 0x00, // A
        31 => 0x01, // S
        32 => 0x02, // D
        33 => 0x03, // F
        34 => 0x05, // G
        35 => 0x04, // H
        36 => 0x26, // J
        37 => 0x28, // K
        38 => 0x25, // L
        39 => 0x29, // Semicolon
        40 => 0x27, // Quote
        41 => 0x32, // Backquote
        42 => 0x38, // ShiftLeft
        43 => 0x2A, // Backslash
        44 => 0x06, // Z
        45 => 0x07, // X
        46 => 0x08, // C
        47 => 0x09, // V
        48 => 0x0B, // B
        49 => 0x2D, // N
        50 => 0x2E, // M
        51 => 0x2B, // Comma
        52 => 0x2F, // Period
        53 => 0x2C, // Slash
        54 => 0x3C, // ShiftRight
        55 => 0x43, // NumpadMultiply
        56 => 0x3A, // AltLeft (Option)
        57 => 0x31, // Space
        58 => 0x39, // CapsLock
        59 => 0x7A, // F1
        60 => 0x78, // F2
        61 => 0x63, // F3
        62 => 0x76, // F4
        63 => 0x60, // F5
        64 => 0x61, // F6
        65 => 0x62, // F7
        66 => 0x64, // F8
        67 => 0x65, // F9
        68 => 0x6D, // F10
        69 => 0x47, // NumLock → Clear
        71 => 0x59, // Numpad7
        72 => 0x5B, // Numpad8
        73 => 0x5C, // Numpad9
        74 => 0x4E, // NumpadSubtract
        75 => 0x56, // Numpad4
        76 => 0x57, // Numpad5
        77 => 0x58, // Numpad6
        78 => 0x45, // NumpadAdd
        79 => 0x53, // Numpad1
        80 => 0x54, // Numpad2
        81 => 0x55, // Numpad3
        82 => 0x52, // Numpad0
        83 => 0x41, // NumpadDecimal
        86 => 0x0A, // IntlBackslash
        87 => 0x67, // F11
        88 => 0x6F, // F12
        89 => 0x5E, // IntlRo
        96 => 0x4C, // NumpadEnter
        97 => 0x3E, // ControlRight
        98 => 0x4B, // NumpadDivide
        100 => 0x3D, // AltRight
        102 => 0x73, // Home
        103 => 0x7E, // ArrowUp
        104 => 0x74, // PageUp
        105 => 0x7B, // ArrowLeft
        106 => 0x7C, // ArrowRight
        107 => 0x77, // End
        108 => 0x7D, // ArrowDown
        109 => 0x79, // PageDown
        110 => 0x72, // Insert → Help
        111 => 0x75, // Delete (vorwärts)
        113 => 0x4A, // AudioVolumeMute
        114 => 0x49, // AudioVolumeDown
        115 => 0x48, // AudioVolumeUp
        117 => 0x51, // NumpadEqual
        121 => 0x5F, // NumpadComma
        124 => 0x5D, // IntlYen
        125 => 0x37, // MetaLeft (Command)
        126 => 0x36, // MetaRight
        127 => 0x6E, // ContextMenu
        183 => 0x69, // F13
        184 => 0x6B, // F14
        185 => 0x71, // F15
        186 => 0x6A, // F16
        187 => 0x40, // F17
        188 => 0x4F, // F18
        189 => 0x50, // F19
        190 => 0x5A, // F20
        _ => return None,
    };
    Some(k)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_scancodes() {
        assert_eq!(evdev_to_win_scancode(30), Some((0x1E, false))); // A
        assert_eq!(evdev_to_win_scancode(103), Some((0x48, true))); // ↑
        assert_eq!(evdev_to_win_scancode(125), Some((0x5B, true))); // Win
        assert_eq!(evdev_to_win_scancode(86), Some((0x56, false))); // < >
        assert_eq!(evdev_to_win_scancode(119), None); // Pause
        // Jede bekannte Taste außer Pause hat einen Scancode.
        for code in ["KeyA", "Digit0", "F12", "Enter", "Delete", "MetaLeft", "AltRight", "F24"] {
            let e = code_to_evdev(code).unwrap();
            assert!(evdev_to_win_scancode(e).is_some(), "{code}");
        }
    }

    #[test]
    fn mac_keycodes() {
        assert_eq!(evdev_to_mac(30), Some(0x00)); // A
        assert_eq!(evdev_to_mac(44), Some(0x06)); // Z
        assert_eq!(evdev_to_mac(28), Some(0x24)); // Return
        assert_eq!(evdev_to_mac(125), Some(0x37)); // Command
        for c in 'A'..='Z' {
            assert!(evdev_to_mac(code_to_evdev(&format!("Key{c}")).unwrap()).is_some(), "Key{c}");
        }
        for f in 1..=20 {
            assert!(evdev_to_mac(code_to_evdev(&format!("F{f}")).unwrap()).is_some(), "F{f}");
        }
        // Keine zwei Tasten auf denselben Code.
        let mut seen = std::collections::HashMap::new();
        for e in 0..256 {
            if let Some(k) = evdev_to_mac(e) {
                assert!(seen.insert(k, e).is_none(), "Code {k:#x} doppelt (evdev {e})");
            }
        }
    }

    #[test]
    fn common_keys() {
        assert_eq!(code_to_evdev("KeyA"), Some(30));
        assert_eq!(code_to_evdev("Enter"), Some(28));
        assert_eq!(code_to_evdev("IntlBackslash"), Some(86));
        assert_eq!(code_to_evdev("AltRight"), Some(100));
        assert_eq!(code_to_evdev("Unidentified"), None);
    }

    #[test]
    fn letters_and_digits_are_complete() {
        for c in 'A'..='Z' {
            assert!(code_to_evdev(&format!("Key{c}")).is_some(), "Key{c}");
        }
        for d in 0..=9 {
            assert!(code_to_evdev(&format!("Digit{d}")).is_some(), "Digit{d}");
        }
        for f in 1..=24 {
            assert!(code_to_evdev(&format!("F{f}")).is_some(), "F{f}");
        }
    }
}
