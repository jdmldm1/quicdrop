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
import android.graphics.Outline
import android.net.Uri
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.widget.Button
import android.widget.ImageView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import com.google.zxing.BarcodeFormat
import com.google.zxing.integration.android.IntentIntegrator
import com.google.zxing.qrcode.QRCodeWriter
import java.io.File
import kotlin.concurrent.thread

/** The app's one screen: a card for each thing it can do. */
class MainActivity : Activity() {
    private lateinit var ui: Ui
    private lateinit var nameText: TextView
    private lateinit var statusPill: LinearLayout
    private lateinit var receiverButton: Button
    private lateinit var updateNote: TextView
    private lateinit var relayNote: TextView
    private lateinit var deviceList: LinearLayout
    private lateinit var log: TextView

    private val handler = Handler(Looper.getMainLooper())
    private var pairDialog: AlertDialog? = null
    private var checkingForUpdate = false
    private var wasRunning: Boolean? = null   // what the button and pill show now; null = not drawn yet

    /** Every second while the screen is visible. */
    private val refresh = object : Runnable {
        override fun run() {
            log.text = Status.text().ifEmpty { "(nothing yet)" }
            val running = ReceiverService.running
            if (running != wasRunning) showRunning(running)
            handler.postDelayed(this, 1000)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ui = Ui(this)
        requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        Native.setName(ownName(this))
        val fingerprint = Native.init(configDir(this))

        val header = header()
        val page = ui.column(
            header,
            thisDeviceCard(fingerprint),
            pairCard(),
            receiveCard(),
            sendCard(),
            updateCard(),
            relayCard(),
            devicesCard(),
            activityCard(),
        )
        show(page, header)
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

    // ---------------------------------------------------------------- the page

    private fun show(page: LinearLayout, header: View) {
        val scroll = ScrollView(this).apply { clipToPadding = false; addView(page) }
        // Edge-to-edge: the gradient runs under the status bar; the last card clears the navigation bar.
        @Suppress("DEPRECATION")
        scroll.setOnApplyWindowInsetsListener { _, insets ->
            header.setPadding(ui.dp(20), ui.dp(24) + insets.systemWindowInsetTop, ui.dp(20), ui.dp(28))
            page.setPadding(0, 0, 0, ui.dp(12) + insets.systemWindowInsetBottom)
            insets
        }
        // Nothing may take focus on its own: a focused text box makes the ScrollView scroll to it whenever the layout
        // changes (the page used to jump away from where you were), and nothing else should be typed into by surprise.
        page.isFocusable = true
        page.isFocusableInTouchMode = true
        page.descendantFocusability = ViewGroup.FOCUS_BEFORE_DESCENDANTS
        setContentView(scroll)
        page.requestFocus()
        scroll.requestApplyInsets()   // so the header clears the status bar from the first frame
    }

    /** The icon's gradient, the icon, this device's name, and whether the receiver is on. */
    private fun header(): View {
        val icon = ImageView(this).apply {
            setImageResource(R.mipmap.ic_launcher)
            layoutParams = LinearLayout.LayoutParams(ui.dp(52), ui.dp(52)).apply { marginEnd = ui.dp(14) }
            clipToOutline = true
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) =
                    outline.setRoundRect(0, 0, view.width, view.height, ui.dp(14).toFloat())
            }
        }
        val title = TextView(this).apply {
            text = "QuicDrop"; textSize = 24f; typeface = Ui.BOLD; setTextColor(Color.WHITE)
        }
        nameText = TextView(this).apply { textSize = 13f; alpha = 0.9f; setTextColor(Color.WHITE) }
        statusPill = LinearLayout(this)
        return LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            val round = ui.dp(28).toFloat()
            background = ui.gradient().apply { cornerRadii = floatArrayOf(0f, 0f, 0f, 0f, round, round, round, round) }
            setPadding(ui.dp(20), ui.dp(24), ui.dp(20), ui.dp(28))
            layoutParams = ui.fullWidth { bottomMargin = ui.dp(16) }
            addView(icon)
            addView(ui.column(title, nameText), LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            addView(statusPill)
        }
    }

    private fun thisDeviceCard(fingerprint: String) = ui.card(
        "This device",
        ui.mono(fingerprint),
        ui.row(ui.button("Rename") { renameDialog() }, ui.button("Copy fingerprint") { copy(fingerprint) }),
    )

    private fun pairCard() = ui.card(
        "Pair a device",
        ui.note(
            "Scan the code `qd pair` shows on a computer, or show your own code for another device to scan. " +
                "Pair with any one device: the rest of your devices follow by themselves.",
        ),
        ui.row(ui.button("Scan a code", Kind.PRIMARY) { scan() }, ui.button("Show my code") { showMyCode() }),
        ui.button("Paste a pairing link", Kind.TEXT) { pasteLink() },
    )

    private fun receiveCard(): View {
        receiverButton = ui.button("Start receiving", Kind.PRIMARY) { ReceiverService.toggle(this) }
        return ui.card(
            "Receive",
            receiverButton,
            ui.button("Open received files") { Downloads.openFolder(this) },
            ui.gap(10),
            ui.note(
                "Saves to Downloads/QuicDrop. Devices on the same network find each other by themselves; Tailscale is " +
                    "optional. There is also a Quick Settings tile (add it from the tile editor).",
            ),
            setting("Start receiving when this device turns on", Prefs.BOOT),
            setting("Browser upload page (anyone with the link can send files here)", Prefs.WEB) { restartIfRunning() },
            ui.row(
                ui.button("Share upload link", Kind.PRIMARY) { shareUploadLink() },
                ui.button("Show link & QR") { showUploadLink() },
            ),
        )
    }

    private fun sendCard(): View {
        val folder = ui.input("Folder, e.g. Pictures/Screenshots or DCIM/Camera", Prefs.watchPath(this))
        folder.setOnFocusChangeListener { _, focused ->
            if (!focused) Prefs.setStr(this, Prefs.WATCH_PATH, folder.text.toString().trim().ifEmpty { Prefs.SCREENSHOTS })
        }
        return ui.card(
            "Send",
            ui.row(
                ui.button("Choose files…", Kind.PRIMARY) { pickFiles(PICK_SEND) },
                ui.button("Choose a folder…") { pickFolder() },
            ),
            ui.button("Send my clipboard to the default device") { sendClipboard() },
            ui.gap(10),
            ui.note("Or use Share → QuicDrop from any app. Shared text goes to the other device's clipboard."),
            setting("Share goes straight to the default device (★)", Prefs.QUICK),
            setting("Send new pictures from a folder to the default device", Prefs.WATCH) { on ->
                if (on) startWatching() else restartIfRunning()
            },
            folder,
        )
    }

    private fun updateCard(): View {
        updateNote = ui.note(
            "Version ${Updater.currentVersion(this)}. " +
                "Any computer you have paired with can hand this app its newest version.",
        )
        return ui.card("App update", updateNote, ui.button("Check for an update") { checkForUpdate(manual = true) })
    }

    private fun relayCard(): View {
        relayNote = ui.note("")
        return ui.card("Other networks", relayNote, ui.button("Relay server…") { relayDialog() })
    }

    private fun devicesCard(): View {
        deviceList = ui.column()
        return ui.card(
            "Devices",
            deviceList,
            ui.gap(6),
            ui.button("Sync the device list now") { syncNow() },
            ui.row(
                ui.button("Import devices.txt…") { pickFiles(PICK_DEVICES, multiple = false) },
                ui.button("Add by hand") { addDeviceDialog() },
            ),
        )
    }

    private fun activityCard(): View {
        log = ui.mono("").apply { textSize = 12f }
        return ui.card("Activity", log)
    }

    private fun showRunning(running: Boolean) {
        wasRunning = running
        receiverButton.text = if (running) "Stop receiving" else "Start receiving"
        ui.style(receiverButton, if (running) Kind.DANGER else Kind.PRIMARY)
        statusPill.removeAllViews()
        statusPill.addView(if (running) ui.pill("Receiving", 0xFF4ADE80) else ui.pill("Not receiving", 0xFFCBD5E1))
    }

    // ---------------------------------------------------------------- pairing

    private fun scan() {
        if (!packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
            return toast("This device has no camera: use \"Paste a pairing link\"")
        }
        IntentIntegrator(this)
            .setDesiredBarcodeFormats(IntentIntegrator.QR_CODE)
            .setPrompt("Scan the QuicDrop pairing code")
            .setBeepEnabled(false)
            .setOrientationLocked(false)
            .initiateScan()
    }

    private fun pasteLink() {
        val copied = clipboardItem()?.text?.toString().orEmpty()
        val link = ui.input("quicdrop://pair?…", if (copied.startsWith("quicdrop://")) copied else "")
        dialog("Pairing link", link)
            .setPositiveButton("Pair") { _, _ -> joinWith(link.text.toString()) }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun joinWith(link: String) {
        toast("Pairing…")
        inBackground({ Native.pairJoin(configDir(this), link.trim()) }) { error ->
            toast(error.ifEmpty { "Paired" })
            showDevices()
        }
    }

    /** Show a QR code another device can scan, and wait for it to join. */
    private fun showMyCode() {
        val link = Native.pairStart(configDir(this))
        if (link.startsWith("error")) return toast(link)
        val help = "Scan this with QuicDrop on the other device, or run `qd pair '$link'` on a computer. " +
            "It works once and expires in 5 minutes."
        val shown = dialog("Waiting for the other device…", qr(link), ui.note(help), ui.button("Copy link") { copy(link) })
            .setNegativeButton("Cancel") { _, _ -> Native.pairCancel() }
            .setOnCancelListener { Native.pairCancel() }
            .show()
        pairDialog = shown
        handler.postDelayed({ pollPairing() }, 1000)
    }

    private fun pollPairing() {
        val state = Native.pairPoll()
        when {
            state.startsWith("ok:") -> {
                pairDialog?.dismiss()
                toast("Paired with ${state.removePrefix("ok:")}")
                showDevices()
            }
            state.startsWith("err:") -> {
                pairDialog?.dismiss()
                toast(state.removePrefix("err:"))
            }
            pairDialog?.isShowing == true -> handler.postDelayed({ pollPairing() }, 1000)
        }
    }

    // ---------------------------------------------------------------- the upload page

    /** The upload page's address, or null (and a hint) if the page is off. */
    private fun uploadLink(): String? {
        if (Prefs.bool(this, Prefs.WEB)) return UploadServer.link(this)
        toast("Turn on the browser upload page first")
        return null
    }

    private fun showUploadLink() {
        val link = uploadLink() ?: return
        val help = "Open this in any browser on the same network while the receiver is running. " +
            "The secret in the link lets people send files here: share it carefully."
        dialog("Upload page", qr(link), ui.mono(link), ui.note(help))
            .setPositiveButton("Share") { _, _ -> shareUploadLink() }
            .setNegativeButton("Close", null)
            .show()
    }

    /** Hand the upload page link to the share sheet (messages, mail, nearby devices...). */
    private fun shareUploadLink() {
        val link = uploadLink() ?: return
        val send = Intent(Intent.ACTION_SEND).setType("text/plain")
            .putExtra(Intent.EXTRA_SUBJECT, "QuicDrop upload page")
            .putExtra(Intent.EXTRA_TEXT, link)
        startActivity(Intent.createChooser(send, "Share the upload page link"))
    }

    // ---------------------------------------------------------------- devices

    private fun showDevices() {
        deviceList.removeAllViews()
        val all = devices(this)
        if (all.isEmpty()) deviceList.addView(ui.note("No paired devices yet."))
        val default = Prefs.str(this, Prefs.DEFAULT)
        for (device in all) deviceList.addView(deviceView(device, isDefault = device.name == default))
    }

    private fun deviceView(device: Device, isDefault: Boolean): View {
        val name = ui.label(if (isDefault) "★ ${device.name}" else device.name).apply { typeface = Ui.MEDIUM }
        val where = device.addr.ifEmpty { "found on the network" } + if (device.fromFile) " · devices.txt" else ""
        val actions = LinearLayout(this).apply { gravity = Gravity.END }
        if (!isDefault) actions.addView(ui.button("Make default", Kind.TEXT) { makeDefault(device) }, ui.wrapped())
        val remove = ui.button("Remove", Kind.TEXT) { remove(device) }.apply { setTextColor(ui.danger) }
        actions.addView(remove, ui.wrapped())
        return ui.column(name, ui.note(where), actions).apply {
            background =
                if (isDefault) ui.shape(ui.fade(ui.accent, 0x1A), 14, ui.accent) else ui.shape(ui.field, 14, ui.line)
            setPadding(ui.dp(14), ui.dp(12), ui.dp(14), ui.dp(6))
            layoutParams = ui.fullWidth { bottomMargin = ui.dp(8) }
        }
    }

    private fun makeDefault(device: Device) {
        Prefs.setStr(this, Prefs.DEFAULT, device.name)
        showDevices()
    }

    private fun remove(device: Device) {
        val error = Native.removePeer(configDir(this), device.name)
        if (error.isNotEmpty()) toast(error)
        if (Prefs.str(this, Prefs.DEFAULT) == device.name) Prefs.setStr(this, Prefs.DEFAULT, "")
        showDevices()
    }

    private fun syncNow() {
        toast("Syncing…")
        inBackground({ Native.syncNow(configDir(this)) }) { result ->
            toast(result)
            showDevices()
        }
    }

    private fun addDeviceDialog() {
        val name = ui.input("Name (e.g. laptop)")
        val fingerprint = ui.input("Fingerprint (64 hex characters)")
        val address = ui.input("Address (optional on the same network)")
        dialog("Add a device", name, fingerprint, address)
            .setPositiveButton("Add") { _, _ ->
                val (n, f, a) = listOf(name, fingerprint, address).map { it.text.toString() }
                val error = Native.addPeer(configDir(this), n, f, a)
                if (error.isNotEmpty()) toast(error)
                showDevices()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    /** Keep a private copy of devices.txt and point the core at it (it is re-read live). */
    private fun importDevices(uri: Uri) {
        val copy = File(configDir(this), "devices.txt")
        copyToFile(uri, copy)
        val error = Native.setDevicesFile(configDir(this), copy.path)
        toast(error.ifEmpty { "devices.txt imported" })
        showDevices()
    }

    // ---------------------------------------------------------------- settings

    /** A switch for the on/off setting `key`. */
    private fun setting(label: String, key: String, changed: (Boolean) -> Unit = {}) =
        ui.toggle(label, Prefs.bool(this, key)) { on ->
            Prefs.setBool(this, key, on)
            changed(on)
        }

    private fun restartIfRunning() {
        if (ReceiverService.running) ReceiverService.start(this)
    }

    private fun startWatching() {
        val needed = arrayOf(Manifest.permission.READ_MEDIA_IMAGES, Manifest.permission.READ_MEDIA_VIDEO)
        val granted = needed.all { checkSelfPermission(it) == PackageManager.PERMISSION_GRANTED }
        if (granted) restartIfRunning() else requestPermissions(needed, ASK_MEDIA)
        if (Prefs.str(this, Prefs.DEFAULT).isEmpty()) toast("Pick a default device (★) so there is somewhere to send to")
    }

    override fun onRequestPermissionsResult(request: Int, permissions: Array<out String>, results: IntArray) {
        if (request == ASK_MEDIA) restartIfRunning()
    }

    private fun renameDialog() {
        val name = ui.input("Name", ownName(this))
        dialog("Name of this device", name)
            .setPositiveButton("Save") { _, _ ->
                Prefs.setStr(this, Prefs.NAME, plainName(name.text.toString()))
                Native.setName(ownName(this))
                nameText.text = ownName(this)
                toast("Other devices see the new name after the receiver restarts")
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun showRelay() {
        val relay = relay(this)
        relayNote.text = when {
            relay == null -> "No relay: devices reach each other directly (same network or Tailscale). A relay lets " +
                "devices on different networks connect; run `qd relay serve` somewhere both can reach."
            relay.addr.isEmpty() -> "Relay ${relay.server} — not registered yet (start receiving)"
            else -> "Relay ${relay.server} — reachable at ${relay.addr}"
        }
    }

    private fun relayDialog() {
        val relay = relay(this)
        val server = ui.input("Relay address, host:4460 (empty = no relay)", relay?.server.orEmpty())
        val secret = ui.input("Relay secret", relay?.secret.orEmpty())
        dialog("Relay server", server, secret)
            .setPositiveButton("Save") { _, _ ->
                val error = Native.setRelay(configDir(this), server.text.toString(), secret.text.toString())
                toast(error.ifEmpty { "Saved. It takes effect while the receiver runs." })
                showRelay()
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    // ---------------------------------------------------------------- sending

    private fun sendClipboard() {
        val device = Prefs.str(this, Prefs.DEFAULT)
        if (device.isEmpty()) return toast("Pick a default device (★) first")
        val text = clipboardItem()?.coerceToText(this)?.toString().orEmpty()
        if (text.isEmpty()) return toast("The clipboard is empty")
        inBackground({ Native.sendClip(configDir(this), device, text) }) { error ->
            toast(error.ifEmpty { "Clipboard sent to $device" })
        }
    }

    private fun pickFiles(request: Int, multiple: Boolean = true) {
        val pick = Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("*/*")
            .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multiple)
        startActivityForResult(pick, request)
    }

    private fun pickFolder() = startActivityForResult(Intent(Intent.ACTION_OPEN_DOCUMENT_TREE), PICK_FOLDER)

    @Deprecated("fine for a single-screen app")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        IntentIntegrator.parseActivityResult(request, result, data)?.contents?.let { return joinWith(it) }
        if (result != RESULT_OK || data == null) return
        val uris = data.clipData?.let { clip -> List(clip.itemCount) { clip.getItemAt(it).uri } } ?: listOfNotNull(data.data)
        when (request) {
            PICK_SEND -> sendFiles(uris)
            PICK_FOLDER -> sendFolder(uris.first())
            PICK_DEVICES -> importDevices(uris.first())
        }
    }

    private fun sendFiles(uris: List<Uri>) {
        // The clip data is what passes on the permission to read the files.
        val clip = ClipData.newRawUri("files", uris.first())
        uris.drop(1).forEach { clip.addItem(ClipData.Item(it)) }
        val send = Intent(this, SendActivity::class.java)
            .setAction(Intent.ACTION_SEND_MULTIPLE)
            .putParcelableArrayListExtra(Intent.EXTRA_STREAM, ArrayList(uris))
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        send.clipData = clip
        startActivity(send)
    }

    private fun sendFolder(tree: Uri) {
        try {
            contentResolver.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION)
        } catch (_: Exception) {
            // Not every provider offers a lasting permission; the one we have lasts long enough to send.
        }
        startActivity(Intent(this, SendActivity::class.java).putExtra(SendActivity.EXTRA_TREE, tree.toString()))
    }

    // ---------------------------------------------------------------- app update

    /** Ask the paired devices for a newer app. Quietly, at most every few hours, unless the button was pressed. */
    private fun checkForUpdate(manual: Boolean) {
        if (checkingForUpdate) return
        if (!manual) {
            val sinceLast = System.currentTimeMillis() - Prefs.long(this, Prefs.UPDATE_CHECKED)
            if (sinceLast < UPDATE_INTERVAL_MS || devices(this).isEmpty()) return
        }
        checkingForUpdate = true
        if (manual) updateNote.text = "Checking…"
        inBackground({
            val outcome = Updater.check(this) { step -> if (manual) runOnUiThread { updateNote.text = step } }
            Prefs.setLong(this, Prefs.UPDATE_CHECKED, System.currentTimeMillis())
            outcome
        }) { (found, message) ->
            checkingForUpdate = false
            if (found != null) offerUpdate(found)
            else updateNote.text = "Version ${Updater.currentVersion(this)}. $message"
        }
    }

    private fun offerUpdate(found: Updater.Found) {
        updateNote.text = "Version ${found.version} is ready (from ${found.from})."
        AlertDialog.Builder(this)
            .setTitle("Update QuicDrop?")
            .setMessage(
                "Version ${found.version} came from ${found.from}. You are on ${Updater.currentVersion(this)}. " +
                    "Receiving stops for a moment while it installs.",
            )
            .setPositiveButton("Install") { _, _ -> updateNote.text = Updater.install(this, found.file) }
            .setNegativeButton("Later", null)
            .show()
    }

    // ---------------------------------------------------------------- small helpers

    /** A dialog with `views` one above the other; add buttons and show it. */
    private fun dialog(title: String, vararg views: View): AlertDialog.Builder {
        val content = ui.column(*views).apply { setPadding(ui.dp(20), ui.dp(8), ui.dp(20), 0) }
        return AlertDialog.Builder(this).setTitle(title).setView(content)
    }

    private fun qr(text: String): ImageView {
        val size = 640
        val bits = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, size, size)
        val image = Bitmap.createBitmap(size, size, Bitmap.Config.RGB_565)
        for (x in 0 until size) for (y in 0 until size) image.setPixel(x, y, if (bits[x, y]) Color.BLACK else Color.WHITE)
        return ImageView(this).apply { setImageBitmap(image) }
    }

    /** Run `work` (which may block) off the main thread, then `done` with its result back on it. */
    private fun <T> inBackground(work: () -> T, done: (T) -> Unit) {
        thread {
            val result = work()
            runOnUiThread { done(result) }
        }
    }

    private fun clipboardItem(): ClipData.Item? = getSystemService(ClipboardManager::class.java).primaryClip?.getItemAt(0)

    private fun copy(text: String) {
        getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("QuicDrop", text))
        toast("Copied")
    }

    private fun toast(message: String) = Toast.makeText(this, message, Toast.LENGTH_LONG).show()

    private companion object {
        // Requests to other screens.
        const val PICK_SEND = 1
        const val PICK_DEVICES = 2
        const val PICK_FOLDER = 3

        // Permission requests.
        const val ASK_MEDIA = 1

        const val UPDATE_INTERVAL_MS = 6 * 3600_000L
    }
}
