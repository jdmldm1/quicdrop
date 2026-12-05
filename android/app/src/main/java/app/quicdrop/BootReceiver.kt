package app.quicdrop

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent

/** Starts the receiver after a reboot, if the user turned that on. */
class BootReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (intent.action == Intent.ACTION_BOOT_COMPLETED && Prefs.bool(context, Prefs.BOOT)) {
            try { ReceiverService.start(context) } catch (e: Exception) { Status.add("could not start at boot: ${e.message}") }
        }
    }
}
