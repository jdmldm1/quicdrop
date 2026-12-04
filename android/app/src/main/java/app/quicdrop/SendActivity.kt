package app.quicdrop

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.OpenableColumns
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
import java.io.File
import kotlin.concurrent.thread

/** Share-sheet target: pick a paired device and the shared files are sent to it. */
class SendActivity : Activity() {
    private lateinit var list: LinearLayout
    private lateinit var status: TextView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uris = sharedUris(intent)
        list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(48, 32, 48, 32) }
        list.addView(TextView(this).apply { text = "Send ${uris.size} file(s) to…"; textSize = 18f })
        status = TextView(this).apply { setPadding(0, 24, 0, 0) }

        val devices = devices(this)
        if (devices.isEmpty()) list.addView(TextView(this).apply { text = "No paired devices yet. Open QuicDrop and add one." })
        for (device in devices) {
            list.addView(Button(this).apply {
                text = device.name
                isEnabled = device.addr.isNotEmpty()
                setOnClickListener { send(device, uris) }
            })
        }
        list.addView(status)
        setContentView(list)
    }

    private fun sharedUris(intent: Intent): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> emptyList()
    }

    private fun send(device: Device, uris: List<Uri>) {
        for (i in 0 until list.childCount) list.getChildAt(i).isEnabled = false
        thread {
            val dir = configDir(this)
            val staging = File(cacheDir, "outgoing").apply { deleteRecursively(); mkdirs() }
            var sent = 0
            for (uri in uris) {
                val name = displayName(uri)
                runOnUiThread { status.text = "Sending $name ($sent/${uris.size} done)…" }
                // The Rust core reads plain paths, so stage the content URI in the cache first.
                val file = File(staging, name)
                try {
                    contentResolver.openInputStream(uri)!!.use { input -> file.outputStream().use { input.copyTo(it) } }
                } catch (e: Exception) {
                    runOnUiThread { status.text = "Could not read $name: ${e.message}" }
                    return@thread
                }
                val error = Native.send(dir, device.name, file.path)
                file.delete()
                if (error.isNotEmpty()) {
                    runOnUiThread { status.text = "Failed on $name: $error" }
                    return@thread
                }
                sent++
            }
            runOnUiThread {
                status.text = "Sent $sent file(s) to ${device.name}"
                status.gravity = Gravity.START
            }
        }
    }

    private fun displayName(uri: Uri): String {
        contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) return it.getString(0)
        }
        return uri.lastPathSegment?.substringAfterLast('/') ?: "file"
    }
}
