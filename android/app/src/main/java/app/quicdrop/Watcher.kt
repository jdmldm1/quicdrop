package app.quicdrop

import android.content.Context
import android.database.ContentObserver
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import kotlin.concurrent.thread

/** Sends new pictures and videos from one folder (default Pictures/Screenshots) to the default device. */
class Watcher(private val context: Context) {
    private val handler = Handler(Looper.getMainLooper())
    private val busy = java.util.concurrent.atomic.AtomicBoolean(false)
    private val observer = object : ContentObserver(handler) {
        override fun onChange(selfChange: Boolean, uri: Uri?) = check()
    }

    fun start() {
        // Only what appears from now on: never a backlog.
        Prefs.setLong(context, "watch_since", System.currentTimeMillis() / 1000)
        for (base in listOf(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, MediaStore.Video.Media.EXTERNAL_CONTENT_URI)) {
            context.contentResolver.registerContentObserver(base, true, observer)
        }
    }

    fun stop() = context.contentResolver.unregisterContentObserver(observer)

    private fun check() {
        val device = Prefs.str(context, Prefs.DEFAULT)
        if (device.isEmpty() || !busy.compareAndSet(false, true)) return
        thread(isDaemon = true) {
            try {
                var folder = Prefs.str(context, Prefs.WATCH_PATH, "Pictures/Screenshots").trim('/') + "/"
                for (base in listOf(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, MediaStore.Video.Media.EXTERNAL_CONTENT_URI)) {
                    val since = Prefs.long(context, "watch_since")
                    val found = ArrayList<Pair<Uri, Long>>()
                    context.contentResolver.query(
                        base, arrayOf(MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DATE_ADDED),
                        "${MediaStore.MediaColumns.RELATIVE_PATH} LIKE ? AND ${MediaStore.MediaColumns.DATE_ADDED} > ? AND ${MediaStore.MediaColumns.IS_PENDING} = 0",
                        arrayOf("$folder%", since.toString()), "${MediaStore.MediaColumns.DATE_ADDED} ASC",
                    )?.use { c ->
                        while (c.moveToNext()) found += android.content.ContentUris.withAppendedId(base, c.getLong(0)) to c.getLong(1)
                    }
                    if (found.isEmpty()) continue
                    val error = Sender.send(context, device, found.map { it.first })
                    Status.add(if (error.isEmpty()) "auto-sent ${found.size} new file(s) from $folder to $device" else "auto-send: $error")
                    if (error.isEmpty()) Prefs.setLong(context, "watch_since", found.maxOf { it.second })
                }
            } finally { busy.set(false) }
        }
    }
}
