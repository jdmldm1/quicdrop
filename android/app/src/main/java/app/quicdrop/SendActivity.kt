package app.quicdrop

import android.app.Activity
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import kotlin.concurrent.thread

/**
 * Share-sheet target: pick a paired device and what was shared is sent to it. Files and folders go as
 * files; plain text goes to the other device's clipboard. With "Share goes straight to the default
 * device" on, there is nothing to pick.
 */
class SendActivity : Activity() {
    private lateinit var list: LinearLayout
    private lateinit var status: TextView
    private lateinit var bar: ProgressBar
    private val handler = Handler(Looper.getMainLooper())
    private var sending = false
    private var directToTarget = false   // chosen by name in the share sheet: close when the send is done
    private val ticker = object : Runnable {
        override fun run() {
            if (!sending) return
            val (done, total) = Native.progress().split('\t').let { (it.getOrNull(0)?.toLongOrNull() ?: 0L) to (it.getOrNull(1)?.toLongOrNull() ?: 0L) }
            if (total > 0) {
                bar.isIndeterminate = false
                bar.max = 1000
                bar.progress = (done * 1000 / total).toInt()
            }
            handler.postDelayed(this, 400)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val uris = sharedUris(intent)
        val tree = intent.getStringExtra(EXTRA_TREE)?.let(Uri::parse)
        val text = if (uris.isEmpty() && tree == null) intent.getStringExtra(Intent.EXTRA_TEXT) else null
        val what = when {
            tree != null -> "a folder"
            text != null -> "text"
            else -> "${uris.size} file(s)"
        }
        val ui = Ui(this)
        list = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(ui.dp(22), ui.dp(22), ui.dp(22), ui.dp(22)) }
        list.addView(ui.heading("QuicDrop"))
        list.addView(ui.label("Send $what to…", 20f).apply { typeface = android.graphics.Typeface.create("sans-serif-medium", android.graphics.Typeface.BOLD); setPadding(0, 0, 0, ui.dp(8)) })
        status = ui.note("").apply { setPadding(0, ui.dp(12), 0, 0) }
        bar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = true; visibility = android.view.View.GONE
            progressTintList = android.content.res.ColorStateList.valueOf(ui.accent)
            indeterminateTintList = android.content.res.ColorStateList.valueOf(ui.accent)
        }

        Shortcuts.publish(this)
        val all = devices(this)
        val preferred = Prefs.str(this, Prefs.DEFAULT)
        val devices = all.sortedByDescending { it.name == preferred }
        if (devices.isEmpty()) list.addView(ui.note("No paired devices yet. Open QuicDrop and pair one."))
        val go = { device: Device ->
            when {
                tree != null -> send(device) { Sender.sendTree(this, device.name, tree) { m -> runOnUiThread { status.text = m } } }
                text != null -> send(device) { Native.sendClip(configDir(this), device.name, text).let { if (it.isEmpty()) "" else "Failed: $it" } }
                else -> send(device) { Sender.send(this, device.name, uris) { m -> runOnUiThread { status.text = m } } }
            }
        }
        for (device in devices) {
            val isDefault = device.name == preferred
            list.addView(ui.button(if (isDefault) "★  ${device.name}" else device.name, if (isDefault) Kind.PRIMARY else Kind.SECONDARY) { go(device) })
        }
        list.addView(bar)
        list.addView(status)
        setContentView(list)
        // Picked by name in the share sheet ("Direct Share"), or "Share goes straight to the default device":
        // either way there is nothing left to tap.
        val chosen = Shortcuts.deviceOf(intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID))?.let { name -> devices.firstOrNull { it.name == name } }
        val target = chosen ?: devices.firstOrNull { it.name == preferred }.takeIf { Prefs.bool(this, Prefs.QUICK) }
        if (target != null && (uris.isNotEmpty() || tree != null || text != null)) { directToTarget = chosen != null; go(target) }
    }

    private fun sharedUris(intent: Intent): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE -> intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> emptyList()
    }

    /** Run `work` (blocking, returns "" or an error) off the main thread, with a progress bar. */
    private fun send(device: Device, work: () -> String) {
        for (i in 0 until list.childCount) list.getChildAt(i).isEnabled = false
        if (Prefs.str(this, Prefs.DEFAULT).isEmpty()) Prefs.setStr(this, Prefs.DEFAULT, device.name)
        bar.visibility = android.view.View.VISIBLE
        bar.isIndeterminate = true
        status.text = "Sending to ${device.name}…"
        sending = true
        handler.post(ticker)
        thread {
            val error = work()
            runOnUiThread {
                sending = false
                bar.visibility = android.view.View.GONE
                status.text = error.ifEmpty { "Sent to ${device.name}" }
                if (error.isEmpty() && (directToTarget || Prefs.bool(this, Prefs.QUICK))) finish()
            }
        }
    }

    override fun onDestroy() {
        sending = false
        super.onDestroy()
    }

    companion object {
        const val EXTRA_TREE = "tree"
    }
}
