package app.quicdrop

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.res.ColorStateList
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.View
import android.widget.LinearLayout
import android.widget.ProgressBar
import android.widget.TextView
import androidx.core.content.IntentCompat
import kotlin.concurrent.thread

class SendActivity : Activity() {
    /** `sendTo` blocks and returns "" or an error. */
    private class Shared(val what: String, val isEmpty: Boolean = false, val sendTo: (device: String) -> String)

    private lateinit var list: LinearLayout
    private lateinit var status: TextView
    private lateinit var bar: ProgressBar
    private val handler = Handler(Looper.getMainLooper())
    private var sending = false
    private var closeWhenSent = false
    private var tree: Uri? = null

    private val ticker = object : Runnable {
        override fun run() {
            if (!sending) return
            showProgress()
            handler.postDelayed(this, 400)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        tree = savedInstanceState?.getString(STATE_TREE)?.let(Uri::parse) ?: pendingTree.also { pendingTree = null }
        Shortcuts.publish(this)
        val shared = shared()
        val preferred = Prefs.str(this, Prefs.DEFAULT)
        val devices = devices(this).sortedByDescending { it.name == preferred }
        show(shared, devices, preferred)

        val quick = Prefs.bool(this, Prefs.QUICK)
        val picked = Shortcuts.deviceOf(intent.getStringExtra(Intent.EXTRA_SHORTCUT_ID))
        val chosen = devices.firstOrNull { it.name == picked }
        val target = chosen ?: devices.firstOrNull { quick && it.name == preferred }
        closeWhenSent = quick || (chosen != null && !shared.isEmpty)
        if (target != null && !shared.isEmpty) send(shared, target)
    }

    private fun shared(): Shared {
        val progress = { message: String -> runOnUiThread { status.text = message } }
        val uris = sharedUris()
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)
        val folder = tree
        return when {
            folder != null -> Shared("a folder") { Sender.sendTree(this, it, folder, progress) }
            uris.isEmpty() && text != null -> Shared("text") { device ->
                val error = Native.sendClip(configDir(this), device, text)
                if (error.isEmpty()) "" else "Failed: $error"
            }
            else -> Shared("${uris.size} file(s)", uris.isEmpty()) { Sender.send(this, it, uris, progress) }
        }
    }

    private fun sharedUris(): List<Uri> = when (intent.action) {
        Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
        Intent.ACTION_SEND_MULTIPLE ->
            IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
        else -> emptyList()
    }.filter { isShareable(it.scheme) }

    private fun show(shared: Shared, devices: List<Device>, preferred: String) {
        val ui = Ui(this)
        val title = ui.label("Send ${shared.what} to…", 20f).apply { typeface = Ui.BOLD; setPadding(0, 0, 0, ui.dp(8)) }
        list = ui.column(ui.heading("QuicDrop"), title).apply { setPadding(ui.dp(22), ui.dp(22), ui.dp(22), ui.dp(22)) }
        if (devices.isEmpty()) list.addView(ui.note("No paired devices yet. Open QuicDrop and pair one."))
        for (device in devices) {
            val isDefault = device.name == preferred
            val label = if (isDefault) "★  ${device.name}" else device.name
            list.addView(ui.button(label, if (isDefault) Kind.PRIMARY else Kind.SECONDARY) { send(shared, device) })
        }
        bar = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            isIndeterminate = true
            visibility = View.GONE
            progressTintList = ColorStateList.valueOf(ui.accent)
            indeterminateTintList = ColorStateList.valueOf(ui.accent)
        }
        status = ui.note("").apply { setPadding(0, ui.dp(12), 0, 0) }
        list.addView(bar)
        list.addView(status)
        setContentView(list)
    }

    private fun showProgress() {
        val (done, total) = Native.progress().split('\t').map { it.toLongOrNull() ?: 0L }
        if (total <= 0) return
        bar.isIndeterminate = false
        bar.max = 1000
        bar.progress = (done * 1000 / total).toInt()
    }

    private fun send(shared: Shared, device: Device) {
        for (i in 0 until list.childCount) list.getChildAt(i).isEnabled = false
        if (Prefs.str(this, Prefs.DEFAULT).isEmpty()) Prefs.setStr(this, Prefs.DEFAULT, device.name)
        bar.visibility = View.VISIBLE
        bar.isIndeterminate = true
        status.text = "Sending to ${device.name}…"
        sending = true
        handler.post(ticker)
        thread {
            val error = shared.sendTo(device.name)
            runOnUiThread {
                sending = false
                bar.visibility = View.GONE
                status.text = error.ifEmpty { "Sent to ${device.name}" }
                if (error.isEmpty() && closeWhenSent) finish()
            }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        tree?.let { outState.putString(STATE_TREE, it.toString()) }
    }

    override fun onDestroy() {
        sending = false
        super.onDestroy()
    }

    companion object {
        private const val STATE_TREE = "tree"
        private var pendingTree: Uri? = null

        fun sendFolder(context: Context, tree: Uri) {
            pendingTree = tree
            context.startActivity(Intent(context, SendActivity::class.java))
        }
    }
}
