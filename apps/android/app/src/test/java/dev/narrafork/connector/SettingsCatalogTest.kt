package dev.narrafork.connector

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsCatalogTest {
    private val groups = listOf(SettingsGroup.APPEARANCE, SettingsGroup.CONNECTION, SettingsGroup.WORKSPACE, SettingsGroup.SYNC,
        SettingsGroup.NOTIFICATIONS, SettingsGroup.STORAGE, SettingsGroup.ABOUT)
    private val serverGroups = listOf(SettingsGroup.SYNC, SettingsGroup.NOTIFICATIONS, SettingsGroup.STORAGE)
    private val device = listOf(
        "restoreSelected", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving",
        "theme", "language", "reduceMotion", "restoreLayout", "maxPanes", "shortcutMode", "privateBudgetMiB",
        "preloadWebPage", "backgroundWebRendering", "systemNotifications",
    )
    private val shared = listOf(
        "background", "autoFollowActive", "autoFollowUnread", "status", "messages", "chat", "review",
        "notifyDone", "notifyWaiting", "notifyChat", "sound", "allowApprove", "cacheMessages",
        "messageBudgetMiB", "retentionDays", "offlineLeaseMinutes", "hotLimit", "activityLimit",
        "notifyServer", "notifyOutline", "notifyPlan", "quickOutline", "quickPlan",
    )
    private val retired = listOf(
        "git", "tasks", "prefetch", "gitLimit", "gitIntervalSeconds", "taskIntervalSeconds", "publicBudgetMiB", "accelerate",
        "notifyReview", "quietEnabled", "quietStart", "quietEnd",
    )

    private fun rows(keys: List<String>) = JSONObject().apply {
        for (key in keys) put(key, JSONObject().put("scope", "both").put("editable", true))
    }

    // Synthetic full capabilities keep the original catalog/retired-key compatibility regressions.
    // Real Android editions are always tested with the explicit android factory below.
    private val complete = SettingsCapabilities(true, true, true, true, true)
    private val backgroundOnly = listOf("background", "status", "messages", "chat", "review")
    private val alertsOnly = listOf("notifyDone", "notifyWaiting", "notifyChat", "sound", "allowApprove")
    private val foregroundConditions = listOf("pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving")
    private val automaticTracking = listOf("autoFollowActive", "autoFollowUnread", "hotLimit", "activityLimit")

    private fun catalogKeys(group: SettingsGroup, server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities = complete) =
        SettingsCatalog.keys(group, server, rows, capabilities)
    private fun catalogGroups(server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities = complete) =
        SettingsCatalog.groups(server, rows, capabilities)
    private fun catalogMatches(group: SettingsGroup, query: String, server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities = complete) =
        SettingsCatalog.matches(group, query, server, rows, capabilities)
    private fun catalogResetKeys(server: Boolean, rows: JSONObject, raw: JSONArray?, capabilities: SettingsCapabilities = complete,
                                 editable: (JSONObject) -> Boolean) = SettingsCatalog.resetKeys(server, rows, raw, capabilities, editable)
    private fun visible(server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities = complete) =
        catalogGroups(server, rows, capabilities).flatMap { catalogKeys(it, server, rows, capabilities) }

    private fun overrideRow(local: Any?, server: Boolean = true) = JSONObject()
        .put("scope", "both").put("type", "boolean").put("value", local ?: false).put("parentValue", false)
        .put("source", if (local == null) (if (server) "global" else "builtin") else (if (server) "server" else "global"))
        .put("override", local ?: JSONObject.NULL)

    // NativeSettings supplies the full editing gate; these fixtures toggle permission flags explicitly.
    private fun reset(server: Boolean, rows: JSONObject, raw: JSONArray?, capabilities: SettingsCapabilities = complete) =
        catalogResetKeys(server, rows, raw, capabilities) { row ->
            (!row.has("editable") || row.opt("editable") == true) && (!row.has("readOnly") || row.opt("readOnly") == false)
        }

    @Test fun allCatalogPoliciesHaveOneHomeInStableDisplayOrder() {
        val all = device + shared
assertEquals(38, all.size)
        val forward = rows(all)
        val reverse = rows(all.reversed())
        val visible = visible(false, forward)
        assertEquals(groups, catalogGroups(false, forward))
        assertEquals(listOf("appearance", "connection", "workspace", "sync", "notifications", "storage", "about"), groups.map { it.key })
        assertEquals(listOf("restoreSelected"), catalogKeys(SettingsGroup.CONNECTION, false, forward))
        assertEquals(listOf("theme", "language", "reduceMotion"), catalogKeys(SettingsGroup.APPEARANCE, false, forward))
        assertEquals(listOf("restoreLayout", "maxPanes", "shortcutMode", "preloadWebPage", "backgroundWebRendering"), catalogKeys(SettingsGroup.WORKSPACE, false, forward))
        assertTrue(catalogMatches(SettingsGroup.CONNECTION, "SOCKS5", false, forward))
        assertTrue(catalogMatches(SettingsGroup.SYNC, "同步叙述者消息正文", true, forward))
        assertFalse(catalogMatches(SettingsGroup.SYNC, SettingsCatalog.label("pauseAll", true), true, forward))
        val defaultKeys = all - NotificationPolicy.quickKeys
        assertEquals(defaultKeys.size, visible.size)
        assertEquals(defaultKeys.size, visible.distinct().size)
        assertEquals(defaultKeys.sorted(), visible.sorted())
        for (group in groups) assertEquals(catalogKeys(group, false, forward), catalogKeys(group, false, reverse))

        assertEquals(listOf("preloadWebPage", "backgroundWebRendering"), catalogKeys(SettingsGroup.WORKSPACE, false, forward).takeLast(2))
assertEquals(listOf("systemNotifications","notifyServer","notifyOutline","notifyPlan","notifyDone","notifyWaiting","notifyChat","sound","allowApprove"), catalogKeys(SettingsGroup.NOTIFICATIONS,false,forward))
assertEquals(listOf("notifyServer","notifyOutline","notifyPlan","notifyDone","notifyWaiting","notifyChat","quickOutline","quickPlan","sound","allowApprove"), catalogKeys(SettingsGroup.NOTIFICATIONS,true,forward))
        assertTrue("offlineLeaseMinutes" in catalogKeys(SettingsGroup.STORAGE, false, forward))
    }

    @Test fun deviceOnlyPoliciesNeverReachTheServerEvenWhenMarkedEditable() {
        val rows = rows(device + shared)
        assertEquals(shared.sorted(), visible(true, rows).sorted())
        assertEquals(serverGroups, catalogGroups(true, rows))
        assertEquals(emptyList<String>(), catalogKeys(SettingsGroup.APPEARANCE, true, rows))
        assertTrue(catalogKeys(SettingsGroup.WORKSPACE, true, rows).isEmpty())
    }

    @Test fun serverRespectsCoreScopeAndEditingPermissionsWhileDeviceKeepsReadOnlyRows() {
        val rows = JSONObject()
            .put("status", JSONObject().put("scope", "globalOnly"))
            .put("messages", JSONObject().put("globalOnly", true))
            .put("chat", JSONObject().put("editable", false))
            .put("review", JSONObject().put("scope", "unknown"))
            .put("git", JSONObject.NULL)
            .put("tasks", "not a row")
            .put("unrecognisedFutureKey", JSONObject())
            .put("prefetch", JSONObject().put("scope", "both")) // Retired even when core returns it.
            .put("background", JSONObject().put("scope", "both")) // Rust doesn't send an editable flag.
        assertEquals(listOf("background"), catalogKeys(SettingsGroup.SYNC, true, rows))
        assertEquals(listOf("background", "status", "messages", "chat", "review"), catalogKeys(SettingsGroup.SYNC, false, rows))
        assertFalse(rows.getJSONObject("chat").getBoolean("editable"))
    }

    @Test fun emptyCategoriesAreHiddenButIndependentHostActionsRemainReachable() {
        val empty = JSONObject()
        assertEquals(listOf(SettingsGroup.CONNECTION, SettingsGroup.NOTIFICATIONS, SettingsGroup.ABOUT), catalogGroups(false, empty))
        assertEquals(listOf(SettingsGroup.STORAGE), catalogGroups(true, empty))
        val readOnly = JSONObject().put("notifyWaiting", JSONObject().put("editable", false))
        assertEquals(listOf(SettingsGroup.STORAGE), catalogGroups(true, readOnly))
        assertEquals(listOf("notifyWaiting"), catalogKeys(SettingsGroup.NOTIFICATIONS, false, readOnly))
        assertEquals(listOf(SettingsGroup.CONNECTION, SettingsGroup.SYNC, SettingsGroup.NOTIFICATIONS, SettingsGroup.ABOUT), catalogGroups(false, rows(listOf("background"))))
    }

    @Test fun inheritedOrInactiveValuesAreNotMistakenForMissingPermissionOrOverrides() {
        val inherited = JSONObject("""{"scope":"both","source":"global","value":false,"parentValue":false,"override":null,"active":false,"blockedReasons":["notificationPermissionDenied"]}""")
        val overridden = JSONObject("""{"scope":"both","source":"server","value":0,"parentValue":64,"override":0}""")
        val rows = JSONObject().put("notifyWaiting", inherited).put("messageBudgetMiB", overridden)
        assertEquals(listOf("notifyWaiting", "messageBudgetMiB"), visible(true, rows))
        assertEquals("Inherited", SettingsCatalog.format("notifyWaiting", inherited.opt("override"), false))
        assertEquals("继承", SettingsCatalog.format("notifyWaiting", null, true))
        assertEquals("关闭", SettingsCatalog.format("notifyWaiting", inherited.opt("value"), true))
        assertEquals("0 MiB", SettingsCatalog.format("messageBudgetMiB", overridden.opt("override"), false))
        assertEquals("64 MiB", SettingsCatalog.format("messageBudgetMiB", overridden.opt("parentValue"), false))
    }

    @Test fun retiredAndUnknownPoliciesHaveNoEntryOrDeadLabel() {
        val all = device + shared
        val hidden = retired + "unrecognisedFutureKey"
        val rows = rows(all + hidden)
        assertEquals(12, retired.size)
        assertEquals((all + retired).size, (all + retired).distinct().size)
        assertEquals((all - NotificationPolicy.quickKeys).sorted(), visible(false, rows).sorted())
        assertEquals(shared.sorted(), visible(true, rows).sorted())
        for (key in hidden) {
            assertEquals("未知设置", SettingsCatalog.label(key, true))
            assertEquals("Unknown setting", SettingsCatalog.label(key, false))
            for (server in listOf(false, true)) assertFalse(groups.any { catalogMatches(it, key, server, rows) })
        }
    }

    @Test fun resetKeepsRetiredUnknownAndReadOnlyOverridesWithoutMutatingTheSnapshot() {
        val rows = JSONObject().put("background", overrideRow(false))
            .put("notifyWaiting", overrideRow(false).put("readOnly", true))
            .put("notifyChat", overrideRow(null))
            .put("unknownReturnedKey", overrideRow(false))
            .put("keepRunningOnClose", overrideRow(false).put("scope", "globalOnly"))
        for (key in retired) rows.put(key, overrideRow(false))
        val raw = JSONArray(listOf("background", "notifyWaiting", "unknownReturnedKey", "keepRunningOnClose", "unknownOpaqueKey") + retired)
        val beforeRows = rows.toString()
        val beforeRaw = raw.toString()
        assertEquals(listOf("background"), reset(true, rows, raw))
        assertEquals(beforeRows, rows.toString())
        assertEquals(beforeRaw, raw.toString())
        assertEquals(false, rows.getJSONObject("background").opt("override"))
        assertTrue(rows.getJSONObject("notifyChat").isNull("override"))
        for (key in retired + listOf("unknownReturnedKey", "keepRunningOnClose", "notifyWaiting")) {
            assertEquals(false, rows.getJSONObject(key).opt("override"))
        }
    }

    @Test fun resetDoesNotPromoteDevicePoliciesOrBypassTheSuppliedEditingGate() {
        val rows = JSONObject().put("restoreSelected", overrideRow(false, false).put("scope", "globalOnly"))
            .put("background", overrideRow(false))
            .put("chat", overrideRow(false).put("editable", false))
            .put("notifyWaiting", overrideRow(false).put("readOnly", true))
            .put("notifyChat", overrideRow(false).put("editable", "true"))
        val raw = JSONArray(listOf("restoreSelected", "background", "chat", "notifyWaiting", "notifyChat"))
        assertEquals(listOf("background"), reset(true, rows, raw))
        assertEquals(listOf("restoreSelected", "background"), reset(false, rows, raw))
        val checked = mutableListOf<JSONObject>()
        val hidden = JSONObject().put("background", overrideRow(false)).put("git", overrideRow(false)).put("unknownReturnedKey", overrideRow(false))
        assertEquals(listOf("background"), catalogResetKeys(true, hidden, JSONArray(listOf("git", "unknownReturnedKey", "background", "unknownOpaqueKey"))) {
            checked.add(it)
            true
        })
        assertEquals(listOf(hidden.getJSONObject("background")), checked)
    }

    @Test fun resetRejectsMalformedPermissionFlagsRatherThanCoercingStrings() {
        val malformed = listOf<Any>("true", "false", "unexpected", 0, 1, JSONObject.NULL, JSONObject())
        for (flag in listOf("editable", "readOnly")) for (value in malformed) {
            val rows = JSONObject().put("background", overrideRow(false).put(flag, value))
            val raw = JSONArray(listOf("background"))
            for (server in listOf(false, true)) assertEquals(emptyList<String>(), reset(server, rows, raw))
        }
        val allowed = JSONObject().put("background", overrideRow(false).put("editable", true).put("readOnly", false))
        assertEquals(listOf("background"), reset(true, allowed, JSONArray(listOf("background"))))
    }

    @Test fun resetStrictlyValidatesEveryReturnedOverrideIncludingHiddenRows() {
        for (key in listOf("background", "git", "unknownReturnedKey")) {
            val rows = JSONObject().put("notifyChat", overrideRow(false)).put(key, overrideRow(false))
            assertNull(reset(true, rows, JSONArray(listOf("notifyChat"))))
            rows.getJSONObject(key).put("override", JSONObject.NULL)
            assertNull(reset(true, rows, JSONArray(listOf("notifyChat", key))))
            rows.put(key, JSONObject())
            assertNull(reset(true, rows, JSONArray(listOf("notifyChat"))))
            rows.put(key, "not a row")
            assertNull(reset(true, rows, JSONArray(listOf("notifyChat", key))))
        }
        assertNull(reset(true, JSONObject(), JSONArray(listOf("background"))))
    }

    @Test fun resetRejectsMalformedKeyInventoriesBeforeInvokingTheEditingGate() {
        val rows = JSONObject().put("background", overrideRow(false))
        val malformed = listOf(
            JSONArray().put(false), JSONArray().put(4), JSONArray().put(JSONObject.NULL),
            JSONArray().put(""), JSONArray().put(" "), JSONArray(listOf("background", "background")),
        )
        for (raw in malformed) assertNull(catalogResetKeys(true, rows, raw) { error("Malformed inventory reached the editing gate") })
        assertNull(reset(true, rows, null))
    }

    @Test fun resetDistinguishesExplicitFalseAndZeroFromNullInheritance() {
        val rows = JSONObject().put("background", overrideRow(false)).put("notifyChat", overrideRow(null))
            .put("messageBudgetMiB", overrideRow(0).put("type", "integer").put("parentValue", 64).put("min", 0).put("max", 128))
        val raw = JSONArray(listOf("background", "messageBudgetMiB"))
        assertEquals(listOf("background", "messageBudgetMiB"), reset(true, rows, raw))
        assertNull(reset(true, rows, JSONArray(listOf("background", "messageBudgetMiB", "notifyChat"))))
        assertEquals("Off", SettingsCatalog.format("background", rows.getJSONObject("background").opt("override"), false))
        assertEquals("Inherited", SettingsCatalog.format("notifyChat", rows.getJSONObject("notifyChat").opt("override"), false))
        assertEquals("0 MiB", SettingsCatalog.format("messageBudgetMiB", rows.getJSONObject("messageBudgetMiB").opt("override"), false))
    }

    @Test fun resetWithOnlyOpaqueOrRetiredOverridesRemainsANoop() {
        val rows = JSONObject().put("git", overrideRow(false)).put("unknownReturnedKey", overrideRow(false))
        val raw = JSONArray(listOf("git", "unknownReturnedKey", "unknownOpaqueKey"))
        assertEquals(emptyList<String>(), reset(true, rows, raw))
        assertEquals(emptyList<String>(), reset(false, rows, raw))
        assertEquals(emptyList<String>(), reset(true, JSONObject(), JSONArray(retired + "unknownOpaqueKey")))
        assertEquals(emptyList<String>(), reset(true, JSONObject().put("background", overrideRow(null)), JSONArray()))
    }

    @Test fun sevenCategoriesAndLegacyAliasesHaveOneCanonicalHome() {
        assertEquals(7, SettingsGroup.values().size)
        assertEquals(listOf("外观", "连接与代理", "窗口与网页", "同步与跟踪", "通知与声音", "隐私与存储", "关于与维护"), groups.map { it.zh })
        assertEquals(SettingsGroup.WORKSPACE, SettingsGroup.fromKey("webLoading"))
        assertEquals(SettingsGroup.STORAGE, SettingsGroup.fromKey("account"))
        for (group in groups) assertEquals(group, SettingsGroup.fromKey(group.key))
        for (key in listOf(null, "", "unknown", "Account")) assertNull(SettingsGroup.fromKey(key))
        val empty = JSONObject()
        assertTrue(catalogMatches(SettingsGroup.STORAGE, "Forget saved password", true, empty))
        assertTrue(catalogMatches(SettingsGroup.STORAGE, "查看缓存与清理", true, empty))
        assertFalse(catalogMatches(SettingsGroup.STORAGE, "Forget saved password", false, empty))
    }

    @Test fun commonAndAdvancedSectionsPartitionEverySupportedAndroidKey() = androidMatrix { bundled, wide, capabilities ->
        val rows = rows(device + shared)
        val advanced = setOf("restoreLayout", "maxPanes", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving",
            "hotLimit", "activityLimit", "privateBudgetMiB", "messageBudgetMiB", "retentionDays")
        for (server in listOf(false, true)) for (group in groups) {
            val selection = SettingsCatalog.detailSelection(group, "", false, server, rows, capabilities)
            val keys = catalogKeys(group, server, rows, capabilities)
            assertEquals(keys.filterNot { it in advanced }, selection.basic)
            assertEquals(keys.filter { it in advanced }, selection.advanced)
            assertFalse(selection.expanded)
            assertTrue(SettingsCatalog.detailSelection(group, "", true, server, rows, capabilities).expanded)
        }
        val workspace = SettingsCatalog.detailSelection(SettingsGroup.WORKSPACE, "", false, false, rows, capabilities)
        assertEquals(listOf("preloadWebPage", "backgroundWebRendering"), workspace.basic)
        assertEquals(if (!bundled && wide) listOf("restoreLayout", "maxPanes") else listOf("restoreLayout"), workspace.advanced)
        assertEquals(listOf("cacheMessages", "offlineLeaseMinutes"),
            SettingsCatalog.detailSelection(SettingsGroup.STORAGE, "", false, false, rows, capabilities).basic)
    }

    @Test fun detailSearchAutomaticallyExpandsOnlyMatchingSupportedAdvancedKeys() = androidMatrix { _, _, capabilities ->
        val rows = rows(device + shared + retired)
        for (server in listOf(false, true)) for (group in groups) {
            for (key in catalogKeys(group, server, rows, capabilities)) for (query in listOf(key, SettingsCatalog.label(key, true), SettingsCatalog.label(key, false))) {
                val selection = SettingsCatalog.detailSelection(group, "  $query  ", false, server, rows, capabilities)
                assertTrue(key in selection.basic + selection.advanced)
                assertEquals(selection.advanced.isNotEmpty(), selection.expanded)
                assertTrue(catalogMatches(group, query, server, rows, capabilities))
            }
for (hidden in (if(server)emptyList()else NotificationPolicy.quickKeys.toList()) + "shortcutMode" + retired + "unknown") {
                val selection = SettingsCatalog.detailSelection(group, hidden, false, server, rows, capabilities)
                assertFalse(hidden in selection.basic + selection.advanced)
            }
            val missing = SettingsCatalog.detailSelection(group, "no-such-setting", false, server, rows, capabilities)
            assertTrue(missing.basic.isEmpty() && missing.advanced.isEmpty())
            assertFalse(missing.expanded)
        }
    }

    @Test fun settingsMotionGateRejectsRefreshFailureAndEveryDisabledAnimationCombination() {
        for (userAction in listOf(false, true)) for (saved in listOf(false, true))
            for (reduced in listOf(false, true)) for (system in listOf(false, true)) {
                assertEquals((userAction || saved) && !reduced && system,
                    SettingsCatalog.motionAllowed(userAction, saved, reduced, system))
            }
        for (status in listOf("saving", "failed", "uncertain", "unavailable", "conflict", "already", "saved"))
            assertEquals(status == "saved", SettingsCatalog.motionAllowed(false, status == "saved", false, true))
        assertFalse(SettingsCatalog.motionAllowed(false, false, false, true)) // Ordinary get/filter has no trigger.
        assertFalse(SettingsCatalog.motionAllowed(true, true, true, true)) // A freshly enabled reduce-motion value wins.
        assertFalse(SettingsCatalog.motionAllowed(true, true, false, false)) // System disabled/unknown fails closed.
    }

    @Test fun rowSearchBuildsAStableAvailableFieldAndCategoryIndex() = androidMatrix { _, _, capabilities ->
        val rows = rows(device + shared + retired + "unrecognisedFutureKey")
        val before = rows.toString()
        for (server in listOf(false, true)) {
            val indexed = SettingsCatalog.searchRows("", server, rows, capabilities)
            val expected = catalogGroups(server, rows, capabilities).flatMap { group ->
                catalogKeys(group, server, rows, capabilities).map { key ->
                    SettingsCatalog.SearchRow(group, key, SettingsCatalog.isAdvanced(key))
                }
            }
            assertEquals(expected, indexed)
            assertEquals(indexed, SettingsCatalog.searchRows("  ", server, rows(device.reversed() + shared.reversed() + retired), capabilities))
            assertEquals(indexed.size, indexed.map { it.key }.distinct().size)
            assertFalse(indexed.any { it.key in retired || it.key == "unrecognisedFutureKey" })
        }
        assertEquals(before, rows.toString())
    }

    @Test fun rowSearchFindsSupportedBasicAdvancedAndCategoryMatches() = androidMatrix { _, _, capabilities ->
        val rows = rows(device + shared)
        for (server in listOf(false, true)) {
            val indexed = SettingsCatalog.searchRows("", server, rows, capabilities)
            for (row in indexed) for (query in listOf(row.key, SettingsCatalog.label(row.key, true), SettingsCatalog.label(row.key, false))) {
                assertTrue(query, row in SettingsCatalog.searchRows("  $query  ", server, rows, capabilities))
                assertTrue(query, row in SettingsCatalog.searchRows(query.uppercase(java.util.Locale.ROOT), server, rows, capabilities))
            }
            for (group in groups) for (query in listOf(group.key, group.zh, group.en)) {
                val matches = SettingsCatalog.searchRows(query, server, rows, capabilities)
                assertTrue(matches.containsAll(indexed.filter { it.group == group }))
            }
            for (query in listOf("高级", "ADVANCED"))
                assertEquals(indexed.filter { it.advanced }, SettingsCatalog.searchRows(query, server, rows, capabilities))
            assertTrue(SettingsCatalog.searchRows("no-such-setting", server, rows, capabilities).isEmpty())
        }
        assertTrue(SettingsCatalog.searchRows("about", false, rows, capabilities).isEmpty()) // Host-only category, not a policy row.
    }

    @Test fun rowSearchCannotRevealUnsupportedMissingOrOutOfScopePolicies() = androidMatrix { _, _, capabilities ->
        val rows = rows(device + shared + retired + "unrecognisedFutureKey")
        for (server in listOf(false, true)) {
            val visible = visible(server, rows, capabilities)
            for (hidden in (device + shared + retired + "unrecognisedFutureKey") - visible.toSet()) {
                for (query in listOf(hidden, SettingsCatalog.label(hidden, true), SettingsCatalog.label(hidden, false)))
                    assertFalse(query, SettingsCatalog.searchRows(query, server, rows, capabilities).any { it.key == hidden })
            }
            val malformed = JSONObject().put("hotLimit", JSONObject.NULL).put("cacheMessages", "not a row")
            assertTrue(SettingsCatalog.searchRows("", server, malformed, capabilities).isEmpty())
            val readOnly = JSONObject().put("hotLimit", overrideRow(3, server).put("readOnly", true))
            assertEquals(listOf(SettingsCatalog.SearchRow(SettingsGroup.SYNC, "hotLimit", true)),
                SettingsCatalog.searchRows("hotLimit", server, readOnly, capabilities))
            assertTrue(readOnly.getJSONObject("hotLimit").getBoolean("readOnly"))
        }
    }

    @Test fun modifiedFilterKeepsExplicitFalseAndZeroButNotInheritedOrUnsupportedRows() = androidMatrix { _, _, capabilities ->
        val rows = JSONObject().put("notifyDone", overrideRow(false))
            .put("notifyWaiting", overrideRow(null).put("value", true))
            .put("allowApprove", overrideRow(false).put("supported", false))
            .put("messageBudgetMiB", overrideRow(0).put("type", "integer"))
            .put("autoFollowUnread", JSONObject().put("scope", "both"))
            .put("shortcutMode", overrideRow(false))
        val original = rows.toString()
        val index = SettingsCatalog.searchRows("", true, rows, capabilities)
        assertEquals(listOf("notifyDone", "messageBudgetMiB"), SettingsCatalog.modifiedRows(index, rows).map { it.key })
        val query = SettingsCatalog.searchRows("完成通知", true, rows, capabilities)
        assertEquals(listOf("notifyDone"), SettingsCatalog.modifiedRows(query, rows).map { it.key })
        assertEquals(original, rows.toString())
        rows.getJSONObject("notifyDone").put("override", JSONObject.NULL)
        assertTrue(SettingsCatalog.modifiedRows(query, rows).isEmpty())
    }

    @Test fun directoryAndCategoryRoundTripRetainsIndependentPresentationContext() {
        val state = NativeSettings.ViewState()
        val directory = state.page(null).apply {
            query = "  自动跟踪  "; focusTarget = "result:hotLimit"; scrollY = 230; selectionStart = 2; selectionEnd = 6
        }
        val category = state.page(SettingsGroup.SYNC).apply {
            query = "limit"; advanced = true; focusTarget = "row:activityLimit"; focusControl = 1; scrollY = 470
        }
        val other = state.page(SettingsGroup.APPEARANCE).apply { query = "theme"; scrollY = 30 }
        assertSame(directory, state.page(null))
        assertSame(category, state.page(SettingsGroup.SYNC))
        assertSame(other, state.page(SettingsGroup.APPEARANCE))
        assertEquals("  自动跟踪  ", state.page(null).query)
        assertEquals("result:hotLimit", state.page(null).focusTarget)
        assertEquals(230, state.page(null).scrollY)
        assertEquals(2, state.page(null).selectionStart)
        assertEquals(6, state.page(null).selectionEnd)
        assertEquals("limit", state.page(SettingsGroup.SYNC).query)
        assertTrue(state.page(SettingsGroup.SYNC).advanced)
        assertEquals("row:activityLimit", state.page(SettingsGroup.SYNC).focusTarget)
        assertEquals(1, state.page(SettingsGroup.SYNC).focusControl)
        assertEquals(470, state.page(SettingsGroup.SYNC).scrollY)
        assertSame(state.page(SettingsGroup.STORAGE), state.page(SettingsGroup.fromKey("account")))
        assertSame(state.page(SettingsGroup.WORKSPACE), state.page(SettingsGroup.fromKey("webLoading")))
    }

    @Test fun rowLocationChangesOnlyItsPageAndKeepsTheSingleScopeTransaction() {
        val state = NativeSettings.ViewState()
        val directory = state.page(null).apply { query = "同步"; focusTarget = "result:hotLimit"; scrollY = 180 }
        val other = state.page(SettingsGroup.APPEARANCE).apply { query = "theme"; scrollY = 90 }
        val latest = JSONObject().put("revision", 7)
        val drafts = JSONObject().put("cacheMessages", false)
        val listener: () -> Unit = {}
        state.latest = latest; state.drafts = drafts; state.pending = true; state.status = "saving"; state.focusKey = "cacheMessages"; state.listener = listener
        state.savedSequence = 7L
        state.locate(SettingsCatalog.SearchRow(SettingsGroup.SYNC, "hotLimit", true))
        val category = state.page(SettingsGroup.SYNC)
        assertEquals("hotLimit", category.query)
        assertTrue(category.advanced)
        assertEquals("row:hotLimit", category.focusTarget)
        assertEquals(-1, category.focusControl)
        assertEquals("hotLimit", category.locateKey)
        assertEquals("hotLimit".length, category.selectionStart)
        assertEquals("hotLimit".length, category.selectionEnd)
        assertEquals("同步", directory.query)
        assertEquals(180, directory.scrollY)
        assertEquals("theme", other.query)
        assertEquals(90, other.scrollY)
        assertSame(latest, state.latest); assertSame(drafts, state.drafts); assertSame(listener, state.listener)
        assertTrue(state.pending); assertEquals("saving", state.status); assertEquals("cacheMessages", state.focusKey)
        assertEquals(7L, state.savedSequence)
    }

    @Test fun scopeClearErasesEveryPageAndSensitiveScopedState() {
        val state = NativeSettings.ViewState()
        val pages = (listOf<SettingsGroup?>(null) + groups).map { group ->
            state.page(group).apply {
                query = "old-scope"; modifiedOnly = true; advanced = true; focusTarget = "row:hotLimit"; focusControl = 1; scrollY = 400
                selectionStart = 1; selectionEnd = 4; locateKey = "hotLimit"
            }
        }
        state.pending = true; state.status = "saving"; state.focusKey = "hotLimit"
        state.latest = JSONObject().put("revision", 4); state.drafts.put("hotLimit", 2); state.listener = {}; state.savedSequence = 3L
        state.clear()
        assertFalse(state.pending); assertEquals("", state.status); assertNull(state.focusKey)
        assertNull(state.latest); assertEquals(0, state.drafts.length()); assertNull(state.listener); assertEquals(0L, state.savedSequence)
        for (page in pages) {
            assertEquals("", page.query); assertFalse(page.modifiedOnly); assertFalse(page.advanced); assertNull(page.focusTarget); assertEquals(-1, page.focusControl)
            assertEquals(0, page.scrollY); assertEquals(0, page.selectionStart); assertEquals(0, page.selectionEnd); assertNull(page.locateKey)
        }
        assertNotSame(pages.first(), state.page(null))
        assertEquals("", state.page(null).query)
    }

    @Test fun foregroundBudgetsUseSixAndSixteenCeilingsAndTotalIncludesBodyPolicyBudget() {
        fun budgets(hot: Any?, total: Any?): Pair<Long, Long>? = SettingsCatalog.trackingLimits(JSONObject()
            .put("hotLimit", JSONObject().put("value", hot ?: JSONObject.NULL))
            .put("activityLimit", JSONObject().put("value", total ?: JSONObject.NULL)))
        assertEquals(0L to 0L, budgets(0, 0))
        assertEquals(4L to 4L, budgets(4, 2))
        assertEquals(6L to 12L, budgets(12, 2))
        assertEquals(6L to 16L, budgets(64, 64))
        assertEquals(3L to 16L, budgets(3, 64))
        assertEquals(6L to 16L, budgets(Long.MAX_VALUE, 1))
        for (bad in listOf(null, "6", "broken", true, 2.5, 6.0, -1, JSONObject(), JSONArray())) {
            assertNull(budgets(bad, 16))
            assertNull(budgets(6, bad))
        }
        assertNull(SettingsCatalog.trackingLimits(JSONObject()))
        val rows = JSONObject().put("hotLimit", JSONObject().put("value", 12)).put("activityLimit", JSONObject().put("value", 2))
        val before = rows.toString()
        assertEquals(6L to 12L, SettingsCatalog.trackingLimits(rows))
        assertEquals(before, rows.toString())
    }

    private fun androidMatrix(check: (Boolean, Boolean, SettingsCapabilities) -> Unit) {
        for (bundled in listOf(false, true)) for (wide in listOf(false, true))
            check(bundled, wide, SettingsCapabilities.android(bundledBrowser = bundled, wideLayout = wide))
    }

    @Test fun androidCapabilitiesExposeNativeSyncAndAlertsButNeverKeyboardShortcuts() = androidMatrix { bundled, wide, capabilities ->
        assertTrue(capabilities.nativeMessageBackground)
        assertTrue(capabilities.nativeMessageNotifications)
        assertFalse(capabilities.keyboardShortcuts)
        assertTrue(capabilities.restoreLayout)
        assertEquals(!bundled && wide, capabilities.parallelPanes)
    }

    @Test fun androidEditionWidthAndScopeFilterOnlyUnsupportedPolicies() = androidMatrix { bundled, wide, capabilities ->
        val all = device + shared
        val rows = rows(all + retired + "unrecognisedFutureKey")
        // A policy value, inactive row or inconsistent server fact cannot grant a host capability.
        for (key in all) rows.getJSONObject(key).put("value", true).put("active", false).put("eligible", true)
        val layoutHidden = if (bundled || !wide) listOf("maxPanes") else emptyList()
        val hidden = listOf("shortcutMode") + layoutHidden
        assertEquals((all - hidden.toSet() - NotificationPolicy.quickKeys).sorted(), visible(false, rows, capabilities).sorted())
        assertEquals(if (!bundled && wide) 35 else 34, visible(false, rows, capabilities).size)
        assertTrue("restoreLayout" in catalogKeys(SettingsGroup.WORKSPACE, false, rows, capabilities))
        assertEquals(shared.sorted(), visible(true, rows, capabilities).sorted())
        assertEquals(23, visible(true, rows, capabilities).size)
        assertEquals(serverGroups, catalogGroups(true, rows, capabilities))
        assertTrue(SettingsGroup.WORKSPACE in catalogGroups(false, rows, capabilities))
        assertEquals(listOf("preloadWebPage", "backgroundWebRendering"), catalogKeys(SettingsGroup.WORKSPACE, false, rows, capabilities).takeLast(2))
        assertTrue(catalogKeys(SettingsGroup.WORKSPACE, true, rows, capabilities).isEmpty())
        for (group in groups) assertEquals(catalogKeys(group, false, rows, capabilities), catalogKeys(group, false, rows(all.reversed()), capabilities))
    }

    @Test fun androidForegroundConditionsAndLimitsStayVisibleWithoutBackgroundEligibility() = androidMatrix { _, _, capabilities ->
        val rows = rows(device + shared)
        for (key in backgroundOnly + alertsOnly + automaticTracking) {
            rows.getJSONObject(key).put("eligible", false).put("active", false)
                .put("blockedReasons", JSONArray(listOf("ineligible", "notificationPermissionDenied")))
        }
        val serviceKeys = listOf("background", "autoFollowActive", "autoFollowUnread", "status", "messages", "chat", "review")
        assertEquals(serviceKeys + foregroundConditions + listOf("hotLimit", "activityLimit"),
            catalogKeys(SettingsGroup.SYNC, false, rows, capabilities))
        assertEquals(serviceKeys + listOf("hotLimit", "activityLimit"), catalogKeys(SettingsGroup.SYNC, true, rows, capabilities))
        assertEquals(listOf("notifyServer","notifyOutline","notifyPlan","notifyDone","notifyWaiting","notifyChat","quickOutline","quickPlan","sound","allowApprove"), catalogKeys(SettingsGroup.NOTIFICATIONS, true, rows, capabilities))
        for (key in foregroundConditions) {
            assertTrue(key, SettingsCatalog.label(key, true).contains("自动跟踪"))
            assertTrue(key, SettingsCatalog.label(key, false).contains("track"))
        }
        assertEquals("同时可见的并排窗格上限", SettingsCatalog.label("maxPanes", true))
        assertEquals("Maximum simultaneously visible side-by-side panes", SettingsCatalog.label("maxPanes", false))
    }

    @Test fun androidServerScopeAndEditingPermissionsRemainIndependentOfCapabilities() = androidMatrix { _, _, capabilities ->
        val rows = JSONObject()
            .put("autoFollowActive", JSONObject().put("scope", "globalOnly"))
            .put("hotLimit", JSONObject().put("scope", "both").put("globalOnly", true))
            .put("activityLimit", JSONObject().put("scope", "both").put("editable", false))
            .put("cacheMessages", JSONObject().put("scope", "unknown"))
            .put("retentionDays", JSONObject().put("scope", "both"))
            .put("unrecognisedFutureKey", JSONObject().put("scope", "both").put("editable", true))
        assertEquals(listOf("retentionDays"), visible(true, rows, capabilities))
        assertEquals((automaticTracking - "autoFollowUnread") + listOf("cacheMessages", "retentionDays"), visible(false, rows, capabilities))
        assertFalse(catalogMatches(SettingsGroup.SYNC, "autoFollowActive", true, rows, capabilities))
        assertTrue(catalogMatches(SettingsGroup.SYNC, "autoFollowActive", false, rows, capabilities))
        assertEquals(listOf(SettingsGroup.STORAGE), catalogGroups(true, rows, capabilities))
        assertEquals("Unknown setting", SettingsCatalog.label("unrecognisedFutureKey", false))
    }

    @Test fun androidSearchCannotRevealHiddenPoliciesOrEmptyCategories() = androidMatrix { bundled, wide, capabilities ->
        val rows = rows(device + shared + retired)
        for (server in listOf(false, true)) {
            for (key in backgroundOnly) for (query in listOf(key, SettingsCatalog.label(key, true), SettingsCatalog.label(key, false)))
                assertTrue(query, catalogMatches(SettingsGroup.SYNC, query, server, rows, capabilities))
            for (key in alertsOnly) for (query in listOf(key, SettingsCatalog.label(key, true), SettingsCatalog.label(key, false)))
                assertTrue(query, catalogMatches(SettingsGroup.NOTIFICATIONS, query, server, rows, capabilities))
            for (key in NotificationPolicy.quickKeys) assertEquals(server, catalogMatches(SettingsGroup.NOTIFICATIONS, key, server, rows, capabilities))
            assertEquals(!server, catalogMatches(SettingsGroup.NOTIFICATIONS, "systemNotifications", server, rows, capabilities))
            for (query in listOf("shortcutMode", "键盘快捷键", "Keyboard shortcuts"))
                assertFalse(query, groups.any { catalogMatches(it, query, server, rows, capabilities) })
            for (key in automaticTracking) assertTrue(catalogMatches(SettingsGroup.SYNC, key, server, rows, capabilities))
            assertEquals(!server, catalogMatches(SettingsGroup.WORKSPACE, "restoreLayout", server, rows, capabilities))
            assertEquals(!server && !bundled && wide, catalogMatches(SettingsGroup.WORKSPACE, "maxPanes", server, rows, capabilities))
            assertEquals(!server, catalogMatches(SettingsGroup.NOTIFICATIONS, "系统通知权限", server, rows, capabilities))
        }
        assertTrue(catalogMatches(SettingsGroup.CONNECTION, "SOCKS5", false, rows, capabilities))
        assertTrue(catalogMatches(SettingsGroup.WORKSPACE, "backgroundWebRendering", false, rows, capabilities))
        assertTrue(catalogMatches(SettingsGroup.NOTIFICATIONS, "", true, rows, capabilities))
        val missing = capabilities.copy(nativeMessageBackground = false, nativeMessageNotifications = false)
        assertFalse(catalogMatches(SettingsGroup.NOTIFICATIONS, "", true, rows, missing))
        assertFalse(catalogMatches(SettingsGroup.NOTIFICATIONS, "", false, rows, missing))
        assertTrue(SettingsCatalog.searchRows("", false, rows, missing).none { it.key in backgroundOnly + alertsOnly })
        assertTrue(catalogMatches(SettingsGroup.WORKSPACE, "", false, rows, capabilities))
        // Legacy keys map to the merged categories, without duplicate directory entries.
        assertEquals(listOf("appearance", "connection", "workspace", "sync", "notifications", "storage", "about"), groups.map { it.key })
    }

    @Test fun androidBlockedReasonsKeepActualForegroundRestrictionsAndUnknownSafetySignals() = androidMatrix { _, _, capabilities ->
        val background = listOf("backgroundOff", "ineligible", "gitLimitZero", "accelerationOff", "publicBudgetZero")
        val alerts = listOf("notificationPermissionDenied", "quietHours")
        val retained = listOf("notSelected", "pausedAll", "locked", "offline", "metered", "notCharging", "powerSaving", "identityUnverified", "globalCeiling", "futureRestriction")
        val raw = JSONArray(background + alerts + retained).put(false).put(JSONObject.NULL).put("powerSaving")
        val before = raw.toString()
        assertEquals(background + retained, SettingsCatalog.blockedReasons(raw, capabilities))
        val unsupported = capabilities.copy(nativeMessageBackground = false, nativeMessageNotifications = false)
        assertEquals(retained, SettingsCatalog.blockedReasons(raw, unsupported))
        assertEquals(before, raw.toString())
        assertTrue(SettingsCatalog.blockedReasons(null, capabilities).isEmpty())
        assertEquals(background + retained, SettingsCatalog.blockedReasons(raw, complete))
    }

    @Test fun androidResetSkipsHiddenHistoricalAndReadOnlyOverridesWithoutMutatingThem() = androidMatrix { _, _, capabilities ->
        for (server in listOf(false, true)) {
            val all = device + shared
            val stored = all + retired + listOf("unknownReturnedKey", "unknownOpaqueKey")
            val rows = JSONObject().apply {
                for (key in stored - "unknownOpaqueKey") put(key, overrideRow(false, server))
            }
            rows.getJSONObject("messageBudgetMiB").put("editable", "true")
            rows.getJSONObject("retentionDays").put("readOnly", true)
            val raw = JSONArray(stored)
            val beforeRows = rows.toString()
            val beforeRaw = raw.toString()
            val visible = visible(server, rows, capabilities).toSet()
            val expected = all.filter { it in visible && it !in setOf("messageBudgetMiB", "retentionDays") }
            assertEquals(expected, reset(server, rows, raw, capabilities))
            val checked = mutableListOf<JSONObject>()
            catalogResetKeys(server, rows, raw, capabilities) { checked.add(it); true }
            assertEquals(all.filter { it in visible }.map { rows.getJSONObject(it) }, checked)
            assertEquals(beforeRows, rows.toString())
            assertEquals(beforeRaw, raw.toString())
            for (key in stored - "unknownOpaqueKey") assertEquals(false, rows.getJSONObject(key).opt("override"))
        }
    }

    @Test fun androidResetOnlyHiddenKeysDoNotRequireRowsButMissingVisibleKeysFailClosed() = androidMatrix { _, _, capabilities ->
        for (server in listOf(false, true)) {
            val all = device + shared
            val hidden = all - visible(server, rows(all), capabilities).toSet()
            val raw = JSONArray(hidden + retired + listOf("unknownOpaqueKey", "autoFollowActive"))
            val rows = JSONObject().put("autoFollowActive", overrideRow(false, server))
            assertEquals(listOf("autoFollowActive"), reset(server, rows, raw, capabilities))
            assertEquals(emptyList<String>(), reset(server, JSONObject(), JSONArray(hidden + retired + "unknownOpaqueKey"), capabilities))
            rows.remove("autoFollowActive")
            assertNull(reset(server, rows, raw, capabilities))
        }
    }

    @Test fun androidResetStillRejectsMalformedReturnedHiddenRowsAndInventory() = androidMatrix { _, _, capabilities ->
        for (key in backgroundOnly + alertsOnly + "shortcutMode" + retired + "unknownReturnedKey") {
            val rows = JSONObject().put("autoFollowActive", overrideRow(false)).put(key, overrideRow(false))
            assertNull(reset(true, rows, JSONArray(listOf("autoFollowActive")), capabilities))
            rows.getJSONObject(key).put("override", JSONObject.NULL)
            assertNull(reset(true, rows, JSONArray(listOf("autoFollowActive", key)), capabilities))
            rows.put(key, JSONObject())
            assertNull(reset(true, rows, JSONArray(listOf("autoFollowActive", key)), capabilities))
        }
        for (flag in listOf("editable", "readOnly")) for (value in listOf<Any>("true", "false", 0, JSONObject.NULL)) {
            val rows = JSONObject().put("autoFollowActive", overrideRow(false).put(flag, value))
            assertEquals(emptyList<String>(), reset(true, rows, JSONArray(listOf("autoFollowActive")), capabilities))
        }
    }

    @Test fun rustMetadataCanRestrictButNeverExpandLocalCapabilities() = androidMatrix { _, _, capabilities ->
        val data = JSONObject()
            .put("autoFollowActive", overrideRow(false).put("category", "sync").put("supported", true))
            .put("autoFollowUnread", overrideRow(true).put("category", "sync").put("supported", false))
            .put("notifyDone", overrideRow(true).put("category", "legacy").put("supported", true))
            .put("allowApprove", overrideRow(true).put("category", "notifications").put("supported", "true"))
            .put("sound", overrideRow(false).put("advanced", 1))
            .put("notifyWaiting", overrideRow(true).put("category", JSONObject.NULL))
            .put("shortcutMode", overrideRow(true).put("category", "workspace").put("supported", true))
        val keys = JSONArray(data.keys().asSequence().toList())
        for (server in listOf(false, true)) {
            assertEquals(listOf("autoFollowActive"), visible(server, data, capabilities))
            assertEquals(listOf("autoFollowActive"), reset(server, data, keys, capabilities))
            assertTrue(SettingsCatalog.searchRows("未读", server, data, capabilities).isEmpty())
            assertTrue(SettingsCatalog.detailSelection(SettingsGroup.NOTIFICATIONS, "", true, server, data, capabilities).basic.isEmpty())
        }
        for (invalid in listOf<Any>(JSONObject.NULL, "false", 1, 0, JSONObject(), JSONArray())) {
            data.getJSONObject("allowApprove").put("supported", invalid)
            assertFalse("allowApprove" in visible(false, data, capabilities))
        }
    }

    @Test fun rustCategoriesAndAdvancedFlagsDriveSearchDetailsAndReset() = androidMatrix { _, _, capabilities ->
        val data = JSONObject()
            .put("restoreSelected", overrideRow(true, false).put("category", "network"))
            .put("autoFollowUnread", overrideRow(true).put("category", "sync").put("advanced", true))
            .put("hotLimit", overrideRow(4).put("advanced", false))
            .put("notifyDone", overrideRow(false).put("category", "sync"))
        assertEquals(listOf("restoreSelected"), catalogKeys(SettingsGroup.CONNECTION, false, data, capabilities))
        assertEquals(listOf("autoFollowUnread", "hotLimit", "notifyDone"), catalogKeys(SettingsGroup.SYNC, true, data, capabilities))
        assertTrue(catalogKeys(SettingsGroup.NOTIFICATIONS, false, data, capabilities).isEmpty())
        val hits = SettingsCatalog.searchRows("ADVANCED", true, data, capabilities)
        assertEquals(listOf(SettingsCatalog.SearchRow(SettingsGroup.SYNC, "autoFollowUnread", true)), hits)
        val result = SettingsCatalog.detailSelection(SettingsGroup.SYNC, "未读同步", false, true, data, capabilities)
        assertEquals(listOf("autoFollowUnread"), result.advanced)
        assertTrue(result.expanded)
        assertEquals(listOf("hotLimit", "notifyDone"), SettingsCatalog.detailSelection(SettingsGroup.SYNC, "", false, true, data, capabilities).basic)
        assertEquals(listOf("autoFollowUnread", "hotLimit", "notifyDone"), reset(true, data,
            JSONArray(listOf("restoreSelected", "autoFollowUnread", "hotLimit", "notifyDone")), capabilities))
    }

    @Test fun independentNotificationAndUnreadPreferencesRemainDiscoverableWithPermissionDenied() = androidMatrix { _, _, capabilities ->
        val data = JSONObject()
            .put("autoFollowActive", overrideRow(false))
            .put("autoFollowUnread", overrideRow(null).put("value", true).put("parentValue", true))
        for (key in alertsOnly) data.put(key, overrideRow(false).put("category", "notifications")
            .put("supported", true).put("active", false).put("blockedReasons", JSONArray(listOf("notificationPermissionDenied"))))
        val original = data.toString()
        for ((term, key) in listOf("已完成未读" to "autoFollowUnread", "问题" to "notifyWaiting", "审批" to "allowApprove",
            "静音" to "sound", "完成通知" to "notifyDone", "聊天通知" to "notifyChat")) {
            val hits = SettingsCatalog.searchRows(term, true, data, capabilities)
            assertEquals(listOf(key), hits.map { it.key })
            assertTrue(catalogMatches(hits.single().group, term, true, data, capabilities))
        }
        assertFalse(SettingsCatalog.patchMatches(data, JSONObject().put("autoFollowUnread", false)))
        assertTrue(SettingsCatalog.patchMatches(data, JSONObject().put("autoFollowUnread", JSONObject.NULL)))
        assertEquals(alertsOnly, catalogKeys(SettingsGroup.NOTIFICATIONS, true, data, capabilities))
        assertEquals(original, data.toString())
    }

    @Test fun inboxWaitingLabelsAcceptOnlyExactKnownTypesAndDoNotEchoRemoteText() {
        val item = JSONObject().put("kind", "waiting").put("title", "private title").put("preview", "private preview")
        val labels = mapOf("permission" to "权限请求", "question" to "有问题等待回答", "plan" to "计划等待审阅", "outline" to "大纲等待审阅")
        val english = mutableSetOf<String>()
        for ((detail, label) in labels) {
            item.put("detail", detail)
            assertEquals(label, inboxLabel(item) { zh, _ -> zh })
            english.add(inboxLabel(item) { _, en -> en })
        }
        assertEquals(labels.size, english.size)
        for (bad in listOf<Any?>(null, JSONObject.NULL, "permission ", "QUESTION", "waiting", "server secret", false)) {
            item.put("detail", bad)
            assertEquals("Waiting for input", inboxLabel(item) { _, en -> en })
        }
        item.put("kind", "unknown").put("detail", "permission")
        assertEquals("Alert", inboxLabel(item) { _, en -> en })
        item.put("kind", "chat")
        assertEquals("聊天提醒", inboxLabel(item) { zh, _ -> zh })
    }

    @Test fun preparedUnreadIsBoundedValidatedDeduplicatedAndIndependentOfRecentViews() {
        val recent = JSONObject().put("narratorId", "manual").put("lastViewedAt", 100)
        val data = JSONObject().put("items", JSONArray().put(recent)).put("preparedUnread", JSONArray(listOf("id-1", "id_2", "id-1")))
        val original = data.toString()
        assertEquals(listOf("id-1", "id_2"), preparedUnread(data))
        assertEquals(listOf("manual"), RecentNarrator.parse(data).map { it.id })
        assertEquals(original, data.toString())
        assertTrue(preparedUnread(null).isEmpty())
        assertTrue(preparedUnread(JSONObject()).isEmpty())
        assertTrue(preparedUnread(data.put("preparedUnread", "id-1")).isEmpty())
        for (bad in listOf<Any>(false, 3, "", " x", "a/b", "id.1", "a".repeat(129), JSONObject.NULL)) {
            assertTrue(preparedUnread(data.put("preparedUnread", JSONArray().put("good").put(bad))).isEmpty())
        }
        assertEquals(50, preparedUnread(data.put("preparedUnread", JSONArray(List(50) { "n$it" }))).size)
        assertTrue(preparedUnread(data.put("preparedUnread", JSONArray(List(51) { "same" }))).isEmpty())
    }

    @Test fun labelsHintsAndAllCoreChoicesAreLocalized() {
        val han = Regex("[一-龥]")
        for (key in device + shared) {
            assertTrue(key, han.containsMatchIn(SettingsCatalog.label(key, true)))
            val en = SettingsCatalog.label(key, false)
            assertTrue(key, en.isNotBlank() && !han.containsMatchIn(en) && en != "Unknown setting" && en != key)
        }
        for (group in groups) {
            assertTrue(han.containsMatchIn(group.zh) && han.containsMatchIn(group.hintZh))
            assertTrue(group.en.isNotBlank() && group.hintEn.isNotBlank() && !han.containsMatchIn(group.en + group.hintEn))
        }
        fun check(key: String, value: Any, zh: String, en: String) {
            assertEquals(zh, SettingsCatalog.format(key, value, true))
            assertEquals(en, SettingsCatalog.format(key, value, false))
        }
        check("theme", "system", "跟随系统", "System default")
        check("theme", "light", "浅色", "Light")
        check("theme", "dark", "深色", "Dark")
        check("language", "system", "跟随系统", "System default")
        check("language", "zh-CN", "简体中文", "Simplified Chinese")
        check("language", "en", "英语", "English")
        check("shortcutMode", "standard", "标准", "Standard")
        check("shortcutMode", "disabled", "停用", "Disabled")
        check("notifyWaiting", true, "开启", "On")
        check("background", false, "关闭", "Off")
        check("preloadWebPage", false, "关闭", "Off")
        check("backgroundWebRendering", "off", "关闭", "Off")
        check("backgroundWebRendering", "current", "仅当前查看页面", "Current page only")
        check("backgroundWebRendering", "all", "所有已打开页面", "All open pages")
        check("backgroundWebRendering", "unexpected", "不可用", "Unavailable")
    }

    @Test fun numericUnitsIncludeZeroAndSingularValues() {
        for (key in listOf("privateBudgetMiB", "messageBudgetMiB")) {
            assertEquals("0 MiB", SettingsCatalog.format(key, 0, false))
            assertEquals("128 MiB", SettingsCatalog.format(key, 128L, true))
        }
        assertEquals("1 day", SettingsCatalog.format("retentionDays", 1, false))
        assertEquals("30 days", SettingsCatalog.format("retentionDays", 30, false))
        assertEquals("15 分钟", SettingsCatalog.format("offlineLeaseMinutes", 15, true))
        assertEquals("2 个窗格", SettingsCatalog.format("maxPanes", 2, true))
        for (key in listOf("activityLimit", "hotLimit")) assertEquals("6 sessions", SettingsCatalog.format(key, 6, false))
    }

    @Test fun retiredQuietHoursHaveNoEntrySearchOrResetAndTheirOverridesArePreserved() {
        val quiet = listOf("quietEnabled", "quietStart", "quietEnd")
        val rows = JSONObject().put("cacheMessages", overrideRow(false, false))
        for (key in quiet) rows.put(key, overrideRow(true, false).put("scope", "globalOnly"))
        val before = rows.toString()
        for (server in listOf(false, true)) {
            assertEquals(listOf("cacheMessages"), visible(server, rows))
            for (key in quiet) assertFalse(catalogMatches(SettingsGroup.NOTIFICATIONS, key, server, rows))
            assertEquals(listOf("cacheMessages"), reset(server, rows, JSONArray(listOf("cacheMessages") + quiet)))
        }
        assertEquals(before, rows.toString())
        for (key in quiet) assertEquals(true, rows.getJSONObject(key).opt("override"))
    }
    @Test fun persistedPatchConfirmationUsesOverridesRatherThanCappedEffectiveValues() {
        val rows = JSONObject().put("messageBudgetMiB", JSONObject().put("value", 32).put("override", 128))
            .put("background", JSONObject().put("value", false).put("override", false))
        assertTrue(SettingsCatalog.patchMatches(rows, JSONObject().put("messageBudgetMiB", 128)))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("messageBudgetMiB", 32)))
        assertTrue(SettingsCatalog.patchMatches(rows, JSONObject().put("background", false)))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("background", JSONObject.NULL)))
        rows.getJSONObject("background").put("override", JSONObject.NULL)
        assertTrue(SettingsCatalog.patchMatches(rows, JSONObject().put("background", JSONObject.NULL)))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("background", false)))
    }

    @Test fun patchConfirmationRejectsMissingFieldsWrongTypesAndEmptyAttempts() {
        val rows = JSONObject().put("limit", JSONObject().put("override", 1L))
            .put("mode", JSONObject().put("override", "system"))
            .put("missing", JSONObject().put("value", false))
        assertTrue(SettingsCatalog.patchMatches(rows, JSONObject().put("limit", 1).put("mode", "system")))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("limit", "1")))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("missing", JSONObject.NULL)))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("unknown", JSONObject.NULL)))
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject()))
        rows.getJSONObject("limit").put("override", 1.5)
        assertFalse(SettingsCatalog.patchMatches(rows, JSONObject().put("limit", 1.5)))
    }

    @Test fun spinnerSetupRepeatedAndSupersededCallbacksAreNotEdits() {
        for (count in 1..5) for (initial in 0 until count) {
            assertFalse(SettingsCatalog.selectionChanged(initial, initial, initial, count))
            for (position in 0 until count) {
                assertEquals(position != initial, SettingsCatalog.selectionChanged(position, position, initial, count))
                assertFalse(SettingsCatalog.selectionChanged(position, -1, initial, count))
                if (position != initial) assertFalse(SettingsCatalog.selectionChanged(position, initial, initial, count))
            }
        }
        for (position in listOf(-1, 3, 99)) assertFalse(SettingsCatalog.selectionChanged(position, position, 0, 3))
        assertFalse(SettingsCatalog.selectionChanged(0, 0, -1, 3))
        assertFalse(SettingsCatalog.selectionChanged(0, 0, 3, 3))
        assertFalse(SettingsCatalog.selectionChanged(0, 0, 0, 0))
    }

    @Test fun explicitBooleanCopyAndInheritanceRemainDistinctSelections() {
        assertTrue(SettingsCatalog.selectionChanged(1, 1, 0, 3))
        assertTrue(SettingsCatalog.selectionChanged(2, 2, 0, 3))
        assertTrue(SettingsCatalog.selectionChanged(0, 0, 1, 3))
        assertTrue(SettingsCatalog.selectionChanged(0, 0, 2, 3))
        assertFalse(SettingsCatalog.selectionChanged(0, 0, 0, 3))
        assertFalse(SettingsCatalog.selectionChanged(1, 0, 0, 3))
        assertFalse(SettingsCatalog.selectionChanged(2, 1, 1, 3))
    }
}
