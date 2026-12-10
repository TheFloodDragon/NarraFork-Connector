package dev.narrafork.connector

import java.io.Closeable
import java.io.EOFException
import java.io.InputStream
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

/** Actual HTTP/SOCKS5 wire relays, restricted to the synthetic origin's one loopback port. */
internal class EmbeddedProxyFixture(val mode: String, private val originPort: Int) : Closeable {
    class Counts {
        val scripts = AtomicInteger()
        val fetches = AtomicInteger()
        val websockets = AtomicInteger()
        val reports = AtomicInteger()
        val challenges = AtomicInteger()
        val absolute = AtomicInteger()
    }

    val fault = AtomicReference<String?>()
    val connections = AtomicInteger()
    val socksDomains = AtomicInteger()
    val socksAddresses = AtomicInteger()
    val restrictedRequests = AtomicInteger()
    val unavailable = AtomicBoolean()
    val unavailableAttempts = AtomicInteger()
    val connectAttempts = AtomicInteger()
    val connectAccepted = AtomicInteger()
    val connectHttpRequests = AtomicInteger()
    val websocketUpgrades = AtomicInteger()
    val requestParseFailures = AtomicInteger()
    val refusedDestinations = AtomicInteger()
    private val stopped = AtomicBoolean()
    private val upstreams = ConcurrentHashMap.newKeySet<Socket>()
    private val stages = ConcurrentHashMap<Int, Counts>()
    private var listener = newListener(0)
    val port: Int = listener.port
    private fun newListener(bindPort: Int) = FixtureListener("$mode-proxy", fault, { Unit }, bindPort) { socket, _ -> serve(socket) }
    fun restart() {
        check(stopped.compareAndSet(true, false))
        try { listener = newListener(port) }
        catch (error: Throwable) { stopped.set(true); throw error }
    }
    val config: HostProxy get() = HostProxy.input(mode, "127.0.0.1", port.toString())

    init { require(mode == "http" || mode == "socks5") }
    fun counts(stage: Int): Counts = stages.computeIfAbsent(stage) { Counts() }
    fun diagnosticCounts(): Map<String, Int> = linkedMapOf(
        "connections" to connections.get(), "absolute" to absoluteRequests.get(),
        "documents" to documentRequests.get(), "connect_attempts" to connectAttempts.get(),
        "connect_accepted" to connectAccepted.get(), "connect_http_requests" to connectHttpRequests.get(),
        "ws_upgrades" to websocketUpgrades.get(), "parse_failures" to requestParseFailures.get(),
        "refused_destinations" to refusedDestinations.get(), "socks_domains" to socksDomains.get(),
        "socks_addresses" to socksAddresses.get(), "fault" to if (fault.get() == null) 0 else 1,
    )

    private fun readRequest(input: InputStream): FixtureHttp.Request? = try {
        FixtureHttp.read(input)
    } catch (error: java.net.URISyntaxException) {
        requestParseFailures.incrementAndGet()
        fault.compareAndSet(null, "proxy_request_parse_failed")
        throw error
    } catch (error: IllegalArgumentException) {
        requestParseFailures.incrementAndGet()
        fault.compareAndSet(null, "proxy_request_parse_failed")
        throw error
    }

    private fun allowed(host: String?, port: Int): Boolean =
        host in setOf("127.0.0.1", "nf-embedded.invalid", "addons.mozilla.org") && port == originPort

    private fun serve(client: Socket) {
        connections.incrementAndGet()
        if (mode == "socks5") socks(client) else http(client)
    }

    private fun socks(client: Socket) {
        val input = client.getInputStream()
        val output = client.getOutputStream()
        require(input.read() == 5)
        val count = input.read()
        require(count in 1..255)
        val methods = FixtureHttp.readExactly(input, count)
        require(methods.any { it.toInt() == 0 })
        output.write(byteArrayOf(5, 0)); output.flush()
        val greeting = FixtureHttp.readExactly(input, 4)
        require(greeting[0].toInt() == 5 && greeting[1].toInt() == 1 && greeting[2].toInt() == 0)
        val host = when (greeting[3].toInt() and 0xff) {
            1 -> {
                socksAddresses.incrementAndGet()
                InetAddress.getByAddress(FixtureHttp.readExactly(input, 4)).hostAddress
            }
            3 -> {
                socksDomains.incrementAndGet()
                val size = input.read()
                require(size in 1..255)
                String(FixtureHttp.readExactly(input, size), Charsets.US_ASCII)
            }
            4 -> {
                socksAddresses.incrementAndGet()
                InetAddress.getByAddress(FixtureHttp.readExactly(input, 16)).hostAddress
            }
            else -> throw IllegalArgumentException("socks_address_type")
        }
        val destination = FixtureHttp.readExactly(input, 2)
        val port = ((destination[0].toInt() and 0xff) shl 8) or (destination[1].toInt() and 0xff)
        if (unavailable.get() && allowed(host, port)) {
            unavailableAttempts.incrementAndGet()
            output.write(byteArrayOf(5, 4, 0, 1, 0, 0, 0, 0, 0, 0)); output.flush()
            return
        }
        if (host == "addons.mozilla.org") restrictedRequests.incrementAndGet()
        if (!allowed(host, port)) {
            refusedDestinations.incrementAndGet()
            output.write(byteArrayOf(5, 2, 0, 1, 0, 0, 0, 0, 0, 0)); output.flush()
            return
        }
        // Resolve the dedicated .invalid name here, never via the browser/device resolver.
        val upstream = connect()
        upstream.use {
            output.write(byteArrayOf(5, 0, 0, 1, 127, 0, 0, 1, 0, 0)); output.flush()
            val request = readRequest(input) ?: return@use
            require(request.target.startsWith('/'))
            forward(client, upstream, request, absolute = false)
        }
        upstreams.remove(upstream)
    }

    private fun http(client: Socket) {
        val request = readRequest(client.getInputStream()) ?: return
        if (unavailable.get() && allowed(request.uri.host, request.uri.port)) {
            unavailableAttempts.incrementAndGet()
            FixtureHttp.respond(client, 502, "relay unavailable")
            return
        }
        if (request.method == "CONNECT") {
            connectAttempts.incrementAndGet()
            val authority = request.uri
            if (authority.host == "addons.mozilla.org") restrictedRequests.incrementAndGet()
            if (!allowed(authority.host, authority.port)) {
                refusedDestinations.incrementAndGet()
                FixtureHttp.respond(client, 403, "fixture destination required")
                return
            }
            val upstream = connect()
            upstream.use {
                client.getOutputStream().apply {
                    write("HTTP/1.1 200 Connection Established\r\n\r\n".toByteArray(Charsets.US_ASCII)); flush()
                }
                connectAccepted.incrementAndGet()
                val tunneled = readRequest(client.getInputStream()) ?: return@use
                require(tunneled.target.startsWith('/'))
                connectHttpRequests.incrementAndGet()
                forward(client, upstream, tunneled, absolute = false)
            }
            upstreams.remove(upstream)
            return
        }
        require(request.uri.scheme == "http" || request.uri.scheme == "ws")
        if (request.uri.host == "addons.mozilla.org") restrictedRequests.incrementAndGet()
        if (!allowed(request.uri.host, request.uri.port)) {
            refusedDestinations.incrementAndGet()
            FixtureHttp.respond(client, 403, "fixture destination required")
            return
        }
        val upstream = connect()
        upstream.use { forward(client, upstream, request, absolute = true) }
        upstreams.remove(upstream)
    }

    private fun connect(): Socket = Socket().also {
        it.connect(InetSocketAddress(InetAddress.getByName("127.0.0.1"), originPort), 5_000)
        it.soTimeout = 20_000
        it.tcpNoDelay = true
        upstreams.add(it)
        if (stopped.get()) { it.close(); throw EOFException() }
    }

    private fun forward(client: Socket, upstream: Socket, request: FixtureHttp.Request, absolute: Boolean) {
        val path = request.uri.rawPath
        // The document has no query. Its following script/fetch/report supplies the correlated stage.
        val stage = request.query["stage"]?.toIntOrNull()
        val counts = stage?.let(::counts)
        if (path.endsWith('/')) documentRequests.incrementAndGet()
        if (absolute) {
            absoluteRequests.incrementAndGet()
            counts?.absolute?.incrementAndGet()
            if (path.endsWith('/')) absoluteDocuments.incrementAndGet()
        }
        if (stage != null) {
            when {
                path.endsWith("resource.js") -> counts!!.scripts.incrementAndGet()
                path.endsWith("payload") -> counts!!.fetches.incrementAndGet()
                path.endsWith("socket") -> counts!!.websockets.incrementAndGet()
                path.endsWith("report") -> counts!!.reports.incrementAndGet()
                path.endsWith("challenge") -> counts!!.challenges.incrementAndGet()
            }
        }
        val websocket = request.headers["upgrade"]?.equals("websocket", true) == true
        if (websocket) websocketUpgrades.incrementAndGet()
        val target = path + (request.uri.rawQuery?.let { "?$it" } ?: "")
        val header = buildString {
            append("${request.method} $target HTTP/1.1\r\n")
            request.headers.forEach { (name, value) ->
                if (name !in setOf("proxy-connection", "proxy-authorization", "connection")) append("$name: $value\r\n")
            }
            append("Connection: ${if (websocket) "Upgrade" else "close"}\r\n\r\n")
        }
        upstream.getOutputStream().apply {
            write(header.toByteArray(Charsets.ISO_8859_1)); write(request.body); flush()
        }
        val upload = if (websocket) Thread({
            runCatching { client.getInputStream().copyTo(upstream.getOutputStream(), 8192) }
        }, "nf-proxy-websocket-upstream").apply { isDaemon = true; start() } else null
        try {
            upstream.getInputStream().copyTo(client.getOutputStream(), 8192)
            client.getOutputStream().flush()
        } finally {
            upstream.close()
            if (upload != null) {
                runCatching { client.shutdownInput() }
                upload.join(1_000)
            }
        }
    }

    val documentRequests = AtomicInteger()
    val absoluteRequests = AtomicInteger()
    val absoluteDocuments = AtomicInteger()

    override fun close() {
        if (!stopped.compareAndSet(false, true)) return
        listener.close()
        upstreams.forEach { runCatching { it.close() } }
        upstreams.clear()
    }
}
