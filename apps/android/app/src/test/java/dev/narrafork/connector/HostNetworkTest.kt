package dev.narrafork.connector

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class HostNetworkTest {
    private val direct = HostProxy.input("direct")
    private val http = HostProxy.input("http", "proxy.example", "8080")
    private val socks = HostProxy.input("socks5", "::1", "1080")

    @Test
    fun onlyExplicitCoreDecisionsSuppressHttpWarnings() {
        val local = "http://[fd00::1]:8080/nf/"
        val row = JSONObject().put("id", "a".repeat(32)).put("profile", "b".repeat(32))
            .put("authEpoch", 1L).put("selected", false).put("name", "NF").put("url", local)
        assertTrue(Server.parse(row).warnHttp)
        assertTrue(Server.parse(row.put("warnHttp", "false")).warnHttp)
        assertFalse(Server.parse(row.put("warnHttp", false)).warnHttp)
        assertFalse(showHttpWarning(local, row))
        assertTrue(showHttpWarning(" HTTP://localhost.example/ ", JSONObject().put("warnHttp", true)))
        assertTrue(showHttpWarning("http://127.0.0.1@example.org/"))
        assertFalse(showHttpWarning("https://example.org/"))
    }

    @Test
    fun explicitDirectAndManualRulesHaveNoFallbackOrLoopbackBypass() {
        val d = direct.webViewConfig()
        assertEquals("direct://", d.proxyRules.single().url)
        assertEquals("*", d.proxyRules.single().schemeFilter)
        assertTrue(d.bypassRules.isEmpty())
        for (proxy in listOf(http, socks)) {
            val config = proxy.webViewConfig()
            assertEquals(proxy.rule, config.proxyRules.single().url)
            assertEquals("*", config.proxyRules.single().schemeFilter)
            assertEquals(listOf("<-loopback>"), config.bypassRules)
            assertFalse(config.isReverseBypassEnabled)
        }
        assertEquals("socks5://[::1]:1080", socks.rule)
        assertEquals(socks, HostProxy.input("socks5", "[::1]", "1080"))
        assertEquals(http, HostProxy.input("http", "PROXY.example", "8080"))
    }

    @Test
    fun inputRejectsUrlsCredentialsPacPortsAndAmbiguousHosts() {
        for (host in
            listOf(
                "",
                " proxy.example",
                "proxy.example ",
                "http://proxy.example",
                "user:pass@proxy.example",
                "proxy.example:80",
                "proxy.example/pac",
                "host?query",
                "host#fragment",
                "host%2eexample",
                "a\\b",
                "a\nb",
                "[::1",
                "::1%lo0",
                "-host",
                "a..b",
                "127.1",
                "0177.0.0.1",
                "0x7f.0.0.1",
                "999.0.0.1",
            )) {
            assertThrows(host, Exception::class.java) { HostProxy.input("http", host, "8080") }
        }
        for (port in
            listOf(
                "",
                "0",
                "65536",
                "-1",
                "+80",
                "80.0",
                "80 ",
                "1e2",
                "9999999999999",
            )) assertThrows(port, IllegalArgumentException::class.java) {
            HostProxy.input("http", "localhost", port)
        }
        for (mode in listOf("system", "pac", "https", "SOCKS5")) assertThrows(
            IllegalArgumentException::class.java
        ) {
            HostProxy.input(mode, "localhost", "8080")
        }
        assertEquals("http://127.0.0.1:1", HostProxy.input("http", "127.0.0.1", "1").rule)
    }

    @Test
    fun serializedSettingsUseExactFieldsAndKeepSavedSeparateFromActive() {
        for (proxy in listOf(direct, http, socks)) assertEquals(
            proxy,
            HostProxy.parse(proxy.json()),
        )
        val saved =
            HostNetworkState.parse(
                JSONObject()
                    .put("proxy", socks.json())
                    .put("activeProxy", http.json())
                    .put("restartRequired", true)
            )
        assertEquals(socks, saved.proxy)
        assertEquals(http, saved.activeProxy)
        assertTrue(saved.restartRequired)
        for (bad in
            listOf(
                direct.json().put("host", "localhost"),
                http.json().put("username", "user"),
                http.json().put("port", "8080"),
                http.json().put("port", 8080.5),
                http.json().put("port", 0),
            )) assertThrows(Exception::class.java) { HostProxy.parse(bad) }
        assertThrows(Exception::class.java) {
            HostNetworkState.parse(
                JSONObject()
                    .put("proxy", socks.json())
                    .put("activeProxy", http.json())
                    .put("restartRequired", false)
            )
        }
    }

    @Test
    fun credentialedRoutesExposeAFlagAndAllowPasswordOnlyChangesToStage() {
        val authenticated = http.json().put("hasCredentials", true)
        val route = HostProxy.parse(authenticated)
        assertTrue(route.hasCredentials)
        assertEquals(http.json().toString(), route.routeJson().toString())
        assertThrows(IllegalArgumentException::class.java) { route.webViewConfig() }
        for (restart in listOf(true, false)) {
            val state = HostNetworkState.parse(JSONObject().put("proxy", authenticated)
                .put("activeProxy", authenticated).put("restartRequired", restart))
            assertEquals(restart, state.restartRequired)
        }
        assertThrows(Exception::class.java) { HostProxy.parse(direct.json().put("hasCredentials", true)) }
        assertThrows(Exception::class.java) { HostProxy.parse(http.json().put("hasCredentials", false)) }
    }

    @Test
    fun credentialsUseProtocolSpecificValidationAndUtf8ByteLimits() {
        val username = "socks:user"
        val password = " spaces:;/\\ "
        assertEquals(username, socks.credentialInput(username, password).getString("username"))
        assertEquals(password, http.credentialInput("proxy user", password).getString("password"))
        assertThrows(IllegalArgumentException::class.java) { direct.credentialInput("user", password) }
        assertThrows(IllegalArgumentException::class.java) { http.credentialInput(username, password) }
        for (invalid in listOf("", "bad\nvalue", "密".repeat(86))) {
            assertThrows(IllegalArgumentException::class.java) { socks.credentialInput(invalid, password) }
            assertThrows(IllegalArgumentException::class.java) { socks.credentialInput(username, invalid) }
        }
        assertEquals("密".repeat(85), socks.credentialInput(username, "密".repeat(85)).getString("password"))
    }

    @Test
    fun webViewWaitsForCompletionAndSerializesAcrossActivityRecreation() {
        val started = mutableListOf<HostProxy>()
        val finishes = mutableListOf<(String?) -> Unit>()
        val barrier = ProxySwitch { config, finish ->
            started += config
            finishes += finish
        }
        val old = barrier.claim()
        var oldDelivered = false
        barrier.ensure(old, http) { oldDelivered = true }
        assertFalse(barrier.ready(old))
        val current = barrier.claim()
        var newDelivered = false
        barrier.ensure(current, socks) {
            assertNull(it)
            newDelivered = true
        }
        assertEquals(listOf(http), started)
        finishes[0](null)
        assertFalse(oldDelivered)
        assertFalse(newDelivered)
        assertFalse(barrier.ready(current))
        assertEquals(listOf(http, socks), started)
        finishes[1](null)
        assertTrue(newDelivered)
        assertTrue(barrier.ready(current))
        assertFalse(barrier.ready(old))
        barrier.release(old)
        assertTrue(barrier.ready(current))
        barrier.release(current)
        assertFalse(barrier.ready(current))
    }

    @Test
    fun failedApplyNeverOpensPageOrAttemptsDirect() {
        val started = mutableListOf<HostProxy>()
        val finishes = mutableListOf<(String?) -> Unit>()
        val barrier = ProxySwitch { config, finish ->
            started += config
            finishes += finish
        }
        val owner = barrier.claim()
        var error: String? = null
        barrier.ensure(owner, socks) { error = it }
        finishes[0]("proxyOverrideUnavailable")
        assertEquals("proxyOverrideUnavailable", error)
        assertFalse(barrier.ready(owner))
        assertEquals(listOf(socks), started)
        barrier.ensure(owner, socks) { error = it }
        finishes[1](null)
        assertNull(error)
        assertTrue(barrier.ready(owner))
    }

    @Test
    fun matchingCompletedOverrideCanBeReusedButPendingOverrideCannot() {
        val finishes = mutableListOf<(String?) -> Unit>()
        val barrier = ProxySwitch { _, finish -> finishes += finish }
        val first = barrier.claim()
        barrier.ensure(first, direct) {}
        val next = barrier.claim()
        barrier.ensure(next, direct) {}
        assertFalse(barrier.ready(next))
        finishes.single()(null)
        assertTrue(barrier.ready(next))
        val third = barrier.claim()
        barrier.ensure(third, direct) {}
        assertTrue(barrier.ready(third))
        assertEquals(1, finishes.size)
    }

    @Test
    fun attachmentPathCannotBypassManualOrSystemProxy() {
        assertTrue(FileRules.permitsNativeDownload(direct, false))
        assertFalse(FileRules.permitsNativeDownload(null, false))
        assertFalse(FileRules.permitsNativeDownload(direct, true))
        // The shared client uses the configured manual route itself, never the OS default.
        for (proxy in listOf(http, socks)) {
            assertTrue(FileRules.permitsNativeDownload(proxy, false))
            assertTrue(FileRules.permitsNativeDownload(proxy, true))
            assertFalse(FileRules.permitsNativeDownload(HostProxy.parse(proxy.json().put("hasCredentials", true)), false))
        }
        assertNotNull(
            FileRules.target("http://example.test/nf/", "http://example.test:80/nf/file.pdf")
        )
        assertNull(
            FileRules.target("https://example.test/nf/", "http://example.test:443/nf/file.pdf")
        )
    }

    @Test
    fun identicalFactsAreCoalescedWithoutDroppingRevocationOrRetries() {
        val changes = ChangedPayloads()
        assertTrue(changes.changed("device", "foreground,online,minute=100"))
        repeat(100) { assertFalse(changes.changed("device", "foreground,online,minute=100")) }
        assertTrue(changes.changed("device", "foreground,online,minute=101"))
        assertTrue(changes.changed("device", "locked,offline"))
        changes.failed("device", "foreground,online,minute=101")
        assertFalse(changes.changed("device", "locked,offline"))
        changes.failed("device", "locked,offline")
        assertTrue(changes.changed("device", "locked,offline"))
        changes.forget("device")
        assertTrue(changes.changed("device", "locked,offline"))
        assertTrue(changes.changed("server", "verified"))
        changes.retain(setOf("device"))
        assertTrue(changes.changed("server", "verified"))
    }
}
