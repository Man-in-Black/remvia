package org.remvia.app

import android.app.Activity
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.graphics.PixelFormat
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.util.Log
import android.view.WindowManager
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/**
 * Bildschirmfreigabe per MediaProjection als Vordergrunddienst. Die Freigabe
 * wird einmal bestätigt und bleibt aktiv, bis der Benutzer sie beendet; Bilder
 * gehen nur an den Agent, solange eine Sitzung sie anfordert.
 */
class ShareService : Service() {
    companion object {
        const val EXTRA_RESULT = "result"
        const val EXTRA_DATA = "data"
        /** Längere Bildseite höchstens so groß (Encoder-Last, Bandbreite). */
        const val MAX_SIDE = 1600

        @Volatile var instance: ShareService? = null
            private set

        private val _running = MutableStateFlow(false)
        val running: StateFlow<Boolean> = _running

        fun start(ctx: Context, resultCode: Int, data: Intent) {
            val i = Intent(ctx, ShareService::class.java).putExtra(EXTRA_RESULT, resultCode).putExtra(EXTRA_DATA, data)
            ctx.startForegroundService(i)
        }
    }

    private var projection: MediaProjection? = null
    private var display: VirtualDisplay? = null
    private var reader: ImageReader? = null
    private lateinit var thread: HandlerThread
    private lateinit var handler: Handler
    @Volatile private var forwarding = false
    @Volatile private var minInterval = 50L
    private var lastFrame = 0L
    private var size = 0 to 0
    /** Kopie des letzten Bildes: Bei unverändertem Bildschirm liefert Android
     *  keine neuen Bilder, eine neue Sitzung braucht aber sofort eins. */
    private var cache: java.nio.ByteBuffer? = null
    private var cacheMeta = Triple(0, 0, 0)
    private var cacheTime = 0L

    private val displayListener = object : DisplayManager.DisplayListener {
        override fun onDisplayAdded(id: Int) {}
        override fun onDisplayRemoved(id: Int) {}
        override fun onDisplayChanged(id: Int) {
            // Drehung: Aufnahme an die neue Ausrichtung anpassen.
            handler.post { resizeIfNeeded() }
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        thread = HandlerThread("remvia-capture").apply { start() }
        handler = Handler(thread.looper)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val notification = Notifications.share(this)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(Notifications.SHARE_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION)
        } else {
            startForeground(Notifications.SHARE_ID, notification)
        }
        val code = intent?.getIntExtra(EXTRA_RESULT, Activity.RESULT_CANCELED) ?: Activity.RESULT_CANCELED
        @Suppress("DEPRECATION")
        val data: Intent? = intent?.getParcelableExtra(EXTRA_DATA)
        if (projection == null) {
            if (code != Activity.RESULT_OK || data == null) {
                stopSelf()
                return START_NOT_STICKY
            }
            val mpm = getSystemService(MediaProjectionManager::class.java)
            val p = mpm.getMediaProjection(code, data)
            if (p == null) {
                stopSelf()
                return START_NOT_STICKY
            }
            p.registerCallback(object : MediaProjection.Callback() {
                override fun onStop() {
                    Log.i("remvia", "Bildschirmfreigabe vom System beendet")
                    stopSelf()
                }
            }, handler)
            projection = p
            createDisplay()
            getSystemService(DisplayManager::class.java).registerDisplayListener(displayListener, handler)
            instance = this
            _running.value = true
        }
        return START_NOT_STICKY
    }

    private fun captureSize(): Pair<Int, Int> {
        val wm = getSystemService(WindowManager::class.java)
        val (w, h) = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            val b = wm.maximumWindowMetrics.bounds
            b.width() to b.height()
        } else {
            val m = android.util.DisplayMetrics()
            @Suppress("DEPRECATION")
            wm.defaultDisplay.getRealMetrics(m)
            m.widthPixels to m.heightPixels
        }
        val scale = minOf(1.0, MAX_SIDE.toDouble() / maxOf(w, h))
        // Gerade Maße für den Encoder (I420).
        return ((w * scale).toInt() and 1.inv()) to ((h * scale).toInt() and 1.inv())
    }

    private fun createDisplay() {
        val (w, h) = captureSize()
        size = w to h
        val r = ImageReader.newInstance(w, h, PixelFormat.RGBA_8888, 2)
        r.setOnImageAvailableListener({ onImage(it) }, handler)
        reader = r
        display = projection?.createVirtualDisplay(
            "Remvia", w, h, resources.displayMetrics.densityDpi,
            DisplayManager.VIRTUAL_DISPLAY_FLAG_AUTO_MIRROR, r.surface, null, handler,
        )
    }

    private fun resizeIfNeeded() {
        val s = captureSize()
        if (s == size || projection == null) return
        val old = reader
        size = s
        val r = ImageReader.newInstance(s.first, s.second, PixelFormat.RGBA_8888, 2)
        r.setOnImageAvailableListener({ onImage(it) }, handler)
        reader = r
        display?.resize(s.first, s.second, resources.displayMetrics.densityDpi)
        display?.surface = r.surface
        old?.close()
    }

    private fun onImage(r: ImageReader) {
        val img = try { r.acquireLatestImage() } catch (e: Exception) { null } ?: return
        try {
            val now = System.currentTimeMillis()
            val plane = img.planes[0]
            if (!forwarding) {
                if (now - cacheTime >= 500) {
                    cacheTime = now
                    val src = plane.buffer
                    val buf = cache?.takeIf { it.capacity() >= src.remaining() }
                        ?: java.nio.ByteBuffer.allocateDirect(src.remaining())
                    buf.clear()
                    buf.put(src)
                    buf.flip()
                    cache = buf
                    cacheMeta = Triple(img.width, img.height, plane.rowStride)
                }
                return
            }
            if (now - lastFrame < minInterval) return
            lastFrame = now
            if (!Native.agentFrame(plane.buffer, img.width, img.height, plane.rowStride)) forwarding = false
        } finally {
            img.close()
        }
    }

    /** Eine Sitzung braucht Bilder. */
    fun startForwarding(fps: Int) {
        minInterval = 1000L / fps.coerceIn(1, 60)
        forwarding = true
        lastFrame = 0
        // Bei unverändertem Bildschirm kommt kein neues Bild – dann das letzte schicken.
        handler.postDelayed({
            val buf = cache
            if (forwarding && lastFrame == 0L && buf != null) {
                val (w, h, stride) = cacheMeta
                Native.agentFrame(buf, w, h, stride)
            }
        }, 300)
    }

    fun stopForwarding() {
        forwarding = false
    }

    override fun onDestroy() {
        instance = null
        _running.value = false
        forwarding = false
        runCatching { getSystemService(DisplayManager::class.java).unregisterDisplayListener(displayListener) }
        display?.release()
        reader?.close()
        projection?.stop()
        projection = null
        thread.quitSafely()
        super.onDestroy()
    }
}
