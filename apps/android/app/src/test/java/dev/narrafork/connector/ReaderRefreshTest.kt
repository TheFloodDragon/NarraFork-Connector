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
