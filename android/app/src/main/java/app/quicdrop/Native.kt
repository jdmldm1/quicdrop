package app.quicdrop

import android.content.Context
import android.provider.Settings
import java.io.File

/** The Rust core (crates/android). Fallible calls return "" on success, else the error message. */
object Native {
    init { System.loadLibrary("quicdrop_android") }

    external fun init(dir: String): String
    external fun peers(dir: String): String
    external fun addPeer(dir: String, name: String, fingerprint: String, addr: String): String
    external fun removePeer(dir: String, name: String): String
    external fun setDevicesFile(dir: String, file: String): String
    external fun startReceiver(dir: String, out: String, port: Int): String
    external fun stopReceiver()
    external fun send(dir: String, peer: String, file: String): String
    external fun drainLog(): String
    external fun setName(name: String)
    external fun addresses(): String
    external fun pairJoin(dir: String, link: String): String
    external fun pairStart(dir: String): String
    external fun pairPoll(): String
    external fun pairCancel()
    external fun syncNow(dir: String): String
    external fun sendClip(dir: String, peer: String, text: String): String
    external fun setRelay(dir: String, server: String, secret: String): String
    external fun relayInfo(dir: String): String
    external fun progress(): String
    /** `updated <version>`, `none`, or `error: ...` after asking a paired device for a newer app, saved to `out`. */
    external fun fetchApp(dir: String, peer: String, have: Long, out: String): String
}

class Device(val name: String, val addr: String, val fingerprint: String, val fromFile: Boolean)

/** Config directory (identity, peers, devices.txt) in app-private storage. */
fun configDir(context: Context): String = File(context.filesDir, "quicdrop").apply { mkdirs() }.path

fun devices(context: Context): List<Device> =
    Native.peers(configDir(context)).lines().filter { it.isNotBlank() }.map {
        val f = it.split('\t')
        Device(f[0], f.getOrElse(1) { "" }, f.getOrElse(2) { "" }, f.getOrElse(3) { "0" } == "1")
    }

/** Small persistent settings. */
object Prefs {
    const val BOOT = "boot"            // start the receiver when the device boots
    const val QUICK = "quick"          // Share -> QuicDrop sends straight to the default device
    const val DEFAULT = "default"      // name of the default device
    const val WATCH = "watch"          // auto-send new pictures from WATCH_PATH to the default device
    const val WATCH_PATH = "watch_path"
    const val WEB = "web"              // serve the browser upload page (TCP 4456) while receiving
    const val WEB_TOKEN = "web_token"
    const val NAME = "name"

    private fun sp(c: Context) = c.getSharedPreferences("quicdrop", Context.MODE_PRIVATE)
    fun bool(c: Context, k: String) = sp(c).getBoolean(k, false)
    fun setBool(c: Context, k: String, v: Boolean) = sp(c).edit().putBoolean(k, v).apply()
    fun str(c: Context, k: String, d: String = "") = sp(c).getString(k, d) ?: d
    fun setStr(c: Context, k: String, v: String) = sp(c).edit().putString(k, v).apply()
    fun long(c: Context, k: String, d: Long = 0) = sp(c).getLong(k, d)
    fun setLong(c: Context, k: String, v: Long) = sp(c).edit().putLong(k, v).apply()
}

/** The name other devices see: what the user chose, else the phone's own name, in plain characters. */
fun ownName(c: Context): String {
    val chosen = Prefs.str(c, Prefs.NAME)
    val raw = chosen.ifEmpty { Settings.Global.getString(c.contentResolver, "device_name") ?: android.os.Build.MODEL }
    return plainName(raw)
}

fun plainName(raw: String): String =
    raw.lowercase().map { if (it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '_') it else '-' }
        .joinToString("").trim('-').replace(Regex("-+"), "-").take(32).ifEmpty { "android" }
