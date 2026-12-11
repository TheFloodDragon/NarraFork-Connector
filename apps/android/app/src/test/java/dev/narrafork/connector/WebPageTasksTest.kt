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

    @Test fun backgroundRenderPolicyNeverSelectsUnopenedTabsAndDefaultsOff() {
        for (value in listOf(null, "off", "unexpected", true)) assertEquals(WebBackgroundMode.OFF, WebBackgroundMode.parse(value))
        val current = WebBackgroundMode.parse("current")
        val all = WebBackgroundMode.parse("all")
        assertTrue(current.keeps(opened = true, current = true))
        assertFalse(current.keeps(opened = true, current = false))
        assertTrue(all.keeps(opened = true, current = false))
        assertFalse(WebBackgroundMode.OFF.keeps(opened = true, current = true))
        for (mode in WebBackgroundMode.values()) assertFalse(mode.keeps(opened = false, current = true))
    }

    @Test fun onlyVisibleOrAuthorizedRenderingRunsAndThePickerAlwaysPauses() {
        fun render(ready: Boolean, visible: Boolean = false, warm: Boolean = false,
                   selected: Boolean = false, lease: Boolean = false, picker: Boolean = false) =
            shouldRunWebDocument(ready, visible, warm, selected, lease, picker)
        assertTrue(render(true, visible = true))
        assertTrue(render(true, warm = true))
        assertTrue(render(true, selected = true))
        assertFalse(render(true)) // An ordinary hidden tab is parked in off mode.
        assertFalse(render(false, warm = true, lease = true)) // Service eligibility never warms a hidden site.
        assertFalse(render(false, selected = true)) // Missing/revoked service eligibility does not render in the background.
        assertTrue(render(false, selected = true, lease = true))
        assertFalse(render(false, lease = true))
        assertFalse(render(true, visible = true, selected = true, lease = true, picker = true))
    }
    @Test fun retainingAPageIgnoresRenamesButRequiresTheOriginalAccountMountAndProfile() {
        val s = Server("1".repeat(32), "test", "https://example.test/a/", "2".repeat(32), true, 3, null, null)
        assertTrue(webBinding(s, s.copy(name = "renamed")))
        for (other in listOf(null, s.copy(url = "https://example.test/b/"), s.copy(user = "new"), s.copy(epoch = 4),
                s.copy(profile = "3".repeat(32)), s.copy(id = "4".repeat(32)), s.copy(selected = false), s.copy(cleanup = "logout")))
            assertFalse(webBinding(s, other))
    }
}
