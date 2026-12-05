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
    private lateinit var ui: Ui
    private lateinit var receiverButton: Button
    private lateinit var statusPill: LinearLayout
    private lateinit var deviceList: LinearLayout
    private lateinit var log: TextView
    private lateinit var nameText: TextView
    private lateinit var relayNote: TextView
    private val handler = Handler(Looper.getMainLooper())
    private var pairDialog: AlertDialog? = null
    private var wasRunning: Boolean? = null
    private val refresh = object : Runnable {
        override fun run() {
            log.text = Status.text().ifEmpty { "(nothing yet)" }
            val running = ReceiverService.running
            receiverButton.text = if (running) "Stop receiving" else "Start receiving"
            if (running != wasRunning) {
                wasRunning = running
                ui.style(receiverButton, if (running) Kind.DANGER else Kind.PRIMARY)
                statusPill.removeAllViews()
                statusPill.addView(ui.pill(if (running) "Receiving" else "Not receiving", if (running) 0xFF4ADE80.toInt() else 0xFFCBD5E1.toInt()))
            }
            handler.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ui = Ui(this)
        requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        Native.setName(ownName(this))
        val me = Native.init(configDir(this))

        val page = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        // Header: the icon's gradient, the icon, and whether the receiver is on.
        nameText = TextView(this).apply { textSize = 13f; setTextColor(0xFFFFFFFF.toInt()); alpha = 0.9f }
        statusPill = LinearLayout(this)
        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL; gravity = android.view.Gravity.CENTER_VERTICAL
            background = ui.gradient().apply { cornerRadii = floatArrayOf(0f, 0f, 0f, 0f, ui.dp(28).toFloat(), ui.dp(28).toFloat(), ui.dp(28).toFloat(), ui.dp(28).toFloat()) }
            setPadding(ui.dp(20), ui.dp(24), ui.dp(20), ui.dp(28))
            addView(ImageView(this@MainActivity).apply {
                setImageResource(R.mipmap.ic_launcher)
                layoutParams = LinearLayout.LayoutParams(ui.dp(52), ui.dp(52)).apply { marginEnd = ui.dp(14) }
                clipToOutline = true
                outlineProvider = object : android.view.ViewOutlineProvider() {
                    override fun getOutline(v: android.view.View, o: android.graphics.Outline) = o.setRoundRect(0, 0, v.width, v.height, ui.dp(14).toFloat())
                }
            })
            addView(LinearLayout(this@MainActivity).apply {
                orientation = LinearLayout.VERTICAL
                layoutParams = LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f)
                addView(TextView(this@MainActivity).apply {
                    text = "QuicDrop"; textSize = 24f; setTextColor(0xFFFFFFFF.toInt()); typeface = android.graphics.Typeface.create("sans-serif-medium", android.graphics.Typeface.BOLD)
                })
                addView(nameText)
            })
            addView(statusPill)
        }
        page.addView(header, LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { bottomMargin = ui.dp(16) })

        fun section(title: String, build: LinearLayout.() -> Unit) {
            page.addView(ui.card().apply { addView(ui.heading(title)); build() })
        }

        section("This device") {
            addView(ui.mono(me))
            addView(ui.row(ui.button("Rename") { renameDialog() }, ui.button("Copy fingerprint") { copy(me) }))
        }

        section("Pair a device") {
            addView(ui.note("Scan the code `qd pair` shows on a computer, or show your own code for another device to scan. Pair with any one device: the rest of your devices follow by themselves."))
            addView(ui.row(ui.button("Scan a code", Kind.PRIMARY) { scan() }, ui.button("Show my code") { showMyCode() }))
            addView(ui.button("Paste a pairing link", Kind.TEXT) { pasteLink() })
        }

        section("Receive") {
            receiverButton = ui.button("Start receiving", Kind.PRIMARY) {
                if (ReceiverService.running) ReceiverService.stop(this@MainActivity) else ReceiverService.start(this@MainActivity)
            }
            addView(receiverButton)
            addView(ui.button("Open received files") { ReceiverService.openReceivedFolder(this@MainActivity) })
            addView(ui.gap(10))
            addView(ui.note("Saves to Downloads/QuicDrop. Devices on the same network find each other by themselves; Tailscale is optional. There is also a Quick Settings tile (add it from the tile editor)."))
            addView(check("Start receiving when this device turns on", Prefs.BOOT))
            addView(check("Browser upload page (anyone with the link can send files here)", Prefs.WEB) { restartIfRunning() })
            addView(ui.row(ui.button("Share upload link", Kind.PRIMARY) { shareUploadLink() }, ui.button("Show link & QR") { showUploadLink() }))
        }

        section("Send") {
            addView(ui.row(ui.button("Choose files…", Kind.PRIMARY) { pickFiles(PICK_SEND) }, ui.button("Choose a folder…") { pickTree() }))
            addView(ui.button("Send my clipboard to the default device") { sendClipboard() })
            addView(ui.gap(10))
            addView(ui.note("Or use Share → QuicDrop from any app. Shared text goes to the other device's clipboard."))
            addView(check("Share goes straight to the default device (★)", Prefs.QUICK))
            addView(check("Send new pictures from a folder to the default device", Prefs.WATCH) { on -> if (on) watchPermission() else restartIfRunning() })
            addView(ui.input("Folder, e.g. Pictures/Screenshots or DCIM/Camera", Prefs.str(this@MainActivity, Prefs.WATCH_PATH, "Pictures/Screenshots")).apply {
                setOnFocusChangeListener { _, focused -> if (!focused) Prefs.setStr(this@MainActivity, Prefs.WATCH_PATH, text.toString().trim().ifEmpty { "Pictures/Screenshots" }) }
            })
        }

        section("App update") {
            updateNote = ui.note("Version ${Updater.currentVersion(this@MainActivity)}. Any computer you have paired with can hand this app its newest version.")
            addView(updateNote)
            addView(ui.button("Check for an update") { checkForUpdate(manual = true) })
        }

        section("Other networks") {
            relayNote = ui.note("")
            addView(relayNote)
            addView(ui.button("Relay server…") { relayDialog() })
        }

        section("Devices") {
            deviceList = LinearLayout(this@MainActivity).apply { orientation = LinearLayout.VERTICAL }
            addView(deviceList)
            addView(ui.gap(6))
            addView(ui.button("Sync the device list now") { syncNow() })
            addView(ui.row(ui.button("Import devices.txt…") { pickFiles(PICK_DEVICES, multiple = false) }, ui.button("Add by hand") { addDeviceDialog() }))
        }

        section("Activity") {
            log = ui.mono("").apply { textSize = 12f }
            addView(log)
        }

        val scroll = ScrollView(this).apply { clipToPadding = false; addView(page) }
        // Edge-to-edge: the gradient runs under the status bar; the last card clears the navigation bar.
        scroll.setOnApplyWindowInsetsListener { _, insets ->
            @Suppress("DEPRECATION")
            header.setPadding(ui.dp(20), ui.dp(24) + insets.systemWindowInsetTop, ui.dp(20), ui.dp(28))
            @Suppress("DEPRECATION")
            page.setPadding(0, 0, 0, ui.dp(12) + insets.systemWindowInsetBottom)
            insets
        }
        // Nothing may take focus on its own: a focused text box makes the ScrollView scroll to it whenever the layout
        // changes (the page used to jump away from where you were), and nothing else should be typed into by surprise.
        page.isFocusable = true
        page.isFocusableInTouchMode = true
        page.descendantFocusability = android.view.ViewGroup.FOCUS_BEFORE_DESCENDANTS
        setContentView(scroll)
        page.requestFocus()
        scroll.requestApplyInsets()   // so the header clears the status bar from the first frame
        showDevices()
        // A pairing link can also arrive by tapping a quicdrop:// link.
        intent?.data?.let { if (it.scheme == "quicdrop") joinWith(it.toString()) }
    }

    override fun onResume() {
        super.onResume()
        checkForUpdate(manual = false)
        nameText.text = ownName(this)
        showRelay()
        showDevices()
        Shortcuts.publish(this)
        wasRunning = null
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
        val field = ui.input("quicdrop://pair?…", if (clip.startsWith("quicdrop://")) clip else "")
        val box = LinearLayout(this).apply { setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0); addView(field) }
        AlertDialog.Builder(this).setTitle("Pairing link").setView(box)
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
            orientation = LinearLayout.VERTICAL; setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0)
            addView(ImageView(this@MainActivity).apply { setImageBitmap(qr(link)) })
            addView(ui.note("Scan this with QuicDrop on the other device, or run `qd pair '$link'` on a computer. It works once and expires in 5 minutes."))
            addView(ui.button("Copy link") { copy(link) })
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
            orientation = LinearLayout.VERTICAL; setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0)
            addView(ImageView(this@MainActivity).apply { setImageBitmap(qr(link)) })
            addView(ui.mono(link))
            addView(ui.note("Open this in any browser on the same network while the receiver is running. The secret in the link lets people send files here: share it carefully."))
        }
        AlertDialog.Builder(this).setTitle("Upload page").setView(view)
            .setPositiveButton("Share") { _, _ -> shareUploadLink() }
            .setNegativeButton("Close", null).show()
    }

    /** Hand the upload page link to the share sheet (messages, mail, nearby devices...). */
    private fun shareUploadLink() {
        if (!Prefs.bool(this, Prefs.WEB)) { toast("Turn on the browser upload page first"); return }
        val link = UploadServer.link(this)
        val send = Intent(Intent.ACTION_SEND).setType("text/plain")
            .putExtra(Intent.EXTRA_SUBJECT, "QuicDrop upload page")
            .putExtra(Intent.EXTRA_TEXT, link)
        startActivity(Intent.createChooser(send, "Share the upload page link"))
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
        if (all.isEmpty()) deviceList.addView(ui.note("No paired devices yet."))
        for (d in all) {
            val isDefault = d.name == default
            val where = d.addr.ifEmpty { "found on the network" } + if (d.fromFile) " · devices.txt" else ""
            deviceList.addView(LinearLayout(this).apply {
                orientation = LinearLayout.VERTICAL
                background = ui.shape(if (isDefault) ui.accent and 0x00FFFFFF or 0x1A000000 else ui.field, 14, if (isDefault) ui.accent else ui.line)
                setPadding(ui.dp(14), ui.dp(12), ui.dp(14), ui.dp(6))
                layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT).apply { bottomMargin = ui.dp(8) }
                addView(ui.label((if (isDefault) "★ " else "") + d.name, 16f).apply { typeface = android.graphics.Typeface.create("sans-serif-medium", android.graphics.Typeface.NORMAL) })
                addView(ui.note(where))
                addView(LinearLayout(this@MainActivity).apply {
                    orientation = LinearLayout.HORIZONTAL; gravity = android.view.Gravity.END
                    if (!isDefault) addView(ui.button("Make default", Kind.TEXT) { Prefs.setStr(this@MainActivity, Prefs.DEFAULT, d.name); showDevices() }.apply { layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT) })
                    addView(ui.button("Remove", Kind.TEXT) {
                        Native.removePeer(configDir(this@MainActivity), d.name).let { if (it.isNotEmpty()) toast(it) }
                        if (Prefs.str(this@MainActivity, Prefs.DEFAULT) == d.name) Prefs.setStr(this@MainActivity, Prefs.DEFAULT, "")
                        showDevices()
                    }.apply { setTextColor(ui.danger); layoutParams = LinearLayout.LayoutParams(LinearLayout.LayoutParams.WRAP_CONTENT, LinearLayout.LayoutParams.WRAP_CONTENT) })
                })
            })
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
        val server = ui.input("Relay address, host:4460 (empty = no relay)", current.getOrElse(0) { "" })
        val secret = ui.input("Relay secret", current.getOrElse(1) { "" })
        val form = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL; setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0); addView(server); addView(secret) }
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
        val field = ui.input("Name", ownName(this@MainActivity))
        val box = LinearLayout(this).apply { setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0); addView(field) }
        AlertDialog.Builder(this).setTitle("Name of this device").setView(box)
            .setPositiveButton("Save") { _, _ ->
                Prefs.setStr(this, Prefs.NAME, plainName(field.text.toString()))
                Native.setName(ownName(this))
                nameText.text = ownName(this)
                toast("Other devices see the new name after the receiver restarts")
            }
            .setNegativeButton("Cancel", null).show()
    }

    private fun addDeviceDialog() {
        val name = ui.input("Name (e.g. laptop)")
        val fp = ui.input("Fingerprint (64 hex characters)")
        val addr = ui.input("Address (optional on the same network)")
        val form = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0)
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

    private fun check(label: String, key: String, changed: (Boolean) -> Unit = {}) =
        ui.toggle(label, Prefs.bool(this, key)) { on -> Prefs.setBool(this, key, on); changed(on) }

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

    private lateinit var updateNote: TextView
    private var checking = false

    /** Ask the paired devices for a newer app. Quietly, at most every few hours, unless the button was pressed. */
    private fun checkForUpdate(manual: Boolean) {
        val now = System.currentTimeMillis()
        if (checking || (!manual && now - Prefs.long(this, "update_checked") < 6 * 3600_000L)) return
        if (!manual && devices(this).isEmpty()) return
        checking = true
        if (manual) updateNote.text = "Checking…"
        thread {
            val (found, message) = Updater.check(this) { m -> if (manual) runOnUiThread { updateNote.text = m } }
            Prefs.setLong(this, "update_checked", System.currentTimeMillis())
            runOnUiThread {
                checking = false
                if (found == null) {
                    updateNote.text = "Version ${Updater.currentVersion(this)}. $message"
                    return@runOnUiThread
                }
                updateNote.text = "Version ${found.version} is ready (from ${found.from})."
                android.app.AlertDialog.Builder(this)
                    .setTitle("Update QuicDrop?")
                    .setMessage("Version ${found.version} came from ${found.from}. You are on ${Updater.currentVersion(this)}. Receiving stops for a moment while it installs.")
                    .setPositiveButton("Install") { _, _ -> updateNote.text = Updater.install(this, found.file) }
                    .setNegativeButton("Later", null)
                    .show()
            }
        }
    }

    private fun toast(msg: String) = Toast.makeText(this, msg, Toast.LENGTH_LONG).show()

    private companion object {
        const val PICK_SEND = 1
        const val PICK_DEVICES = 2
        const val PICK_TREE = 3
    }
}
