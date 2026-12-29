package app.quicdrop

import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageInstaller
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.provider.Settings
import androidx.core.content.IntentCompat
import java.io.File

/** Nothing is installed without a tap: [check] only downloads; [install] hands the file to Android's installer. */
object Updater {
    class Found(val version: Long, val from: String, val file: File)

    fun currentVersion(context: Context): Long =
        context.packageManager.getPackageInfo(context.packageName, 0).longVersionCode

    fun check(context: Context, progress: (String) -> Unit = {}): Pair<Found?, String> {
        val devices = devices(context)
        if (devices.isEmpty()) return null to "No paired devices yet."
        val have = currentVersion(context)
        val dir = File(context.cacheDir, "update").apply { deleteRecursively(); mkdirs() }
        val file = File(dir, "quicdrop.apk")
        var problem = ""
        for (device in devices) {
            progress("Asking ${device.name}…")
            val reply = Native.fetchApp(configDir(context), device.name, have, file.path)
            when {
                reply.startsWith("updated ") -> {
                    val version = reply.removePrefix("updated ").trim().toLongOrNull() ?: continue
                    if (!sameSigner(context, file)) {
                        file.delete()
                        problem = "${device.name} has a newer app, but it was built on a different machine " +
                            "and Android would refuse to replace this one with it"
                        continue
                    }
                    return Found(version, device.name, file) to ""
                }
                reply.startsWith("error:") && problem.isEmpty() ->
                    problem = "${device.name}: ${reply.removePrefix("error:").trim()}"
            }
        }
        return null to problem.ifEmpty { "This is the newest version ($have)." }
    }

    /** Android only replaces an app with one signed by the same key. */
    private fun sameSigner(context: Context, apk: File): Boolean = try {
        val flags = PackageManager.GET_SIGNING_CERTIFICATES
        val manager = context.packageManager
        val mine = manager.getPackageInfo(context.packageName, flags).signingInfo?.apkContentsSigners.orEmpty()
        val theirs = manager.getPackageArchiveInfo(apk.path, flags)?.signingInfo?.apkContentsSigners.orEmpty()
        theirs.isNotEmpty() && theirs.all { it in mine }
    } catch (e: Exception) {
        false
    }

    fun install(context: Context, apk: File): String {
        if (!context.packageManager.canRequestPackageInstalls()) {
            val self = Uri.parse("package:${context.packageName}")
            val settings = Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, self)
            context.startActivity(settings.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            return "Allow QuicDrop to install apps in the screen that just opened, then tap the update again."
        }
        return try {
            val installer = context.packageManager.packageInstaller
            val params = PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL)
            if (Build.VERSION.SDK_INT >= 31) {
                params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED)
            }
            installer.openSession(installer.createSession(params)).use { session ->
                session.openWrite("quicdrop.apk", 0, apk.length()).use { out ->
                    apk.inputStream().use { it.copyTo(out) }
                    session.fsync(out)
                }
                session.commit(installResult(context).intentSender)
            }
            "Installing…"
        } catch (e: Exception) {
            "Could not install: ${e.message}"
        }
    }

    private fun installResult(context: Context): PendingIntent {
        val intent = Intent(context, InstallResult::class.java).setPackage(context.packageName)
        val flags = PendingIntent.FLAG_MUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
        return PendingIntent.getBroadcast(context, 0, intent, flags)
    }
}

class InstallResult : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        when (val status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, -1)) {
            PackageInstaller.STATUS_PENDING_USER_ACTION -> {
                val confirm = IntentCompat.getParcelableExtra(intent, Intent.EXTRA_INTENT, Intent::class.java) ?: return
                context.startActivity(confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
            }
            PackageInstaller.STATUS_SUCCESS -> Status.add("app updated")
            else -> Status.add("app update failed ($status): ${intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE)}")
        }
    }
}
