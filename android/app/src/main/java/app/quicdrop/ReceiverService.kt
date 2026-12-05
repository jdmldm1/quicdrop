package app.quicdrop

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import java.io.File

/**
 * Runs the QUIC receiver (UDP 4455) as a foreground service. Files land in the app's own folder
 * first (the Rust side writes plain paths), then move to Downloads/QuicDrop through MediaStore.
 */
class ReceiverService : Service() {
    private val handler = Handler(Looper.getMainLooper())
    private val pump = object : Runnable {
        override fun run() {
            Native.drainLog().lines().filter { it.isNotBlank() }.forEach(::onLog)
            handler.postDelayed(this, 1000)
        }
    }

    private var web: UploadServer? = null
    private var watcher: Watcher? = null
    private var multicast: android.net.wifi.WifiManager.MulticastLock? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP) {
            stopSelf()
            return START_NOT_STICKY
        }
        val channel = NotificationChannel("receiver", "Receiver", NotificationManager.IMPORTANCE_LOW)
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        val open = android.app.PendingIntent.getActivity(this, 0, Intent(this, MainActivity::class.java), android.app.PendingIntent.FLAG_IMMUTABLE)
        val note = Notification.Builder(this, "receiver")
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("QuicDrop is receiving")
            .setContentText("Listening on UDP $PORT")
            .setContentIntent(open)
            .setOngoing(true)
            .build()
        startForeground(1, note)

        // Finding devices on the local network needs multicast, which Android filters out unless asked.
        if (multicast == null) {
            multicast = applicationContext.getSystemService(android.net.wifi.WifiManager::class.java)
                .createMulticastLock("quicdrop").apply { setReferenceCounted(false); acquire() }
        }
        Native.setName(ownName(this))
        val error = Native.startReceiver(configDir(this), receivedDir(this).path, PORT)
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

    /** The optional parts follow the settings every time the service is (re)started. */
    private fun applySettings() {
        web?.stop(); web = null
        if (Prefs.bool(this, Prefs.WEB)) web = UploadServer(this).also { it.start() }
        watcher?.stop(); watcher = null
        if (Prefs.bool(this, Prefs.WATCH)) watcher = Watcher(this).also { it.start() }
    }

    override fun onDestroy() {
        web?.stop(); watcher?.stop()
        multicast?.release(); multicast = null
        running = false
        handler.removeCallbacks(pump)
        Native.stopReceiver()
        Status.add("receiver stopped")
        super.onDestroy()
    }

    private fun onLog(line: String) {
        Status.add(line)
        if (!line.startsWith("received ")) return
        val path = line.removePrefix("received ").substringBeforeLast(" from ")
        val file = File(path)
        if (file.exists() && publishToDownloads(this, file)) Status.add("saved ${file.name} to Downloads/QuicDrop")
    }

    companion object {
        const val PORT = 4455
        const val STOP = "stop"
        @Volatile var running = false

        fun receivedDir(context: Context): File = File(context.getExternalFilesDir(null), "received").apply { mkdirs() }

        fun start(context: Context) = context.startForegroundService(Intent(context, ReceiverService::class.java))
        fun stop(context: Context) = context.stopService(Intent(context, ReceiverService::class.java))
    }
}

/** A small in-memory activity log shown on the main screen. */
object Status {
    private val lines = ArrayDeque<String>()

    @Synchronized fun add(line: String) {
        if (lines.size >= 100) lines.removeFirst()
        lines.addLast(line)
    }

    @Synchronized fun text(): String = lines.joinToString("\n")
}
