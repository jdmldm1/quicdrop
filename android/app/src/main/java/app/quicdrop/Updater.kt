package app.quicdrop

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.os.Build
import java.io.File

/**
 * Updating the app from a paired device. The computers publish the newest build (the deploy workflow does
 * that), and any paired device can fetch it over the same pinned connection files travel on. Nothing is
 * installed without a tap: [check] only downloads; [install] hands the file to Android's installer.
 */
object Updater {
    class Found(val version: Long, val from: String, val file: File)

    fun currentVersion(context: Context): Long = context.packageManager.getPackageInfo(context.packageName, 0).longVersionCode

    /** Ask each paired device for something newer than what is installed. Blocking. Returns what was found, or why not. */
    fun check(context: Context, progress: (String) -> Unit = {}): Pair<Found?, String> {
        val have = currentVersion(context)
        val dir = File(context.cacheDir, "update").apply { deleteRecursively(); mkdirs() }
        val file = File(dir, "quicdrop.apk")
        var problem = ""
        var asked = 0
        for (device in devices(context)) {
            progress("Asking ${device.name}…")
            asked++
            val reply = Native.fetchApp(configDir(context), device.name, have, file.path)
            when {
                reply.startsWith("updated ") -> {
                    val version = reply.removePrefix("updated ").trim().toLongOrNull() ?: continue
                    if (!sameSigner(context, file)) {
                        file.delete()
                        problem = "${device.name} has a newer app, but it was built on a different machine and Android would refuse to replace this one with it"
                        continue
                    }
                    return Found(version, device.name, file) to ""
                }
                reply.startsWith("error:") -> if (problem.isEmpty()) problem = "${device.name}: ${reply.removePrefix("error:").trim()}"
            }
        }
        return null to when {
            asked == 0 -> "No paired devices yet."
            problem.isNotEmpty() -> problem
            else -> "This is the newest version (${have})."
        }
    }

    /** Android only replaces an app with one signed by the same key. */
    private fun sameSigner(context: Context, apk: File): Boolean = try {
        val flags = PackageManager.GET_SIGNING_CERTIFICATES
        val mine = context.packageManager.getPackageInfo(context.packageName, flags).signingInfo?.apkContentsSigners.orEmpty()
        val theirs = context.packageManager.getPackageArchiveInfo(apk.path, flags)?.signingInfo?.apkContentsSigners.orEmpty()
        theirs.isNotEmpty() && theirs.all { t -> mine.any { it == t } }
    } catch (e: Exception) {
        false
    }

    /** Hand the downloaded app to Android's installer (it asks for confirmation, and the first time for permission to install apps). */
    fun install(context: Context, apk: File): String {
        if (!context.packageManager.canRequestPackageInstalls()) {
            context.startActivity(Intent(android.provider.Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, android.net.Uri.parse("package:${context.packageName}")).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return "Allow QuicDrop to install apps in the screen that just opened, then tap the update again."
        }
        return try {
            val installer = context.packageManager.packageInstaller
            val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
            if (Build.VERSION.SDK_INT >= 31) params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            val session = installer.openSession(installer.createSession(params))
            session.use { s ->
                apk.inputStream().use { input -> s.openWrite("quicdrop.apk", 0, apk.length()).use { out -> input.copyTo(out); s.fsync(out) } }
                val done = PendingIntent.getBroadcast(context, 0, Intent(context, InstallResult::class.java).setPackage(context.packageName), PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
                s.commit(done.intentSender)
            }
            "Installing…"
        } catch (e: Exception) {
            "Could not install: ${e.message}"
        }
    }
}

/** Android's answer to an install: usually "needs the user to confirm", which is shown; a failure is logged. */
class InstallResult : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -1)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent::class.java) ?: return
                context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            PackageInstaller.STATUS_SUCCESS -> Status.add("app updated")
            else -> Status.add("app update failed ($status): ${intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)}")
        }
    }
}
