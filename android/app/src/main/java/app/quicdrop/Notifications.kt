package app.quicdrop

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.webkit.MimeTypeMap

object Notifications {
    /** The permanent one that keeps the receiver running; tapping it opens the app. */
    fun receiving(context: Context): Notification =
        builder(context, "receiver", "Receiver", NotificationManager.IMPORTANCE_LOW)
            .setContentTitle("QuicDrop is receiving")
            .setContentText("Listening on UDP ${ReceiverService.PORT}")
            .setContentIntent(opens(context, 0, Intent(context, MainActivity::class.java)))
            .setOngoing(true)
            .build()

    /** A file arrived: tapping opens it, and a button opens the folder it is in. */
    fun file(context: Context, uri: Uri, name: String, from: String) {
        val extension = name.substringAfterLast('.', "").lowercase()
        val type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension) ?: "*/*"
        val view = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, type)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        val folder = opens(context, 7, Downloads.folderIntent())
        val note = arrival(context, "Received $name", "from $from — tap to open")
            .setContentIntent(opens(context, uri.hashCode(), view))
            .addAction(Notification.Action.Builder(null, "Open folder", folder).build())
        post(context, note)
    }

    /** Text arrived and is on the clipboard. */
    fun clipboard(context: Context, from: String, length: Int) =
        post(context, arrival(context, "Clipboard from $from", "$length characters copied — paste anywhere"))

    private fun arrival(context: Context, title: String, text: String) =
        builder(context, "arrived", "Received", NotificationManager.IMPORTANCE_DEFAULT)
            .setContentTitle(title)
            .setContentText(text)
            .setAutoCancel(true)

    private fun builder(context: Context, channel: String, channelName: String, importance: Int): Notification.Builder {
        manager(context).createNotificationChannel(NotificationChannel(channel, channelName, importance))
        return Notification.Builder(context, channel).setSmallIcon(R.drawable.ic_notification)
    }

    /** Each one gets its own id, so arrivals add up instead of replacing each other. */
    private fun post(context: Context, note: Notification.Builder) =
        manager(context).notify((System.nanoTime() and 0x7fffffff).toInt(), note.build())

    private fun opens(context: Context, request: Int, intent: Intent) =
        PendingIntent.getActivity(context, request, intent, PendingIntent.FLAG_IMMUTABLE)

    private fun manager(context: Context) = context.getSystemService(NotificationManager::class.java)
}
