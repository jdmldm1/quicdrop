package app.quicdrop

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
}

class Device(val name: String, val addr: String, val fingerprint: String, val fromFile: Boolean)

/** Config directory (identity, peers, devices.txt) in app-private storage. */
fun configDir(context: android.content.Context): String = File(context.filesDir, "quicdrop").apply { mkdirs() }.path

fun devices(context: android.content.Context): List<Device> =
    Native.peers(configDir(context)).lines().filter { it.isNotBlank() }.map {
        val f = it.split('\t')
        Device(f[0], f.getOrElse(1) { "" }, f.getOrElse(2) { "" }, f.getOrElse(3) { "0" } == "1")
    }
