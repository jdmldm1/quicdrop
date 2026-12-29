package app.quicdrop

import android.app.Service
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.wifi.WifiManager
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import java.io.File
import org.json.JSONArray

/**
 * Runs the QUIC receiver (UDP 4455) as a foreground service. Files land in the app's own folder
 * first (the Rust side writes plain paths), then move to Downloads/QuicDrop through MediaStore.
 */
class ReceiverService : Service() {
    private val handler = Handler(Looper.getMainLooper())
    private var ticks = 0
    private var web: UploadServer? = null
    private var watcher: Watcher? = null
    private var multicast: WifiManager.MulticastLock? = null

    /** Every second: act on what the Rust side has logged. */
    private val pump = object : Runnable {
        override fun run() {
            Native.drainLog().lines().filter { it.isNotBlank() }.forEach(::onLog)
            if (++ticks % 30 == 0) Shortcuts.publish(this@ReceiverService)   // devices that arrived by sync
            handler.postDelayed(this, 1000)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        startForeground(1, Notifications.receiving(this))
        allowMulticast()
        Native.setName(ownName(this))
        val error = Native.startReceiver(configDir(this), receivedDir().path, PORT)
        if (error.isNotEmpty()) {
            Status.add("could not start receiver: $error")
            stopSelf()
            return START_NOT_STICKY
        }
        running = true
        applySettings()
        handler.removeCallbacks(pump)
        handler.post(pump)
        return START_STICKY
    }

    /** Finding devices on the local network needs multicast, which Android filters out unless asked. */
    private fun allowMulticast() {
        if (multicast != null) return
        val wifi = applicationContext.getSystemService(WifiManager::class.java)
        multicast = wifi.createMulticastLock("quicdrop").apply { setReferenceCounted(false); acquire() }
    }

    /** The optional parts follow the settings every time the service is (re)started. */
    private fun applySettings() {
        stopOptionalParts()
        if (Prefs.bool(this, Prefs.WEB)) web = UploadServer(this).also { it.start() }
        if (Prefs.bool(this, Prefs.WATCH)) watcher = Watcher(this).also { it.start() }
    }

    private fun stopOptionalParts() {
        web?.stop()
        web = null
        watcher?.stop()
        watcher = null
    }

    override fun onDestroy() {
        stopOptionalParts()
        multicast?.release()
        multicast = null
        running = false
        handler.removeCallbacks(pump)
        Native.stopReceiver()
        Status.add("receiver stopped")
        super.onDestroy()
    }

    private fun onLog(line: String) {
        if (line.startsWith("clipboard ")) return onClipboard(line.removePrefix("clipboard "))
        Status.add(line)
        if (line.startsWith("received ")) onFile(line.removePrefix("received "))
    }

    /** `<path> from <device>`: a file has arrived. */
    private fun onFile(arrival: String) {
        val file = File(arrival.substringBeforeLast(" from "))
        val from = arrival.substringAfterLast(" from ", "another device")
        if (!file.exists()) return
        val uri = Downloads.save(this, file) ?: return
        Status.add("saved ${file.name} to Downloads/QuicDrop")
        Notifications.file(this, uri, file.name, from)
    }

    /** `<device> <text as a JSON string>`: text pushed from another device lands on this device's clipboard. */
    private fun onClipboard(arrival: String) {
        val from = arrival.substringBefore(' ')
        val text = try {
            JSONArray("[${arrival.substringAfter(' ')}]").getString(0)
        } catch (_: Exception) {
            return
        }
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("QuicDrop", text))
        Status.add("clipboard from $from (${text.length} characters)")
        Notifications.clipboard(this, from, text.length)
    }

    private fun receivedDir() = File(getExternalFilesDir(null), "received").apply { mkdirs() }

    companion object {
        const val PORT = 4455

        @Volatile var running = false
            private set

        /** Start the receiver, or restart it so that changed settings take effect. */
        fun start(context: Context) {
            context.startForegroundService(Intent(context, ReceiverService::class.java))
        }

        fun toggle(context: Context) {
            if (running) context.stopService(Intent(context, ReceiverService::class.java)) else start(context)
        }
    }
}
