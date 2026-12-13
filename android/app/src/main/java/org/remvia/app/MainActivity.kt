package org.remvia.app

import android.Manifest
import android.content.Intent
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import org.json.JSONObject
import kotlin.concurrent.thread

class MainActivity : ComponentActivity() {
    private lateinit var prefs: Prefs

    private val projection = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { r ->
        val data = r.data
        if (r.resultCode == RESULT_OK && data != null) ShareService.start(this, r.resultCode, data)
    }
    private val notifyPermission = registerForActivityResult(ActivityResultContracts.RequestPermission()) {}

    override fun onCreate(savedInstanceState: Bundle?) {
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        if (Build.VERSION.SDK_INT >= 33) notifyPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        setContent {
            RemviaTheme { App() }
        }
    }

    fun startShare() {
        val mpm = getSystemService(MediaProjectionManager::class.java)
        projection.launch(mpm.createScreenCaptureIntent())
    }

    fun stopShare() = stopService(Intent(this, ShareService::class.java))

    fun openViewer(deviceId: String, password: String?, server: String? = null, name: String = "") {
        val i = Intent(this, ViewerActivity::class.java)
            .putExtra("device_id", deviceId.filter { it.isDigit() })
            .putExtra("server", server ?: prefs.server)
            .putExtra("password", password)
            .putExtra("relay", prefs.alwaysRelay)
            .putExtra("name", name)
        startActivity(i)
    }

    @Composable
    private fun App() {
        var tab by rememberSaveable { mutableIntStateOf(0) }
        val confirms by AgentBridge.confirms.collectAsStateWithLifecycle()
        val home by AgentBridge.home.collectAsStateWithLifecycle()
        Scaffold(
            containerColor = pal.bg,
            topBar = {
                Row(
                    Modifier.fillMaxWidth().background(pal.bg).statusBarsPadding().padding(horizontal = 16.dp, vertical = 12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    Logo(30.dp)
                    Text("Remvia", fontSize = 20.sp, fontWeight = FontWeight.SemiBold, modifier = Modifier.weight(1f))
                    if (home.online) Pill("Bereit", pal.success) else Pill("Offline", pal.danger)
                }
            },
            bottomBar = {
                Column {
                    Divider()
                    NavigationBar(containerColor = pal.surface, tonalElevation = 0.dp) {
                        val colors = NavigationBarItemDefaults.colors(
                            selectedIconColor = pal.accent, selectedTextColor = pal.text, indicatorColor = pal.accent.copy(alpha = 0.16f),
                            unselectedIconColor = pal.muted, unselectedTextColor = pal.muted,
                        )
                        NavigationBarItem(tab == 0, { tab = 0 }, { Icon(Icons.Default.Home, null) }, label = { Text("Dieses Gerät") }, colors = colors)
                        NavigationBarItem(tab == 1, { tab = 1 }, { Icon(Icons.Default.PlayArrow, null) }, label = { Text("Verbinden") }, colors = colors)
                        NavigationBarItem(tab == 2, { tab = 2 }, { Icon(Icons.Default.Settings, null) }, label = { Text("Einstellungen") }, colors = colors)
                    }
                }
            },
        ) { pad ->
            Box(Modifier.padding(pad).fillMaxSize()) {
                when (tab) {
                    0 -> DeviceTab()
                    1 -> ConnectTab()
                    else -> SettingsTab()
                }
            }
        }
        confirms.firstOrNull()?.let { c -> ConfirmDialog(c) }
    }

    @Composable
    private fun ConfirmDialog(c: AgentBridge.Confirm) {
        AlertDialog(
            onDismissRequest = {},
            containerColor = pal.surface,
            shape = RoundedCornerShape(16.dp),
            icon = { Logo(40.dp) },
            title = { Text("Fernwartungs-Anfrage", fontWeight = FontWeight.SemiBold) },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("${c.viewer} möchte diesen Bildschirm sehen und steuern.", color = pal.muted)
                    Column(
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp)).background(pal.subtle).padding(12.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                    ) {
                        Section("Sicherheitscode")
                        Digits(c.code, size = 30)
                    }
                    Hint("Lassen Sie den Zugriff nur zu, wenn der Techniker Ihnen denselben Code nennt.")
                }
            },
            confirmButton = { PrimaryButton("Zulassen", wide = false) { AgentBridge.answer(c.id, true) } },
            dismissButton = { SoftButton("Ablehnen", Modifier.heightIn(min = 44.dp)) { AgentBridge.answer(c.id, false) } },
        )
    }

    // ---------------------------------------------------------------- Dieses Gerät

    @Composable
    private fun DeviceTab() {
        val home by AgentBridge.home.collectAsStateWithLifecycle()
        val sharing by ShareService.running.collectAsStateWithLifecycle()
        val sessions by AgentBridge.sessions.collectAsStateWithLifecycle()
        var inputOn by remember { mutableStateOf(InputService.isEnabled(this)) }
        LifecycleEventEffect(Lifecycle.Event.ON_RESUME) { inputOn = InputService.isEnabled(this@MainActivity) }

        Column(Modifier.verticalScroll(rememberScrollState()).padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            sessions.forEach { s -> SessionCard(s) }
            Hint("Nennen Sie diese Daten Ihrem Techniker.")
            RCard {
                Section("Ihre ID")
                Digits(formatId(home.deviceId).ifEmpty { "…" }, size = 30)
                Divider()
                Section("Einmal-Kennwort")
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Digits(home.otp ?: "······", Modifier.weight(1f), size = 30)
                    SoftButton("Neu") { AgentBridge.newOtp() }
                }
                Hint("Gilt für eine Sitzung und wird danach automatisch erneuert.")
            }
            RCard {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Bildschirmfreigabe", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, modifier = Modifier.weight(1f))
                    if (sharing) Pill("Aktiv", pal.success) else Pill("Aus", pal.faint)
                }
                Hint(if (sharing) "Techniker können nach Ihrer Zustimmung (oder mit Kennwort) zusehen."
                    else "Ohne Freigabe sieht ein Techniker kein Bild.")
                if (sharing) SoftButton("Freigabe beenden", Modifier.fillMaxWidth(), danger = true) { stopShare() }
                else PrimaryButton("Freigabe starten") { startShare() }
                Divider()
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Fernsteuerung", fontWeight = FontWeight.SemiBold, fontSize = 16.sp, modifier = Modifier.weight(1f))
                    if (inputOn) Pill("Aktiv", pal.success) else Pill("Aus", pal.faint)
                }
                Hint(if (inputOn) "Tippen, Wischen und Texteingabe sind möglich."
                    else "Für Eingaben die Bedienungshilfe „Remvia Fernsteuerung“ aktivieren.")
                if (!inputOn) SoftButton("Bedienungshilfe öffnen", Modifier.fillMaxWidth()) {
                    startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
                }
            }
            home.config?.let { c ->
                RCard {
                    Section("So kann zugegriffen werden")
                    CheckLine(true, "Mit dem Einmal-Kennwort")
                    CheckLine(c.optBoolean("password_set"), "Mit dem dauerhaften Kennwort")
                    CheckLine(c.optBoolean("confirm"), "Nach Ihrer Bestätigung am Gerät")
                }
            }
        }
    }

    @Composable
    private fun SessionCard(s: AgentBridge.Session) {
        var msg by remember { mutableStateOf("") }
        RCard {
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                Pill("Live", pal.danger)
                Column(Modifier.weight(1f)) {
                    Text("Fernwartung aktiv", fontWeight = FontWeight.SemiBold)
                    Hint(s.viewer)
                }
                SoftButton("Beenden", danger = true) { AgentBridge.endSession(s.id) }
            }
            if (s.chat.isNotEmpty()) Divider()
            s.chat.takeLast(8).forEach { (mine, text) -> Bubble(mine, if (mine) "Sie" else s.viewer, text) }
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                OutlinedTextField(msg, { msg = it }, Modifier.weight(1f), placeholder = { Text("Nachricht an den Techniker …") },
                    singleLine = true, shape = RoundedCornerShape(10.dp))
                PrimaryButton("Senden", wide = false) { if (msg.isNotBlank()) { AgentBridge.chat(s.id, msg.trim()); msg = "" } }
            }
        }
    }

    // ---------------------------------------------------------------- Verbinden

    data class Found(val id: String, val name: String, val server: String, val online: Boolean = true)

    @Composable
    private fun ConnectTab() {
        var id by rememberSaveable { mutableStateOf("") }
        var pw by rememberSaveable { mutableStateOf("") }
        var relay by remember { mutableStateOf(prefs.alwaysRelay) }
        var lan by remember { mutableStateOf<List<Found>?>(null) }
        var searching by remember { mutableStateOf(false) }
        var book by remember { mutableStateOf<List<Found>?>(null) }
        var bookError by remember { mutableStateOf<String?>(null) }
        val recent = remember { prefs.recent }

        fun loadBook() {
            val token = prefs.token ?: return
            val base = Api.httpBase(prefs.server)
            thread {
                try {
                    val r = Api.request("GET", "$base/api/book", token)
                    val list = mutableListOf<Found>()
                    val entries = r.optJSONArray("entries")
                    for (i in 0 until (entries?.length() ?: 0)) {
                        val e = entries!!.getJSONObject(i)
                        list += Found(e.optString("device_id"), e.optString("alias").ifBlank { e.optString("hostname") }, prefs.server, e.optBoolean("online"))
                    }
                    val owned = r.optJSONArray("owned")
                    for (i in 0 until (owned?.length() ?: 0)) {
                        val o = owned!!.getJSONObject(i)
                        val d = o.getJSONObject("device")
                        if (list.none { it.id == d.optString("device_id") })
                            list += Found(d.optString("device_id"), d.optString("hostname"), prefs.server, o.optBoolean("online"))
                    }
                    runOnUiThread { book = list.sortedByDescending { it.online }; bookError = null }
                } catch (e: Exception) {
                    runOnUiThread { bookError = e.message }
                }
            }
        }
        LaunchedEffect(Unit) { loadBook() }

        Column(Modifier.verticalScroll(rememberScrollState()).padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            if (prefs.server.isBlank()) {
                Hint("Bitte zuerst unter „Einstellungen“ den Server eintragen. Geräte im LAN gehen auch ohne Server.", color = pal.danger)
            }
            RCard {
                Text("Mit einem Gerät verbinden", fontWeight = FontWeight.SemiBold, fontSize = 16.sp)
                Hint("Ohne Kennwort wird am anderen Gerät eine Bestätigung angefragt.")
                OutlinedTextField(id, { id = it }, Modifier.fillMaxWidth(), label = { Text("Geräte-ID") }, singleLine = true,
                    shape = RoundedCornerShape(10.dp), textStyle = LocalTextStyle.current.copy(fontSize = 18.sp, fontWeight = FontWeight.SemiBold, letterSpacing = 1.sp),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
                OutlinedTextField(pw, { pw = it }, Modifier.fillMaxWidth(), label = { Text("Kennwort (optional)") }, singleLine = true,
                    shape = RoundedCornerShape(10.dp), visualTransformation = PasswordVisualTransformation(),
                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
                SettingRow("Immer über den Server", "Relay, z. B. bei strenger Firewall", relay) { relay = it; prefs.alwaysRelay = it }
                PrimaryButton("Verbinden", enabled = id.count { it.isDigit() } == 9 && prefs.server.isNotBlank()) { openViewer(id, pw.ifBlank { null }) }
            }
            if (recent.isNotEmpty()) {
                RCard {
                    Section("Zuletzt verbunden")
                    recent.forEachIndexed { i, r ->
                        if (i > 0) Divider()
                        DeviceRow(r.name.ifBlank { "Gerät" }, formatId(r.deviceId)) { openViewer(r.deviceId, null, null, r.name) }
                    }
                }
            }
            if (prefs.token != null) {
                RCard {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Section("Adressbuch", Modifier.weight(1f))
                        SoftButton("Aktualisieren") { loadBook() }
                    }
                    bookError?.let { Hint(it, color = pal.danger) }
                    if (book?.isEmpty() == true) Hint("Noch keine Geräte im Adressbuch.")
                    book?.forEachIndexed { i, f ->
                        if (i > 0) Divider()
                        DeviceRow(f.name, formatId(f.id), online = f.online, enabled = f.online) { openViewer(f.id, null, null, f.name) }
                    }
                }
            }
            RCard {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Section("Im lokalen Netz", Modifier.weight(1f))
                    if (searching) CircularProgressIndicator(Modifier.size(18.dp), strokeWidth = 2.dp)
                    else SoftButton("Geräte suchen") {
                        searching = true
                        thread {
                            val arr = org.json.JSONArray(Native.discoverLan(1500))
                            val list = (0 until arr.length()).map {
                                val o = arr.getJSONObject(it)
                                Found(o.optString("device_id"), o.optString("hostname"), "ws://${o.optString("ip")}:${o.optInt("port")}")
                            }
                            runOnUiThread { lan = list; searching = false }
                        }
                    }
                }
                Hint("Ohne Server: Geräte im selben Netz, auf denen Direktverbindungen aktiviert sind.")
                lan?.let { list ->
                    if (list.isEmpty()) Hint("Keine Geräte gefunden.")
                    list.forEach { f -> DeviceRow(f.name, formatId(f.id) + " · " + f.server.removePrefix("ws://"), online = true) { openViewer(f.id, pw.ifBlank { null }, f.server, f.name) } }
                }
            }
        }
    }

    // ---------------------------------------------------------------- Einstellungen

    @Composable
    private fun SettingsTab() {
        val home by AgentBridge.home.collectAsStateWithLifecycle()
        val cfg = home.config
        var server by rememberSaveable { mutableStateOf(prefs.server) }
        var name by rememberSaveable { mutableStateOf(prefs.viewerName) }
        var password by remember { mutableStateOf("") }
        var user by remember { mutableStateOf(prefs.username) }
        var login by remember { mutableStateOf<String?>(null) }

        Column(Modifier.verticalScroll(rememberScrollState()).padding(16.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
            home.result?.let { (ok, text) -> Hint(text, color = if (ok) pal.success else pal.danger) }
            RCard {
                Section("Zugriff auf dieses Gerät")
                if (cfg == null) Hint("Agent startet …")
                cfg?.let { c ->
                    SettingRow("Bestätigung am Gerät", "Techniker können ohne Kennwort anfragen, Sie lassen den Zugriff zu.", c.optBoolean("confirm")) { AgentBridge.setOption("confirm", it) }
                    Divider()
                    SettingRow("Zwischenablage", "Text vom Techniker auf dieses Gerät übernehmen.", c.optBoolean("clipboard")) { AgentBridge.setOption("clipboard", it) }
                    Divider()
                    SettingRow("Dateiübertragung", "Techniker dürfen Dateien senden und abrufen.", c.optBoolean("files")) { AgentBridge.setOption("files", it) }
                    Divider()
                    SettingRow("Direktzugriff im LAN", "Andere Remvia-Clients im Netz können sich ohne Server verbinden.", c.optBoolean("lan")) { AgentBridge.setOption("lan", it) }
                    Hint("Upload-Ordner: ${c.optString("upload_dir")}")
                }
                if (Build.VERSION.SDK_INT >= 30 && !AgentBridge.hasAllFiles()) {
                    Divider()
                    Hint("Für Dateibrowser und Uploads im gemeinsamen Speicher (wirkt nach Neustart der App).")
                    SoftButton("Zugriff auf alle Dateien erlauben", Modifier.fillMaxWidth()) {
                        startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName")))
                    }
                }
            }
            cfg?.let { c ->
                RCard {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Section("Dauerhaftes Kennwort", Modifier.weight(1f))
                        if (c.optBoolean("password_set")) Pill("Gesetzt", pal.success) else Pill("Nicht gesetzt", pal.faint)
                    }
                    Hint("Für unbeaufsichtigten Zugriff auf dieses Gerät.")
                    OutlinedTextField(password, { password = it }, Modifier.fillMaxWidth(), label = { Text("Neues Kennwort (mind. 8 Zeichen)") },
                        singleLine = true, shape = RoundedCornerShape(10.dp), visualTransformation = PasswordVisualTransformation())
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp), verticalAlignment = Alignment.CenterVertically) {
                        PrimaryButton("Kennwort setzen", wide = false, enabled = password.length >= 8) { AgentBridge.setPassword(password); password = "" }
                        if (c.optBoolean("password_set")) SoftButton("Entfernen", Modifier.heightIn(min = 44.dp), danger = true) { AgentBridge.setPassword(null) }
                    }
                }
            }
            RCard {
                Section("Server")
                OutlinedTextField(server, { server = it }, Modifier.fillMaxWidth(), label = { Text("https://remote.example.org") }, singleLine = true,
                    shape = RoundedCornerShape(10.dp), keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri))
                PrimaryButton("Speichern") {
                    val s = Api.httpBase(server)
                    prefs.server = s
                    server = s
                    if (s.isNotBlank()) AgentBridge.setServer(s)
                }
                cfg?.let { Hint("Dieses Gerät verbindet sich mit: ${it.optString("server")}") }
            }
            RCard {
                Section("Als Techniker")
                OutlinedTextField(name, { name = it; prefs.viewerName = it }, Modifier.fillMaxWidth(), label = { Text("Ihr Name (für das Gegenüber)") },
                    singleLine = true, shape = RoundedCornerShape(10.dp))
                if (user != null) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                        Avatar(user ?: "")
                        Column(Modifier.weight(1f)) {
                            Text(user ?: "", fontWeight = FontWeight.SemiBold)
                            Hint("Am Server angemeldet")
                        }
                    }
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        SoftButton("Abmelden") {
                            val t = prefs.token
                            val base = Api.httpBase(prefs.server)
                            thread { runCatching { Api.request("POST", "$base/api/logout", t, JSONObject()) } }
                            prefs.token = null; prefs.username = null; user = null
                        }
                        SoftButton("Gerät meinem Konto zuordnen") { prefs.token?.let { AgentBridge.claim(it) } }
                    }
                } else {
                    login?.let { Hint(it) }
                    PrimaryButton("Am Server anmelden", enabled = prefs.server.isNotBlank()) {
                        startLogin { msg, u -> runOnUiThread { login = msg; if (u != null) user = u } }
                    }
                }
            }
            Hint("Remvia ${packageManager.getPackageInfo(packageName, 0).versionName}", Modifier.align(Alignment.CenterHorizontally))
        }
    }

    /** Client-Login per Gerätecode: Code im Browser bestätigen, Token abholen. */
    private fun startLogin(update: (String, String?) -> Unit) {
        val base = Api.httpBase(prefs.server)
        thread {
            try {
                val r = Api.request("POST", "$base/api/client/code", null, JSONObject().put("label", "Remvia Android (${Build.MODEL})"))
                val uri = r.getString("verification_uri")
                update("Bitte im Browser bestätigen. Code: ${r.optString("user_code")}", null)
                runOnUiThread { startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(uri))) }
                val deadline = System.currentTimeMillis() + 10 * 60_000
                while (System.currentTimeMillis() < deadline) {
                    Thread.sleep(3000)
                    val t = Api.request("POST", "$base/api/client/token", null, JSONObject().put("device_code", r.getString("device_code")))
                    if (t.optString("status") == "ok") {
                        prefs.token = t.getString("token")
                        val u = t.optJSONObject("user")?.optString("username") ?: t.optString("user")
                        prefs.username = u
                        update("Angemeldet.", u)
                        return@thread
                    }
                }
                update("Anmeldung abgelaufen.", null)
            } catch (e: Exception) {
                update("Anmeldung fehlgeschlagen: ${e.message}", null)
            }
        }
    }
}
