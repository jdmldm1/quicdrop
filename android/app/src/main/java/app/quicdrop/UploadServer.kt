package app.quicdrop

import android.content.Context
import java.io.BufferedInputStream
import java.io.File
import java.io.InputStream
import java.net.ServerSocket
import java.net.Socket
import java.security.MessageDigest
import java.security.SecureRandom
import kotlin.concurrent.thread

/**
 * The browser upload page: open http://<this device>:4456/#t=<secret> in any browser on the same
 * network and drop files; they land in Downloads/QuicDrop. Only PUT with the secret is accepted.
 */
class UploadServer(private val context: Context, private val port: Int = PORT) {
    private var server: ServerSocket? = null
    private val token = token(context)

    fun start() {
        if (server != null) return
        val s = try { ServerSocket(port) } catch (e: Exception) { Status.add("upload page: cannot listen on $port: ${e.message}"); return }
        server = s
        thread(name = "quicdrop-upload", isDaemon = true) {
            while (!s.isClosed) {
                val client = try { s.accept() } catch (e: Exception) { break }
                thread(isDaemon = true) { try { handle(client) } catch (_: Exception) {} finally { client.close() } }
            }
        }
        Status.add("upload page on port $port")
    }

    fun stop() { server?.close(); server = null }

    private fun handle(client: Socket) {
        client.soTimeout = 30_000
        val input = BufferedInputStream(client.getInputStream())
        val out = client.getOutputStream()
        val request = readLine(input) ?: return
        val parts = request.split(' ')
        if (parts.size < 2) return
        val headers = HashMap<String, String>()
        while (true) {
            val line = readLine(input) ?: return
            if (line.isEmpty()) break
            val i = line.indexOf(':')
            if (i > 0) headers[line.substring(0, i).trim().lowercase()] = line.substring(i + 1).trim()
        }
        val (method, path) = parts[0] to parts[1].substringBefore('?')
        fun reply(code: String, body: String, type: String = "text/plain; charset=utf-8") {
            val bytes = body.toByteArray()
            out.write("HTTP/1.1 $code\r\nContent-Type: $type\r\nContent-Length: ${bytes.size}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n".toByteArray())
            out.write(bytes); out.flush()
        }
        when {
            method == "GET" && path == "/" -> reply("200 OK", PAGE, "text/html; charset=utf-8")
            method == "PUT" && path.startsWith("/upload/") -> {
                val given = headers["authorization"]?.removePrefix("Bearer ")?.trim().orEmpty()
                if (!MessageDigest.isEqual(given.toByteArray(), token.toByteArray())) return reply("401 Unauthorized", "the secret is missing or wrong")
                val length = headers["content-length"]?.toLongOrNull() ?: return reply("411 Length Required", "send a Content-Length")
                if (length > MAX) return reply("413 Payload Too Large", "too big")
                val name = cleanName(java.net.URLDecoder.decode(path.removePrefix("/upload/"), "UTF-8"))
                val temp = File(context.cacheDir, "upload-${System.nanoTime()}").also { it.parentFile?.mkdirs() }
                try {
                    temp.outputStream().use { copyExactly(input, it, length) }
                } catch (e: Exception) {
                    temp.delete(); return reply("400 Bad Request", "upload interrupted")
                }
                val saved = publishToDownloadsUri(context, temp, name)
                if (saved != null) {
                    Status.add("received $name over the upload page")
                    announce(saved, name)
                    reply("201 Created", "saved $name")
                } else reply("500 Internal Server Error", "could not save")
            }
            else -> reply("404 Not Found", "not found")
        }
    }

    /** A notification for a file that came in through the upload page; tapping it opens the file. */
    private fun announce(uri: android.net.Uri, name: String) {
        val type = android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase()) ?: "*/*"
        val view = android.content.Intent(android.content.Intent.ACTION_VIEW).setDataAndType(uri, type)
            .addFlags(android.content.Intent.FLAG_GRANT_READ_URI_PERMISSION or android.content.Intent.FLAG_ACTIVITY_NEW_TASK)
        val tap = android.app.PendingIntent.getActivity(context, uri.hashCode(), view, android.app.PendingIntent.FLAG_IMMUTABLE)
        ReceiverService.announce(context, "Received $name", "from the upload page — tap to open", tap)
    }

    private fun readLine(input: InputStream): String? {
        val sb = StringBuilder()
        while (sb.length < 8192) {
            val b = input.read()
            if (b < 0) return null
            if (b == '\n'.code) return sb.toString().trimEnd('\r')
            sb.append(b.toChar())
        }
        return null
    }

    private fun copyExactly(input: InputStream, out: java.io.OutputStream, length: Long) {
        val buf = ByteArray(64 * 1024)
        var left = length
        while (left > 0) {
            val n = input.read(buf, 0, minOf(buf.size.toLong(), left).toInt())
            if (n < 0) throw java.io.EOFException()
            out.write(buf, 0, n); left -= n
        }
    }

    private fun cleanName(raw: String): String {
        val base = raw.substringAfterLast('/').substringAfterLast('\\').filter { it >= ' ' && it !in "<>:\"|?*" }.trim().trim('.')
        return base.ifEmpty { "upload" }.take(120)
    }

    companion object {
        const val PORT = 4456
        const val MAX = 4L shl 30

        fun token(context: Context): String {
            val have = Prefs.str(context, Prefs.WEB_TOKEN)
            if (have.length >= 32) return have
            val bytes = ByteArray(16).also { SecureRandom().nextBytes(it) }
            return bytes.joinToString("") { "%02x".format(it) }.also { Prefs.setStr(context, Prefs.WEB_TOKEN, it) }
        }

        fun link(context: Context): String {
            val host = Native.addresses().split(',').firstOrNull { it.isNotBlank() } ?: "this-device"
            return "http://$host:$PORT/#t=${token(context)}"
        }

        private val PAGE = """<!doctype html><meta charset=utf-8><meta name=viewport content="width=device-width,initial-scale=1">
<title>QuicDrop</title><style>body{font:16px system-ui;max-width:32rem;margin:2rem auto;padding:0 1rem}
#drop{border:2px dashed #888;border-radius:12px;padding:2.5rem 1rem;text-align:center}#drop.on{background:#e8f0ff}
li{margin:.3rem 0}</style><h2>Send files to this device</h2>
<div id=drop>Drop files here or <input type=file id=f multiple></div><ul id=l></ul>
<script>
const h=new URLSearchParams(location.hash.slice(1));if(h.get('t'))localStorage.t=h.get('t');history.replaceState(null,'',location.pathname);
const l=document.getElementById('l'),d=document.getElementById('drop');
async function up(file){const li=document.createElement('li');li.textContent=file.name+' …';l.append(li);
try{const r=await fetch('/upload/'+encodeURIComponent(file.name),{method:'PUT',headers:{Authorization:'Bearer '+(localStorage.t||'')},body:file});
li.textContent=file.name+(r.ok?' ✓':' ✗ '+await r.text())}catch(e){li.textContent=file.name+' ✗ '+e}}
function go(fs){for(const f of fs)up(f)}
f.onchange=()=>go(f.files);
d.ondragover=e=>{e.preventDefault();d.classList.add('on')};d.ondragleave=()=>d.classList.remove('on');
d.ondrop=e=>{e.preventDefault();d.classList.remove('on');go(e.dataTransfer.files)};
</script>"""
    }
}
