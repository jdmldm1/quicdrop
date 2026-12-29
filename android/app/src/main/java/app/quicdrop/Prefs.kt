package app.quicdrop

import android.content.Context
import android.os.Build
import android.provider.Settings

object Prefs {
    const val BOOT = "boot"
    const val QUICK = "quick"
    const val DEFAULT = "default"
    const val WATCH = "watch"
    const val WATCH_PATH = "watch_path"
    const val WATCH_SINCE = "watch_since"  // Unix seconds
    const val WEB = "web"
    const val WEB_TOKEN = "web_token"
    const val NAME = "name"
    const val UPDATE_CHECKED = "update_checked"  // Unix milliseconds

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

fun ownName(c: Context): String {
    val chosen = Prefs.str(c, Prefs.NAME)
    return plainName(chosen.ifEmpty { Settings.Global.getString(c.contentResolver, "device_name") ?: Build.MODEL })
}

fun plainName(raw: String): String =
    raw.lowercase().map { if (it in 'a'..'z' || it in '0'..'9' || it == '-' || it == '_') it else '-' }
        .joinToString("").trim('-').replace(Regex("-+"), "-").take(32).ifEmpty { "android" }
