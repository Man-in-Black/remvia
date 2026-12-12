package org.remvia.app

import android.app.Application

class RemviaApp : Application() {
    override fun onCreate() {
        super.onCreate()
        Notifications.createChannels(this)
        // Der Agent läuft, solange der App-Prozess läuft; die Bildschirmfreigabe
        // (Vordergrunddienst) hält den Prozess am Leben.
        AgentBridge.start(this)
    }
}
