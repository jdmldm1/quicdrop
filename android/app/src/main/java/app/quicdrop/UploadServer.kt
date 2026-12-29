package app.quicdrop

import android.content.Context
import java.io.BufferedInputStream
import java.io.EOFException
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.net.ServerSocket
import java.net.Socket
import java.net.URLDecoder
import java.security.MessageDigest
import java.security.SecureRandom
import kotlin.concurrent.thread

/**
 * The browser upload page: open http://<this device>:4456/#t=<secret> in any browser on the same
 * network and drop files; they land in Downloads/QuicDrop. Only PUT with the secret is accepted.
 */
class UploadServer(private val context: Context) {
    private class Request(val method: String, val path: String, val headers: Map<String, String>, val body: InputStream)
    private class Reply(val status: String, val body: String, val type: String = "text/plain; charset=utf-8")

    private var server: ServerSocket? = null
    private val token = token(context)

    fun start() {
        if (server != null) return
        val socket = try {
            ServerSocket(PORT)
        } catch (e: Exception) {
            return Status.add("upload page: cannot listen on $PORT: ${e.message}")
        }
        server = socket
        thread(name = "quicdrop-upload", isDaemon = true) { accept(socket) }
        Status.add("upload page on port $PORT")
    }

    fun stop() {
        server?.close()
        server = null
    }

    private fun accept(socket: ServerSocket) {
        while (!socket.isClosed) {
            val client = try { socket.accept() } catch (_: Exception) { break }
            thread(isDaemon = true) {
                try { client.use(::handle) } catch (_: Exception) { /* the browser went away */ }
            }
        }
    }

    private fun handle(client: Socket) {
        client.soTimeout = 30_000
        val request = readRequest(BufferedInputStream(client.getInputStream())) ?: return
        val reply = answer(request)
        val body = reply.body.toByteArray()
        val head = listOf(
            "HTTP/1.1 ${reply.status}",
            "Content-Type: ${reply.type}",
            "Content-Length: ${body.size}",
            "Connection: close",
            "Cache-Control: no-store",
        )
        client.getOutputStream().apply {
            write((head.joinToString("\r\n") + "\r\n\r\n").toByteArray())
            write(body)
            flush()
        }
    }

    private fun answer(request: Request): Reply = when {
        request.method == "GET" && request.path == "/" -> Reply("200 OK", page(), "text/html; charset=utf-8")
        request.method == "PUT" && request.path.startsWith("/upload/") -> upload(request)
        else -> Reply("404 Not Found", "not found")
    }

    private fun upload(request: Request): Reply {
        val given = request.headers["authorization"]?.removePrefix("Bearer ")?.trim().orEmpty()
        if (!MessageDigest.isEqual(given.toByteArray(), token.toByteArray())) {
            return Reply("401 Unauthorized", "the secret is missing or wrong")
        }
        val length = request.headers["content-length"]?.toLongOrNull()
            ?: return Reply("411 Length Required", "send a Content-Length")
        if (length > MAX) return Reply("413 Payload Too Large", "too big")

        val name = cleanName(URLDecoder.decode(request.path.removePrefix("/upload/"), "UTF-8"))
        val temp = File(context.cacheDir, "upload-${System.nanoTime()}")
        try {
            temp.outputStream().use { copyExactly(request.body, it, length) }
        } catch (_: Exception) {
            temp.delete()
            return Reply("400 Bad Request", "upload interrupted")
        }
        val saved = Downloads.save(context, temp, name) ?: return Reply("500 Internal Server Error", "could not save")
        Status.add("received $name over the upload page")
        Notifications.file(context, saved, name, "the upload page")
        return Reply("201 Created", "saved $name")
    }

    private fun page() = context.resources.openRawResource(R.raw.upload_page).use { it.readBytes().decodeToString() }

    /** Null if the browser hung up or did not speak HTTP. */
    private fun readRequest(input: InputStream): Request? {
        val parts = readLine(input)?.split(' ') ?: return null
        if (parts.size < 2) return null
        val headers = HashMap<String, String>()
        while (true) {
            val line = readLine(input) ?: return null
            if (line.isEmpty()) break
            val colon = line.indexOf(':')
            if (colon > 0) headers[line.substring(0, colon).trim().lowercase()] = line.substring(colon + 1).trim()
        }
        return Request(parts[0], parts[1].substringBefore('?'), headers, input)
    }

    private fun readLine(input: InputStream): String? {
        val line = StringBuilder()
        while (line.length < 8192) {
            val byte = input.read()
            if (byte < 0) return null
            if (byte == '\n'.code) return line.toString().trimEnd('\r')
            line.append(byte.toChar())
        }
        return null
    }

    private fun copyExactly(input: InputStream, out: OutputStream, length: Long) {
        val buf = ByteArray(64 * 1024)
        var left = length
        while (left > 0) {
            val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
            if (n < 0) throw EOFException()
            out.write(buf, 0, n)
            left -= n
        }
    }

    private fun cleanName(raw: String) =
        safeFileName(raw.substringAfterLast('/').substringAfterLast('\\'), "upload").take(120)

    companion object {
        private const val PORT = 4456
        private const val MAX = 4L shl 30

        /** The page's secret, created on first use. */
        private fun token(context: Context): String {
            val have = Prefs.str(context, Prefs.WEB_TOKEN)
            if (have.length >= 32) return have
            val bytes = ByteArray(16).also { SecureRandom().nextBytes(it) }
            return bytes.joinToString("") { "%02x".format(it) }.also { Prefs.setStr(context, Prefs.WEB_TOKEN, it) }
        }

        fun link(context: Context): String {
            val host = Native.addresses().split(',').firstOrNull { it.isNotBlank() } ?: "this-device"
            return "http://$host:$PORT/#t=${token(context)}"
        }
    }
}
