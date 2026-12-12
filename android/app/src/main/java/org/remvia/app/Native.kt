package org.remvia.app

import android.view.Surface
import java.nio.ByteBuffer

/** JNI-Schnittstelle zu libremvia.so (crates/remvia-android). Alle Nachrichten sind JSON. */
object Native {
    init {
        System.loadLibrary("remvia")
    }

    // Agent: dieses Gerät fernwarten lassen
    external fun agentStart(json: String)
    external fun agentPoll(timeoutMs: Int): String?
    external fun agentSend(json: String)
    external fun agentFrame(buffer: ByteBuffer, width: Int, height: Int, stride: Int): Boolean

    // Viewer: ein anderes Gerät steuern
    external fun viewerOpen(json: String): Long
    external fun viewerPoll(handle: Long, timeoutMs: Int): String?
    external fun viewerSend(handle: Long, json: String)
    external fun viewerSurface(handle: Long, surface: Surface?)
    external fun viewerClose(handle: Long)

    external fun discoverLan(timeoutMs: Int): String
}
