package org.remvia.app

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat

/** Benachrichtigungen: Zugriffsanfragen, laufende Sitzungen, Bildschirmfreigabe. */
object Notifications {
    const val CH_CONFIRM = "confirm"
    const val CH_SESSION = "session"
    const val CH_SHARE = "share"
    const val SHARE_ID = 1

    fun createChannels(ctx: Context) {
        val nm = ctx.getSystemService(NotificationManager::class.java)
        nm.createNotificationChannel(NotificationChannel(CH_CONFIRM, "Zugriffsanfragen", NotificationManager.IMPORTANCE_HIGH))
        nm.createNotificationChannel(NotificationChannel(CH_SESSION, "Laufende Sitzungen", NotificationManager.IMPORTANCE_DEFAULT))
        nm.createNotificationChannel(NotificationChannel(CH_SHARE, "Bildschirmfreigabe", NotificationManager.IMPORTANCE_LOW))
    }

    private fun canPost(ctx: Context) = Build.VERSION.SDK_INT < 33 ||
        ContextCompat.checkSelfPermission(ctx, Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun openApp(ctx: Context): PendingIntent = PendingIntent.getActivity(
        ctx, 0, Intent(ctx, MainActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun action(ctx: Context, what: String, id: Long, ok: Boolean = false): PendingIntent = PendingIntent.getBroadcast(
        ctx, (id * 4 + if (ok) 1 else 0).toInt() + what.hashCode(),
        Intent(ctx, ActionReceiver::class.java).putExtra("what", what).putExtra("id", id).putExtra("ok", ok),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private fun notifyId(id: Long) = 1000 + id.toInt()

    fun confirm(ctx: Context, c: AgentBridge.Confirm) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, CH_CONFIRM)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle("Fernzugriff von ${c.viewer}?")
            .setContentText("Sicherheitscode ${c.code}")
            .setStyle(NotificationCompat.BigTextStyle().bigText(
                "${c.viewer} möchte diesen Bildschirm sehen und steuern. Sicherheitscode: ${c.code}"))
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setCategory(NotificationCompat.CATEGORY_CALL)
            .setContentIntent(openApp(ctx))
            .setAutoCancel(true)
            .setTimeoutAfter((c.deadline - System.currentTimeMillis()).coerceAtLeast(1000))
            .addAction(0, "Ablehnen", action(ctx, "confirm", c.id, false))
            .addAction(0, "Zulassen", action(ctx, "confirm", c.id, true))
            .build()
        NotificationManagerCompat.from(ctx).notify(notifyId(c.id), n)
    }

    fun session(ctx: Context, id: Long, viewer: String, message: String?) {
        if (!canPost(ctx)) return
        val n = NotificationCompat.Builder(ctx, CH_SESSION)
            .setSmallIcon(R.drawable.ic_notify)
            .setContentTitle("Fernzugriff durch $viewer")
            .setContentText(message ?: "Tippen zum Öffnen – dort auch Chat")
            .setOngoing(true)
            .setOnlyAlertOnce(message == null)
            .setContentIntent(openApp(ctx))
            .addAction(0, "Sitzung beenden", action(ctx, "end", id))
            .build()
        NotificationManagerCompat.from(ctx).notify(notifyId(id), n)
    }

    fun share(ctx: Context): Notification = NotificationCompat.Builder(ctx, CH_SHARE)
        .setSmallIcon(R.drawable.ic_notify)
        .setContentTitle("Remvia: Bildschirmfreigabe aktiv")
        .setContentText("Das Gerät kann ferngewartet werden.")
        .setOngoing(true)
        .setContentIntent(openApp(ctx))
        .addAction(0, "Freigabe beenden", action(ctx, "stop_share", 0))
        .build()

    fun cancel(ctx: Context, id: Long) = NotificationManagerCompat.from(ctx).cancel(notifyId(id))
}

class ActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = intent.getLongExtra("id", 0)
        when (intent.getStringExtra("what")) {
            "confirm" -> AgentBridge.answer(id, intent.getBooleanExtra("ok", false))
            "end" -> AgentBridge.endSession(id)
            "stop_share" -> context.stopService(Intent(context, ShareService::class.java))
        }
    }
}
