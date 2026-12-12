package org.remvia.app

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.provider.Settings
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONObject
import kotlin.math.abs
import kotlin.math.hypot

/**
 * Führt Eingaben des Technikers aus (Bedienungshilfe). Android erlaubt
 * Apps keine echten Maus- und Tastaturereignisse; deshalb:
 * - Linke Maustaste → Tippen, Ziehen → Wischen, langes Drücken → langes Tippen
 * - Rechte Maustaste/Escape → „Zurück“, mittlere Taste/Windows-Taste → „Startbildschirm“
 * - Mausrad → Wischen
 * - Text und Buchstaben → in das fokussierte Eingabefeld
 */
class InputService : AccessibilityService() {
    companion object {
        @Volatile var instance: InputService? = null
            private set

        fun isEnabled(ctx: Context): Boolean {
            val list = Settings.Secure.getString(ctx.contentResolver, Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES) ?: return false
            return list.split(':').any { it.startsWith(ctx.packageName + "/") }
        }
    }

    private var pos = 0f to 0f
    private var down: Long? = null
    private val path = mutableListOf<Pair<Float, Float>>()
    private val pressed = mutableSetOf<String>()
    private var wheelAcc = 0f to 0f

    override fun onServiceConnected() {
        instance = this
    }

    override fun onDestroy() {
        instance = null
        super.onDestroy()
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}
    override fun onInterrupt() {}

    private fun screen(): Pair<Int, Int> {
        val wm = getSystemService(WindowManager::class.java)
        return if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm.maximumWindowMetrics.bounds
            b.width() to b.height()
        } else {
            val m = android.util.DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(m)
            m.widthPixels to m.heightPixels
        }
    }

    fun handle(ev: JSONObject) {
        when (ev.optString("type")) {
            "mouse_move" -> {
                val (w, h) = screen()
                pos = (ev.optDouble("x").toFloat().coerceIn(0f, 1f) * (w - 1)) to
                    (ev.optDouble("y").toFloat().coerceIn(0f, 1f) * (h - 1))
                if (down != null) path += pos
            }
            "mouse_button" -> button(ev.optString("button"), ev.optBoolean("down"))
            "wheel" -> wheel(ev.optDouble("dx").toFloat(), ev.optDouble("dy").toFloat())
            "key" -> key(ev.optString("code"), ev.optBoolean("down"))
            "text" -> typeText(ev.optString("text"))
        }
    }

    private fun button(b: String, isDown: Boolean) {
        when (b) {
            "left" -> if (isDown) {
                shadow = null
                down = SystemClock.uptimeMillis()
                path.clear()
                path += pos
            } else {
                val start = down ?: return
                down = null
                val duration = (SystemClock.uptimeMillis() - start).coerceIn(1, 10_000)
                gesture(path.toList().ifEmpty { listOf(pos) }, duration)
            }
            "right", "back" -> if (isDown) performGlobalAction(GLOBAL_ACTION_BACK)
            "middle" -> if (isDown) performGlobalAction(GLOBAL_ACTION_HOME)
            "forward" -> if (isDown) performGlobalAction(GLOBAL_ACTION_RECENTS)
        }
    }

    /** Tippen, langes Tippen oder Wischen entlang der Punkte. */
    private fun gesture(points: List<Pair<Float, Float>>, durationMs: Long) {
        val first = points.first()
        val moved = points.any { hypot(it.first - first.first, it.second - first.second) > 12f }
        val p = Path().apply { moveTo(first.first, first.second) }
        val duration = if (moved) {
            // Punkte ausdünnen, sonst wird der Pfad unnötig lang.
            points.drop(1).filterIndexed { i, _ -> i % 2 == 0 || i == points.size - 2 }.forEach { p.lineTo(it.first, it.second) }
            durationMs.coerceIn(50, 5_000)
        } else if (durationMs >= 500) {
            durationMs.coerceAtMost(3_000) // langes Tippen
        } else {
            1L
        }
        val stroke = GestureDescription.StrokeDescription(p, 0, duration)
        dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
    }

    private fun wheel(dx: Float, dy: Float) {
        wheelAcc = (wheelAcc.first + dx) to (wheelAcc.second + dy)
        val (ax, ay) = wheelAcc
        if (abs(ax) < 100f && abs(ay) < 100f) return
        wheelAcc = 0f to 0f
        val (w, h) = screen()
        // Mausrad nach unten = Inhalt nach oben = Finger wischt nach oben.
        val ddy = (-ay * 3f).coerceIn(-h / 3f, h / 3f)
        val ddx = (-ax * 3f).coerceIn(-w / 3f, w / 3f)
        val sx = pos.first.coerceIn(w * 0.1f, w * 0.9f)
        val sy = pos.second.coerceIn(h * 0.2f, h * 0.8f)
        val p = Path().apply {
            moveTo(sx, sy)
            lineTo((sx + ddx).coerceIn(0f, w - 1f), (sy + ddy).coerceIn(0f, h - 1f))
        }
        dispatchGesture(GestureDescription.Builder().addStroke(GestureDescription.StrokeDescription(p, 0, 150)).build(), null, null)
    }

    // ---------------------------------------------------------------- Tastatur

    private val shift get() = "ShiftLeft" in pressed || "ShiftRight" in pressed

    private fun key(code: String, isDown: Boolean) {
        if (isDown) pressed += code else pressed -= code
        if (!isDown) return
        val ctrl = "ControlLeft" in pressed || "ControlRight" in pressed
        when (code) {
            "Escape", "BrowserBack" -> performGlobalAction(GLOBAL_ACTION_BACK)
            "MetaLeft", "MetaRight", "BrowserHome" -> performGlobalAction(GLOBAL_ACTION_HOME)
            "Backspace" -> editFocused { t, s, e -> if (s != e) t.removeRange(s, e) to s else if (s > 0) t.removeRange(s - 1, s) to s - 1 else t to s }
            "Delete" -> editFocused { t, s, e -> if (s != e) t.removeRange(s, e) to s else if (s < t.length) t.removeRange(s, s + 1) to s else t to s }
            "Enter", "NumpadEnter" -> enter()
            "ArrowLeft" -> moveCursor(-1)
            "ArrowRight" -> moveCursor(1)
            "Home" -> moveCursor(Int.MIN_VALUE)
            "End" -> moveCursor(Int.MAX_VALUE)
            else -> {
                if (ctrl) {
                    when (code) {
                        "KeyA" -> selectAll()
                        "KeyC" -> focused()?.performAction(AccessibilityNodeInfo.ACTION_COPY)
                        "KeyX" -> focused()?.performAction(AccessibilityNodeInfo.ACTION_CUT)
                        "KeyV" -> focused()?.performAction(AccessibilityNodeInfo.ACTION_PASTE)
                    }
                    return
                }
                charFor(code, shift)?.let { typeText(it.toString()) }
            }
        }
    }

    /** US-Belegung als Rückfall, falls der Viewer Tastencodes statt Text schickt. */
    private fun charFor(code: String, shift: Boolean): Char? {
        if (code.startsWith("Key") && code.length == 4) return if (shift) code[3] else code[3].lowercaseChar()
        if (code.startsWith("Digit") && code.length == 6) {
            val d = code[5]
            return if (shift) ")!@#$%^&*("[d - '0'] else d
        }
        if (code.startsWith("Numpad") && code.length == 7 && code[6].isDigit()) return code[6]
        val pair = mapOf(
            "Space" to (' ' to ' '), "Minus" to ('-' to '_'), "Equal" to ('=' to '+'),
            "BracketLeft" to ('[' to '{'), "BracketRight" to (']' to '}'), "Backslash" to ('\\' to '|'),
            "Semicolon" to (';' to ':'), "Quote" to ('\'' to '"'), "Backquote" to ('`' to '~'),
            "Comma" to (',' to '<'), "Period" to ('.' to '>'), "Slash" to ('/' to '?'),
            "NumpadAdd" to ('+' to '+'), "NumpadSubtract" to ('-' to '-'), "NumpadMultiply" to ('*' to '*'),
            "NumpadDivide" to ('/' to '/'), "NumpadDecimal" to (',' to ','), "Tab" to ('\t' to '\t'),
        )[code] ?: return null
        return if (shift) pair.second else pair.first
    }

    /** Fokussiertes Eingabefeld. `findFocus` liefert bei manchen Apps (z. B.
     *  Jetpack Compose) nur die Host-View – dann im Baum suchen. */
    private fun focused(): AccessibilityNodeInfo? {
        val root = rootInActiveWindow ?: return null
        val f = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
        if (f != null && f.isEditable) return f
        val queue = ArrayDeque<AccessibilityNodeInfo>().apply { add(root) }
        var visited = 0
        while (queue.isNotEmpty() && visited++ < 2000) {
            val n = queue.removeFirst()
            if (n.isEditable && n.isFocused) return n
            for (i in 0 until n.childCount) n.getChild(i)?.let { queue.add(it) }
        }
        return f
    }

    private fun currentText(n: AccessibilityNodeInfo): String {
        val t = n.text?.toString() ?: ""
        // Platzhaltertext zählt nicht als Inhalt.
        return if (Build.VERSION.SDK_INT >= 26 && n.hintText != null && t == n.hintText.toString()) "" else t
    }

    private fun setText(n: AccessibilityNodeInfo, text: String, cursor: Int) {
        val args = Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text) }
        n.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
        val c = cursor.coerceIn(0, text.length)
        val sel = Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, c)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, c)
        }
        n.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel)
    }

    /** Zuletzt gesetzter Text je Feld: Apps übernehmen ACTION_SET_TEXT
     *  asynchron, schnell folgende Tasten würden sonst veralteten Text lesen. */
    private data class Shadow(val key: String, val text: String, val cursor: Int, val time: Long)
    private var shadow: Shadow? = null

    private fun nodeKey(n: AccessibilityNodeInfo): String {
        val r = android.graphics.Rect()
        n.getBoundsInScreen(r)
        return "${n.windowId}|${n.viewIdResourceName}|$r"
    }

    /** Text im fokussierten Feld ändern: (Text, Anfang, Ende der Auswahl) → (neuer Text, Cursor). */
    private fun editFocused(f: (String, Int, Int) -> Pair<String, Int>) {
        val n = focused() ?: return
        if (!n.isEditable) return
        val key = nodeKey(n)
        val now = SystemClock.uptimeMillis()
        val sh = shadow?.takeIf { it.key == key && now - it.time < 1500 }
        val t: String
        var s: Int
        var e: Int
        if (sh != null) {
            t = sh.text
            s = sh.cursor
            e = sh.cursor
        } else {
            t = currentText(n)
            s = n.textSelectionStart.takeIf { it >= 0 } ?: t.length
            e = n.textSelectionEnd.takeIf { it >= 0 } ?: t.length
            if (s > e) s = e.also { e = s }
        }
        val (nt, c) = f(t, s.coerceIn(0, t.length), e.coerceIn(0, t.length))
        setText(n, nt, c)
        shadow = Shadow(key, nt, c.coerceIn(0, nt.length), now)
    }

    private fun typeText(text: String) {
        if (text.isEmpty()) return
        val clean = text.replace("\r\n", "\n")
        if (clean == "\n") return enter()
        editFocused { t, s, e -> (t.substring(0, s) + clean + t.substring(e)) to s + clean.length }
    }

    private fun enter() {
        val n = focused()
        if (n != null && Build.VERSION.SDK_INT >= 30) {
            n.performAction(AccessibilityNodeInfo.AccessibilityAction.ACTION_IME_ENTER.id)
        }
    }

    private fun moveCursor(delta: Int) {
        shadow = null
        val n = focused() ?: return
        val len = currentText(n).length
        val cur = n.textSelectionEnd.takeIf { it >= 0 } ?: len
        val c = when (delta) {
            Int.MIN_VALUE -> 0
            Int.MAX_VALUE -> len
            else -> (cur + delta).coerceIn(0, len)
        }
        val sel = Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, c)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, c)
        }
        n.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel)
    }

    private fun selectAll() {
        shadow = null
        val n = focused() ?: return
        val sel = Bundle().apply {
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_START_INT, 0)
            putInt(AccessibilityNodeInfo.ACTION_ARGUMENT_SELECTION_END_INT, currentText(n).length)
        }
        n.performAction(AccessibilityNodeInfo.ACTION_SET_SELECTION, sel)
    }
}
