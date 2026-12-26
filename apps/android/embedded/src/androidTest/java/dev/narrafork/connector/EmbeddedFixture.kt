package dev.narrafork.connector

import java.io.ByteArrayOutputStream
import java.io.Closeable
import java.io.EOFException
import java.io.InputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ServerSocket
import java.net.Socket
import java.net.SocketException
import java.net.SocketTimeoutException
import java.net.URI
import java.net.URLDecoder
import java.security.MessageDigest
import java.util.Base64
import java.util.Locale
import java.util.UUID
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.atomic.AtomicReference
import org.json.JSONObject

/** API 28 reports the two non-exported component denials in the system log, not am's stdout. */
internal fun newComponentDenials(before: Set<String>, after: Sequence<String>, app: String, uid: Int): Boolean {
    val service = "$app/dev.narrafork.connector.EmbeddedPageBindingService"
    val receiver = "$app/dev.narrafork.connector.EmbeddedBrowserControlReceiver"
    var serviceDenied = false
    var receiverDenied = false
    for (line in after) {
        if (line in before) continue
        if ("ActivityManager: Permission Denial: Accessing service ComponentInfo{$service}" in line &&
            line.endsWith("uid=2000 that is not exported from uid $uid")) serviceDenied = true
        if ("BroadcastQueue: Permission Denial: broadcasting Intent" in line &&
            "act=$app.embedded.CLOSE " in line && "cmp=$receiver " in line &&
            "uid=2000) is not exported from uid $uid due to receiver $receiver" in line) receiverDenied = true
    }
    return serviceDenied && receiverDenied
}

/** Test-APK-only HTTP server; lives in the instrumentation/manager process across browser exits. */
internal class EmbeddedFixture(private val script: String) : Closeable {
    data class IndexLink(val label: String, val path: String, val stage: Int, val bindingId: String)

    class Stage(
        val sequence: Int,
        val mount: String,
        val storage: Boolean,
        val writeMarker: String?,
        val cacheResponse: String,
        val boundaries: Boolean,
        val proxyFailureProbe: Boolean,
        val restrictedDomainProbe: Boolean,
        val wire: Wire?,
        val indexLinks: List<IndexLink> = emptyList(),
        val indexPage: Boolean = false,
        val documentPath: String = mount,
        val pulse: Boolean = false,
    ) {
        val bindingId: String = UUID.randomUUID().toString()
        val reports = ArrayBlockingQueue<JSONObject>(8)
        val scriptErrors = AtomicInteger()
        val requests = AtomicInteger()
        val boundRequests = AtomicInteger()
        val pulseMemoryMatches = AtomicInteger()
        val pulseMemoryMismatches = AtomicInteger()
        val firstDocumentAt = AtomicLong()
        val armedAtNanos = AtomicLong()
        private val counts = ConcurrentHashMap<String, AtomicInteger>()
        fun hit(name: String) { counts.computeIfAbsent(name) { AtomicInteger() }.incrementAndGet() }
        fun count(name: String): Int = counts[name]?.get() ?: 0
        fun total(): Int = counts.values.sumOf { it.get() }
        fun countSnapshot(): Map<String, Int> = counts.mapValues { it.value.get() }.toSortedMap()
        fun wireEvidence(): JSONObject {
            val snapshot = countSnapshot()
            val observed = JSONObject()
            snapshot.forEach { (name, count) -> observed.put(name, count) }
            return JSONObject().put("bindingId", bindingId).put("requests", requests.get())
                .put("boundRequests", boundRequests.get()).put("pulseMemoryMatches", pulseMemoryMatches.get())
                .put("pulseMemoryMismatches", pulseMemoryMismatches.get())
                .put("hits", snapshot.values.sum()).put("counts", observed)
        }
        fun config(): JSONObject = JSONObject()
            .put("stage", sequence).put("bindingId", bindingId).put("mount", mount).put("storage", storage)
            .put("writeMarker", writeMarker ?: JSONObject.NULL).put("boundaries", boundaries)
            .put("proxyFailureProbe", proxyFailureProbe).put("restrictedDomainProbe", restrictedDomainProbe)
            .put("wire", wire != null).put("trustedReturn", wire?.trustedReturn == true).put("pulse", pulse)
    }

    /** Only the instrumentation releases these HTTP responses, never a timer or the page. */
    class Wire(holdDocument: Boolean = false, val trustedReturn: Boolean = false) {
        val document = CountDownLatch(if (holdDocument) 1 else 0)
        val gates = mapOf("hidden" to Gate(), "shown" to Gate())
        class Gate {
            val nonce = AtomicReference<String?>()
            val requestedAt = AtomicLong()
            val releasedAt = AtomicLong()
            val reportedAt = AtomicLong()
            val proof = AtomicReference<String?>()
            val challenge = UUID.randomUUID().toString()
            private val allowed = CountDownLatch(1)
            fun release() {
                check(requestedAt.get() != 0L && releasedAt.compareAndSet(0, System.nanoTime()))
                allowed.countDown()
            }
            fun respond(socket: Socket, memory: String?) {
                require(memory != null && memory.matches(Regex("[0-9a-f]{32}")) && nonce.compareAndSet(null, memory))
                requestedAt.set(System.nanoTime())
                check(allowed.await(90, TimeUnit.SECONDS))
                FixtureHttp.respond(socket, 200, challenge)
            }
            fun accept(value: JSONObject) {
                val received = System.nanoTime()
                require(releasedAt.get() != 0L && releasedAt.get() < received &&
                    nonce.get() == value.getString("memory") && value.getString("proof") == challenge &&
                    value.getString("subresource") == "subresource-ok" && value.getInt("blockedAttempts") == 1 &&
                    proof.compareAndSet(null, value.getString("proof")) && reportedAt.compareAndSet(0, received))
            }
        }
    }

    private val next = AtomicInteger()
    private val active = AtomicReference<Stage?>()
    private val knownStages = ConcurrentHashMap<Int, Stage>()
    private val activeStages = ConcurrentHashMap<Int, Stage>()
    val fault = AtomicReference<String?>()
    private val listener = FixtureListener("http-fixture", fault, { active.get() }, handler = ::serve)
    val port: Int get() = listener.port
    val origin: String get() = "http://127.0.0.1:$port"

    /** Fixed counters only: never return a request path, document body or marker. */
    fun diagnosticCounts(): Map<String, Int> {
        val stage = active.get()
        val counts = listOf("document", "script", "subresource", "cache", "fetch", "socket", "challenge", "report", "blocked")
            .associateWith { stage?.count(it) ?: 0 }.toMutableMap()
        counts["javascript_errors"] = stage?.scriptErrors?.get() ?: 0
        stage?.indexLinks?.forEachIndexed { i, link ->
            val tab = activeStages[link.stage] ?: return@forEachIndexed
            for (key in listOf("document", "script", "challenge", "report", "pulse")) {
                counts["tab${i + 1}_$key"] = tab.count(key)
            }
        }
        stage?.wire?.gates?.forEach { (name, gate) ->
            counts["${name}_requested"] = if (gate.requestedAt.get() > 0) 1 else 0
            counts["${name}_released"] = if (gate.releasedAt.get() > 0) 1 else 0
            counts["${name}_reported"] = if (gate.reportedAt.get() > 0) 1 else 0
        }
        return counts
    }

    private fun newStage(
        mount: String,
        storage: Boolean = false,
        writeMarker: String? = null,
        cacheResponse: String = "cache-unused",
        boundaries: Boolean = false,
        proxyFailureProbe: Boolean = false,
        restrictedDomainProbe: Boolean = false,
        wire: Wire? = null,
        indexLinks: List<IndexLink> = emptyList(),
        indexPage: Boolean = false,
        documentPath: String = mount,
        pulse: Boolean = false,
    ) = Stage(next.incrementAndGet(), mount, storage, writeMarker, cacheResponse, boundaries,
        proxyFailureProbe, restrictedDomainProbe, wire, indexLinks, indexPage, documentPath, pulse)

    private fun activate(stages: List<Stage>) {
        activeStages.clear()
        stages.forEach { stage ->
            knownStages[stage.sequence] = stage
            activeStages[stage.sequence] = stage
        }
        active.set(stages.firstOrNull())
    }

    fun begin(
        mount: String,
        storage: Boolean = false,
        writeMarker: String? = null,
        cacheResponse: String = "cache-unused",
        boundaries: Boolean = false,
        proxyFailureProbe: Boolean = false,
        restrictedDomainProbe: Boolean = false,
        wire: Wire? = null,
    ): Stage {
        require(mount.startsWith('/') && mount.endsWith('/'))
        return newStage(mount, storage, writeMarker, cacheResponse, boundaries,
            proxyFailureProbe, restrictedDomainProbe, wire).also { activate(listOf(it)) }
    }

    fun beginServerPair(): List<Stage> = listOf(
        newStage("/nf-a/", writeMarker = "wire-a", wire = Wire(trustedReturn = true)),
        newStage("/nf-b/", writeMarker = "wire-b", wire = Wire(trustedReturn = true)),
    ).also(::activate)

    fun beginTabWorkspace(mount: String, firstPath: String, secondPath: String): List<Stage> {
        require(mount.startsWith('/') && mount.endsWith('/') &&
            firstPath.startsWith(mount) && secondPath.startsWith(mount) && firstPath != secondPath)
        val first = newStage(mount, wire = Wire(holdDocument = true, trustedReturn = true), documentPath = firstPath, pulse = true)
        val second = newStage(mount, wire = Wire(holdDocument = true, trustedReturn = true), documentPath = secondPath, pulse = true)
        val root = newStage(mount, indexLinks = listOf(
            IndexLink("Tab A", firstPath, first.sequence, first.bindingId),
            IndexLink("Tab B", secondPath, second.sequence, second.bindingId)), indexPage = true)
        return listOf(root, first, second).also(::activate)
    }

    private fun serve(socket: Socket, captured: Stage?) {
        val input = socket.getInputStream()
        val request = FixtureHttp.read(input) ?: return
        val requestStage = request.query["stage"]?.toIntOrNull()
        val path = request.uri.rawPath
        val byPath = activeStages.values.asSequence()
            .filter { path == it.documentPath || path.startsWith(it.mount) }
            .maxWithOrNull(compareBy<Stage> { if (path == it.documentPath) 1 else 0 }
                .thenBy { it.mount.length }.thenBy { if (it.indexPage) 1 else 0 })
        val stage = requestStage?.let(knownStages::get) ?: byPath ?: captured ?: active.get()
        stage?.requests?.incrementAndGet() // Includes unknown, expired and speculative traffic.
        if (stage == null) { FixtureHttp.respond(socket, 503, "inactive"); return }
        if (activeStages[stage.sequence] !== stage) { FixtureHttp.respond(socket, 410, "expired connection"); return }
        val requestBinding = request.query["binding"]
        if (requestStage != null && (requestStage != stage.sequence ||
            (requestBinding != null && requestBinding != stage.bindingId))) {
            FixtureHttp.respond(socket, 410, "expired binding")
            return
        }
        if (requestStage == stage.sequence && requestBinding == stage.bindingId) stage.boundRequests.incrementAndGet()
        val own = path.startsWith(stage.mount)
        val document = path == stage.documentPath
        val endpoint = if (document) "" else if (own) path.removePrefix(stage.mount) else ""
        // A blocked endpoint still answers if reached: its hit is a test failure, never simulated denial.
        if (path.contains("/blocked-")) {
            if (requestStage == stage.sequence) stage.hit("blocked")
            if (path.endsWith("blocked-ws")) websocket(socket, input, request, stage, "blocked-socket")
            else FixtureHttp.respond(socket, 200, "<p>Boundary was crossed</p>", "text/html")
            return
        }
        if (!own) { FixtureHttp.respond(socket, 404, "outside fixture mount"); return }
        if (endpoint !in setOf("", "cache.txt") && requestStage != stage.sequence) {
            FixtureHttp.respond(socket, 410, "stage required")
            return
        }
        when (endpoint) {
            "" -> {
                stage.hit("document")
                stage.firstDocumentAt.compareAndSet(0, System.nanoTime())
                if (stage.indexPage) {
                    val links = stage.indexLinks.joinToString("") { link ->
                        "<a style=\"flex:1;display:grid;place-items:center\" " +
                            "href=\"${link.path}?stage=${link.stage}&amp;binding=${link.bindingId}\">${link.label}</a>"
                    }
                    FixtureHttp.respond(socket, 200, "<!doctype html><meta charset=utf-8><title>Fixture tabs</title>" +
                        "<meta name=viewport content=\"width=device-width,initial-scale=1\">" +
                        "<body style=\"font:24px sans-serif;margin:0\"><main style=\"position:fixed;inset:0;display:flex\">" +
                        "$links</main><script>requestAnimationFrame(() => requestAnimationFrame(() => " +
                        "fetch('${stage.mount}painted?stage=${stage.sequence}&binding=${stage.bindingId}'," +
                        "{cache:'no-store'})));</script></body>", "text/html; charset=utf-8")
                    return
                }
                stage.wire?.let { check(it.document.await(90, TimeUnit.SECONDS)) }
                val config = stage.config().toString().replace("<", "\\u003c")
                FixtureHttp.respond(socket, 200, """
                    <!doctype html><html><head><meta charset="utf-8">
                    <meta name="viewport" content="width=device-width,initial-scale=1">
                    <title>Fixture waiting for JavaScript</title></head>
                    <body style="background:#fff;color:#111;font:20px sans-serif">
                    <main id="fixture-result" style="display:block;min-width:200px;min-height:60px">Waiting</main>
                    <script type="application/json" id="fixture-config">$config</script>
                    <script src="${stage.mount}resource.js?stage=${stage.sequence}&binding=${stage.bindingId}"></script>
                    <script src="${stage.mount}step.js?stage=${stage.sequence}&binding=${stage.bindingId}"></script>
                    </body></html>
                """.trimIndent(), "text/html; charset=utf-8")
            }
            "painted" -> {
                if (!stage.indexPage || requestBinding != stage.bindingId) {
                    FixtureHttp.respond(socket, 410, "inactive index")
                    return
                }
                stage.hit("painted")
                FixtureHttp.respond(socket, 200, "ready")
            }
            "step.js" -> { stage.hit("script"); FixtureHttp.respond(socket, 200, script, "application/javascript") }
            "resource.js" -> {
                stage.hit("subresource")
                FixtureHttp.respond(socket, 200, "window.fixtureSubresource='subresource-ok';", "application/javascript")
            }
            "payload" -> { stage.hit("fetch"); FixtureHttp.respond(socket, 200, "fetch-ok") }
            "pulse" -> {
                stage.hit("pulse")
                val expected = stage.wire?.gates?.get("hidden")?.nonce?.get()
                if (stage.pulse && expected != null && request.query["memory"] == expected) stage.pulseMemoryMatches.incrementAndGet()
                else stage.pulseMemoryMismatches.incrementAndGet()
                FixtureHttp.respond(socket, 200, "pulse-ok")
            }
            "challenge" -> {
                val gate = requireNotNull(stage.wire?.gates?.get(request.query["phase"]))
                stage.hit("challenge")
                gate.respond(socket, request.query["memory"])
            }
            "cache.txt" -> {
                stage.hit("cache")
                FixtureHttp.respond(socket, 200, stage.cacheResponse, cache = "public, max-age=86400, immutable")
            }
            "socket" -> websocket(socket, input, request, stage, "socket")
            "fault-fetch", "fault-script.js" -> {
                stage.hit("live-fault")
                FixtureHttp.respond(socket, 200, "/* unexpected direct fallback */", "application/javascript")
            }
            "fault-socket" -> websocket(socket, input, request, stage, "live-fault")
            "redirect" -> {
                stage.hit("redirect")
                val target = if (request.query["kind"] == "deeper") "/nf-a/neighbour/" else "/nf-b/"
                val via = if (request.query["via"] == "frame") "frame" else "fetch"
                FixtureHttp.respond(socket, 302, "redirect", headers = mapOf(
                    "Location" to "${target}blocked-redirect-$via?stage=${stage.sequence}&binding=${stage.bindingId}"))
            }
            "report" -> {
                if (request.method != "POST") { FixtureHttp.respond(socket, 405, "POST required"); return }
                val value = JSONObject(String(request.body, Charsets.UTF_8))
                val reportBinding = if (value.has("bindingId")) value.optString("bindingId") else null
                if (value.optInt("stage", -1) != stage.sequence ||
                    (reportBinding != null && reportBinding != stage.bindingId) || activeStages[stage.sequence] !== stage) {
                    FixtureHttp.respond(socket, 410, "expired report")
                    return
                }
                stage.hit("report")
                if (value.optString("phase") == "javascript-error") stage.scriptErrors.incrementAndGet()
                stage.wire?.gates?.get(value.optString("phase"))?.accept(value)
                if (value.optString("phase") == "proxy-failure-armed") stage.armedAtNanos.set(System.nanoTime())
                if (!stage.reports.offer(value)) fault.compareAndSet(null, "report_queue_full")
                FixtureHttp.respond(socket, 200, "accepted")
            }
            else -> FixtureHttp.respond(socket, 404, "unknown fixture resource")
        }
    }

    private fun websocket(
        socket: Socket,
        input: InputStream,
        request: FixtureHttp.Request,
        stage: Stage,
        counter: String,
    ) {
        val key = requireNotNull(request.headers["sec-websocket-key"])
        require(request.headers["upgrade"]?.lowercase(Locale.ROOT) == "websocket")
        val digest = MessageDigest.getInstance("SHA-1").digest(
            (key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").toByteArray(Charsets.US_ASCII))
        val accept = Base64.getEncoder().encodeToString(digest)
        val output = socket.getOutputStream()
        output.write(("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n" +
            "Connection: Upgrade\r\nSec-WebSocket-Accept: $accept\r\n\r\n").toByteArray(Charsets.US_ASCII))
        output.flush()
        stage.hit(counter)
        if (counter == "blocked-socket" || counter == "live-fault") return
        val first = input.read()
        val second = input.read()
        require(first == 0x81 && second >= 0 && second and 0x80 != 0)
        val length = second and 0x7f
        require(length in 1..125)
        val mask = FixtureHttp.readExactly(input, 4)
        val bytes = FixtureHttp.readExactly(input, length)
        for (index in bytes.indices) bytes[index] = (bytes[index].toInt() xor mask[index % 4].toInt()).toByte()
        require(String(bytes, Charsets.UTF_8) == "fixture-ping")
        stage.hit("socket-message")
        val response = "websocket-ok".toByteArray(Charsets.UTF_8)
        output.write(byteArrayOf(0x81.toByte(), response.size.toByte()))
        output.write(response)
        output.flush()
        // Let the browser acknowledge closure, so the message cannot race an immediate TCP reset.
        runCatching {
            val closeFirst = input.read()
            val closeSecond = input.read()
            if (closeFirst == 0x88 && closeSecond >= 0) {
                val closeSize = closeSecond and 0x7f
                if (closeSecond and 0x80 != 0) FixtureHttp.readExactly(input, 4)
                if (closeSize in 1..125) FixtureHttp.readExactly(input, closeSize)
                output.write(byteArrayOf(0x88.toByte(), 0))
                output.flush()
            }
        }
    }

    override fun close() { active.set(null); listener.close() }
}

/** Bounded concurrent socket listener shared by the origin and the two real relay proxies. */
internal class FixtureListener<T>(
    name: String,
    private val fault: AtomicReference<String?>,
    private val capture: () -> T,
    bindPort: Int = 0,
    private val handler: (Socket, T) -> Unit,
) : Closeable {
    private val stopped = AtomicBoolean()
    private val sockets = ConcurrentHashMap.newKeySet<Socket>()
    private val server = ServerSocket().apply {
        reuseAddress = true // The proxy outage probe rebinds its exact former loopback port.
        bind(InetSocketAddress(InetAddress.getByName("127.0.0.1"), bindPort), 64)
    }
    val port: Int = server.localPort
    private val workers = ThreadPoolExecutor(12, 24, 20, TimeUnit.SECONDS,
        ArrayBlockingQueue(64), { work -> Thread(work, "nf-$name-worker").apply { isDaemon = true } })
    private val acceptor = Thread({
        while (!stopped.get()) {
            try {
                val socket = server.accept().apply { soTimeout = 20_000; tcpNoDelay = true }
                val state = capture()
                sockets.add(socket)
                try {
                    workers.execute {
                        try { socket.use { handler(it, state) } }
                        catch (_: EOFException) { /* Browser/proxy teardown may close speculative sockets. */ }
                        catch (_: SocketException) { /* Peer closed during an explicitly bounded request. */ }
                        catch (_: SocketTimeoutException) { /* Expire unused browser speculative connections. */ }
                        catch (_: Throwable) { if (!stopped.get()) fault.compareAndSet(null, "fixture_worker_failed") }
                        finally { sockets.remove(socket) }
                    }
                } catch (_: Throwable) {
                    sockets.remove(socket)
                    socket.close()
                    if (!stopped.get()) fault.compareAndSet(null, "fixture_worker_capacity")
                }
            } catch (_: SocketException) {
                if (!stopped.get()) fault.compareAndSet(null, "fixture_accept_failed")
            } catch (_: Throwable) {
                if (!stopped.get()) fault.compareAndSet(null, "fixture_accept_failed")
            }
        }
    }, "nf-$name-accept").apply { isDaemon = true; start() }

    override fun close() {
        if (!stopped.compareAndSet(false, true)) return
        server.close()
        sockets.forEach { runCatching { it.close() } }
        workers.shutdownNow()
        acceptor.join(2_000)
        workers.awaitTermination(2, TimeUnit.SECONDS)
    }
}

internal object FixtureHttp {
    data class Request(val method: String, val target: String, val uri: URI,
        val headers: Map<String, String>, val body: ByteArray) {
        val query: Map<String, String> = uri.rawQuery.orEmpty().split('&').filter { it.isNotEmpty() }.associate {
            val pair = it.split('=', limit = 2)
            URLDecoder.decode(pair[0], "UTF-8") to URLDecoder.decode(pair.getOrElse(1) { "" }, "UTF-8")
        }
    }

    fun read(input: InputStream): Request? {
        val start = line(input, 8192) ?: return null
        val parts = start.split(' ')
        require(parts.size == 3 && parts[2].startsWith("HTTP/1."))
        val headers = linkedMapOf<String, String>()
        var size = start.length
        while (true) {
            val value = line(input, 8192) ?: throw EOFException()
            size += value.length
            require(size <= 32768)
            if (value.isEmpty()) break
            val colon = value.indexOf(':')
            require(colon > 0)
            headers[value.substring(0, colon).trim().lowercase(Locale.ROOT)] = value.substring(colon + 1).trim()
        }
        require(headers["transfer-encoding"] == null)
        val length = headers["content-length"]?.toInt() ?: 0
        require(length in 0..65536)
        // CONNECT uses authority-form, not a URI scheme. URI("127.0.0.1:port") fails
        // before the proxy could establish the tunnel used by Gecko's ws transport.
        val uri = if (parts[0] == "CONNECT") URI("http://${parts[1]}").also {
            require(it.rawAuthority == parts[1] && it.host != null && it.port in 1..65535 &&
                it.rawUserInfo == null && it.rawPath.isNullOrEmpty() && it.rawQuery == null && it.rawFragment == null)
        } else URI(parts[1])
        return Request(parts[0], parts[1], uri, headers, readExactly(input, length))
    }

    private fun line(input: InputStream, maximum: Int): String? {
        val bytes = ByteArrayOutputStream()
        while (bytes.size() <= maximum) {
            val value = input.read()
            if (value < 0) { if (bytes.size() == 0) return null; throw EOFException() }
            if (value == 10) return bytes.toString("ISO-8859-1").removeSuffix("\r")
            bytes.write(value)
        }
        throw IllegalArgumentException("http_line_too_long")
    }

    fun readExactly(input: InputStream, count: Int): ByteArray {
        val result = ByteArray(count)
        var offset = 0
        while (offset < count) {
            val read = input.read(result, offset, count - offset)
            if (read < 0) throw EOFException()
            offset += read
        }
        return result
    }

    fun respond(socket: Socket, status: Int, body: String, type: String = "text/plain; charset=utf-8",
        cache: String = "no-store", headers: Map<String, String> = emptyMap()) {
        val bytes = body.toByteArray(Charsets.UTF_8)
        val response = buildString {
            append("HTTP/1.1 $status Fixture\r\nContent-Type: $type\r\nContent-Length: ${bytes.size}\r\n")
            append("Cache-Control: $cache\r\nConnection: close\r\n")
            headers.forEach { (key, value) -> append("$key: $value\r\n") }
            append("\r\n")
        }
        socket.getOutputStream().apply { write(response.toByteArray(Charsets.US_ASCII)); write(bytes); flush() }
    }
}
