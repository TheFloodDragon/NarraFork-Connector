package dev.narrafork.connector

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class ReaderRefreshTest {
    private fun page(text: String = "Synthetic text") =
        JSONObject()
            .put(
                "rows",
                JSONArray()
                    .put(
                        JSONObject()
                            .put("role", "assistant")
                            .put("time", "10:00")
                            .put(
                                "blocks",
                                JSONArray().put(JSONObject().put("kind", "text").put("text", text)),
                            )
                    ),
            )
            .put("anchorLost", false)
            .put("beforeSeq", 10L)
            .put("status", "online")
            .put("confirmedAt", 100L)
            .put("expiresAt", 200L)

    @Test
    fun renewedAuthorizationAndStatusDoNotChangeSelectableContent() {
        val first = ReaderWindow.parse(page())
        val renewed = page().put("confirmedAt", 101L).put("expiresAt", 201L).put("status", "syncing")
        assertEquals(first, ReaderWindow.parse(renewed))
        assertNotEquals(first, ReaderWindow.parse(page("Changed message")))
        assertNotEquals(first, ReaderWindow.parse(page().put("anchorLost", true)))
        assertNotEquals(first, ReaderWindow.parse(page().put("beforeSeq", 9L)))
        val changedRole = page()
        changedRole.getJSONArray("rows").getJSONObject(0).put("role", "user")
        assertNotEquals(first, ReaderWindow.parse(changedRole))
    }

    @Test
    fun unchangedRowsStillRequireCurrentAccessAndUnexpiredLease() {
        for (status in listOf("online", "offline", "syncing")) {
            assertEquals(200000L, ReaderWindow.leaseDue(status, null, 100, 200, 199999))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 100, 200, 200000))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 201, 300, 199999))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 0, 200, 199999))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 100, -1, 199999))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 100, Long.MAX_VALUE, 199999))
        }
        for (status in listOf(null, "locked", "lostAccess", "firstSync", "unavailable"))
            assertEquals(0L, ReaderWindow.leaseDue(status, null, 100, 200, 199999))
        assertEquals(0L, ReaderWindow.leaseDue("offline", "cache", 100, 0, 159999))
        assertEquals(0L, ReaderWindow.leaseDue("online", "online", 100, 0, 159999))
        assertEquals(160000L, ReaderWindow.leaseDue("online", null, 100, 0, 159999))
        assertEquals(200000L, ReaderWindow.leaseDue("syncing", "online", 100, 200, 199999))
    }

    @Test
    fun manualAndRestoreOpensAreDistinctAndOtherRequestsNeverCarryIntent() {
        assertTrue(openReaderCommand("server", "story", true).getBoolean("manual"))
        assertFalse(openReaderCommand("server", "story", false).getBoolean("manual"))
        val pane = ReaderPane("server", "story", 9_007_199_254_740_991L)
        for ((op, command) in listOf("reader.preview" to pane.preview(18L), "reader.view" to pane.read(null),
            "reader.page" to pane.read(18L), "reader.release" to pane.release())) {
            assertEquals(op, command.getString("op"))
            assertEquals("server", command.getString("serverId"))
            assertEquals("story", command.getString("narratorId"))
            assertEquals(pane.handle, wireInteger(command.opt("paneHandle")))
            assertFalse(command.has("manual"))
            assertEquals(op in setOf("reader.preview", "reader.page"), command.has("beforeSeq"))
        }
        for (value in listOf(null, "7", 7.5, -1, 0, Long.MAX_VALUE)) assertNull(wireInteger(value))
    }

    @Test
    fun closedOrSupersededOpenReleasesOnlyItsOwnHandleEvenForTheSameNarrator() {
        val released = mutableListOf<ReaderPane>()
        val slot = ReaderPaneSlot { released += it }
        val old = ReaderPane("server", "story", 1)
        val new = old.copy(handle = 2)
        val first = slot.begin()
        val second = slot.begin()
        assertTrue(slot.complete(second, new, true))
        assertFalse(slot.complete(first, old, true))
        assertEquals(new, slot.pane)
        assertEquals(listOf(old), released)
        slot.clear(); slot.clear()
        assertEquals(listOf(old, new), released)
        val abandoned = old.copy(handle = 3)
        assertFalse(slot.complete(slot.begin(), abandoned, false))
        assertNull(slot.pane)
        assertEquals(listOf(old, new, abandoned), released)
    }

    private val server = Server("server", "name", "https://test", "profile", true, 3, "user", null)

    private fun status(verified: Any, epoch: Any = server.epoch) = JSONObject().put("ok", true)
        .put("data", JSONObject().put("verified", verified).put("authEpoch", epoch))

    private inner class History {
        var bound = server
        var generation = 1L
        var unlocked = true
        val calls = mutableListOf<JSONObject>()
        val ops get() = calls.map { it.getString("op") }
        val slot = ReaderPaneSlot { calls += it.release() }
        val displayed = mutableListOf<JSONObject?>()
        lateinit var onStatus: (JSONObject) -> Unit
        lateinit var onRestore: (Boolean) -> Unit
        lateinit var onOpen: (JSONObject) -> Unit
        var restores = 0
        var renders = 0
        val verified = mutableSetOf<Pair<String, Long>>()
        val session = NativeSessionCheck(verified, { command, result ->
            calls += command
            onStatus = result
        }, {}, { renders++ })

        fun check(online: Boolean = true, ready: ((Boolean) -> Unit)? = null) {
            val visit = generation
            session.verify(server, visit, online, ready, { bound.takeIf { unlocked && visit == generation } }) { _, done ->
                restores++
                onRestore = done
            }
        }

        fun open(manual: Boolean = true, offline: Boolean = false) {
            val visit = generation
            slot.open(server.id, "story", manual, { generation == visit && unlocked },
                { ready -> check(!offline, ready) },
                { command, result -> calls += command; onOpen = result }, displayed::add,
                { calls += slot.pane!!.read(null) })
        }

        fun opened(handle: Any = 7L) {
            onOpen(JSONObject().put("ok", true).put("data", JSONObject().put("paneHandle", handle)
                .put("preview", JSONObject().put("status", "firstSync"))))
        }
    }

    @Test
    fun coldManualOpenWaitsForRestoreAndFetchesExactlyOnce() {
        val h = History()
        h.open()
        assertEquals(listOf("service.status"), h.ops)
        h.onStatus(status(false))
        h.onStatus(status(false))
        assertEquals(1, h.restores)
        assertEquals(listOf("service.status"), h.ops)
        h.onRestore(true)
        h.onRestore(true)
        h.opened()
        assertEquals(listOf("service.status", "reader.open", "reader.view"), h.ops)
        assertTrue(h.calls[1].getBoolean("manual"))
        assertEquals(7L, h.calls.last().getLong("paneHandle"))
        assertEquals("firstSync", h.displayed.single()?.getString("status"))
    }

    @Test
    fun manualRefreshJoinsCurrentRestorationButCannotReviveAnAbortedCheck() {
        val h = History()
        h.check(); h.onStatus(status(false))
        h.open()
        h.onRestore(true); h.opened()
        assertEquals(listOf("service.status", "reader.open", "reader.view"), h.ops)
        assertEquals(1, h.restores)
        assertEquals(0, h.renders)
        h.generation++; h.slot.clear(); h.verified.clear()
        h.open(); h.onStatus(status(false))
        val stale = h.onRestore
        h.session.cancel(); h.slot.clear()
        h.open()
        stale(true)
        assertTrue(h.verified.isEmpty())
        assertEquals("service.status", h.ops.last())
        h.onStatus(status(true)); h.opened(9)
        assertEquals(2, h.ops.count { it == "reader.view" })
    }

    @Test
    fun returningThroughHomeReusesLiveCoreProofAndExpiredProofRequiresRestore() {
        val h = History()
        h.open(); h.onStatus(status(true)); h.opened()
        val binding = server.id to server.epoch
        assertTrue(binding in h.verified)
        h.generation++; h.slot.clear(); h.verified.clear() // Home
        h.check() // Inbox
        h.onStatus(status(true))
        assertTrue(binding in h.verified)
        assertEquals(1, h.renders)
        h.generation++; h.verified.clear()
        h.open(); h.onStatus(status(true)); h.opened(8)
        assertEquals(0, h.restores)
        assertTrue(binding in h.verified)
        assertEquals(listOf("service.status", "reader.open", "reader.view", "reader.release",
            "service.status", "service.status", "reader.open", "reader.view"), h.ops)
        h.generation++
        h.check()
        h.onStatus(status(false))
        assertFalse(binding in h.verified)
        assertEquals(1, h.restores)
        h.onRestore(false)
        assertFalse(binding in h.verified)
        assertEquals(2, h.renders)
    }

    @Test
    fun failedStatusMissingHandleAndFailedRestoreCannotReplayOnRedraw() {
        for (reply in listOf(status(true, 4), status(true, "3"), status("true"), status(true).put("ok", false), status(false))) {
            val h = History()
            h.open(); h.onStatus(reply)
            if (h.restores > 0) { h.onRestore(false); h.onRestore(true) }
            assertEquals(listOf("service.status"), h.ops)
            assertNull(h.displayed.single())
            h.open(manual = false); h.opened()
            assertFalse(h.calls.last().getBoolean("manual"))
            assertEquals(listOf("service.status", "reader.open"), h.ops)
        }
        val h = History()
        h.open(); h.onStatus(status(true)); h.opened(JSONObject.NULL)
        assertNull(h.slot.pane)
        assertEquals(listOf("service.status", "reader.open"), h.ops)
    }

    @Test
    fun changedBindingLockedOrSupersededReaderDropsPendingIntentAndLateHandle() {
        for (replacement in listOf(server.copy(id = "other"), server.copy(user = "other"), server.copy(epoch = 4),
            server.copy(url = "https://other"), server.copy(profile = "other"), server.copy(selected = false),
            server.copy(cleanup = "logout"))) {
            val h = History()
            h.open(); h.onStatus(status(false))
            h.bound = replacement
            h.onRestore(true)
            assertEquals(listOf("service.status"), h.ops)
        }
        val h = History()
        h.open(); h.unlocked = false; h.onStatus(status(false))
        assertEquals(0, h.restores)
        h.unlocked = true; h.generation++
        h.open(); h.onStatus(status(false))
        h.generation++; h.slot.clear()
        h.open(manual = false); h.opened(8)
        h.onRestore(true)
        assertEquals(8L, h.slot.pane?.handle)
        assertEquals(listOf("service.status", "service.status", "reader.open"), h.ops)
        h.open(); h.onStatus(status(true))
        h.generation++; h.slot.clear(); h.opened(9)
        assertEquals("reader.release", h.ops.last())
        assertEquals(9L, h.calls.last().getLong("paneHandle"))
        assertFalse("reader.view" in h.ops)
    }

    @Test
    fun offlineManualOpenUsesCoreWithoutNetworkRestore() {
        val h = History()
        h.open(offline = true); h.opened()
        assertEquals(listOf("reader.open", "reader.view"), h.ops)
        assertTrue(h.calls.first().getBoolean("manual"))
        assertEquals(0, h.restores)
    }

    @Test
    fun recentViewsAreBoundedAndDoNotInterpretUrlsOrNonIntegerDates() {
        val recent = JSONObject("""{"items":[{"narratorId":"story","lastViewedAt":100,"trackingUntil":200},
            {"narratorId":"story","lastViewedAt":90,"trackingUntil":190},
            {"narratorId":"https://x.test","lastViewedAt":100,"trackingUntil":200},
            {"narratorId":"invalid","lastViewedAt":"100","trackingUntil":200}]}""")
        assertEquals(listOf(RecentNarrator("story", 100, 200)), RecentNarrator.parse(recent))
    }

    @Test
    fun renderedWindowKeepsExistingBounds() {
        val rows = JSONArray()
        repeat(110) {
            val blocks = JSONArray()
            repeat(270) { blocks.put(JSONObject().put("kind", "text").put("text", "Synthetic")) }
            rows.put(JSONObject().put("role", "assistant").put("blocks", blocks))
        }
        val window = ReaderWindow.parse(page().put("rows", rows))
        assertEquals(100, window.rows.size)
        assertEquals(256, window.rows.last().blocks.size)
    }
}
