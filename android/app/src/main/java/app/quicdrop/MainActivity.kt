package app.quicdrop

import android.Manifest
import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.widget.Button
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.io.File

class MainActivity : Activity() {
    private lateinit var fingerprint: TextView
    private lateinit var receiverButton: Button
    private lateinit var deviceList: LinearLayout
    private lateinit var log: TextView
    private val handler = Handler(Looper.getMainLooper())
    private val refresh = object : Runnable {
        override fun run() {
            log.text = Status.text().ifEmpty { "(nothing yet)" }
            receiverButton.text = if (ReceiverService.running) "Stop receiving" else "Start receiving"
            handler.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        val me = Native.init(configDir(this))

        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(40, 24, 40, 24) }
        root.addView(heading("This device"))
        fingerprint = TextView(this).apply {
            text = me
            textSize = 12f
            typeface = android.graphics.Typeface.MONOSPACE
            setTextIsSelectable(true)
        }
        root.addView(fingerprint)
        root.addView(button("Copy fingerprint") { copy(me) })
        root.addView(note("Add this fingerprint to devices.txt (or `qd peer add`) on your other devices so they trust this phone."))

        root.addView(heading("Receive"))
        receiverButton = button("Start receiving") {
            if (ReceiverService.running) ReceiverService.stop(this) else ReceiverService.start(this)
        }
        root.addView(receiverButton)
        root.addView(note("Saves to Downloads/QuicDrop. Tailscale must be running on this phone."))

        root.addView(heading("Send"))
        root.addView(button("Choose files to send…") { pickFiles(PICK_SEND) })
        root.addView(note("Or use Share → QuicDrop from any app."))

        root.addView(heading("Devices"))
        deviceList = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        root.addView(deviceList)
        root.addView(button("Import devices.txt…") { pickFiles(PICK_DEVICES, multiple = false) })
        root.addView(button("Add a device by hand") { addDeviceDialog() })

        root.addView(heading("Activity"))
        log = TextView(this).apply { textSize = 12f; typeface = android.graphics.Typeface.MONOSPACE }
        root.addView(log)

        setContentView(ScrollView(this).apply { addView(root) })
        showDevices()
    }

    override fun onResume() {
        super.onResume()
        handler.post(refresh)
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    private fun showDevices() {
        deviceList.removeAllViews()
        val all = devices(this)
        if (all.isEmpty()) deviceList.addView(note("No paired devices yet."))
        for (d in all) {
            val row = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
            row.addView(TextView(this).apply {
                text = "${d.name}  ${d.addr.ifEmpty { "(no address)" }}${if (d.fromFile) "  [devices.txt]" else ""}"
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            })
            if (!d.fromFile) row.addView(Button(this).apply {
                text = "Remove"
                setOnClickListener {
                    Native.removePeer(configDir(this@MainActivity), d.name).let { if (it.isNotEmpty()) toast(it) }
                    showDevices()
                }
            })
            deviceList.addView(row)
        }
    }

    private fun addDeviceDialog() {
        val name = EditText(this).apply { hint = "Name (e.g. laptop)" }
        val fp = EditText(this).apply { hint = "Fingerprint (64 hex characters)" }
        val addr = EditText(this).apply { hint = "Tailscale address or MagicDNS name" }
        val form = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 16, 48, 0)
            addView(name); addView(fp); addView(addr)
        }
        android.app.AlertDialog.Builder(this)
            .setTitle("Add a device")
            .setView(form)
            .setPositiveButton("Add") { _, _ ->
                val error = Native.addPeer(configDir(this), name.text.toString(), fp.text.toString(), addr.text.toString())
                if (error.isNotEmpty()) toast(error)
                showDevices()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun pickFiles(request: Int, multiple: Boolean = true) {
        startActivityForResult(
            Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*")
                .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple),
            request,
        )
    }

    @Deprecated("fine for a single-screen app")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        if (result != RESULT_OK || data == null) return
        val uris = data.clipData?.let { clip -> (0 until clip.itemCount).map { clip.getItemAt(it).uri } } ?: listOfNotNull(data.data)
        when (request) {
            PICK_SEND -> startActivity(
                Intent(this, SendActivity::class.java).setAction(Intent.ACTION_SEND_MULTIPLE)
                    .putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                    .apply { clipData = ClipData.newRawUri("files", uris.first()).also { c -> uris.drop(1).forEach { c.addItem(ClipData.Item(it)) } } },
            )
            PICK_DEVICES -> importDevices(uris.first())
        }
    }

    /** Keep a private copy of devices.txt and point the core at it (it is re-read live). */
    private fun importDevices(uri: Uri) {
        val dir = configDir(this)
        val copy = File(dir, "devices.txt")
        contentResolver.openInputStream(uri)!!.use { input -> copy.outputStream().use { input.copyTo(it) } }
        val error = Native.setDevicesFile(dir, copy.path)
        toast(error.ifEmpty { "devices.txt imported" })
        showDevices()
    }

    private fun copy(text: String) {
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("fingerprint", text))
        toast("Copied")
    }

    private fun toast(msg: String) = Toast.makeText(this, msg, Toast.LENGTH_LONG).show()
    private fun heading(t: String) = TextView(this).apply { text = t; textSize = 18f; setPadding(0, 32, 0, 8) }
    private fun note(t: String) = TextView(this).apply { text = t; textSize = 12f }
    private fun button(t: String, onClick: () -> Unit) = Button(this).apply { text = t; setOnClickListener { onClick() } }

    private companion object {
        const val PICK_SEND = 1
        const val PICK_DEVICES = 2
    }
}
