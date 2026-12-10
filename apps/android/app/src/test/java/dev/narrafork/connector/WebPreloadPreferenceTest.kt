package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class WebPreloadPreferenceTest {
    private val a = Server("a".repeat(32), "Private alias", "https://local.invalid/team/", "b".repeat(32), true, 9, "private-user", null)
    private val b = a.copy(id = "c".repeat(32), profile = "d".repeat(32))
    private var saved: String? = null
    private val choice = WebPreloadPreference({ saved }, { saved = it })

    @Test fun unsetNeverChoosesTheFirstServer() {
        assertNull(choice.candidate(listOf(a, b)))
        choice.remember(a.copy(selected = false))
        choice.remember(a.copy(cleanup = "logout"))
        assertNull(saved)
    }

    @Test fun optInStoresOnlyBindingAndFollowsRename() {
        choice.remember(a)
        assertEquals("${a.id}:${a.profile}:9", saved)
        assertEquals(a.copy(name = "Renamed"), choice.candidate(listOf(b, a.copy(name = "Renamed"))))
        assertFalse(choice.matches(b))
    }

    @Test fun rotationDisconnectCleanupAndAmbiguousRecordsCannotOpen() {
        choice.remember(a)
        for (bad in listOf(a.copy(selected = false), a.copy(profile = b.profile), a.copy(epoch = 10), a.copy(cleanup = "remove"))) {
            assertNull(choice.candidate(listOf(b, bad)))
        }
        assertNull(choice.candidate(listOf(a, a.copy(epoch = 10))))
        assertNull(choice.candidate(listOf(b)))
    }

    @Test fun changingOrForgettingOneTargetDoesNotSelectAnother() {
        choice.remember(a)
        choice.remember(b)
        choice.forget(a.id)
        assertEquals(b, choice.candidate(listOf(a,b)))
        choice.forget(b.id)
        assertNull(choice.candidate(listOf(a,b)))
    }

    @Test fun corruptPreferenceFailsClosed() {
        val prefix = "${a.id}:${a.profile}:"
        for (bad in listOf("", prefix+"+9", prefix+"09", prefix+"0", prefix+"-1", prefix+"9007199254740992", prefix+"9:extra", "x".repeat(4096))) {
            saved = bad
            assertFalse(choice.matches(a))
            assertNull(choice.candidate(listOf(a)))
        }
    }
}
