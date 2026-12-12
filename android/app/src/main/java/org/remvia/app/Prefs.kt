package org.remvia.app

import android.content.Context
import android.content.SharedPreferences
import org.json.JSONArray
import org.json.JSONObject

/** Einstellungen des Viewers: Server, Login, zuletzt verbundene Geräte, gemerkte Schlüssel. */
class Prefs(context: Context) {
    private val p: SharedPreferences = context.getSharedPreferences("remvia", Context.MODE_PRIVATE)

    var server: String
        get() = p.getString("server", "") ?: ""
        set(v) = p.edit().putString("server", v.trim().trimEnd('/')).apply()

    var token: String?
        get() = p.getString("token", null)
        set(v) = p.edit().putString("token", v).apply()

    var username: String?
        get() = p.getString("username", null)
        set(v) = p.edit().putString("username", v).apply()

    var viewerName: String
        get() = p.getString("viewer_name", "") ?: ""
        set(v) = p.edit().putString("viewer_name", v.trim()).apply()

    var alwaysRelay: Boolean
        get() = p.getBoolean("always_relay", false)
        set(v) = p.edit().putBoolean("always_relay", v).apply()

    data class Recent(val deviceId: String, val name: String, val ts: Long)

    val recent: List<Recent>
        get() {
            val arr = JSONArray(p.getString("recent", "[]"))
            return (0 until arr.length()).map {
                val o = arr.getJSONObject(it)
                Recent(o.getString("id"), o.optString("name"), o.optLong("ts"))
            }
        }

    fun addRecent(deviceId: String, name: String) {
        val list = listOf(Recent(deviceId, name, System.currentTimeMillis())) + recent.filter { it.deviceId != deviceId }
        val arr = JSONArray()
        list.take(20).forEach { arr.put(JSONObject().put("id", it.deviceId).put("name", it.name).put("ts", it.ts)) }
        p.edit().putString("recent", arr.toString()).apply()
    }

    /** Abgeleiteter Schlüssel (nie das Kennwort) je Gerät. */
    fun savedKey(deviceId: String): JSONObject? = p.getString("key_$deviceId", null)?.let { JSONObject(it) }

    fun saveKey(deviceId: String, key: JSONObject?) {
        p.edit().apply { if (key == null) remove("key_$deviceId") else putString("key_$deviceId", key.toString()) }.apply()
    }

    fun effectiveViewerName(): String =
        viewerName.ifBlank { username ?: android.os.Build.MODEL ?: "Techniker" }
}

fun formatId(id: String): String = id.filter { it.isDigit() }.chunked(3).joinToString(" ")
