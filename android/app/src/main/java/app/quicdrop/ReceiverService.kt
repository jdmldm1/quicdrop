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
            if (++ticks % 30 == 0) Shortcuts.publish(this@ReceiverService)   // devices that arrived by sync
            handler.postDelayed(this, 1000)
        }
    }

    private var ticks = 0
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
        if (line.startsWith("clipboard ")) return onClipboard(line)
        Status.add(line)
        if (!line.startsWith("received ")) return
        val path = line.removePrefix("received ").substringBeforeLast(" from ")
        val from = line.substringAfterLast(" from ", "another device")
        val file = File(path)
        if (!file.exists()) return
        val uri = publishToDownloadsUri(this, file) ?: return
        Status.add("saved ${file.name} to Downloads/QuicDrop")
        notify("Received ${file.name}", "from $from — tap to open", openIntent(uri, file.name))
    }

    /** Text pushed from another device lands on this device's clipboard. */
    private fun onClipboard(line: String) {
        val rest = line.removePrefix("clipboard ")
        val who = rest.substringBefore(' ')
        val text = try { org.json.JSONArray("[" + rest.substringAfter(' ') + "]").getString(0) } catch (e: Exception) { return }
        getSystemService(android.content.ClipboardManager::class.java).setPrimaryClip(android.content.ClipData.newPlainText("QuicDrop", text))
        Status.add("clipboard from $who (${text.length} characters)")
        notify("Clipboard from $who", "${text.length} characters copied — paste anywhere", null)
    }

    private fun openIntent(uri: android.net.Uri, name: String): android.app.PendingIntent {
        val type = android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "*/*"
        val view = Intent(Intent.ACTION_VIEW).setDataAndType(uri, type).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        return android.app.PendingIntent.getActivity(this, uri.hashCode(), view, android.app.PendingIntent.FLAG_IMMUTABLE)
    }

    private fun notify(title: String, text: String, tap: android.app.PendingIntent?) = announce(this, title, text, tap)

    companion object {
        /** "Received ..." notification: tap opens the file, the Folder action opens Downloads/QuicDrop. */
        fun announce(context: Context, title: String, text: String, tap: android.app.PendingIntent?, folder: Boolean = tap != null) {
            val manager = context.getSystemService(NotificationManager::class.java)
            manager.createNotificationChannel(NotificationChannel("arrived", "Received", NotificationManager.IMPORTANCE_DEFAULT))
            val note = Notification.Builder(context, "arrived").setSmallIcon(R.drawable.ic_notification).setContentTitle(title).setContentText(text).setAutoCancel(true)
            if (tap != null) note.setContentIntent(tap)
            if (folder) {
                val open = android.app.PendingIntent.getActivity(context, 7, receivedFolderIntent(), android.app.PendingIntent.FLAG_IMMUTABLE)
                note.addAction(Notification.Action.Builder(null, "Open folder", open).build())
            }
            manager.notify((System.nanoTime() and 0x7fffffff).toInt(), note.build())
        }

        /** The file manager, at Downloads/QuicDrop where received files are kept. */
        fun receivedFolderIntent(): Intent =
            Intent(Intent.ACTION_VIEW)
                .setDataAndType(android.net.Uri.parse("content://com.android.externalstorage.documents/document/primary%3ADownload%2FQuicDrop"), "vnd.android.document/directory")
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

        fun openReceivedFolder(context: Context) {
            try {
                context.startActivity(receivedFolderIntent())
            } catch (e: Exception) {
                // No file manager that takes a folder: the system Downloads screen is one tap from it.
                try { context.startActivity(Intent(android.app.DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
                catch (_: Exception) { android.widget.Toast.makeText(context, "Open Downloads/QuicDrop in your Files app", android.widget.Toast.LENGTH_LONG).show() }
            }
        }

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
