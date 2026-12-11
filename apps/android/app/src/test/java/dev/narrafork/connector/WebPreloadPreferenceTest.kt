package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class WebPreloadPreferenceTest {
    private val a = Server("a".repeat(32), "Private alias", "https://local.invalid/team/", "b".repeat(32), true, 9, null, null)
    private val b = a.copy(id = "c".repeat(32), profile = "d".repeat(32))
    private val choice = WebPreloadPreference()
    private fun take(vararg servers: Server, occupied: (String) -> Boolean = { false }) =
        choice.take(servers.associateBy { it.id }, occupied)

    @Test fun defaultAndPassiveSettingsReadDoNotQueuePages() {
        choice.offer(a)
        assertNull(take(a))
        choice.update(false, enableHere = true, connected = listOf(a))
        assertNull(take(a))
        choice.update(true, enableHere = false, connected = listOf(a))
        assertNull(take(a))
    }

    @Test fun optInQueuesBoundConnectedPagesOnceAndSkipsOpenPages() {
        choice.update(true, enableHere = true, connected = listOf(a, b, b.copy(id = "e".repeat(32), selected = false)))
        val renamed = b.copy(name = "Renamed")
        assertEquals(renamed, take(a, renamed, occupied = { it == a.id }))
        choice.offer(b)
        choice.offer(a)
        assertNull(take(a, b))
    }

    @Test fun rotationDisconnectCleanupAndMountChangesInvalidateReservations() {
        for (replacement in listOf(a.copy(selected = false), a.copy(profile = b.profile), a.copy(epoch = 10),
                a.copy(cleanup = "remove"), a.copy(url = "https://local.invalid/elsewhere/"), a.copy(user = "other"))) {
            choice.update(true, enableHere = true, connected = listOf(a))
            assertNull(take(replacement))
            choice.offer(replacement)
            assertNull(take(replacement))
        }
    }

    @Test fun cancelAndDisableDoNotRequeueButReconnectCan() {
        choice.update(true, enableHere = true, connected = listOf(a, b))
        choice.skip(a.id)
        choice.offer(a)
        assertEquals(b, take(a, b))
        assertNull(take(a, b))
        choice.forget(a.id)
        choice.offer(a)
        assertEquals(a, take(a))
        choice.update(true, enableHere = true, connected = listOf(a))
        choice.update(false, enableHere = false, connected = listOf(a))
        choice.update(true, enableHere = false, connected = listOf(a))
        assertNull(take(a))
    }
}
