package app.quicdrop

import android.content.ContentUris
import android.content.Context
import android.database.ContentObserver
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.MediaStore.MediaColumns
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

/** Sends new pictures and videos from one folder (default Pictures/Screenshots) to the default device. */
class Watcher(private val context: Context) {
    private class Media(val uri: Uri, val added: Long)

    private val collections =
        listOf(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, MediaStore.Video.Media.EXTERNAL_CONTENT_URI)
    private val busy = AtomicBoolean(false)
    private val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
        override fun onChange(selfChange: Boolean, uri: Uri?) = check()
    }

    fun start() {
        // Only what appears from now on: never a backlog.
        Prefs.setLong(context, Prefs.WATCH_SINCE, System.currentTimeMillis() / 1000)
        for (collection in collections) context.contentResolver.registerContentObserver(collection, true, observer)
    }

    fun stop() = context.contentResolver.unregisterContentObserver(observer)

    private fun check() {
        val device = Prefs.str(context, Prefs.DEFAULT)
        if (device.isEmpty() || !busy.compareAndSet(false, true)) return
        thread(isDaemon = true) {
            try {
                for (collection in collections) sendNew(collection, device)
            } finally {
                busy.set(false)
            }
        }
    }

    private fun sendNew(collection: Uri, device: String) {
        val folder = Prefs.watchPath(context).trim('/') + "/"
        val found = findNew(collection, folder)
        if (found.isEmpty()) return
        val error = Sender.send(context, device, found.map { it.uri })
        if (error.isNotEmpty()) return Status.add("auto-send: $error")
        Status.add("auto-sent ${found.size} new file(s) from $folder to $device")
        Prefs.setLong(context, Prefs.WATCH_SINCE, found.maxOf { it.added })
    }

    /** What was added to `folder` since the last send, oldest first. */
    private fun findNew(collection: Uri, folder: String): List<Media> {
        val since = Prefs.long(context, Prefs.WATCH_SINCE)
        val found = ArrayList<Media>()
        context.contentResolver.query(
            collection,
            arrayOf(MediaColumns._ID, MediaColumns.DATE_ADDED),
            "${MediaColumns.RELATIVE_PATH} LIKE ? AND ${MediaColumns.DATE_ADDED} > ? AND ${MediaColumns.IS_PENDING} = 0",
            arrayOf("$folder%", since.toString()),
            "${MediaColumns.DATE_ADDED} ASC",
        )?.use { row ->
            while (row.moveToNext()) found += Media(ContentUris.withAppendedId(collection, row.getLong(0)), row.getLong(1))
        }
        return found
    }
}
