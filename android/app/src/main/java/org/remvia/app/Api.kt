package org.remvia.app

import org.json.JSONObject
import java.net.HttpURLConnection
import java.net.URL

/** Kleiner HTTP-Client für die Server-API (Client-Login, Adressbuch). Blockierend. */
object Api {
    class ApiError(message: String) : Exception(message)

    /** https://… aus der eingegebenen Server-Adresse. */
    fun httpBase(server: String): String {
        val s = server.trim().trimEnd('/')
        return when {
            s.startsWith("wss://") -> "https://" + s.removePrefix("wss://")
            s.startsWith("ws://") -> "http://" + s.removePrefix("ws://")
            s.startsWith("http://") || s.startsWith("https://") -> s
            s.isEmpty() -> s
            else -> "https://$s"
        }
    }

    fun request(method: String, url: String, token: String? = null, body: JSONObject? = null): JSONObject {
        val conn = URL(url).openConnection() as HttpURLConnection
        try {
            conn.requestMethod = method
            conn.connectTimeout = 10_000
            conn.readTimeout = 15_000
            conn.setRequestProperty("Accept", "application/json")
            token?.let { conn.setRequestProperty("Authorization", "Bearer $it") }
            if (body != null) {
                conn.doOutput = true
                conn.setRequestProperty("Content-Type", "application/json")
                conn.outputStream.use { it.write(body.toString().toByteArray()) }
            }
            val code = conn.responseCode
            val stream = if (code in 200..299) conn.inputStream else conn.errorStream
            val text = stream?.bufferedReader()?.use { it.readText() } ?: ""
            val json = runCatching { JSONObject(text) }.getOrElse { JSONObject() }
            if (code !in 200..299) throw ApiError(json.optString("error").ifBlank { "Fehler $code" })
            return json
        } catch (e: ApiError) {
            throw e
        } catch (e: Exception) {
            throw ApiError("Server nicht erreichbar: ${e.message}")
        } finally {
            conn.disconnect()
        }
    }
}
