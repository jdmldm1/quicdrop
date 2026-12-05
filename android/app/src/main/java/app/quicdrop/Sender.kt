package app.quicdrop

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import java.io.File

object Sender {
    /** Send each file to the device (blocking: call from a background thread). Returns "" or the error. */
    fun send(context: Context, device: String, uris: List<Uri>, progress: (String) -> Unit = {}): String {
        val staging = File(context.cacheDir, "outgoing").apply { deleteRecursively(); mkdirs() }
        var sent = 0
        for (uri in uris) {
            val name = displayName(context, uri)
            progress("Sending $name ($sent/${uris.size} done)…")
            // The Rust core reads plain paths, so stage the content URI in the cache first.
            val file = File(staging, name)
            try {
                context.contentResolver.openInputStream(uri)!!.use { input -> file.outputStream().use { input.copyTo(it) } }
            } catch (e: Exception) {
                return "Could not read $name: ${e.message}"
            }
            val error = Native.send(configDir(context), device, file.path)
            file.delete()
            if (error.isNotEmpty()) return "Failed on $name: $error"
            sent++
        }
        return ""
    }

    fun displayName(context: Context, uri: Uri): String {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) return it.getString(0)
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "file"
    }
}

/** Copy into Downloads/QuicDrop (a new name if one exists) and remove the private copy. */
fun publishToDownloads(context: Context, file: File, name: String = file.name): Boolean = try {
    val values = ContentValues().apply {
        put(MediaStore.Downloads.DISPLAY_NAME, name)
        put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/QuicDrop")
    }
    val uri = context.contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)!!
    context.contentResolver.openOutputStream(uri)!!.use { out -> file.inputStream().use { it.copyTo(out) } }
    file.delete()
} catch (e: Exception) {
    Status.add("could not move $name to Downloads: ${e.message}")
    false
}
