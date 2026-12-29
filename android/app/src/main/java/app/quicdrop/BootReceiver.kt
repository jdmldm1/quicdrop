package app.quicdrop

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Starts the receiver after a reboot, or after the app was updated (which stops it), if the user turned that on. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action != Intent.ACTION_BOOT_COMPLETED && intent.action != Intent.ACTION_MY_PACKAGE_REPLACED) return
        if (!Prefs.bool(context, Prefs.BOOT)) return
        try {
            ReceiverService.start(context)
        } catch (e: Exception) {
            Status.add("could not start the receiver: ${e.message}")
        }
    }
}
