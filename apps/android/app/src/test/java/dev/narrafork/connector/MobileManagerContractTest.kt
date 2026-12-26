package dev.narrafork.connector

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class MobileManagerContractTest {
    private val id = "a".repeat(32)
    private val bridge = MobileManagerContract

    @Test fun managerOnlyAcceptsTypedRoutesAndServerActions() {
        assertNull(bridge.validate(cmd("mobile.navigate", "page" to "settings")))
        for (page in listOf("management", "settings", "auth", "inbox", "reader")) {
            assertNull(bridge.validate(cmd("mobile.navigate", "page" to page, "serverId" to id)))
        }
        assertNull(bridge.validate(cmd("open", "serverId" to id, "mode" to "tab")))
        assertNull(bridge.validate(cmd("add", "url" to "https://example.invalid/nf/")))
        for (request in listOf(
            cmd("mobile.navigate", "page" to "auth"), cmd("mobile.navigate", "page" to "web", "serverId" to id),
            cmd("network.set"), cmd("device.scope"), cmd("cleaned"), cmd("service.decide"),
            cmd("open", "serverId" to id, "url" to "https://example.invalid/"),
            cmd("open", "serverId" to id, "mode" to "window"), cmd("list", "profile" to id),
            cmd("add", "url" to "https://example.invalid/?ticket=x"), cmd("add", "url" to "https://invalid\\path/"),
            cmd("add", "url" to "https://example.invalid/team+unsafe/"), cmd("add", "url" to "http://nf.test/../x"),
            cmd("rename", "serverId" to id, "name" to ""), cmd("rename", "serverId" to id, "name" to "a".repeat(97)),
            cmd("rename", "name" to 4, "serverId" to id), cmd("remove", "serverId" to "invalid"),
            cmd("policy.get", "scope" to "global", "serverId" to id), cmd("policy.get", "scope" to "server")
        )) assertNotNull(request.toString(), bridge.validate(request))
    }

    @Test fun tabAndTransferCommandsAreScopedToOpaqueIds() {
        for (op in listOf("panes", "paneGeometry", "downloads.list", "downloads.clear")) {
            assertNull(bridge.validate(cmd(op)))
            assertNotNull(bridge.validate(cmd(op, "serverId" to id)))
        }
        for (op in listOf("focusPane", "closePane", "downloads.cancel")) {
            val key = if (op == "downloads.cancel") "id" else "paneId"
            assertNull(bridge.validate(cmd(op, key to id)))
            assertNotNull(bridge.validate(cmd(op, key to "file:///download")))
            assertNotNull(bridge.validate(cmd(op, key to id, "profile" to id)))
        }
        assertNull(bridge.validate(cmd("mobile.navigate", "page" to "home")))
        assertNotNull(bridge.validate(cmd("mobile.navigate", "page" to "home", "serverId" to id)))
        assertNotNull(bridge.validate(cmd("downloads.reveal", "id" to id)))
    }

    @Test fun managerRepliesOmitPartitionAndPrivateHostData() {
        val server = JSONObject().put("name", "Fixture").put("id", id).put("profile", "b".repeat(32))
            .put("hostOnly", "not for UI").put("loginState", "mismatch").put("userId", "previous").put("verifiedAt", 1)
        val response = JSONObject().put("ok",true).put("data", JSONArray().put(server))
        val row = bridge.project("list", response).getJSONArray("data").getJSONObject(0)
        assertEquals(id, row.getString("id"))
        assertFalse(row.has("profile")); assertFalse(row.has("hostOnly"))
        assertTrue(row.isNull("userId")); assertTrue(row.isNull("verifiedAt"))
        assertTrue(bridge.project("connect", response).isNull("data"))
        assertFalse(bridge.project("list", response.put("data", server)).getBoolean("ok"))
        val error = JSONObject().put("ok", false).put("error", "file:///private")
        assertEquals("hostUnavailable", bridge.project("list", error).getString("error"))
    }
}
