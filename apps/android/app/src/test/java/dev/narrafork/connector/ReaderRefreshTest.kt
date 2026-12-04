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
        val renewed =
            page().put("confirmedAt", 101L).put("expiresAt", 201L).put("status", "syncing")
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
            assertTrue(ReaderWindow.visible(status, 100, 200, 199999))
            assertFalse(ReaderWindow.visible(status, 100, 200, 200000))
            assertFalse(ReaderWindow.visible(status, 0, 200, 199999))
            assertFalse(ReaderWindow.visible(status, 100, -1, 199999))
            assertFalse(ReaderWindow.visible(status, 100, Long.MAX_VALUE, 199999))
        }
        for (status in
            listOf(null, "locked", "lostAccess", "firstSync", "unavailable")) assertFalse(
            ReaderWindow.visible(status, 100, 200, 199999)
        )
        assertFalse(ReaderWindow.visible("offline", 100, 0, 199999))
        assertTrue(ReaderWindow.visible("online", 100, 0, 199999))
    }

    @Test
    fun onlyNewestDesiredPageRunsAfterInFlightRead() {
        val reads = LatestRead<String>()
        val first = requireNotNull(reads.request("latest"))
        repeat(100) { assertNull(reads.request("latest")) }
        assertNull(reads.request("before-100"))
        assertNull(reads.request("before-50"))
        assertNull(reads.request("before-10"))
        val result = requireNotNull(reads.complete(first))
        assertFalse(result.display)
        val next = requireNotNull(result.next)
        assertEquals("before-10", next.value)
        assertTrue(reads.busy)
        assertNull(reads.complete(first))
        val done = requireNotNull(reads.complete(next))
        assertTrue(done.display)
        assertNull(done.next)
        assertFalse(reads.busy)
    }

    @Test
    fun returningToInFlightWindowRemovesUnnecessaryPendingRead() {
        val reads = LatestRead<String>()
        val first = requireNotNull(reads.request("latest"))
        reads.request("older")
        reads.request("latest")
        val result = requireNotNull(reads.complete(first))
        assertTrue(result.display)
        assertNull(result.next)
        assertFalse(reads.busy)
    }

    @Test
    fun privacyExpiryAndNavigationCancelPendingAndRejectLateResults() {
        val reads = LatestRead<String>()
        val old = requireNotNull(reads.request("private"))
        reads.request("older private")
        reads.cancel()
        assertFalse(reads.busy)
        val fresh = requireNotNull(reads.request("private"))
        assertNotEquals(old, fresh)
        assertNull(reads.complete(old))
        assertTrue(reads.busy)
        assertTrue(requireNotNull(reads.complete(fresh)).display)
        assertFalse(reads.busy)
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
