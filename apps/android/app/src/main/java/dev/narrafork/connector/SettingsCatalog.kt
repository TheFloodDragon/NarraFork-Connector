package dev.narrafork.connector

import java.util.Locale
import org.json.JSONArray
import org.json.JSONObject

/** Host facts only; policy values and server replies never grant an unimplemented capability. */
internal data class SettingsCapabilities(
    val nativeMessageBackground: Boolean,
    val nativeMessageNotifications: Boolean,
    val keyboardShortcuts: Boolean,
    val restoreLayout: Boolean,
    val parallelPanes: Boolean,
) {
    companion object {
        fun android(bundledBrowser: Boolean, wideLayout: Boolean) = SettingsCapabilities(
            // Both editions use the same native scheduler and inbox. Runtime permission and
            // job eligibility are device facts, not reasons to remove a preference.
            nativeMessageBackground = true,
            nativeMessageNotifications = true,
            keyboardShortcuts = false,
            restoreLayout = !bundledBrowser,
            parallelPanes = !bundledBrowser && wideLayout,
        )
    }
}

internal enum class SettingsGroup(
    val key: String,
    val zh: String,
    val en: String,
    val hintZh: String,
    val hintEn: String,
) {
    APPEARANCE("appearance", "外观", "Appearance", "主题、语言、减少动效", "Theme, language and reduced motion"),
    CONNECTION("connection", "连接与代理", "Connections and proxy", "直连、代理与启动时恢复", "Direct connection, proxy and startup"),
    WORKSPACE("workspace", "窗口与网页", "Windows and web pages", "预加载、后台渲染与可用的布局选项", "Preloading, background rendering and available layout options"),
    SYNC("sync", "同步与跟踪", "Sync and tracking", "自动发现、同步内容与运行条件", "Automatic discovery, synced content and run conditions"),
    NOTIFICATIONS("notifications", "通知与声音", "Notifications and sound", "事件提醒、通知声音与快捷操作", "Event alerts, notification sounds and quick actions"),
    STORAGE("storage", "隐私与存储", "Privacy and storage", "消息缓存、保留时间与按服清理、忘记密码", "Cached messages, retention, per-server cleanup and saved passwords"),
    ABOUT("about", "关于与维护", "About and maintenance", "应用版本、引擎与平台支持", "App version, engine and platform support"),
    ;

    companion object {
        fun fromKey(key: String?): SettingsGroup? = when (key) {
            "webLoading" -> WORKSPACE
            "account" -> STORAGE
            else -> values().firstOrNull { it.key == key }
        }
    }
}

/** Presentation only: values, inheritance, numeric limits and editing permissions come from policy.get. */
internal object SettingsCatalog {
    private enum class Display { PLAIN, THEME, LANGUAGE, SHORTCUT, WEB_RENDERING, MIB, DAYS, MINUTES, PANES, SESSIONS }

    private data class Item(val key: String, val zh: String, val en: String, val deviceOnly: Boolean, val display: Display)

    private fun device(key: String, zh: String, en: String, display: Display = Display.PLAIN) = Item(key, zh, en, true, display)
    private fun shared(key: String, zh: String, en: String, display: Display = Display.PLAIN) = Item(key, zh, en, false, display)

    private val sections = mapOf(
        SettingsGroup.APPEARANCE to listOf(
            device("theme", "界面主题", "Theme", Display.THEME),
            device("language", "界面语言", "Interface language", Display.LANGUAGE),
            device("reduceMotion", "减少动画", "Reduce motion"),
        ),
        SettingsGroup.CONNECTION to listOf(
            device("restoreSelected", "启动时恢复已选服务器", "Restore selected servers on startup"),
        ),
        SettingsGroup.WORKSPACE to listOf(
            device("restoreLayout", "启动时恢复窗口布局", "Restore window layout on startup"),
            device("maxPanes", "同时可见的并排窗格上限", "Maximum simultaneously visible side-by-side panes", Display.PANES),
            device("shortcutMode", "键盘快捷键", "Keyboard shortcuts", Display.SHORTCUT),
            device("preloadWebPage", "预加载网页", "Preload web pages"),
            device("backgroundWebRendering", "后台渲染", "Background rendering", Display.WEB_RENDERING),
        ),
        SettingsGroup.SYNC to listOf(
            shared("background", "允许后台同步", "Allow background sync"),
            shared("autoFollowActive", "自动跟踪活跃叙述者", "Auto-follow active narrators"),
            shared("autoFollowUnread", "自动跟踪已完成未读的叙述者", "Auto-follow completed narrators with unread messages"),
            shared("status", "同步状态与提醒", "Sync status and alerts"),
            shared("messages", "同步叙述者消息正文", "Sync narrator messages"),
            shared("chat", "同步聊天室", "Sync chat rooms"),
            shared("review", "同步知识审核摘要", "Sync knowledge review summaries"),
            device("pauseAll", "暂停所有服务器的自动跟踪与后台同步", "Pause automatic tracking and background sync for all servers"),
            device("unmeteredOnly", "仅在非计量网络自动跟踪与后台同步", "Automatically track and sync only on unmetered networks"),
            device("chargingOnly", "仅在充电时自动跟踪与后台同步", "Automatically track and sync only while charging"),
            device("respectPowerSaving", "省电模式下暂停自动跟踪与后台同步", "Pause automatic tracking and background sync in power saving mode"),
            shared("hotLimit", "自动跟踪正文的会话上限", "Maximum sessions with automatic message tracking", Display.SESSIONS),
            shared("activityLimit", "自动跟踪状态的会话上限", "Maximum sessions with automatic status tracking", Display.SESSIONS),
        ),
        SettingsGroup.NOTIFICATIONS to listOf(
            device("systemNotifications", "本机系统通知", "Device system notifications"),
            shared("notifyServer", "服务器提醒", "Server alerts"),
            shared("notifyOutline", "大纲变更提醒", "Outline change alerts"),
            shared("notifyPlan", "计划审批提醒", "Plan approval alerts"),
            shared("notifyDone", "任务完成提醒", "Task completion alerts"),
            shared("notifyWaiting", "其他待处理提醒", "Other waiting for input alerts"),
            shared("notifyChat", "聊天提醒", "Chat alerts"),
            shared("quickOutline", "允许在通知中同意大纲变更", "Allow outline decisions in notifications"),
            shared("quickPlan", "允许在通知中同意计划或按草稿执行", "Allow plan approval or draft execution in notifications"),
            shared("sound", "通知声音", "Notification sounds"),
            shared("allowApprove", "普通权限快捷同意/拒绝", "Quick approve or deny for standard permissions"),
        ),
        SettingsGroup.STORAGE to listOf(
            shared("cacheMessages", "缓存消息正文", "Cache message bodies"),
            device("privateBudgetMiB", "本机私有缓存总上限", "Device private cache limit", Display.MIB),
            shared("messageBudgetMiB", "每个账号的消息缓存上限", "Message cache limit per account", Display.MIB),
            shared("retentionDays", "消息保留时间", "Message retention period", Display.DAYS),
            shared("offlineLeaseMinutes", "离线阅读时限", "Offline reading time limit", Display.MINUTES),
        ),
        SettingsGroup.ABOUT to emptyList(),
    )
    private val byKey = sections.values.flatten().associateBy { it.key }

    private fun supported(item: Item, server: Boolean, capabilities: SettingsCapabilities): Boolean {
        if (server && item.deviceOnly) return false
        if (!server && item.key in setOf("quickOutline", "quickPlan")) return false
        return when (item.key) {
            "background", "status", "messages", "chat", "review" -> capabilities.nativeMessageBackground
            "systemNotifications", "notifyServer", "notifyOutline", "notifyPlan", "notifyDone", "notifyWaiting", "notifyChat", "quickOutline", "quickPlan", "sound", "allowApprove" -> capabilities.nativeMessageNotifications
            "shortcutMode" -> capabilities.keyboardShortcuts
            "restoreLayout" -> capabilities.restoreLayout
            "maxPanes" -> capabilities.parallelPanes
            else -> true
        }
    }

    fun keys(group: SettingsGroup, server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities): List<String> =
        byKey.values.mapNotNull { item ->
            if (!supported(item, server, capabilities)) return@mapNotNull null
            val row = rows.optJSONObject(item.key) ?: return@mapNotNull null
            if (row.has("supported") && row.opt("supported") != true) return@mapNotNull null
            if (groupFor(item.key, row) != group || (row.has("advanced") && row.opt("advanced") !is Boolean)) return@mapNotNull null
            // Never offer device keys on a server, even with an incomplete or inconsistent reply.
            if (server && (row.optString("scope", "both") != "both" || row.optBoolean("globalOnly") ||
                    !row.optBoolean("editable", true))) null else item.key
        }

    private val advancedKeys = setOf(
        "restoreLayout", "maxPanes", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving",
        "hotLimit", "activityLimit", "privateBudgetMiB", "messageBudgetMiB", "retentionDays",
    )

    private val groupByKey = sections.flatMap { (group, items) -> items.map { it.key to group } }.toMap()

    /** Only absent metadata implies the older core. Unknown or retired categories are not editable. */
    private fun groupFor(key: String, row: JSONObject): SettingsGroup? =
        if (!row.has("category")) groupByKey[key] else when (row.opt("category")) {
            "appearance" -> SettingsGroup.APPEARANCE
            "network" -> SettingsGroup.CONNECTION
            "workspace" -> SettingsGroup.WORKSPACE
            "sync" -> SettingsGroup.SYNC
            "notifications" -> SettingsGroup.NOTIFICATIONS
            "storage" -> SettingsGroup.STORAGE
            else -> null
        }

    /** Only explicit interactions or a newly confirmed save can request presentation motion. */
    fun motionAllowed(userAction: Boolean, confirmedSaved: Boolean, reducedMotion: Boolean, systemAnimations: Boolean): Boolean =
        (userAction || confirmedSaved) && !reducedMotion && systemAnimations

    /** Spinner can deliver setup or superseded selection callbacks; they are not edits. */
    fun selectionChanged(position: Int, selectedPosition: Int, initialPosition: Int, optionCount: Int): Boolean =
        initialPosition in 0 until optionCount && position in 0 until optionCount &&
            position == selectedPosition && position != initialPosition

    fun isAdvanced(key: String): Boolean = key in advancedKeys

    private fun isAdvanced(key: String, row: JSONObject): Boolean =
        row.opt("advanced") as? Boolean ?: isAdvanced(key) // Malformed metadata was excluded by keys().

    private val aliases = mapOf(
        "autoFollowUnread" to "未读同步 已完成未读 unread completed",
        "autoFollowActive" to "活跃同步 运行中 active running",
        "notifyDone" to "叙述者完成 完成通知 done finished",
        "notifyWaiting" to "问题 提问 等待通知 question input",
        "notifyChat" to "聊天通知 chat",
        "allowApprove" to "审批 批准 拒绝 权限请求 同意 快捷操作 approval permission deny",
        "sound" to "静音 铃声 音效 mute tone",
    )

    fun matchesKey(key: String, query: String): Boolean {
        val term = query.trim().lowercase(Locale.ROOT)
        return listOf(key, label(key, true), label(key, false), aliases[key].orEmpty()).any { term in it.lowercase(Locale.ROOT) }
    }

    internal data class SearchRow(val group: SettingsGroup, val key: String, val advanced: Boolean)

    /** Empty queries also provide a stable, scope/capability-filtered index; no values or edits are involved. */
    fun searchRows(query: String, server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities): List<SearchRow> {
        val term = query.trim().lowercase(Locale.ROOT)
        return groups(server, rows, capabilities).flatMap { group ->
            val categoryMatch = listOf(group.key, group.zh, group.en, group.hintZh, group.hintEn)
                .any { term in it.lowercase(Locale.ROOT) }
            keys(group, server, rows, capabilities).mapNotNull { key ->
                val row = rows.optJSONObject(key) ?: return@mapNotNull null
                val advanced = isAdvanced(key, row)
                if (categoryMatch || matchesKey(key, term) ||
                    (advanced && listOf("高级", "advanced").any { term in it }))
                    SearchRow(group, key, advanced) else null
            }
        }
    }

    /** Filter the already capability-checked index, never the reset inventory or effective values. */
    fun modifiedRows(index: List<SearchRow>, rows: JSONObject): List<SearchRow> = index.filter { hit ->
        val row = rows.optJSONObject(hit.key) ?: return@filter false
        row.has("override") && !row.isNull("override")
    }

    internal data class DetailSelection(val basic: List<String>, val advanced: List<String>, val expanded: Boolean)

    fun detailSelection(group: SettingsGroup, query: String, expanded: Boolean, server: Boolean,
                        rows: JSONObject, capabilities: SettingsCapabilities): DetailSelection {
        val term = query.trim().lowercase(Locale.ROOT)
        val matching = keys(group, server, rows, capabilities).filter { key ->
            matchesKey(key, term) || (term in setOf("高级", "advanced") && isAdvanced(key, rows.getJSONObject(key)))
        }
        val (advanced, basic) = matching.partition { key -> isAdvanced(key, rows.getJSONObject(key)) }
        return DetailSelection(basic, advanced, expanded || (query.isNotBlank() && advanced.isNotEmpty()))
    }

    /** Compare persisted overrides, not effective/capped values, after a scoped write or readback. */
    fun patchMatches(rows: JSONObject, patch: JSONObject): Boolean {
        val keys = patch.keys().asSequence().toList()
        if (keys.isEmpty()) return false
        return keys.all { key ->
            val row = rows.optJSONObject(key) ?: return@all false
            if (!row.has("override")) return@all false
            if (patch.isNull(key)) row.isNull("override") else {
                val wanted = patch.opt(key); val actual = row.opt("override")
                if (wanted is Number && actual is Number) {
                    val a = wanted.toString().toLongOrNull(); val b = actual.toString().toLongOrNull()
                    a != null && a == b
                } else wanted == actual
            }
        }
    }

    /** Effective foreground budgets, not preallocated capacity or a change to policy ranges. */
    fun trackingLimits(rows: JSONObject): Pair<Long, Long>? {
        fun value(key: String): Long? = (rows.optJSONObject(key)?.opt("value") as? Number)
            ?.toString()?.toLongOrNull()?.takeIf { it >= 0 }
        val hot = value("hotLimit") ?: return null
        val activity = value("activityLimit") ?: return null
        return minOf(hot, 6L) to minOf(maxOf(activity, hot), 16L)
    }

    /** Validate core's stored-key inventory before selecting visible, editable overrides only. */
    fun resetKeys(server: Boolean, rows: JSONObject, raw: JSONArray?, capabilities: SettingsCapabilities,
                  editable: (JSONObject) -> Boolean): List<String>? {
        if (raw == null) return null
        val overrides = (0 until raw.length()).map { raw.opt(it) as? String ?: return null }
        if (overrides.any { it.isBlank() } || overrides.size != overrides.distinct().size) return null
        val stored = overrides.toSet()
        val rowKeys = rows.keys().asSequence().toSet()
        for (key in rowKeys) {
            val row = rows.optJSONObject(key) ?: return null
            if (!row.has("override") || (key in stored) != !row.isNull("override")) return null
        }
        // Only host-supported keys require a row. Hidden historical/reset-only keys stay untouched.
        val supportedKeys = byKey.values.filter { supported(it, server, capabilities) }.map { it.key }.toSet()
        if (overrides.any { it in supportedKeys && it !in rowKeys }) return null
        val visible = SettingsGroup.values().flatMap { keys(it, server, rows, capabilities) }.toSet()
        return overrides.filter { it in visible && editable(rows.getJSONObject(it)) }
    }

    fun groups(server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities): List<SettingsGroup> = SettingsGroup.values().filter { group ->
        // Host actions stay reachable even if the policy read fails.
        (server && group == SettingsGroup.STORAGE) ||
            (!server && group in setOf(SettingsGroup.CONNECTION, SettingsGroup.ABOUT)) ||
            (!server && group == SettingsGroup.NOTIFICATIONS && capabilities.nativeMessageNotifications) ||
            keys(group, server, rows, capabilities).isNotEmpty()
    }

    fun matches(group: SettingsGroup, query: String, server: Boolean, rows: JSONObject, capabilities: SettingsCapabilities): Boolean {
        if (group !in groups(server, rows, capabilities)) return false
        val term = query.trim().lowercase(Locale.ROOT)
        if (term.isEmpty()) return true
        if (!server && group == SettingsGroup.CONNECTION && term in setOf("http", "socks5", "端口", "ip")) return true
        // Category names must not masquerade as an unsupported setting (for example, sound).
        val visibleKeys = keys(group, server, rows, capabilities)
        val exactHidden = sections.getValue(group).any { item ->
            item.key !in visibleKeys && listOf(item.key, item.zh, item.en).any { it.lowercase(Locale.ROOT) == term }
        }
        if (exactHidden && visibleKeys.none { matchesKey(it, term) }) return false
        val actions = when {
            server && group == SettingsGroup.STORAGE -> listOf("查看缓存与清理", "Inspect and clear cache", "忘记此账号的密码", "Forget saved password")
            !server && group == SettingsGroup.NOTIFICATIONS && capabilities.nativeMessageNotifications ->
                listOf("系统通知权限", "System notification permission", "Android 通知授权")
            else -> emptyList()
        }
        val searchable = listOf(group.key, group.zh, group.en, group.hintZh, group.hintEn) + actions
        return searchable.any { term in it.lowercase(Locale.ROOT) } || visibleKeys.any { matchesKey(it, term) }
    }

    /** Background-only diagnostics must not look like restrictions on foreground automatic work. */
    fun blockedReasons(raw: JSONArray?, capabilities: SettingsCapabilities): List<String> {
        val backgroundOnly = setOf("backgroundOff", "ineligible", "gitLimitZero", "accelerationOff", "publicBudgetZero")
        val alertsOnly = setOf("notificationPermissionDenied", "quietHours")
        return (0 until (raw?.length() ?: 0)).mapNotNull { raw?.opt(it) as? String }.filterNot { code ->
            (!capabilities.nativeMessageBackground && code in backgroundOnly) ||
                code in alertsOnly // Notification restrictions do not block foreground tracking or manual reading.
        }.distinct()
    }

    fun label(key: String, chinese: Boolean): String =
        byKey[key]?.let { if (chinese) it.zh else it.en } ?: if (chinese) "未知设置" else "Unknown setting"

    fun format(key: String, value: Any?, chinese: Boolean): String {
        fun t(zh: String, en: String) = if (chinese) zh else en
        if (value == null || value === JSONObject.NULL) return t("继承", "Inherited")
        if (value is Boolean) return if (value) t("开启", "On") else t("关闭", "Off")
        val display = byKey[key]?.display
        val unavailable = t("不可用", "Unavailable")
        if (value is String) return when (display) {
            Display.THEME -> when (value) {
                "system" -> t("跟随系统", "System default")
                "light" -> t("浅色", "Light")
                "dark" -> t("深色", "Dark")
                else -> unavailable
            }
            Display.LANGUAGE -> when (value) {
                "system" -> t("跟随系统", "System default")
                "zh-CN" -> t("简体中文", "Simplified Chinese")
                "en" -> t("英语", "English")
                else -> unavailable
            }
            Display.WEB_RENDERING -> when (value) {
                "off" -> t("关闭", "Off")
                "current" -> t("仅当前查看页面", "Current page only")
                "all" -> t("所有已打开页面", "All open pages")
                else -> unavailable
            }
            Display.SHORTCUT -> when (value) {
                "standard" -> t("标准", "Standard")
                "disabled" -> t("停用", "Disabled")
                else -> unavailable
            }
            else -> unavailable
        }
        if (value !is Number) return unavailable
        val n = value.toString().toLongOrNull() ?: return unavailable
        fun count(zh: String, en: String) = if (chinese) "$n $zh" else "$n $en${if (n == 1L) "" else "s"}"
        return when (display) {
            Display.MIB -> "$n MiB"
            Display.DAYS -> count("天", "day")
            Display.MINUTES -> count("分钟", "minute")
            Display.PANES -> count("个窗格", "pane")
            Display.SESSIONS -> count("个会话", "session")
            else -> unavailable
        }
    }

}
