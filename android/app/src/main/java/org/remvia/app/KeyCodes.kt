package org.remvia.app

import android.view.KeyEvent

/** Android-Tastencodes → Browser-Tastencodes (`KeyboardEvent.code`) für Hardware-Tastaturen. */
object KeyCodes {
    private val map: Map<Int, String> by lazy {
        val m = HashMap<Int, String>()
        for (i in 0..25) m[KeyEvent.KEYCODE_A + i] = "Key" + ('A' + i)
        for (i in 0..9) m[KeyEvent.KEYCODE_0 + i] = "Digit$i"
        for (i in 0..9) m[KeyEvent.KEYCODE_NUMPAD_0 + i] = "Numpad$i"
        for (i in 0..11) m[KeyEvent.KEYCODE_F1 + i] = "F${i + 1}"
        m += mapOf(
            KeyEvent.KEYCODE_ENTER to "Enter", KeyEvent.KEYCODE_ESCAPE to "Escape", KeyEvent.KEYCODE_DEL to "Backspace",
            KeyEvent.KEYCODE_FORWARD_DEL to "Delete", KeyEvent.KEYCODE_TAB to "Tab", KeyEvent.KEYCODE_SPACE to "Space",
            KeyEvent.KEYCODE_MINUS to "Minus", KeyEvent.KEYCODE_EQUALS to "Equal", KeyEvent.KEYCODE_LEFT_BRACKET to "BracketLeft",
            KeyEvent.KEYCODE_RIGHT_BRACKET to "BracketRight", KeyEvent.KEYCODE_BACKSLASH to "Backslash",
            KeyEvent.KEYCODE_SEMICOLON to "Semicolon", KeyEvent.KEYCODE_APOSTROPHE to "Quote", KeyEvent.KEYCODE_GRAVE to "Backquote",
            KeyEvent.KEYCODE_COMMA to "Comma", KeyEvent.KEYCODE_PERIOD to "Period", KeyEvent.KEYCODE_SLASH to "Slash",
            KeyEvent.KEYCODE_CAPS_LOCK to "CapsLock", KeyEvent.KEYCODE_SHIFT_LEFT to "ShiftLeft", KeyEvent.KEYCODE_SHIFT_RIGHT to "ShiftRight",
            KeyEvent.KEYCODE_CTRL_LEFT to "ControlLeft", KeyEvent.KEYCODE_CTRL_RIGHT to "ControlRight",
            KeyEvent.KEYCODE_ALT_LEFT to "AltLeft", KeyEvent.KEYCODE_ALT_RIGHT to "AltRight",
            KeyEvent.KEYCODE_META_LEFT to "MetaLeft", KeyEvent.KEYCODE_META_RIGHT to "MetaRight",
            KeyEvent.KEYCODE_DPAD_UP to "ArrowUp", KeyEvent.KEYCODE_DPAD_DOWN to "ArrowDown",
            KeyEvent.KEYCODE_DPAD_LEFT to "ArrowLeft", KeyEvent.KEYCODE_DPAD_RIGHT to "ArrowRight",
            KeyEvent.KEYCODE_MOVE_HOME to "Home", KeyEvent.KEYCODE_MOVE_END to "End",
            KeyEvent.KEYCODE_PAGE_UP to "PageUp", KeyEvent.KEYCODE_PAGE_DOWN to "PageDown", KeyEvent.KEYCODE_INSERT to "Insert",
            KeyEvent.KEYCODE_SYSRQ to "PrintScreen", KeyEvent.KEYCODE_SCROLL_LOCK to "ScrollLock", KeyEvent.KEYCODE_BREAK to "Pause",
            KeyEvent.KEYCODE_NUM_LOCK to "NumLock", KeyEvent.KEYCODE_NUMPAD_ENTER to "NumpadEnter",
            KeyEvent.KEYCODE_NUMPAD_ADD to "NumpadAdd", KeyEvent.KEYCODE_NUMPAD_SUBTRACT to "NumpadSubtract",
            KeyEvent.KEYCODE_NUMPAD_MULTIPLY to "NumpadMultiply", KeyEvent.KEYCODE_NUMPAD_DIVIDE to "NumpadDivide",
            KeyEvent.KEYCODE_NUMPAD_DOT to "NumpadDecimal", KeyEvent.KEYCODE_MENU to "ContextMenu",
        )
        m
    }

    fun toCode(keyCode: Int): String? = map[keyCode]
}
