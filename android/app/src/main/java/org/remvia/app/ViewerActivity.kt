package org.remvia.app

import android.app.Activity
import android.app.AlertDialog
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Color
import android.graphics.Matrix
import android.graphics.SurfaceTexture
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.GestureDetector
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.ScaleGestureDetector
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.PopupMenu
import android.widget.TextView
import org.json.JSONArray
import org.json.JSONObject
import kotlin.concurrent.thread
import kotlin.math.abs

/** Ein anderes Gerät ansehen und steuern. */
class ViewerActivity : Activity() {
    private lateinit var prefs: Prefs
    private var handle = 0L
    @Volatile private var running = true
    private var deviceId = ""
    private var hostname = ""

    private lateinit var root: FrameLayout
    private lateinit var video: TextureView
    private lateinit var status: TextView
    private lateinit var toolbar: LinearLayout
    private lateinit var keyboard: KeyInput

    private var videoW = 0
    private var videoH = 0
    private var authed = false
    private var control = false
    private var monitors = JSONArray()
    private var monitor = 0L
    private val chat = mutableListOf<String>()
    private var authDialog: AlertDialog? = null
    private var code = ""

    // Zoom und Verschiebung der Ansicht (zusätzlich zum Einpassen).
    private var zoom = 1f
    private var panX = 0f
    private var panY = 0f

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        deviceId = intent.getStringExtra("device_id") ?: ""
        hostname = intent.getStringExtra("name") ?: ""
        buildUi()

        val server = intent.getStringExtra("server") ?: prefs.server
        val isLan = server.startsWith("ws://") && server.count { it == ':' } >= 2 && prefs.token == null
        val params = JSONObject()
            .put("server", server)
            .put("device_id", deviceId)
            .put("relay", intent.getBooleanExtra("relay", false))
            .put("viewer_name", prefs.effectiveViewerName())
        if (!isLan) prefs.token?.let { params.put("token", it) }
        prefs.savedKey(deviceId)?.let { params.put("saved_key", it) }
        intent.getStringExtra("password")?.let { params.put("password", it) }
        handle = Native.viewerOpen(params.toString())

        thread(name = "remvia-viewer-poll") {
            while (running) {
                val m = Native.viewerPoll(handle, 500) ?: continue
                val ev = runCatching { JSONObject(m) }.getOrNull() ?: continue
                runOnUiThread { if (running) onEvent(ev) }
            }
        }
    }

    override fun onDestroy() {
        running = false
        authDialog?.dismiss()
        if (handle != 0L) Native.viewerClose(handle)
        handle = 0
        super.onDestroy()
    }

    // ---------------------------------------------------------------- Oberfläche

    private fun buildUi() {
        root = FrameLayout(this).apply { setBackgroundColor(getColor(R.color.viewer_bg)) }
        video = TextureView(this)
        root.addView(video, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        video.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(st: SurfaceTexture, w: Int, h: Int) {
                if (handle != 0L) Native.viewerSurface(handle, Surface(st))
                applyTransform()
            }
            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, w: Int, h: Int) = applyTransform()
            override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                if (handle != 0L) Native.viewerSurface(handle, null)
                return true
            }
            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
        }

        status = TextView(this).apply {
            setTextColor(getColor(R.color.viewer_muted))
            textSize = 15f
            typeface = inter(true)
            gravity = Gravity.CENTER
            text = "Verbinde …"
        }
        root.addView(status, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.CENTER))

        keyboard = KeyInput(this)
        root.addView(keyboard, FrameLayout.LayoutParams(1, 1))

        toolbar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            val p = dp(8)
            setPadding(p, p, p, p)
        }
        val scroll = HorizontalScrollView(this).apply {
            addView(toolbar)
            setBackgroundColor(getColor(R.color.viewer_bar))
            isHorizontalScrollBarEnabled = false
        }
        root.addView(scroll, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP))
        addTool("Tastatur") { showKeyboard() }
        addTool("Tasten") { specialKeys(it) }
        addTool("Bildschirm") { chooseMonitor(it) }
        addTool("Qualität") { chooseQuality(it) }
        addTool("Einfügen") { pasteClipboard() }
        addTool("Chat") { showChat() }
        addTool("1:1") { zoom = 1f; panX = 0f; panY = 0f; applyTransform() }
        addTool("Trennen", danger = true) { finish() }

        root.setOnTouchListener { _, e -> onTouch(e); true }
        setContentView(root)
        root.setOnApplyWindowInsetsListener { v, insets ->
            @Suppress("DEPRECATION")
            scroll.setPadding(0, insets.systemWindowInsetTop, 0, 0)
            insets
        }
    }

    private fun addTool(label: String, danger: Boolean = false, action: (View) -> Unit) {
        val b = TextView(this).apply {
            text = label
            textSize = 13.5f
            typeface = inter(true)
            setTextColor(if (danger) Color.WHITE else getColor(R.color.viewer_text))
            background = getDrawable(if (danger) R.drawable.viewer_tool_danger else R.drawable.viewer_tool)
            setPadding(dp(12), dp(7), dp(12), dp(7))
            isClickable = true
            isFocusable = true
            setOnClickListener { action(it) }
        }
        val lp = LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT)
        lp.marginEnd = dp(6)
        toolbar.addView(b, lp)
    }

    private fun dp(v: Int) = (v * resources.displayMetrics.density).toInt()

    /** Eingabefeld im Dialog mit Abstand zum Rand. */
    private fun padded(v: View): View = FrameLayout(this).apply {
        setPadding(dp(20), dp(4), dp(20), 0)
        addView(v)
    }

    private fun inter(semibold: Boolean): android.graphics.Typeface {
        val family = resources.getFont(R.font.inter)
        return if (Build.VERSION.SDK_INT >= 28) android.graphics.Typeface.create(family, if (semibold) 600 else 400, false)
        else android.graphics.Typeface.create(family, if (semibold) android.graphics.Typeface.BOLD else android.graphics.Typeface.NORMAL)
    }

    /** Bild eingepasst (Letterbox), dazu Zoom und Verschiebung. */
    private fun applyTransform() {
        val vw = video.width.toFloat()
        val vh = video.height.toFloat()
        if (vw <= 0 || vh <= 0 || videoW <= 0 || videoH <= 0) return
        val fit = minOf(vw / videoW, vh / videoH)
        val dw = videoW * fit * zoom
        val dh = videoH * fit * zoom
        // Verschiebung so begrenzen, dass das Bild den Rand nicht verlässt.
        panX = if (dw <= vw) 0f else panX.coerceIn(-(dw - vw) / 2, (dw - vw) / 2)
        panY = if (dh <= vh) 0f else panY.coerceIn(-(dh - vh) / 2, (dh - vh) / 2)
        val m = Matrix()
        // TextureView streckt den Puffer auf die View-Größe; erst zurückskalieren.
        m.setScale(dw / vw, dh / vh)
        m.postTranslate((vw - dw) / 2 + panX, (vh - dh) / 2 + panY)
        video.setTransform(m)
        video.invalidate()
    }

    /** View-Koordinaten → normierte Bildkoordinaten (oder null außerhalb). */
    private fun toImage(x: Float, y: Float): Pair<Float, Float>? {
        val vw = video.width.toFloat()
        val vh = video.height.toFloat()
        if (vw <= 0 || videoW <= 0) return null
        val fit = minOf(vw / videoW, vh / videoH)
        val dw = videoW * fit * zoom
        val dh = videoH * fit * zoom
        val left = (vw - dw) / 2 + panX
        val top = (vh - dh) / 2 + panY
        return ((x - left) / dw).coerceIn(0f, 1f) to ((y - top) / dh).coerceIn(0f, 1f)
    }

    // ---------------------------------------------------------------- Ereignisse der Sitzung

    private fun onEvent(ev: JSONObject) {
        when (ev.optString("t")) {
            "status" -> status.text = ev.optString("text")
            "started" -> hostname = ev.optString("hostname").ifBlank { hostname }
            "secure" -> code = ev.optString("code")
            "auth" -> onAuth(ev)
            "saved_key" -> prefs.saveKey(deviceId, JSONObject().put("salt", ev.optString("salt"))
                .put("iterations", ev.optInt("iterations")).put("key", ev.optString("key")))
            "video_size" -> {
                videoW = ev.optInt("width")
                videoH = ev.optInt("height")
                status.text = ""
                applyTransform()
            }
            "control" -> onControl(ev.getJSONObject("msg"))
            "closed" -> {
                authDialog?.dismiss()
                AlertDialog.Builder(this)
                    .setTitle("Verbindung beendet")
                    .setMessage(ev.optString("reason"))
                    .setPositiveButton("OK") { _, _ -> finish() }
                    .setOnCancelListener { finish() }
                    .show()
            }
        }
    }

    private fun onAuth(ev: JSONObject) {
        authDialog?.dismiss()
        authDialog = null
        when (ev.optString("state")) {
            "done" -> {
                authed = true
                status.text = "Warte auf Bild …"
                prefs.addRecent(deviceId, hostname)
            }
            "checking" -> status.text = "Anmeldung wird geprüft …"
            "confirming" -> {
                status.text = "Warte auf Bestätigung am Gerät …"
                authDialog = AlertDialog.Builder(this)
                    .setTitle("Bestätigung am Gerät")
                    .setMessage("Der Benutzer am Gerät muss den Zugriff zulassen.\n\nSicherheitscode: $code")
                    .setNegativeButton("Abbrechen") { _, _ -> finish() }
                    .apply { if (ev.optBoolean("password")) setPositiveButton("Kennwort eingeben") { _, _ -> askPassword(null) } }
                    .setCancelable(false)
                    .show()
            }
            "password" -> askPassword(ev.optString("message").takeIf { !ev.isNull("message") }, ev.optBoolean("confirm"))
        }
    }

    private fun askPassword(message: String?, canConfirm: Boolean = false) {
        val input = EditText(this).apply {
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
            typeface = inter(false) // Passwortfelder nehmen sonst Monospace
            hint = "Kennwort"
        }
        val msg = buildString {
            message?.let { append(it).append("\n\n") }
            append("Dauerhaftes oder Einmal-Kennwort des Geräts.")
            if (code.isNotEmpty()) append("\nSicherheitscode: $code")
        }
        authDialog = AlertDialog.Builder(this)
            .setTitle("Anmeldung an ${hostname.ifBlank { formatId(deviceId) }}")
            .setMessage(msg)
            .setView(padded(input))
            .setPositiveButton("Anmelden") { _, _ -> send(JSONObject().put("t", "password").put("password", input.text.toString())) }
            .setNegativeButton("Abbrechen") { _, _ -> finish() }
            .apply { if (canConfirm) setNeutralButton("Am Gerät bestätigen") { _, _ -> send(JSONObject().put("t", "confirm")) } }
            .setCancelable(false)
            .show()
    }

    private fun onControl(msg: JSONObject) {
        when (msg.optString("type")) {
            "session_info" -> {
                monitors = msg.optJSONArray("monitors") ?: JSONArray()
                monitor = msg.optLong("monitor")
                control = msg.optBoolean("control")
            }
            "monitor_changed" -> monitor = msg.optLong("index")
            "chat" -> {
                chat += "${hostname.ifBlank { "Gerät" }}: ${msg.optString("text")}"
                showChat()
            }
            "clipboard" -> {
                val cm = getSystemService(ClipboardManager::class.java)
                cm.setPrimaryClip(android.content.ClipData.newPlainText("Remvia", msg.optString("text")))
            }
            "session_ended" -> status.text = msg.optString("reason")
            "error" -> android.widget.Toast.makeText(this, msg.optString("message"), android.widget.Toast.LENGTH_LONG).show()
        }
    }

    // ---------------------------------------------------------------- Senden

    private fun send(m: JSONObject) {
        if (handle != 0L) Native.viewerSend(handle, m.toString())
    }

    private fun ctrl(msg: JSONObject) = send(JSONObject().put("t", "control").put("msg", msg))

    private fun input(ev: JSONObject) {
        if (authed && control) send(JSONObject().put("t", "input").put("ev", ev))
    }

    private fun move(p: Pair<Float, Float>) = input(JSONObject().put("type", "mouse_move").put("x", p.first.toDouble()).put("y", p.second.toDouble()))

    private fun button(b: String, down: Boolean) = input(JSONObject().put("type", "mouse_button").put("button", b).put("down", down))

    private fun click(p: Pair<Float, Float>, b: String = "left", times: Int = 1) {
        move(p)
        repeat(times) { button(b, true); button(b, false) }
    }

    private fun key(code: String, down: Boolean) = input(JSONObject().put("type", "key").put("code", code).put("down", down))

    private fun combo(vararg codes: String) {
        codes.forEach { key(it, true) }
        codes.reversed().forEach { key(it, false) }
    }

    private fun text(t: String) = input(JSONObject().put("type", "text").put("text", t))

    // ---------------------------------------------------------------- Touch

    private var dragging = false
    private var twoFinger = false
    private var lastTwo = 0f to 0f

    private val gestures by lazy { GestureDetector(this, object : GestureDetector.SimpleOnGestureListener() {
        override fun onSingleTapConfirmed(e: MotionEvent): Boolean {
            toImage(e.x, e.y)?.let { click(it) }
            return true
        }
        override fun onDoubleTap(e: MotionEvent): Boolean {
            toImage(e.x, e.y)?.let { click(it, times = 2) }
            return true
        }
        override fun onLongPress(e: MotionEvent) {
            if (twoFinger) return
            toImage(e.x, e.y)?.let { click(it, "right") }
        }
        override fun onScroll(e1: MotionEvent?, e2: MotionEvent, dx: Float, dy: Float): Boolean {
            if (e2.pointerCount > 1 || twoFinger) return false
            val p = toImage(e2.x, e2.y) ?: return true
            if (!dragging) {
                // Ziehen mit gedrückter linker Taste ab dem Startpunkt.
                dragging = true
                e1?.let { s -> toImage(s.x, s.y)?.let { move(it) } }
                button("left", true)
            }
            move(p)
            return true
        }
    }) }

    private val scaler by lazy { ScaleGestureDetector(this, object : ScaleGestureDetector.SimpleOnScaleGestureListener() {
        override fun onScale(d: ScaleGestureDetector): Boolean {
            zoom = (zoom * d.scaleFactor).coerceIn(1f, 6f)
            applyTransform()
            return true
        }
    }) }

    private fun onTouch(e: MotionEvent) {
        scaler.onTouchEvent(e)
        when (e.actionMasked) {
            MotionEvent.ACTION_POINTER_DOWN -> {
                twoFinger = true
                if (dragging) { button("left", false); dragging = false }
                lastTwo = avg(e)
            }
            MotionEvent.ACTION_MOVE -> if (twoFinger && e.pointerCount >= 2 && !scaler.isInProgress) {
                val now = avg(e)
                val dx = now.first - lastTwo.first
                val dy = now.second - lastTwo.second
                lastTwo = now
                if (zoom > 1.01f) {
                    // Vergrößert: Ansicht verschieben.
                    panX += dx; panY += dy
                    applyTransform()
                } else if (abs(dy) > 0.5f || abs(dx) > 0.5f) {
                    // Zwei Finger: Mausrad (Finger nach oben = nach unten scrollen).
                    input(JSONObject().put("type", "wheel").put("dx", (-dx * 4).toDouble()).put("dy", (-dy * 4).toDouble()))
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                if (dragging) {
                    toImage(e.x, e.y)?.let { move(it) }
                    button("left", false)
                    dragging = false
                }
                twoFinger = false
            }
        }
        if (!twoFinger || e.actionMasked == MotionEvent.ACTION_DOWN) gestures.onTouchEvent(e)
    }

    private fun avg(e: MotionEvent): Pair<Float, Float> {
        var x = 0f
        var y = 0f
        for (i in 0 until e.pointerCount) { x += e.getX(i); y += e.getY(i) }
        return x / e.pointerCount to y / e.pointerCount
    }

    // ---------------------------------------------------------------- Werkzeuge

    private fun showKeyboard() {
        keyboard.requestFocus()
        getSystemService(InputMethodManager::class.java).showSoftInput(keyboard, InputMethodManager.SHOW_FORCED)
    }

    private fun specialKeys(anchor: View) {
        val items = linkedMapOf(
            "Strg+Alt+Entf" to arrayOf("ControlLeft", "AltLeft", "Delete"),
            "Windows/Super" to arrayOf("MetaLeft"),
            "Alt+Tab" to arrayOf("AltLeft", "Tab"),
            "Esc" to arrayOf("Escape"),
            "Tab" to arrayOf("Tab"),
            "Enter" to arrayOf("Enter"),
            "Strg+C" to arrayOf("ControlLeft", "KeyC"),
            "Strg+V" to arrayOf("ControlLeft", "KeyV"),
            "Strg+Z" to arrayOf("ControlLeft", "KeyZ"),
            "Alt+F4" to arrayOf("AltLeft", "F4"),
            "Pfeil links" to arrayOf("ArrowLeft"),
            "Pfeil rechts" to arrayOf("ArrowRight"),
            "Pfeil hoch" to arrayOf("ArrowUp"),
            "Pfeil runter" to arrayOf("ArrowDown"),
            "Entf" to arrayOf("Delete"),
            "F5" to arrayOf("F5"),
        )
        val menu = PopupMenu(this, anchor)
        items.keys.forEachIndexed { i, k -> menu.menu.add(0, i, i, k) }
        menu.setOnMenuItemClickListener { item -> combo(*items.values.elementAt(item.itemId)); true }
        menu.show()
    }

    private fun chooseMonitor(anchor: View) {
        val menu = PopupMenu(this, anchor)
        for (i in 0 until monitors.length()) {
            val m = monitors.getJSONObject(i)
            val label = "${m.optString("name")} (${m.optInt("width")}×${m.optInt("height")})"
            menu.menu.add(0, i, i, if (m.optLong("index") == monitor) "✓ $label" else label)
        }
        if (monitors.length() > 1) menu.menu.add(0, 1000, 1000, "Alle Bildschirme")
        menu.setOnMenuItemClickListener { item ->
            val index = if (item.itemId == 1000) 4294967295L else monitors.getJSONObject(item.itemId).optLong("index")
            ctrl(JSONObject().put("type", "select_monitor").put("index", index))
            true
        }
        menu.show()
    }

    private fun chooseQuality(anchor: View) {
        val levels = listOf(Triple("Hoch (30 fps)", 30, 6000), Triple("Normal (20 fps)", 20, 3000), Triple("Sparsam (10 fps)", 10, 1000), Triple("Minimal (5 fps)", 5, 400))
        val menu = PopupMenu(this, anchor)
        levels.forEachIndexed { i, l -> menu.menu.add(0, i, i, l.first) }
        menu.setOnMenuItemClickListener { item ->
            val l = levels[item.itemId]
            ctrl(JSONObject().put("type", "set_quality").put("fps", l.second).put("bitrate_kbps", l.third))
            true
        }
        menu.show()
    }

    private fun pasteClipboard() {
        val cm = getSystemService(ClipboardManager::class.java)
        val t = cm.primaryClip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)?.toString()
        if (t.isNullOrEmpty()) {
            android.widget.Toast.makeText(this, "Zwischenablage ist leer", android.widget.Toast.LENGTH_SHORT).show()
            return
        }
        // Als Text tippen: funktioniert auch in Feldern, die kein Einfügen erlauben.
        ctrl(JSONObject().put("type", "type_text").put("text", t))
    }

    private fun showChat() {
        val input = EditText(this).apply { hint = "Nachricht"; setSingleLine(); typeface = inter(false) }
        AlertDialog.Builder(this)
            .setTitle("Chat mit ${hostname.ifBlank { "dem Gerät" }}")
            .setMessage(chat.takeLast(15).joinToString("\n").ifEmpty { "Noch keine Nachrichten." })
            .setView(padded(input))
            .setPositiveButton("Senden") { _, _ ->
                val t = input.text.toString().trim()
                if (t.isNotEmpty()) {
                    chat += "Sie: $t"
                    ctrl(JSONObject().put("type", "chat").put("text", t))
                }
            }
            .setNegativeButton("Schließen", null)
            .show()
    }

    // ---------------------------------------------------------------- Tastatur

    /** Unsichtbare View, die Eingaben der Bildschirmtastatur annimmt. */
    inner class KeyInput(ctx: Context) : View(ctx) {
        init {
            isFocusable = true
            isFocusableInTouchMode = true
        }

        override fun onCheckIsTextEditor() = true

        override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection {
            outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_EXTRACT_UI or EditorInfo.IME_FLAG_NO_FULLSCREEN
            return object : BaseInputConnection(this, false) {
                override fun commitText(t: CharSequence, newCursorPosition: Int): Boolean {
                    val s = t.toString()
                    if (s == "\n") combo("Enter") else if (s.isNotEmpty()) text(s)
                    return true
                }
                override fun deleteSurroundingText(before: Int, after: Int): Boolean {
                    repeat(before.coerceAtMost(50)) { combo("Backspace") }
                    repeat(after.coerceAtMost(50)) { combo("Delete") }
                    return true
                }
                override fun sendKeyEvent(event: KeyEvent): Boolean {
                    if (event.action != KeyEvent.ACTION_DOWN) return true
                    when (event.keyCode) {
                        KeyEvent.KEYCODE_DEL -> combo("Backspace")
                        KeyEvent.KEYCODE_FORWARD_DEL -> combo("Delete")
                        KeyEvent.KEYCODE_ENTER -> combo("Enter")
                        KeyEvent.KEYCODE_TAB -> combo("Tab")
                        else -> event.unicodeChar.takeIf { it != 0 }?.let { text(it.toChar().toString()) }
                    }
                    return true
                }
                override fun performEditorAction(actionCode: Int): Boolean {
                    combo("Enter")
                    return true
                }
            }
        }
    }

    /** Hardware-Tastatur (z. B. Bluetooth): Tasten direkt weitergeben. */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.keyCode == KeyEvent.KEYCODE_BACK) return super.dispatchKeyEvent(event)
        if (!authed || event.device?.isVirtual == true) return super.dispatchKeyEvent(event)
        val code = KeyCodes.toCode(event.keyCode) ?: return super.dispatchKeyEvent(event)
        when (event.action) {
            KeyEvent.ACTION_DOWN -> if (event.repeatCount == 0) key(code, true)
            KeyEvent.ACTION_UP -> key(code, false)
        }
        return true
    }
}
