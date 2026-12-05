package app.quicdrop

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.widget.Button
import android.widget.LinearLayout
import android.widget.TextView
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

        val all = devices(this)
        val preferred = Prefs.str(this, Prefs.DEFAULT)
        val devices = all.sortedByDescending { it.name == preferred }
        if (devices.isEmpty()) list.addView(TextView(this).apply { text = "No paired devices yet. Open QuicDrop and add one." })
        for (device in devices) {
            list.addView(Button(this).apply {
                text = if (device.name == preferred) "${device.name}  (default)" else device.name
                setOnClickListener { send(device, uris) }
            })
        }
        list.addView(status)
        setContentView(list)
        // "Share goes straight to the default device": no extra tap.
        val target = devices.firstOrNull { it.name == preferred }
        if (Prefs.bool(this, Prefs.QUICK) && target != null && uris.isNotEmpty()) send(target, uris)
    }

    private fun sharedUris(intent: Intent): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> emptyList()
    }

    private fun send(device: Device, uris: List<Uri>) {
        for (i in 0 until list.childCount) list.getChildAt(i).isEnabled = false
        if (Prefs.str(this, Prefs.DEFAULT).isEmpty()) Prefs.setStr(this, Prefs.DEFAULT, device.name)
        thread {
            val error = Sender.send(this, device.name, uris) { msg -> runOnUiThread { status.text = msg } }
            runOnUiThread {
                status.text = error.ifEmpty { "Sent ${uris.size} file(s) to ${device.name}" }
                status.gravity = Gravity.START
                if (error.isEmpty() && Prefs.bool(this, Prefs.QUICK)) finish()
            }
        }
    }
}
