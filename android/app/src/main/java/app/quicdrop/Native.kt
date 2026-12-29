package app.quicdrop

import android.content.Context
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

/** The relay this device uses; `addr` is where it can be reached through it ("" until it has registered). */
class Relay(val server: String, val secret: String, val addr: String)

fun relay(context: Context): Relay? {
    val info = Native.relayInfo(configDir(context)).split('\t')
    return if (info.size < 3 || info[0].isEmpty()) null else Relay(info[0], info[1], info[2])
}
