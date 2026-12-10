package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class WebPageTasksTest {
    @Test fun onlyColdLauncherCanPreloadAndOnlyOnceAfterChecksAndFocus() {
        val g = WebStartupGate()
        g.onCreate(launcher = true, savedState = false, retained = false)
        assertFalse(g.take(false)); assertTrue(g.take(true)); assertFalse(g.take(true))
    }

    @Test fun systemRestoreNonLauncherAndRetainedActivityDoNotArmStartup() {
        for (entry in listOf(Triple(false, false, false), Triple(true, true, false), Triple(true, false, true))) {
            val g = WebStartupGate()
            g.onCreate(entry.first, entry.second, entry.third)
            assertFalse(g.take(true))
            g.onCreate(true, false, false)
            assertFalse(g.take(true)) // a subsequent instance cannot promote a non-launch startup
        }
    }

    @Test fun notificationHandoffOrLeavingCancelsBeforeFocusAndRecreationCannotRearm() {
        val g = WebStartupGate()
        g.onCreate(true, false, false)
        assertFalse(g.take(false))
        g.cancel() // a private inbox handoff can arrive in an otherwise ordinary launcher Intent
        assertFalse(g.take(true))
        g.onCreate(true, false, false); assertFalse(g.take(true))
    }

    @Test fun ordinaryOpenCanNavigateWhileHomeButClaimsItsWindowOnceAfterFocus() {
        val request = WebWindowRequest(true)
        // A core/proxy callback may have already created the page. Home, then an unfocused
        // foreground window, must both leave the same display request pending.
        repeat(2) { assertFalse(request.claim(false)); assertTrue(request.pending) }
        assertTrue(request.claim(true)); request.shown()
        assertTrue(request.presented); assertFalse(request.claim(true))
    }

    @Test fun hiddenPreloadNeedsAnExplicitOpenAndCanWaitForFocus() {
        val request = WebWindowRequest(false)
        assertFalse(request.claim(true)); assertFalse(request.presented)
        request.request()
        assertFalse(request.claim(false)); assertTrue(request.claim(true))
        request.shown(); assertFalse(request.claim(true))
    }

    @Test fun stopAtAnyStageCannotBeUndoneByAFocusOrReadyCallback() {
        for (initial in listOf(false, true)) {
            val request = WebWindowRequest(initial)
            request.cancel(); request.request(); request.shown()
            assertFalse(request.claim(true)); assertFalse(request.pending); assertFalse(request.presented)
        }
    }

    @Test fun retainingAPageIgnoresRenamesButRequiresTheOriginalAccountMountAndProfile() {
        val s = Server("1".repeat(32), "test", "https://example.test/a/", "2".repeat(32), true, 3, null, null)
        assertTrue(webBinding(s, s.copy(name = "renamed")))
        for (other in listOf(null, s.copy(url = "https://example.test/b/"), s.copy(user = "new"), s.copy(epoch = 4),
                s.copy(profile = "3".repeat(32)), s.copy(id = "4".repeat(32)), s.copy(selected = false), s.copy(cleanup = "logout")))
            assertFalse(webBinding(s, other))
    }
}
