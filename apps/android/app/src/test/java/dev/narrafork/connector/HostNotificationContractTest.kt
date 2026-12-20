package dev.narrafork.connector

import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** Pure wire/presentation checks, not device, authenticated server or background-delivery evidence. */
class HostNotificationContractTest {
    private val serverId = "0".repeat(32)
    private val noticeId = "1".repeat(32)
    private val actionId = "2".repeat(32)
    private val states = listOf("locked", "cleanup", "disconnected", "offline", "checking", "verified", "unverified",
        "webUnknown", "signedOut", "mfa", "expired", "unavailable", "mismatch")
    private fun server(state: String = "verified", mode: Any = "native", at: Any = 1_790_000_000_000L) = JSONObject()
        .put("id", serverId).put("profile", noticeId).put("name", "Synthetic server")
        .put("url", "https://local.invalid/nf-a/").put("selected", true).put("authEpoch", 7)
        .put("userId", "private fixture user").put("cleanup", JSONObject.NULL)
        .put("loginMode", mode).put("loginState", state).put("verifiedAt", at)
    private fun quick(verb: String = "confirmOutline", summary: String = "调整 2 个步骤") = JSONObject()
        .put("actionId", actionId).put("verb", verb).put("summary", summary)
    private fun rows(vararg values: Pair<String, Any>) = JSONObject().apply {
        values.forEach { (key, value) -> put(key, JSONObject().put("value", value).put("parentValue", value)) }
    }

    @Test fun onlyListProjectionsCanShowTheVerifiedIdentity() {
        val raw = server()
        val listed = Server.parse(raw, loginSnapshot = true)
        assertEquals("native", listed.loginMode)
        assertEquals("verified", listed.loginState)
        assertEquals(1_790_000_000_000L, listed.verifiedAt)
        assertTrue(LoginStatus.label(listed.loginState, listed.user, true).contains("private fixture user"))
        val response = Server.parse(raw)
        assertNull(response.loginMode); assertNull(response.verifiedAt)
        assertEquals("unavailable", response.loginState)
        assertFalse(LoginStatus.label(response.loginState, response.user, true).contains("private fixture user"))
        for (field in listOf("loginMode", "loginState", "verifiedAt")) {
            val old = JSONObject(raw.toString()).apply { remove(field) }
            assertEquals("unavailable", Server.parse(old, loginSnapshot = true).loginState)
            assertEquals(serverId, Server.parse(old, loginSnapshot = true).id) // Older cores remain navigable.
        }
    }

    @Test fun everyStateIsReadOnlyAndOnlyVerifiedLabelsContainAnAccount() {
        for (state in states) for (mode in listOf<Any>("web", "native", JSONObject.NULL)) {
            val raw = server(state, mode, JSONObject.NULL)
            val before = raw.toString()
            val parsed = Server.parse(raw, loginSnapshot = true)
            assertEquals(state, parsed.loginState); assertEquals(before, raw.toString())
            for (chinese in listOf(false, true)) {
                val label = LoginStatus.label(state, parsed.user, chinese)
                assertTrue(label.isNotBlank())
                assertEquals(state == "verified", label.contains("private fixture user"))
            }
        }
        assertEquals("暂时无法核验", LoginStatus.label("future", "private fixture user", true))
    }

    @Test fun malformedModeStateAndTimestampNeverPromoteSavedUserIdToProof() {
        for (bad in listOf<Any>("cookie", true, 1, JSONObject()))
            assertEquals("unavailable", Server.parse(server(mode = bad), loginSnapshot = true).loginState)
        for (bad in listOf<Any>("1790000000000", -1L, 2.5, true, JSONObject(), 9007199254740992L)) {
            assertEquals("unavailable", Server.parse(server(at = bad), loginSnapshot = true).loginState)
            assertNull(LoginStatus.timestamp(bad))
        }
        for (bad in listOf<Any>("future", "VERIFIED", true, 1, JSONObject.NULL))
            assertEquals("unavailable", Server.parse(server().put("loginState", bad), loginSnapshot = true).loginState)
        assertEquals(0L, LoginStatus.timestamp(0))
        assertEquals(9007199254740991L, LoginStatus.timestamp(9007199254740991L))
        assertTrue(LoginStatus.checkedAt(null, true).contains("尚无"))
        assertTrue(LoginStatus.checkedAt(1_790_000_000_000L, false).startsWith("Last verified:"))
    }

    @Test fun lockCleanupSelectionAndOfflineTakePrecedenceWithoutSigningOutOrLeakingIdentity() {
        val s = Server.parse(server(), loginSnapshot = true)
        assertEquals("locked", LoginStatus.state(s.copy(cleanup = "logout", selected = false), true, false))
        assertEquals("cleanup", LoginStatus.state(s.copy(cleanup = "logout", selected = false), false, false))
        assertEquals("disconnected", LoginStatus.state(s.copy(selected = false), false, false))
        assertEquals("offline", LoginStatus.state(s, false, false))
        assertEquals("verified", LoginStatus.state(s, false, true))
        assertEquals("verified", s.loginState)
        assertNotNull(s.verifiedAt)
        assertFalse(LoginStatus.label("offline", s.user, true).contains(s.user!!))
        assertEquals("网页登录", LoginStatus.source("web", true))
        assertEquals("In-app sign-in", LoginStatus.source("native", false))
        assertEquals("No sign-in method selected", LoginStatus.source(null, false))
    }

    @Test fun independentOpaquePrefixesNeverAcceptCallerRoutesOrDecisionVerbs() {
        assertEquals(actionId, NoticeId.parse(NoticeId.DECIDE + actionId, NoticeId.DECIDE))
        assertNull(NoticeId.parse(NoticeId.DECIDE + actionId))
        assertNull(NoticeId.parse(NoticeId.OPEN + actionId, NoticeId.DECIDE))
        for (bad in listOf(actionId.uppercase().replace('2', 'A'), actionId + "?route=/private", actionId + ":approvePlan", "３".repeat(32), actionId.take(31)))
            assertNull(NoticeId.parse(NoticeId.DECIDE + bad, NoticeId.DECIDE))
        assertNotEquals(NoticeId.OPEN + actionId, NoticeId.DECIDE + actionId)
        assertNotEquals(NoticeId.DECIDE + actionId, NoticeId.DISMISS + actionId)
    }

    @Test fun quickButtonsRequireAnExactSupportedClassifierAndACompletePrintableSummary() {
        val outline = NoticeQuick.parse(quick(), "outline")!!
        assertEquals(actionId, outline.actionId); assertEquals("同意变更", outline.caption(true))
        assertEquals("Approve plan", NoticeQuick.parse(quick("approvePlan"), "plan")!!.caption(false))
        assertEquals("按草稿执行", NoticeQuick.parse(quick("executeDraft"), "plan")!!.caption(true))
        for (detail in listOf("other", "permission", "chat", "plan")) assertNull(NoticeQuick.parse(quick(), detail))
        for (verb in listOf("approve", "deny", "executeDraft", "approvePlan", "ConfirmOutline"))
            assertNull(NoticeQuick.parse(quick(verb), "outline"))
        for (summary in listOf("", " \n ", "x".repeat(513), "unsafe\u202etext", "bad\u0000text", "bad\ud800text"))
            assertNull(NoticeQuick.parse(quick(summary = summary), "outline"))
        assertNotNull(NoticeQuick.parse(quick(summary = "第一步\n第二步"), "outline"))
        assertNull(NoticeQuick.parse(quick().put("summary", 42), "outline"))
        assertNull(NoticeQuick.parse(quick().put("actionId", "not-an-id"), "outline"))
        val note = NoticeContent.parse(JSONObject().put("detail", "outline").put("quick", quick()), true)
        assertTrue(note.text().contains(outline.summary))
        assertFalse(NoticeContent.parse(JSONObject().put("detail", "other").put("quick", quick()), true).text().contains(outline.summary))
    }

    @Test fun deviceAndServerConsentAreIndependentAndNeverImplyBackgroundEligibility() {
        val settings = rows("systemNotifications" to true, "notifyServer" to true, "notifyOutline" to true, "quickOutline" to true)
        assertTrue(NotificationPolicy.quickAllowed("outline", settings))
        assertFalse(NotificationPolicy.quickAllowed("plan", settings))
        for (key in listOf("systemNotifications", "notifyServer", "notifyOutline", "quickOutline")) {
            val blocked = JSONObject(settings.toString()); blocked.getJSONObject(key).put("value", false)
            assertFalse(NotificationPolicy.quickAllowed("outline", blocked))
            blocked.getJSONObject(key).put("value", "true")
            assertFalse(NotificationPolicy.quickAllowed("outline", blocked))
        }
        assertFalse(NotificationPolicy.quickAllowed("outline", JSONObject()))
        for (bundled in listOf(false, true)) {
            val capabilities = SettingsCapabilities.android(bundled, true)
            assertTrue(capabilities.nativeMessageNotifications)
            assertTrue(capabilities.nativeMessageBackground) // Availability is not running or enabled.
            assertFalse(settings.has("background")) // Notification consent does not switch on sync.
        }
        assertFalse(NotificationPolicy.editable("notifyChat", rows("systemNotifications" to false)))
        assertTrue(NotificationPolicy.editable("systemNotifications", JSONObject()))
        assertTrue(NotificationPolicy.editable("cacheMessages", JSONObject()))
    }

    @Test fun explicitEnableAndInheritanceThatEnablesQuickActionsRequireDisclosure() {
        val settings = rows("quickOutline" to false, "quickPlan" to false)
        settings.getJSONObject("quickOutline").put("parentValue", true)
        assertEquals(listOf("quickOutline"), NotificationPolicy.consentKeys(settings, JSONObject().put("quickOutline", true)))
        assertEquals(listOf("quickOutline"), NotificationPolicy.consentKeys(settings, JSONObject().put("quickOutline", JSONObject.NULL)))
        assertEquals(listOf("quickOutline", "quickPlan"), NotificationPolicy.consentKeys(settings, JSONObject().put("quickOutline", true).put("quickPlan", true)))
        for (patch in listOf(JSONObject().put("quickOutline", false), JSONObject().put("notifyOutline", true), JSONObject().put("quickPlan", JSONObject.NULL)))
            assertTrue(NotificationPolicy.consentKeys(settings, patch).isEmpty())
        settings.getJSONObject("quickOutline").put("value", true)
        assertTrue(NotificationPolicy.consentKeys(settings, JSONObject().put("quickOutline", JSONObject.NULL)).isEmpty())
    }

    @Test fun decisionBindingAndSubmissionContainNoSummaryVerbRouteOrCredentials() {
        val decision = NoticeDecision(serverId, 7, noticeId, actionId, "outline", 100)
        assertEquals(decision, NoticeDecision.parse(actionId, decision.binding(), 100))
        for (bad in listOf("$serverId:07:$noticeId:outline", "$serverId:-1:$noticeId:outline", "$serverId:7:$noticeId:approve", "$serverId:7:$noticeId:outline:route", "$serverId:7:invalid:outline"))
            assertNull(NoticeDecision.parse(actionId, bad, 100))
        val request = decision.request()
        assertEquals(setOf("op", "serverId", "authEpoch", "actionId"), request.keys().asSequence().toSet())
        assertEquals("service.decide", request.getString("op"))
        assertEquals(serverId, request.getString("serverId")); assertEquals(7L, request.getLong("authEpoch"))
        assertEquals(actionId, request.getString("actionId"))
        assertFalse(decision.fresh(99)); assertTrue(decision.fresh(100)); assertTrue(decision.fresh(10_100))
        assertFalse(decision.fresh(10_101))
    }

    @Test fun everyDecisionResultIsTerminalAndMalformedRepliesAreUnavailable() {
        for (status in listOf("success", "changed", "denied", "gone", "unknown", "unavailable")) {
            val reply = JSONObject().put("ok", true).put("data", JSONObject().put("status", status))
            assertEquals(status, NoticeDecision.status(reply))
            for (chinese in listOf(false, true)) assertTrue(NoticeDecision.result(status, chinese).isNotBlank())
            if (status != "success") assertTrue(NoticeDecision.result(status, false).contains("No retry"))
            reply.put("ok", false)
            assertEquals("unavailable", NoticeDecision.status(reply))
        }
        for (bad in listOf<Any>("approved", "SUCCESS", 42, true, JSONObject.NULL))
            assertEquals("unavailable", NoticeDecision.status(JSONObject().put("ok", true).put("data", JSONObject().put("status", bad))))
        assertEquals("unavailable", NoticeDecision.status(JSONObject()))
        assertEquals("unavailable", NoticeDecision.status(JSONObject().put("ok", "true").put("data", JSONObject().put("status", "success"))))
    }
}
