package dev.narrafork.connector

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class SettingsCatalogTest {
    private val groups = listOf(SettingsGroup.APPEARANCE, SettingsGroup.CONNECTION, SettingsGroup.WORKSPACE, SettingsGroup.WEB_LOADING, SettingsGroup.SYNC,
        SettingsGroup.NOTIFICATIONS, SettingsGroup.STORAGE, SettingsGroup.ACCOUNT, SettingsGroup.ABOUT)
    private val serverGroups = listOf(SettingsGroup.SYNC, SettingsGroup.NOTIFICATIONS, SettingsGroup.STORAGE, SettingsGroup.ACCOUNT)
    private val device = listOf(
        "restoreSelected", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving", "quietEnabled", "quietStart", "quietEnd",
        "theme", "language", "reduceMotion", "restoreLayout", "maxPanes", "shortcutMode", "publicBudgetMiB", "privateBudgetMiB",
        "preloadWebPage", "backgroundWebRendering",
    )
    private val shared = listOf(
        "background", "autoFollowActive", "status", "messages", "chat", "git", "tasks", "review", "prefetch", "notifyDone", "notifyWaiting", "notifyChat",
        "notifyReview", "sound", "allowApprove", "accelerate", "cacheMessages", "messageBudgetMiB", "retentionDays", "offlineLeaseMinutes",
        "hotLimit", "activityLimit", "gitLimit", "gitIntervalSeconds", "taskIntervalSeconds",
    )

    private fun rows(keys: List<String>) = JSONObject().apply {
        for (key in keys) put(key, JSONObject().put("scope", "both").put("editable", true))
    }

    private fun visible(server: Boolean, rows: JSONObject) = SettingsCatalog.groups(server, rows).flatMap { SettingsCatalog.keys(it, server, rows) }

    @Test fun allCatalogPoliciesHaveOneHomeInStableDisplayOrder() {
        val all = device + shared
        val forward = rows(all)
        val reverse = rows(all.reversed())
        val visible = visible(false, forward)
        assertEquals(groups, SettingsCatalog.groups(false, forward))
        assertEquals(listOf("appearance", "connection", "workspace", "webLoading", "sync", "notifications", "storage", "account", "about"), groups.map { it.key })
        assertEquals(listOf("restoreSelected"), SettingsCatalog.keys(SettingsGroup.CONNECTION, false, forward))
        assertEquals(listOf("theme", "language", "reduceMotion"), SettingsCatalog.keys(SettingsGroup.APPEARANCE, false, forward))
        assertEquals(listOf("restoreLayout", "maxPanes", "shortcutMode"), SettingsCatalog.keys(SettingsGroup.WORKSPACE, false, forward))
        assertTrue(SettingsCatalog.matches(SettingsGroup.CONNECTION, "SOCKS5", false, forward))
        assertTrue(SettingsCatalog.matches(SettingsGroup.SYNC, "同步叙述者消息正文", true, forward))
        assertFalse(SettingsCatalog.matches(SettingsGroup.SYNC, "暂停所有服务器的后台同步", true, forward))
        assertEquals(all.size, visible.size)
        assertEquals(all.size, visible.distinct().size)
        assertEquals(all.sorted(), visible.sorted())
        for (group in groups) assertEquals(SettingsCatalog.keys(group, false, forward), SettingsCatalog.keys(group, false, reverse))

        assertEquals(listOf("preloadWebPage", "backgroundWebRendering"), SettingsCatalog.keys(SettingsGroup.WEB_LOADING, false, forward))
        assertEquals(listOf("allowApprove"), SettingsCatalog.keys(SettingsGroup.ACCOUNT, false, forward))
        assertEquals(listOf("quietEnabled", "quietStart", "quietEnd"), SettingsCatalog.keys(SettingsGroup.NOTIFICATIONS, false, forward).takeLast(3))
        assertTrue("offlineLeaseMinutes" in SettingsCatalog.keys(SettingsGroup.STORAGE, false, forward))
    }

    @Test fun deviceOnlyPoliciesNeverReachTheServerEvenWhenMarkedEditable() {
        val rows = rows(device + shared)
        assertEquals(shared.sorted(), visible(true, rows).sorted())
        assertEquals(serverGroups, SettingsCatalog.groups(true, rows))
        assertEquals(emptyList<String>(), SettingsCatalog.keys(SettingsGroup.APPEARANCE, true, rows))
        assertTrue(SettingsCatalog.keys(SettingsGroup.WEB_LOADING, true, rows).isEmpty())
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
            .put("prefetch", JSONObject().put("scope", "both")) // Rust doesn't send an editable flag.
        assertEquals(listOf("prefetch"), SettingsCatalog.keys(SettingsGroup.SYNC, true, rows))
        assertEquals(listOf("status", "messages", "chat", "review", "prefetch"), SettingsCatalog.keys(SettingsGroup.SYNC, false, rows))
        assertFalse(rows.getJSONObject("chat").getBoolean("editable"))
    }

    @Test fun emptyCategoriesAreHiddenButIndependentHostActionsRemainReachable() {
        val empty = JSONObject()
        assertEquals(listOf(SettingsGroup.CONNECTION, SettingsGroup.NOTIFICATIONS, SettingsGroup.ABOUT), SettingsCatalog.groups(false, empty))
        assertEquals(listOf(SettingsGroup.STORAGE, SettingsGroup.ACCOUNT), SettingsCatalog.groups(true, empty))
        val readOnly = JSONObject().put("notifyDone", JSONObject().put("editable", false))
        assertEquals(listOf(SettingsGroup.STORAGE, SettingsGroup.ACCOUNT), SettingsCatalog.groups(true, readOnly))
        assertEquals(listOf("notifyDone"), SettingsCatalog.keys(SettingsGroup.NOTIFICATIONS, false, readOnly))
        assertEquals(listOf(SettingsGroup.CONNECTION, SettingsGroup.SYNC, SettingsGroup.NOTIFICATIONS, SettingsGroup.ABOUT), SettingsCatalog.groups(false, rows(listOf("background"))))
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
        check("allowApprove", true, "开启", "On")
        check("background", false, "关闭", "Off")
        check("preloadWebPage", false, "关闭", "Off")
        check("backgroundWebRendering", "off", "关闭", "Off")
        check("backgroundWebRendering", "current", "仅当前查看页面", "Current page only")
        check("backgroundWebRendering", "all", "所有已打开页面", "All open pages")
        check("backgroundWebRendering", "unexpected", "不可用", "Unavailable")
    }

    @Test fun numericUnitsIncludeZeroAndSingularValues() {
        for (key in listOf("publicBudgetMiB", "privateBudgetMiB", "messageBudgetMiB")) {
            assertEquals("0 MiB", SettingsCatalog.format(key, 0, false))
            assertEquals("128 MiB", SettingsCatalog.format(key, 128L, true))
        }
        assertEquals("1 day", SettingsCatalog.format("retentionDays", 1, false))
        assertEquals("30 days", SettingsCatalog.format("retentionDays", 30, false))
        assertEquals("15 分钟", SettingsCatalog.format("offlineLeaseMinutes", 15, true))
        for (key in listOf("gitIntervalSeconds", "taskIntervalSeconds")) assertEquals("300 seconds", SettingsCatalog.format(key, 300, false))
        assertEquals("2 个窗口", SettingsCatalog.format("maxPanes", 2, true))
        assertEquals("1 workspace", SettingsCatalog.format("gitLimit", 1, false))
        for (key in listOf("activityLimit", "hotLimit")) assertEquals("6 sessions", SettingsCatalog.format(key, 6, false))
    }

    @Test fun quietHoursRoundTripEveryMinuteWithoutLosingMidnightOrSwappingOvernightBounds() {
        for (value in 0..1439) {
            val text = SettingsCatalog.format("quietStart", value, true)
            assertEquals(5, text.length)
            assertEquals(':', text[2])
            assertEquals(value, SettingsCatalog.clockMinutes(text.substring(0, 2).toInt(), text.substring(3, 5).toInt()))
        }
        assertEquals("00:00", SettingsCatalog.format("quietEnd", 0, false))
        assertEquals("23:59", SettingsCatalog.format("quietStart", SettingsCatalog.clockMinutes(23, 59), false))
        assertEquals("22:00", SettingsCatalog.format("quietStart", 1320L, false))
        assertEquals("07:00", SettingsCatalog.format("quietEnd", 420L, true))
        assertEquals("Unavailable", SettingsCatalog.format("quietEnd", 1440, false))
        assertEquals("不可用", SettingsCatalog.format("quietStart", -1, true))
        assertThrows(IllegalArgumentException::class.java) { SettingsCatalog.clockMinutes(24, 0) }
        assertThrows(IllegalArgumentException::class.java) { SettingsCatalog.clockMinutes(0, 60) }
    }
}
