package dev.narrafork.connector

import android.content.Context
import android.os.ParcelFileDescriptor
import java.io.File
import java.net.InetAddress
import java.net.ServerSocket
import java.nio.file.Files
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject

/** API 28, real JNI and a local-only listener. No account, picker, WebView or public files. */
internal fun runAttachmentSmoke(context: Context) {
    val dir = Files.createTempDirectory(context.cacheDir.toPath(), "nf-attachment-test-").toFile()
    check(dir.canonicalFile.parentFile == context.cacheDir.canonicalFile)
    val handle = CoreBindings.open(CoreUtf8.encode(dir.absolutePath))
    try {
        check(handle != 0L)
        fun request(op: String, vararg fields: Pair<String, Any?>): JSONObject {
            val reply = CoreBindings.request(handle, CoreUtf8.encode(cmd(op, *fields).toString()))
            val result = JSONObject(CoreUtf8.decode(reply))
            check(result.getBoolean("ok"))
            return result.getJSONObject("data")
        }
        ServerSocket(0, 1, InetAddress.getByName("127.0.0.1")).use { listener ->
            listener.soTimeout = 8_000
            val mount = "http://127.0.0.1:${listener.localPort}/nf/"
            val id = request("add", "url" to mount, "name" to "Local attachment test").getString("id")
            val server = request("connect", "serverId" to id)
            val epoch = server.getLong("authEpoch")
            val profile = server.getString("profile")
            val path = "api/fs/download?ticket=synthetic_attachment_ticket"
            val file = File.createTempFile("attachment-", ".tmp", dir)
            ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_WRITE).use { scratch ->
                fun save(version: Long = epoch, live: Boolean = true, owner: String = profile) =
                    CoreBindings.receiveAttachment(handle, CoreUtf8.encode(id), version, CoreUtf8.encode(owner),
                        CoreUtf8.encode(mount + path), true, scratch.fd, AtomicBoolean(live))
                check(save() == null) // No web reservation yet.
                request("open", "serverId" to id, "authEpoch" to epoch)
                check(save() == null && file.length() == 0L) // Refuse a linked destination.
                check(file.delete())
                check(save(epoch + 1) == null && save(live = false) == null && save(owner = "bad") == null)
                val serve = FutureTask {
                    listener.accept().use { socket ->
                        socket.soTimeout = 5_000
                        val reader = socket.getInputStream().bufferedReader(Charsets.US_ASCII)
                        check(reader.readLine() == "GET /nf/$path HTTP/1.1")
                        while (true) {
                            val header = requireNotNull(reader.readLine())
                            if (header.isEmpty()) break
                            check(header.substringBefore(':').lowercase() !in setOf("cookie", "authorization", "referer", "range"))
                        }
                        socket.getOutputStream().write(("HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n" +
                            "Content-Disposition: attachment; filename=test.bin\r\nContent-Length: 3\r\nConnection: close\r\n\r\nabc")
                            .toByteArray(Charsets.US_ASCII))
                    }
                }
                Thread(serve, "attachment-loopback").apply { isDaemon = true }.start()
                check(CoreUtf8.decode(requireNotNull(save())) == "test.bin")
                serve.get(10, TimeUnit.SECONDS)
                check(File("/proc/self/fd/${scratch.fd}").readBytes().contentEquals(byteArrayOf(97, 98, 99)))
                check(save() == null) // Refuse a populated output descriptor.
            }
        }
    } finally {
        if (handle != 0L) CoreBindings.close(handle)
        check(dir.deleteRecursively())
    }
}
