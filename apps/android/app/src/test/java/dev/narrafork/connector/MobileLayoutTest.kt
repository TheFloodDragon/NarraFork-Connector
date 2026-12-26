package dev.narrafork.connector

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class MobileLayoutTest {
    private val a = Server("a".repeat(32), "Private name", "https://one.invalid/", "1".repeat(32), true, 2, null, null)
    private val b = Server("b".repeat(32), "Secret", "https://two.invalid/", "2".repeat(32), true, 5, null, null)
    private val first = LayoutTab("c".repeat(32), a)
    private val second = LayoutTab("d".repeat(32), b)
    private val third = LayoutTab("e".repeat(32), a)
    private val servers = listOf(a,b).associateBy { it.id }
    private val saved = MobileLayout(listOf(first,second,third), second.id, listOf(second.id), false, 65)

    @Test fun allTabsSurviveIndependentlyOfVisiblePaneLimit() {
        val raw = saved.encode()
        assertFalse(raw.contains(a.name)); assertFalse(raw.contains(a.url))
        assertEquals(saved, MobileLayout.decode(raw, servers))
        assertTrue(MobileLayout.decode(saved.copy(manager = true).encode(), servers)!!.manager)
        val closed = saved.copy(tabs = listOf(second, third))
        assertEquals(closed, MobileLayout.decode(closed.encode(), servers))
    }

    @Test fun onlyValidCurrentBindingsSurvive() {
        for (invalid in listOf(b.copy(selected = false), b.copy(epoch = 6), b.copy(profile = "f".repeat(32)),
                b.copy(cleanup = "logout"), b.copy(loginMode = "native"))) {
            val restored = MobileLayout.decode(saved.encode(), servers + (b.id to invalid))!!
            assertEquals(listOf(first, third), restored.tabs)
            assertEquals(third.id, restored.active); assertTrue(restored.visible.isEmpty())
        }
        assertNull(MobileLayout.decode(saved.encode(), emptyMap()))
        assertNull(MobileLayout.decode("{", servers))
        assertNull(MobileLayout.decode(JSONObject(saved.encode()).put("version", 3).toString(), servers))
        val duplicate = saved.copy(tabs = listOf(first, first, second))
        assertEquals(listOf(first, second), MobileLayout.decode(duplicate.encode(), servers)!!.tabs)
    }
}
