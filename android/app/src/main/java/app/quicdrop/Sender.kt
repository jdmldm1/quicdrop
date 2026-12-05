package app.quicdrop

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.provider.OpenableColumns
import androidx.documentfile.provider.DocumentFile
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

    /** Send a whole folder (the structure is kept). Blocking. Returns "" or the error. */
    fun sendTree(context: Context, device: String, tree: Uri, progress: (String) -> Unit = {}): String {
        val root = DocumentFile.fromTreeUri(context, tree) ?: return "Cannot open that folder"
        val name = plainFolderName(root.name ?: "folder")
        val staging = File(context.cacheDir, "outgoing").apply { deleteRecursively(); mkdirs() }
        val top = File(staging, name).apply { mkdirs() }
        progress("Reading $name…")
        try { copyTree(context, root, top) } catch (e: Exception) { return "Could not read the folder: ${e.message}" }
        progress("Sending $name…")
        val error = Native.send(configDir(context), device, top.path)
        top.deleteRecursively()
        return if (error.isEmpty()) "" else "Failed: $error"
    }

    private fun copyTree(context: Context, from: DocumentFile, to: File) {
        for (child in from.listFiles()) {
            val childName = plainFolderName(child.name ?: continue)
            if (child.isDirectory) copyTree(context, child, File(to, childName).apply { mkdirs() })
            else context.contentResolver.openInputStream(child.uri)?.use { input -> File(to, childName).outputStream().use { input.copyTo(it) } }
        }
    }

    private fun plainFolderName(raw: String) = raw.filter { it >= ' ' && it !in "<>:\"|?*/\\" }.trim().trim('.').ifEmpty { "folder" }

    fun displayName(context: Context, uri: Uri): String {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) return it.getString(0)
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "file"
    }
}

/** Copy into Downloads/QuicDrop and remove the private copy. Returns where it ended up, or null. */
fun publishToDownloadsUri(context: Context, file: File, name: String = file.name): Uri? = try {
    val values = ContentValues().apply {
        put(MediaStore.Downloads.DISPLAY_NAME, name)
        put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/QuicDrop")
    }
    val uri = context.contentResolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)!!
    context.contentResolver.openOutputStream(uri)!!.use { out -> file.inputStream().use { it.copyTo(out) } }
    file.delete()
    uri
} catch (e: Exception) {
    Status.add("could not move $name to Downloads: ${e.message}")
    null
}

fun publishToDownloads(context: Context, file: File, name: String = file.name): Boolean = publishToDownloadsUri(context, file, name) != null
