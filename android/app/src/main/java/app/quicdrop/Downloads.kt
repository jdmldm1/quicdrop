package app.quicdrop

import android.app.DownloadManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Environment
import android.provider.MediaStore
import android.widget.Toast
import java.io.File

/** Downloads/QuicDrop, where received files are kept. */
object Downloads {
    private const val FOLDER_URI =
        "content://com.android.externalstorage.documents/document/primary%3ADownload%2FQuicDrop"

    /** Move a file from the app's own storage into the folder. Returns where it ended up, or null. */
    fun save(context: Context, file: File, name: String = file.name): Uri? = try {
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

    /** Opens the folder in the file manager. */
    fun folderIntent(): Intent = Intent(Intent.ACTION_VIEW)
        .setDataAndType(Uri.parse(FOLDER_URI), "vnd.android.document/directory")
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)

    fun openFolder(context: Context) {
        // Without a file manager that takes a folder, the system Downloads screen is one tap from it.
        val downloads = Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        for (intent in listOf(folderIntent(), downloads)) {
            try {
                return context.startActivity(intent)
            } catch (_: Exception) {
                // Try the next one.
            }
        }
        Toast.makeText(context, "Open Downloads/QuicDrop in your Files app", Toast.LENGTH_LONG).show()
    }
}
