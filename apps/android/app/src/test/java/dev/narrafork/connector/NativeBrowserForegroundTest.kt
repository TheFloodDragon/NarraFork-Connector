package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class NativeBrowserForegroundTest {
    private val key = NativeBrowserForeground.Key("a".repeat(32), "b".repeat(32), 1,
        "https://example.invalid/app/", "c".repeat(32), 1, "d".repeat(32))

    @Test fun onlyCurrentNativeEvidenceMayExtendVisibility() {
        val foreground = NativeBrowserForeground()
        assertNull(foreground.key(1))
        assertFalse(foreground.renew(key, 2))
        assertTrue(foreground.claim(key, 3))
        assertTrue(foreground.renew(key, 503))
        assertTrue(foreground.holds(key, 503 + NativeBrowserForeground.TTL - 1))
        assertFalse(foreground.renew(key, 503 + NativeBrowserForeground.TTL))
        assertNull(foreground.key(504 + NativeBrowserForeground.TTL))
    }

    @Test fun staleAcknowledgementAndHeartbeatCannotAffectANewDocument() {
        val foreground = NativeBrowserForeground()
        assertTrue(foreground.claim(key, 0))
        for (other in listOf(key.copy(serverId = "e".repeat(32)), key.copy(profile = "f".repeat(32)),
            key.copy(mount = "https://example.invalid/other/"), key.copy(epoch = 2),
            key.copy(document = 2), key.copy(launch = "e".repeat(32)), key.copy(nonce = "f".repeat(32)))) {
            assertFalse(foreground.claim(other, 1))
            assertFalse(foreground.renew(other, 1))
            assertFalse(foreground.revoke(other))
        }
        assertTrue(foreground.revoke(key))
        assertFalse(foreground.holds(key, 2))
        val next = key.copy(nonce = "1".repeat(32), document = 2)
        assertTrue(foreground.claim(next, 3))
        assertFalse(foreground.revoke(key))
        assertFalse(foreground.renew(key, 4))
        assertTrue(foreground.holds(next, 5))
        foreground.clear()
        assertFalse(foreground.renew(next, 6))
    }

    @Test fun invalidScopeOrClockCannotAssertForeground() {
        val foreground = NativeBrowserForeground()
        for (bad in listOf(key.copy(epoch = 0), key.copy(document = 0), key.copy(mount = "not-a-mount"),
            key.copy(launch = ""), key.copy(profile = ""), key.copy(nonce = ""))) assertFalse(foreground.claim(bad, 5))
        assertTrue(foreground.claim(key, 7))
        assertFalse(foreground.holds(key, 6))
        assertNull(foreground.key(8))
        assertFalse(foreground.claim(key, Long.MAX_VALUE))
    }
}
