package app.quicdrop

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import androidx.documentfile.provider.DocumentFile
import java.io.File

/**
 * Sends what other apps share. The Rust core reads plain paths, so everything is staged in the cache first.
 * Both calls block (use a background thread) and return "" or the error.
 */
object Sender {
    /** Send each file to the device. */
    fun send(context: Context, device: String, uris: List<Uri>, progress: (String) -> Unit = {}): String {
        val staging = emptyStaging(context)
        for ((sent, uri) in uris.withIndex()) {
            val name = displayName(context, uri)
            progress("Sending $name ($sent/${uris.size} done)…")
            val file = File(staging, name)
            try {
                context.copyToFile(uri, file)
            } catch (e: Exception) {
                return "Could not read $name: ${e.message}"
            }
            val error = Native.send(configDir(context), device, file.path)
            file.delete()
            if (error.isNotEmpty()) return "Failed on $name: $error"
        }
        return ""
    }

    /** Send a whole folder (the structure is kept). */
    fun sendTree(context: Context, device: String, tree: Uri, progress: (String) -> Unit = {}): String {
        val root = DocumentFile.fromTreeUri(context, tree) ?: return "Cannot open that folder"
        val name = safeFileName(root.name.orEmpty(), "folder")
        val top = File(emptyStaging(context), name).apply { mkdirs() }
        progress("Reading $name…")
        try {
            copyTree(context, root, top)
        } catch (e: Exception) {
            return "Could not read the folder: ${e.message}"
        }
        progress("Sending $name…")
        val error = Native.send(configDir(context), device, top.path)
        top.deleteRecursively()
        return if (error.isEmpty()) "" else "Failed: $error"
    }

    private fun emptyStaging(context: Context) =
        File(context.cacheDir, "outgoing").apply { deleteRecursively(); mkdirs() }

    private fun copyTree(context: Context, from: DocumentFile, to: File) {
        for (child in from.listFiles()) {
            val target = File(to, safeFileName(child.name ?: continue, "folder"))
            if (child.isDirectory) {
                copyTree(context, child, target.apply { mkdirs() })
            } else {
                val input = context.contentResolver.openInputStream(child.uri) ?: continue
                input.use { target.outputStream().use { out -> it.copyTo(out) } }
            }
        }
    }

    private fun displayName(context: Context, uri: Uri): String {
        context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) return it.getString(0)
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "file"
    }
}

/** Copy what `uri` points at into `file`; throws if it cannot be read. */
fun Context.copyToFile(uri: Uri, file: File) {
    contentResolver.openInputStream(uri)!!.use { input -> file.outputStream().use { input.copyTo(it) } }
}

/** `raw` without the characters a file name cannot have, or `fallback` if nothing is left. */
fun safeFileName(raw: String, fallback: String): String =
    raw.filter { it >= ' ' && it !in "<>:\"|?*/\\" }.trim().trim('.').ifEmpty { fallback }
