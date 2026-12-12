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
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Home
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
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
        super.onCreate(savedInstanceState)
        prefs = Prefs(this)
        if (Build.VERSION.SDK_INT >= 33) notifyPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        setContent {
            MaterialTheme(colorScheme = if (isSystemInDarkThemeCompat()) darkColorScheme() else lightColorScheme()) {
                App()
            }
        }
    }

    private fun isSystemInDarkThemeCompat(): Boolean =
        (resources.configuration.uiMode and android.content.res.Configuration.UI_MODE_NIGHT_MASK) ==
            android.content.res.Configuration.UI_MODE_NIGHT_YES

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

    @OptIn(ExperimentalMaterial3Api::class)
    @Composable
    private fun App() {
        var tab by rememberSaveable { mutableIntStateOf(0) }
        val confirms by AgentBridge.confirms.collectAsStateWithLifecycle()
        Scaffold(
            topBar = { TopAppBar(title = { Text("Remvia") }) },
            bottomBar = {
                NavigationBar {
                    NavigationBarItem(tab == 0, { tab = 0 }, { Icon(Icons.Default.Home, null) }, label = { Text("Dieses Gerät") })
                    NavigationBarItem(tab == 1, { tab = 1 }, { Icon(Icons.Default.PlayArrow, null) }, label = { Text("Verbinden") })
                    NavigationBarItem(tab == 2, { tab = 2 }, { Icon(Icons.Default.Settings, null) }, label = { Text("Einstellungen") })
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
        confirms.firstOrNull()?.let { c ->
            AlertDialog(
                onDismissRequest = {},
                title = { Text("Fernzugriff zulassen?") },
                text = {
                    Text("${c.viewer} möchte diesen Bildschirm sehen und steuern.\n\nSicherheitscode: ${c.code}\n\n" +
                        "Lassen Sie den Zugriff nur zu, wenn der Techniker Ihnen denselben Code nennt.")
                },
                confirmButton = { TextButton({ AgentBridge.answer(c.id, true) }) { Text("Zulassen") } },
                dismissButton = { TextButton({ AgentBridge.answer(c.id, false) }) { Text("Ablehnen") } },
            )
        }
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
            ElevatedCard(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp)) {
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text("Ihre ID", style = MaterialTheme.typography.labelLarge, modifier = Modifier.weight(1f))
                        AssistChip({}, { Text(if (home.online) "Online" else "Offline") })
                    }
                    Text(formatId(home.deviceId).ifEmpty { "…" }, fontSize = 34.sp, fontWeight = FontWeight.Bold, fontFamily = FontFamily.Monospace)
                    Spacer(Modifier.height(8.dp))
                    Text("Einmal-Kennwort", style = MaterialTheme.typography.labelLarge)
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Text(home.otp ?: "…", fontSize = 24.sp, fontFamily = FontFamily.Monospace, modifier = Modifier.weight(1f))
                        IconButton({ AgentBridge.newOtp() }) { Icon(Icons.Default.Refresh, "Neues Kennwort") }
                    }
                }
            }
            ElevatedCard(Modifier.fillMaxWidth()) {
                Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Bildschirmfreigabe", style = MaterialTheme.typography.titleMedium)
                    Text(if (sharing) "Aktiv – Techniker können nach Ihrer Zustimmung (oder mit Kennwort) zusehen."
                        else "Aus – ohne Freigabe sieht ein Techniker kein Bild.")
                    if (sharing) OutlinedButton({ stopShare() }) { Text("Freigabe beenden") }
                    else Button({ startShare() }) { Text("Freigabe starten") }
                    HorizontalDivider()
                    Text("Fernsteuerung", style = MaterialTheme.typography.titleMedium)
                    Text(if (inputOn) "Aktiv – Tippen, Wischen und Texteingabe sind möglich."
                        else "Für Eingaben die Bedienungshilfe „Remvia Fernsteuerung“ aktivieren.")
                    if (!inputOn) OutlinedButton({ startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }) {
                        Text("Bedienungshilfe öffnen")
                    }
                }
            }
            sessions.forEach { s -> SessionCard(s) }
        }
    }

    @Composable
    private fun SessionCard(s: AgentBridge.Session) {
        var msg by remember { mutableStateOf("") }
        ElevatedCard(Modifier.fillMaxWidth()) {
            Column(Modifier.padding(16.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("Fernzugriff durch ${s.viewer}", style = MaterialTheme.typography.titleMedium)
                s.chat.takeLast(8).forEach { (mine, text) -> Text((if (mine) "Sie: " else "${s.viewer}: ") + text) }
                Row(verticalAlignment = Alignment.CenterVertically) {
                    OutlinedTextField(msg, { msg = it }, Modifier.weight(1f), placeholder = { Text("Nachricht") }, singleLine = true)
                    TextButton({ if (msg.isNotBlank()) { AgentBridge.chat(s.id, msg.trim()); msg = "" } }) { Text("Senden") }
                }
                Button({ AgentBridge.endSession(s.id) }, colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)) {
                    Text("Sitzung beenden")
                }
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
                Text("Bitte zuerst unter „Einstellungen“ den Server eintragen. Geräte im LAN gehen auch ohne Server.",
                    color = MaterialTheme.colorScheme.error)
            }
            OutlinedTextField(id, { id = it }, Modifier.fillMaxWidth(), label = { Text("Geräte-ID") }, singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number))
            OutlinedTextField(pw, { pw = it }, Modifier.fillMaxWidth(), label = { Text("Kennwort (optional)") }, singleLine = true,
                visualTransformation = PasswordVisualTransformation(),
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Password))
            Row(verticalAlignment = Alignment.CenterVertically) {
                Checkbox(relay, { relay = it; prefs.alwaysRelay = it })
                Text("Immer über den Server (Relay)")
            }
            Button({ openViewer(id, pw.ifBlank { null }) }, enabled = id.count { it.isDigit() } == 9 && prefs.server.isNotBlank()) {
                Text("Verbinden")
            }
            HorizontalDivider()
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("Im lokalen Netz", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                TextButton({
                    searching = true
                    thread {
                        val arr = org.json.JSONArray(Native.discoverLan(1500))
                        val list = (0 until arr.length()).map {
                            val o = arr.getJSONObject(it)
                            Found(o.optString("device_id"), o.optString("hostname"), "ws://${o.optString("ip")}:${o.optInt("port")}")
                        }
                        runOnUiThread { lan = list; searching = false }
                    }
                }, enabled = !searching) { Text(if (searching) "Suche …" else "Suchen") }
            }
            lan?.let { list ->
                if (list.isEmpty()) Text("Keine Geräte gefunden (am Gerät muss „LAN-Zugriff“ an sein).")
                list.forEach { f -> DeviceRow(f.name, formatId(f.id) + " · " + f.server.removePrefix("ws://")) { openViewer(f.id, pw.ifBlank { null }, f.server, f.name) } }
            }
            if (prefs.token != null) {
                HorizontalDivider()
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Text("Adressbuch", style = MaterialTheme.typography.titleMedium, modifier = Modifier.weight(1f))
                    IconButton({ loadBook() }) { Icon(Icons.Default.Refresh, "Aktualisieren") }
                }
                bookError?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                book?.forEach { f -> DeviceRow(f.name, formatId(f.id) + if (f.online) " · online" else " · offline") { openViewer(f.id, null, null, f.name) } }
            }
            if (recent.isNotEmpty()) {
                HorizontalDivider()
                Text("Zuletzt verbunden", style = MaterialTheme.typography.titleMedium)
                recent.forEach { r -> DeviceRow(r.name.ifBlank { formatId(r.deviceId) }, formatId(r.deviceId)) { openViewer(r.deviceId, null, null, r.name) } }
            }
        }
    }

    @Composable
    private fun DeviceRow(title: String, subtitle: String, onClick: () -> Unit) {
        ListItem(
            headlineContent = { Text(title) },
            supportingContent = { Text(subtitle) },
            modifier = Modifier.fillMaxWidth().clickable(onClick = onClick),
        )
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

        Column(Modifier.verticalScroll(rememberScrollState()).padding(16.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
            home.result?.let { (ok, text) ->
                Text(text, color = if (ok) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.error)
            }
            Text("Server", style = MaterialTheme.typography.titleMedium)
            OutlinedTextField(server, { server = it }, Modifier.fillMaxWidth(), label = { Text("https://remote.example.org") }, singleLine = true,
                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri))
            Button({
                val s = Api.httpBase(server)
                prefs.server = s
                server = s
                if (s.isNotBlank()) AgentBridge.setServer(s)
            }) { Text("Speichern") }
            cfg?.let { Text("Dieses Gerät verbindet sich mit: ${it.optString("server")}", style = MaterialTheme.typography.bodySmall) }

            HorizontalDivider()
            Text("Als Techniker", style = MaterialTheme.typography.titleMedium)
            OutlinedTextField(name, { name = it; prefs.viewerName = it }, Modifier.fillMaxWidth(), label = { Text("Ihr Name (für das Gegenüber)") }, singleLine = true)
            if (user != null) {
                Text("Angemeldet als $user")
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedButton({
                        val t = prefs.token
                        val base = Api.httpBase(prefs.server)
                        thread { runCatching { Api.request("POST", "$base/api/logout", t, JSONObject()) } }
                        prefs.token = null; prefs.username = null; user = null
                    }) { Text("Abmelden") }
                    OutlinedButton({ prefs.token?.let { AgentBridge.claim(it) } }) { Text("Gerät meinem Konto zuordnen") }
                }
            } else {
                login?.let { Text(it) }
                Button({ startLogin { msg, u -> runOnUiThread { login = msg; if (u != null) user = u } } }, enabled = prefs.server.isNotBlank()) {
                    Text("Am Server anmelden")
                }
            }

            HorizontalDivider()
            Text("Zugriff auf dieses Gerät", style = MaterialTheme.typography.titleMedium)
            if (cfg == null) Text("Agent startet …")
            cfg?.let { c ->
                Toggle("Bestätigung am Gerät erlauben", c.optBoolean("confirm")) { AgentBridge.setOption("confirm", it) }
                Toggle("Zwischenablage (Techniker → Gerät)", c.optBoolean("clipboard")) { AgentBridge.setOption("clipboard", it) }
                Toggle("Dateiübertragung", c.optBoolean("files")) { AgentBridge.setOption("files", it) }
                Toggle("Direktzugriff im LAN (ohne Server)", c.optBoolean("lan")) { AgentBridge.setOption("lan", it) }
                Text("Dauerhaftes Kennwort: " + if (c.optBoolean("password_set")) "gesetzt" else "nicht gesetzt")
                OutlinedTextField(password, { password = it }, Modifier.fillMaxWidth(), label = { Text("Neues Kennwort (unbeaufsichtigter Zugriff)") },
                    singleLine = true, visualTransformation = PasswordVisualTransformation())
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Button({ AgentBridge.setPassword(password); password = "" }, enabled = password.length >= 8) { Text("Setzen") }
                    if (c.optBoolean("password_set")) OutlinedButton({ AgentBridge.setPassword(null) }) { Text("Entfernen") }
                }
                Text("Upload-Ordner: ${c.optString("upload_dir")}", style = MaterialTheme.typography.bodySmall)
            }
            if (Build.VERSION.SDK_INT >= 30 && !AgentBridge.hasAllFiles()) {
                OutlinedButton({
                    startActivity(Intent(Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION, Uri.parse("package:$packageName")))
                }) { Text("Zugriff auf alle Dateien erlauben") }
                Text("Ermöglicht Dateibrowser und Uploads im gemeinsamen Speicher (wirkt nach Neustart der App).",
                    style = MaterialTheme.typography.bodySmall)
            }
            HorizontalDivider()
            Text("Remvia ${packageManager.getPackageInfo(packageName, 0).versionName}", style = MaterialTheme.typography.bodySmall)
        }
    }

    @Composable
    private fun Toggle(label: String, value: Boolean, onChange: (Boolean) -> Unit) {
        Row(verticalAlignment = Alignment.CenterVertically, modifier = Modifier.fillMaxWidth()) {
            Text(label, Modifier.weight(1f))
            Switch(value, onChange)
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
