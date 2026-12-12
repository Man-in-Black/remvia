package org.remvia.app

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.util.Log
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.update
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/**
 * Agent-Seite: Dieses Gerät lässt sich fernwarten. Der Agent läuft in Rust
 * (libremvia.so); hier werden seine Nachrichten abgeholt und auf App,
 * Benachrichtigungen, Bildschirmfreigabe und Bedienungshilfe verteilt.
 */
object AgentBridge {
    private const val TAG = "remvia"

    data class Home(
        val deviceId: String = "",
        val otp: String? = null,
        val online: Boolean = false,
        val config: JSONObject? = null,
        val result: Pair<Boolean, String>? = null,
    )

    data class Session(val id: Long, val viewer: String, val chat: List<Pair<Boolean, String>> = emptyList())

    data class Confirm(val id: Long, val viewer: String, val code: String, val deadline: Long)

    private val _home = MutableStateFlow(Home())
    val home: StateFlow<Home> = _home
    private val _sessions = MutableStateFlow<List<Session>>(emptyList())
    val sessions: StateFlow<List<Session>> = _sessions
    private val _confirms = MutableStateFlow<List<Confirm>>(emptyList())
    val confirms: StateFlow<List<Confirm>> = _confirms

    private var homeId: Long? = null
    private lateinit var app: Context
    private val main = Handler(Looper.getMainLooper())
    @Volatile private var started = false

    fun start(context: Context) {
        if (started) return
        started = true
        app = context.applicationContext
        val opts = JSONObject()
            .put("config_dir", File(app.filesDir, "remvia").absolutePath)
            .put("upload_dir", uploadDir(app).absolutePath)
            .put("home_dir", homeDir(app).absolutePath)
            .put("device_name", deviceName(app))
        Native.agentStart(opts.toString())
        Thread({
            while (true) {
                val msg = Native.agentPoll(1000) ?: continue
                try {
                    handle(JSONObject(msg))
                } catch (e: Exception) {
                    Log.w(TAG, "Nachricht des Agents fehlerhaft", e)
                }
            }
        }, "remvia-agent-poll").apply { isDaemon = true }.start()
    }

    /** Mit „Zugriff auf alle Dateien“ der gemeinsame Speicher, sonst der App-Ordner. */
    fun hasAllFiles(): Boolean =
        Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && Environment.isExternalStorageManager()

    private fun homeDir(ctx: Context): File =
        if (hasAllFiles()) Environment.getExternalStorageDirectory() else (ctx.getExternalFilesDir(null) ?: ctx.filesDir)

    private fun uploadDir(ctx: Context): File =
        if (hasAllFiles()) File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Remvia")
        else File(ctx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: ctx.filesDir, "Remvia")

    private fun deviceName(ctx: Context): String =
        Settings.Global.getString(ctx.contentResolver, Settings.Global.DEVICE_NAME)
            ?: "${Build.MANUFACTURER} ${Build.MODEL}"

    // ---------------------------------------------------------------- Nachrichten des Agents

    private fun handle(m: JSONObject) {
        val id = m.optLong("id")
        when (m.optString("t")) {
            "open" -> {
                val args = m.getJSONArray("args")
                when (args.optString(0)) {
                    "home" -> {
                        homeId = id
                        _home.update { it.copy(deviceId = argValue(args, "--id") ?: it.deviceId) }
                    }
                    "session" -> {
                        val viewer = argValue(args, "--viewer") ?: "Techniker"
                        _sessions.update { it + Session(id, viewer) }
                        Notifications.session(app, id, viewer, null)
                    }
                }
            }
            "line" -> onLine(id, m.getJSONObject("line"))
            "close" -> {
                if (id == homeId) homeId = null
                _sessions.update { list -> list.filter { it.id != id } }
                _confirms.update { list -> list.filter { it.id != id } }
                Notifications.cancel(app, id)
            }
            "confirm" -> {
                val c = Confirm(id, m.optString("viewer"), m.optString("code"),
                    System.currentTimeMillis() + m.optLong("timeout", 60) * 1000)
                _confirms.update { it + c }
                Notifications.confirm(app, c)
            }
            "capture_start" -> {
                val svc = ShareService.instance
                if (svc == null) {
                    send(JSONObject().put("t", "capture_error").put("message",
                        "Die Bildschirmfreigabe ist auf dem Gerät nicht gestartet. Bitte in der Remvia-App „Freigabe starten“ wählen."))
                } else {
                    svc.startForwarding(m.optInt("fps", 20))
                }
            }
            "capture_stop" -> ShareService.instance?.stopForwarding()
            "input" -> {
                val ev = m.getJSONObject("ev")
                main.post {
                    val svc = InputService.instance
                    if (svc == null) Log.d(TAG, "Eingabe verworfen: Bedienungshilfe nicht aktiv") else svc.handle(ev)
                }
            }
            "clipboard" -> {
                val text = m.optString("text")
                main.post {
                    val cm = app.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                    cm.setPrimaryClip(ClipData.newPlainText("Remvia", text))
                }
            }
        }
    }

    private fun argValue(args: JSONArray, name: String): String? {
        for (i in 0 until args.length() - 1) if (args.optString(i) == name) return args.optString(i + 1)
        return null
    }

    private fun onLine(id: Long, line: JSONObject) {
        if (id == homeId) {
            when (line.optString("type")) {
                "otp" -> _home.update { it.copy(otp = line.optString("password")) }
                "status" -> _home.update { it.copy(online = line.optBoolean("online")) }
                "config" -> _home.update { it.copy(config = line, deviceId = line.optString("device_id", it.deviceId)) }
                "result" -> _home.update { it.copy(result = line.optBoolean("ok") to line.optString("message")) }
            }
            return
        }
        if (line.optString("type") == "chat") {
            val text = line.optString("text")
            var viewer = ""
            _sessions.update { list ->
                list.map { if (it.id == id) it.copy(chat = it.chat + (false to text)).also { s -> viewer = s.viewer } else it }
            }
            Notifications.session(app, id, viewer, text)
        }
    }

    // ---------------------------------------------------------------- Befehle der App

    private fun send(m: JSONObject) = Native.agentSend(m.toString())

    /** Zeile an den Agent im Namen des Hauptfensters. */
    fun homeLine(line: JSONObject) {
        val id = homeId ?: return
        _home.update { it.copy(result = null) }
        send(JSONObject().put("t", "line").put("id", id).put("line", line))
    }

    fun newOtp() = homeLine(JSONObject().put("type", "new_otp"))

    fun setServer(url: String) = homeLine(JSONObject().put("type", "set_server").put("url", url))

    fun setPassword(password: String?) =
        homeLine(JSONObject().put("type", "set_password").put("password", password ?: JSONObject.NULL))

    fun setOption(name: String, value: Boolean) = homeLine(JSONObject().put("type", "set_options").put(name, value))

    fun claim(token: String) = homeLine(JSONObject().put("type", "claim").put("token", token))

    fun chat(sessionId: Long, text: String) {
        _sessions.update { list -> list.map { if (it.id == sessionId) it.copy(chat = it.chat + (true to text)) else it } }
        send(JSONObject().put("t", "line").put("id", sessionId).put("line", JSONObject().put("type", "chat").put("text", text)))
    }

    fun endSession(sessionId: Long) =
        send(JSONObject().put("t", "line").put("id", sessionId).put("line", JSONObject().put("type", "end")))

    fun answer(confirmId: Long, ok: Boolean) {
        _confirms.update { list -> list.filter { it.id != confirmId } }
        Notifications.cancel(app, confirmId)
        send(JSONObject().put("t", "confirm").put("id", confirmId).put("ok", ok))
    }
}
