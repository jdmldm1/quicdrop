package app.quicdrop

import android.content.Context
import android.os.Build
import android.provider.Settings

/** Small persistent settings. */
object Prefs {
    const val BOOT = "boot"            // start the receiver when the device boots
    const val QUICK = "quick"          // Share -> QuicDrop sends straight to the default device
    const val DEFAULT = "default"      // name of the default device
    const val WATCH = "watch"          // auto-send new pictures from WATCH_PATH to the default device
    const val WATCH_PATH = "watch_path"
    const val WATCH_SINCE = "watch_since"         // pictures up to this time (Unix seconds) are dealt with
    const val WEB = "web"              // serve the browser upload page (TCP 4456) while receiving
    const val WEB_TOKEN = "web_token"
    const val NAME = "name"
    const val UPDATE_CHECKED = "update_checked"   // when a newer app was last looked for (Unix milliseconds)

    /** Where [WATCH] looks unless told otherwise. */
    const val SCREENSHOTS = "Pictures/Screenshots"

    private fun sp(c: Context) = c.getSharedPreferences("quicdrop", Context.MODE_PRIVATE)
    fun bool(c: Context, k: String) = sp(c).getBoolean(k, false)
    fun setBool(c: Context, k: String, v: Boolean) = sp(c).edit().putBoolean(k, v).apply()
    fun str(c: Context, k: String, d: String = "") = sp(c).getString(k, d) ?: d
    fun setStr(c: Context, k: String, v: String) = sp(c).edit().putString(k, v).apply()
    fun long(c: Context, k: String) = sp(c).getLong(k, 0)
    fun setLong(c: Context, k: String, v: Long) = sp(c).edit().putLong(k, v).apply()

    fun watchPath(c: Context) = str(c, WATCH_PATH, SCREENSHOTS)
}

/** The name other devices see: what the user chose, else the phone's own name, in plain characters. */
fun ownName(c: Context): String {
    val chosen = Prefs.str(c, Prefs.NAME)
    return plainName(chosen.ifEmpty { Settings.Global.getString(c.contentResolver, "device_name") ?: Build.MODEL })
}

fun plainName(raw: String): String =
    raw.lowercase().map { if (it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '_') it else '-' }
        .joinToString("").trim('-').replace(Regex("-+"), "-").take(32).ifEmpty { "android" }
