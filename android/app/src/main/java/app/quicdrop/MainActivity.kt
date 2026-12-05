package app.quicdrop

import android.Manifest
import android.app.Activity
import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import com.google.zxing.integration.android.IntentIntegrator
import java.io.File
import kotlin.concurrent.thread

class MainActivity : Activity() {
    private lateinit var receiverButton: Button
    private lateinit var deviceList: LinearLayout
    private lateinit var log: TextView
    private lateinit var nameText: TextView
    private lateinit var relayNote: TextView
    private val handler = Handler(Looper.getMainLooper())
    private var pairDialog: AlertDialog? = null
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
        Native.setName(ownName(this))
        val me = Native.init(configDir(this))

        val root = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(40, 24, 40, 24) }

        root.addView(heading("This device"))
        nameText = TextView(this).apply { textSize = 16f }
        root.addView(nameText)
        root.addView(TextView(this).apply {
            text = me; textSize = 11f; typeface = android.graphics.Typeface.MONOSPACE; setTextIsSelectable(true)
        })
        root.addView(row(button("Rename") { renameDialog() }, button("Copy fingerprint") { copy(me) }))

        root.addView(heading("Pair a device"))
        root.addView(note("Scan the code `qd pair` shows on a computer, or show your own code for another device to scan. Pair with any one device: the rest of your devices follow by themselves."))
        root.addView(row(button("Scan a code") { scan() }, button("Show my code") { showMyCode() }))
        root.addView(button("Paste a pairing link") { pasteLink() })

        root.addView(heading("Receive"))
        receiverButton = button("Start receiving") {
            if (ReceiverService.running) ReceiverService.stop(this) else ReceiverService.start(this)
        }
        root.addView(receiverButton)
        root.addView(note("Saves to Downloads/QuicDrop. Devices on the same network find each other by themselves; Tailscale is optional. There is also a Quick Settings tile (add it from the tile editor)."))
        root.addView(check("Start receiving when this device turns on", Prefs.BOOT))
        root.addView(check("Browser upload page (anyone with the link can send files here)", Prefs.WEB) { restartIfRunning() })
        root.addView(button("Show the upload page link") { showUploadLink() })

        root.addView(heading("Send"))
        root.addView(row(button("Choose files…") { pickFiles(PICK_SEND) }, button("Choose a folder…") { pickTree() }))
        root.addView(button("Send my clipboard to the default device") { sendClipboard() })
        root.addView(note("Or use Share → QuicDrop from any app. Shared text goes to the other device's clipboard."))
        root.addView(check("Share goes straight to the default device (★)", Prefs.QUICK))
        root.addView(check("Send new pictures from a folder to the default device", Prefs.WATCH) { on -> if (on) watchPermission() else restartIfRunning() })
        root.addView(EditText(this).apply {
            hint = "Folder, e.g. Pictures/Screenshots or DCIM/Camera (camera backup)"
            setText(Prefs.str(this@MainActivity, Prefs.WATCH_PATH, "Pictures/Screenshots"))
            setSingleLine()
            setOnFocusChangeListener { _, focused -> if (!focused) Prefs.setStr(this@MainActivity, Prefs.WATCH_PATH, text.toString().trim().ifEmpty { "Pictures/Screenshots" }) }
        })

        root.addView(heading("Reach devices on other networks"))
        relayNote = note("")
        root.addView(relayNote)
        root.addView(button("Relay server…") { relayDialog() })

        root.addView(heading("Devices"))
        deviceList = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }
        root.addView(deviceList)
        root.addView(button("Sync the device list now") { syncNow() })
        root.addView(button("Import devices.txt…") { pickFiles(PICK_DEVICES, multiple = false) })
        root.addView(button("Add a device by hand") { addDeviceDialog() })

        root.addView(heading("Activity"))
        log = TextView(this).apply { textSize = 12f; typeface = android.graphics.Typeface.MONOSPACE }
        root.addView(log)

        setContentView(ScrollView(this).apply { addView(root) })
        showDevices()
        // A pairing link can also arrive by tapping a quicdrop:// link.
        intent?.data?.let { if (it.scheme == "quicdrop") joinWith(it.toString()) }
    }

    override fun onResume() {
        super.onResume()
        nameText.text = "Name: ${ownName(this)}"
        showRelay()
        showDevices()
        handler.post(refresh)
    }

    override fun onPause() {
        handler.removeCallbacks(refresh)
        super.onPause()
    }

    // ---------------------------------------------------------------- pairing

    private fun scan() {
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            toast("This device has no camera: use \"Paste a pairing link\"")
            return
        }
        IntentIntegrator(this).setDesiredBarcodeFormats(IntentIntegrator.QR_CODE).setPrompt("Scan the QuicDrop pairing code").setBeepEnabled(false).setOrientationLocked(false).initiateScan()
    }

    private fun pasteLink() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip?.getItemAt(0)?.text?.toString().orEmpty()
        val field = EditText(this).apply { hint = "quicdrop://pair?…"; setText(if (clip.startsWith("quicdrop://")) clip else "") }
        AlertDialog.Builder(this).setTitle("Pairing link").setView(field)
            .setPositiveButton("Pair") { _, _ -> joinWith(field.text.toString()) }
            .setNegativeButton("Cancel", null).show()
    }

    private fun joinWith(link: String) {
        toast("Pairing…")
        thread {
            val error = Native.pairJoin(configDir(this), link.trim())
            runOnUiThread {
                toast(error.ifEmpty { "Paired" })
                showDevices()
            }
        }
    }

    /** Show a QR code another device can scan, and wait for it to join. */
    private fun showMyCode() {
        val link = Native.pairStart(configDir(this))
        if (link.startsWith("error")) { toast(link); return }
        val view = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; setPadding(32, 16, 32, 0)
            addView(ImageView(this@MainActivity).apply { setImageBitmap(qr(link)) })
            addView(note("Scan this with QuicDrop on the other device, or run `qd pair '$link'` on a computer. It works once and expires in 5 minutes."))
            addView(button("Copy link") { copy(link) })
        }
        pairDialog = AlertDialog.Builder(this).setTitle("Waiting for the other device…").setView(view)
            .setNegativeButton("Cancel") { _, _ -> Native.pairCancel() }
            .setOnCancelListener { Native.pairCancel() }
            .show()
        val poll = object : Runnable {
            override fun run() {
                val state = Native.pairPoll()
                when {
                    state.startsWith("ok:") -> { pairDialog?.dismiss(); toast("Paired with ${state.removePrefix("ok:")}"); showDevices() }
                    state.startsWith("err:") -> { pairDialog?.dismiss(); toast(state.removePrefix("err:")) }
                    pairDialog?.isShowing == true -> handler.postDelayed(this, 1000)
                }
            }
        }
        handler.postDelayed(poll, 1000)
    }

    private fun showUploadLink() {
        if (!Prefs.bool(this, Prefs.WEB)) { toast("Turn on the browser upload page first"); return }
        val link = UploadServer.link(this)
        val view = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL; setPadding(32, 16, 32, 0)
            addView(ImageView(this@MainActivity).apply { setImageBitmap(qr(link)) })
            addView(TextView(this@MainActivity).apply { text = link; textSize = 12f; setTextIsSelectable(true) })
            addView(note("Open this in any browser on the same network while the receiver is running. The secret in the link lets people send files here: share it carefully."))
        }
        AlertDialog.Builder(this).setTitle("Upload page").setView(view).setPositiveButton("Close", null).show()
    }

    private fun qr(text: String): Bitmap {
        val size = 640
        val bits = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, size, size)
        val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.RGB_565)
        for (x in 0 until size) for (y in 0 until size) bmp.setPixel(x, y, if (bits[x, y]) Color.BLACK else Color.WHITE)
        return bmp
    }

    // ---------------------------------------------------------------- devices

    private fun showDevices() {
        deviceList.removeAllViews()
        val all = devices(this)
        val default = Prefs.str(this, Prefs.DEFAULT)
        if (all.isEmpty()) deviceList.addView(note("No paired devices yet."))
        for (d in all) {
            val star = if (d.name == default) "★ " else ""
            deviceList.addView(row(
                TextView(this).apply {
                    text = "$star${d.name}  ${d.addr.ifEmpty { "(found on the network)" }}${if (d.fromFile) "  [devices.txt]" else ""}"
                    layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                },
                Button(this).apply { text = "Default"; setOnClickListener { Prefs.setStr(this@MainActivity, Prefs.DEFAULT, d.name); showDevices() } },
                Button(this).apply {
                    text = "Remove"
                    setOnClickListener {
                        Native.removePeer(configDir(this@MainActivity), d.name).let { if (it.isNotEmpty()) toast(it) }
                        if (Prefs.str(this@MainActivity, Prefs.DEFAULT) == d.name) Prefs.setStr(this@MainActivity, Prefs.DEFAULT, "")
                        showDevices()
                    }
                },
            ))
        }
    }

    private fun pickTree() = startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK_TREE)

    private fun sendClipboard() {
        val device = Prefs.str(this, Prefs.DEFAULT)
        if (device.isEmpty()) { toast("Pick a default device (★) first"); return }
        val text = getSystemService(ClipboardManager::class.java).primaryClip?.getItemAt(0)?.coerceToText(this)?.toString().orEmpty()
        if (text.isEmpty()) { toast("The clipboard is empty"); return }
        thread {
            val error = Native.sendClip(configDir(this), device, text)
            runOnUiThread { toast(error.ifEmpty { "Clipboard sent to $device" }) }
        }
    }

    private fun showRelay() {
        val info = Native.relayInfo(configDir(this)).split('\t')
        relayNote.text = if (info.size < 3 || info[0].isEmpty()) "No relay: devices reach each other directly (same network or Tailscale). A relay lets devices on different networks connect; run `qd relay serve` somewhere both can reach."
        else "Relay ${info[0]} — " + info[2].ifEmpty { "not registered yet (start receiving)" }.let { if (it.startsWith("not")) it else "reachable at $it" }
    }

    private fun relayDialog() {
        val current = Native.relayInfo(configDir(this)).split('\t')
        val server = EditText(this).apply { hint = "Relay address, host:4460 (empty = no relay)"; setSingleLine(); setText(current.getOrElse(0) { "" }) }
        val secret = EditText(this).apply { hint = "Relay secret"; setSingleLine(); setText(current.getOrElse(1) { "" }) }
        val form = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(48, 16, 48, 0); addView(server); addView(secret) }
        AlertDialog.Builder(this).setTitle("Relay server").setView(form)
            .setPositiveButton("Save") { _, _ ->
                val error = Native.setRelay(configDir(this), server.text.toString(), secret.text.toString())
                toast(error.ifEmpty { "Saved. It takes effect while the receiver runs." })
                showRelay()
            }
            .setNegativeButton("Cancel", null).show()
    }

    private fun syncNow() {
        toast("Syncing…")
        thread {
            val result = Native.syncNow(configDir(this))
            runOnUiThread { toast(result); showDevices() }
        }
    }

    private fun renameDialog() {
        val field = EditText(this).apply { setText(ownName(this@MainActivity)); setSingleLine() }
        AlertDialog.Builder(this).setTitle("Name of this device").setView(field)
            .setPositiveButton("Save") { _, _ ->
                Prefs.setStr(this, Prefs.NAME, plainName(field.text.toString()))
                Native.setName(ownName(this))
                nameText.text = "Name: ${ownName(this)}"
                toast("Other devices see the new name after the receiver restarts")
            }
            .setNegativeButton("Cancel", null).show()
    }

    private fun addDeviceDialog() {
        val name = EditText(this).apply { hint = "Name (e.g. laptop)"; setSingleLine() }
        val fp = EditText(this).apply { hint = "Fingerprint (64 hex characters)"; setSingleLine() }
        val addr = EditText(this).apply { hint = "Address (optional on the same network)"; setSingleLine() }
        val form = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(48, 16, 48, 0)
            addView(name); addView(fp); addView(addr)
        }
        AlertDialog.Builder(this)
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

    // ---------------------------------------------------------------- settings

    private fun check(label: String, key: String, changed: (Boolean) -> Unit = {}) = CheckBox(this).apply {
        text = label
        isChecked = Prefs.bool(this@MainActivity, key)
        setOnCheckedChangeListener { _, on -> Prefs.setBool(this@MainActivity, key, on); changed(on) }
    }

    private fun restartIfRunning() { if (ReceiverService.running) ReceiverService.start(this) }

    private fun watchPermission() {
        val needed = arrayOf(Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO)
        if (needed.any { checkSelfPermission(it) != PackageManager.PERMISSION_GRANTED }) requestPermissions(needed, 1)
        else restartIfRunning()
        if (Prefs.str(this, Prefs.DEFAULT).isEmpty()) toast("Pick a default device (★) so there is somewhere to send to")
    }

    override fun onRequestPermissionsResult(request: Int, permissions: Array<out String>, results: IntArray) {
        if (request == 1) restartIfRunning()
    }

    // ---------------------------------------------------------------- files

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
        IntentIntegrator.parseActivityResult(request, result, data)?.contents?.let { joinWith(it); return }
        if (result != RESULT_OK || data == null) return
        val uris = data.clipData?.let { clip -> (0 until clip.itemCount).map { clip.getItemAt(it).uri } } ?: listOfNotNull(data.data)
        when (request) {
            PICK_TREE -> {
                try { contentResolver.takePersistableUriPermission(uris.first(), Intent.FLAG_GRANT_READ_URI_PERMISSION) } catch (_: Exception) {}
                startActivity(Intent(this, SendActivity::class.java).putExtra(SendActivity.EXTRA_TREE, uris.first().toString()))
            }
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

    // ---------------------------------------------------------------- small helpers

    private fun copy(text: String) {
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("QuicDrop", text))
        toast("Copied")
    }

    private fun toast(msg: String) = Toast.makeText(this, msg, Toast.LENGTH_LONG).show()
    private fun heading(t: String) = TextView(this).apply { text = t; textSize = 18f; setPadding(0, 32, 0, 8) }
    private fun note(t: String) = TextView(this).apply { text = t; textSize = 12f }
    private fun button(t: String, onClick: () -> Unit) = Button(this).apply { text = t; setOnClickListener { onClick() } }
    private fun row(vararg views: android.view.View) = LinearLayout(this).apply {
        orientation = LinearLayout.HORIZONTAL
        views.forEach { v ->
            if (v.layoutParams == null) v.layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
            addView(v)
        }
    }

    private companion object {
        const val PICK_SEND = 1
        const val PICK_DEVICES = 2
        const val PICK_TREE = 3
    }
}
