package dev.narrafork.connector

import java.net.Socket
import java.net.SocketTimeoutException
import java.util.concurrent.TimeUnit
import org.json.JSONObject

/** Tests the actual origin worker and socket gates on the JVM, never certifies a browser or Android. */
fun main() {
    val pkg = "dev.narrafork.connector.debug"
    val component = "$pkg/dev.narrafork.connector."
    val service = "W ActivityManager: Permission Denial: Accessing service ComponentInfo{${component}EmbeddedPageBindingService} " +
        "from pid=100, uid=2000 that is not exported from uid 10086"
    val receiver = "W BroadcastQueue: Permission Denial: broadcasting Intent { act=$pkg.embedded.CLOSE " +
        "flg=0x400010 cmp=${component}EmbeddedBrowserControlReceiver (has extras) } from null (pid=101, uid=2000) " +
        "is not exported from uid 10086 due to receiver ${component}EmbeddedBrowserControlReceiver"
    val both = listOf(service, receiver)
    check(newComponentDenials(emptySet(), both.asSequence(), pkg, 10086))
    check(!newComponentDenials(setOf(service), both.asSequence(), pkg, 10086))
    check(!newComponentDenials(emptySet(), sequenceOf(service), pkg, 10086))
    check(!newComponentDenials(emptySet(), sequenceOf(receiver), pkg, 10086))
    check(!newComponentDenials(emptySet(), both.asSequence(), pkg, 10087))
    check(!newComponentDenials(emptySet(), both.asSequence(), "$pkg.other", 10086))
    EmbeddedFixture("/* fixture */").use { origin ->
        val wire = EmbeddedFixture.Wire(holdDocument = true)
        val stage = origin.begin("/nf-a/", wire = wire)
        val memory = "0123456789abcdef0123456789abcdef"
        fun send(target: String, payload: JSONObject? = null): Socket {
            val sock = Socket("127.0.0.1", origin.port).apply { soTimeout = 3000 }
            val body = payload?.toString()?.toByteArray() ?: byteArrayOf()
            val method = if (payload == null) "GET" else "POST"
            sock.getOutputStream().apply {
                write(("$method $target HTTP/1.1\r\nHost: 127.0.0.1:${origin.port}\r\n" +
                    "Content-Length: ${body.size}\r\nConnection: close\r\n\r\n").toByteArray()); write(body); flush()
            }
            return sock
        }
        fun blocked(sock: Socket, received: () -> Long) {
            val until = System.nanoTime() + TimeUnit.SECONDS.toNanos(3)
            while (received() == 0L && System.nanoTime() < until) Thread.yield()
            check(received() > 0)
            sock.soTimeout = 125
            check(runCatching { sock.getInputStream().read() }.exceptionOrNull() is SocketTimeoutException)
            sock.soTimeout = 3000
        }
        fun body(sock: Socket): String {
            val response = String(sock.getInputStream().readBytes())
            check(response.startsWith("HTTP/1.1 200") && response.contains("Cache-Control: no-store"))
            return response.substringAfter("\r\n\r\n")
        }
        send("/nf-a/").use { sock ->
            blocked(sock) { stage.firstDocumentAt.get() }; wire.document.countDown()
            val document = body(sock)
            check(document.contains("fixture-config") && wire.gates.values.none { document.contains(it.challenge) })
        }
        for (phase in listOf("hidden", "shown")) {
            val gate = wire.gates.getValue(phase)
            val proof = send("/nf-a/challenge?stage=${stage.sequence}&phase=$phase&memory=$memory").use { sock ->
                blocked(sock) { gate.requestedAt.get() }
                check(stage.reports.isEmpty() && gate.reportedAt.get() == 0L)
                gate.release(); body(sock)
            }
            check(proof == gate.challenge && runCatching { gate.release() }.isFailure)
            val valid = JSONObject().put("stage", stage.sequence).put("phase", phase).put("memory", memory)
                .put("proof", proof).put("subresource", "subresource-ok").put("blockedAttempts", 1)
            check(runCatching { gate.accept(JSONObject(valid.toString()).put("proof", "wrong")) }.isFailure)
            check(runCatching { gate.accept(JSONObject(valid.toString()).put("memory", "e".repeat(32))) }.isFailure)
            val stale = JSONObject(valid.toString()).put("stage", stage.sequence + 1)
            send("/nf-a/report?stage=${stage.sequence}", stale).use { check(String(it.getInputStream().readBytes()).startsWith("HTTP/1.1 410")) }
            check(stage.reports.isEmpty())
            send("/nf-a/report?stage=${stage.sequence}", valid).use { check(body(it) == "accepted") }
            check(stage.reports.remove().getString("proof") == proof && gate.reportedAt.get() > gate.releasedAt.get())
            check(runCatching { gate.accept(valid) }.isFailure)
        }
        check(wire.gates.getValue("hidden").challenge != wire.gates.getValue("shown").challenge)
        check(origin.fault.get() == null && stage.count("document") == 1 && stage.count("challenge") == 2 && stage.count("report") == 2)

        val (index, left, right) = origin.beginTabWorkspace("/nf-a/", "/nf-a/tab-a/", "/nf-a/tab-b/")
        val html = send(index.documentPath).use(::body)
        val links = Regex("href=\"([^\"]+)\"").findAll(html).map { it.groupValues[1].replace("&amp;", "&") }.toList()
        check(links.size == 2 && html.contains("display:flex"))
        val painted = "${index.mount}painted?stage=${index.sequence}&binding=${index.bindingId}"
        check(html.contains("fetch('$painted'") && index.count("painted") == 0)
        send(painted).use { check(body(it) == "ready") }
        check(index.count("painted") == 1 && left.count("document") == 0 && right.count("document") == 0)
        for ((link, tab) in links.zip(listOf(left, right))) {
            check(link == "${tab.documentPath}?stage=${tab.sequence}&binding=${tab.bindingId}")
            send(link).use { sock ->
                blocked(sock) { tab.firstDocumentAt.get() }
                check(tab.count("document") == 1 && tab.boundRequests.get() == 1)
                requireNotNull(tab.wire).document.countDown()
                check(body(sock).contains(tab.bindingId))
            }
        }
        check(index.count("document") == 1 && origin.fault.get() == null)
    }
    println("FIXTURE_PROTOCOL_OK held_document=1 held_http_challenges=2 accepted_reports=2 wrong_or_replayed_reports_rejected=true")
}
