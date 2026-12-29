package app.quicdrop

import android.content.Context
import android.content.Intent
import android.content.pm.ShortcutInfo
import android.content.pm.ShortcutManager
import android.graphics.drawable.Icon

object Shortcuts {
    private const val CATEGORY = "app.quicdrop.category.DEVICE"
    private const val PREFIX = "device:"
    private var published = ""

    fun deviceOf(shortcutId: String?): String? = shortcutId?.takeIf { it.startsWith(PREFIX) }?.removePrefix(PREFIX)

    fun publish(context: Context) {
        val manager = context.getSystemService(ShortcutManager::class.java) ?: return
        val preferred = Prefs.str(context, Prefs.DEFAULT)
        val limit = manager.maxShortcutCountPerActivity.coerceAtMost(8)
        val names = devices(context).map { it.name }.sortedByDescending { it == preferred }.take(limit)
        val signature = names.joinToString("\n")
        if (signature == published) return
        val open = Intent(context, MainActivity::class.java).setAction(Intent.ACTION_VIEW)
        val shortcuts = names.mapIndexed { rank, name ->
            ShortcutInfo.Builder(context, PREFIX + name)
                .setShortLabel(name)
                .setLongLabel("Send to $name")
                .setIcon(Icon.createWithResource(context, R.mipmap.ic_launcher))
                .setIntent(open)
                .setCategories(setOf(CATEGORY))
                .setLongLived(true)
                .setRank(rank)
                .build()
        }
        try {
            manager.setDynamicShortcuts(shortcuts)
            published = signature
        } catch (e: Exception) {
            Status.add("could not publish share-sheet shortcuts: ${e.message}")
        }
    }
}
