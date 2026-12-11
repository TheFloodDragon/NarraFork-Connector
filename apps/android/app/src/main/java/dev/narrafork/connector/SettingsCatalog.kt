package dev.narrafork.connector

import java.util.Locale
import org.json.JSONObject

internal enum class SettingsGroup(
    val key: String,
    val zh: String,
    val en: String,
    val hintZh: String,
    val hintEn: String,
) {
    APPEARANCE("appearance", "通用与外观", "General and appearance", "主题、语言、减少动效", "Theme, language and reduced motion"),
    CONNECTION("connection", "连接与代理", "Connections and proxy", "直连、代理与启动时恢复", "Direct connection, proxy and startup"),
    WORKSPACE("workspace", "工作区与快捷键", "Workspace and shortcuts", "窗口布局与操作偏好", "Window layout and interaction preferences"),
    WEB_LOADING("webLoading", "网页加载", "Web page loading", "预加载与后台渲染", "Preloading and background rendering"),
    SYNC("sync", "后台同步", "Background sync", "同步内容、设备限制和频率", "Content, device conditions and frequency"),
    NOTIFICATIONS("notifications", "通知与声音", "Notifications and sound", "任务提醒、声音与勿扰", "Task alerts, sound and quiet hours"),
    STORAGE("storage", "存储与缓存", "Storage and cache", "公共资源、消息缓存与保留时间", "Public assets, cached messages and retention"),
    ACCOUNT("account", "账号与权限", "Account and permissions", "账号访问与审批确认", "Account access and approval confirmations"),
    ABOUT("about", "诊断与关于", "Diagnostics and about", "应用版本与引擎许可", "App version and engine licenses"),
}

/** Presentation only: values, inheritance, numeric limits and editing permissions come from policy.get. */
internal object SettingsCatalog {
    private enum class Display { PLAIN, THEME, LANGUAGE, SHORTCUT, WEB_RENDERING, CLOCK, MIB, DAYS, MINUTES, SECONDS, PANES, SESSIONS, WORKSPACES }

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
            device("maxPanes", "同时打开的窗口上限", "Maximum live panes", Display.PANES),
            device("shortcutMode", "键盘快捷键", "Keyboard shortcuts", Display.SHORTCUT),
        ),
        SettingsGroup.WEB_LOADING to listOf(
            device("preloadWebPage", "预加载网页", "Preload web pages"),
            device("backgroundWebRendering", "后台渲染", "Background rendering", Display.WEB_RENDERING),
        ),
        SettingsGroup.SYNC to listOf(
            shared("background", "允许后台同步", "Allow background sync"),
            shared("autoFollowActive", "自动跟踪活跃叙述者", "Auto-follow active narrators"),
            device("pauseAll", "暂停所有服务器的后台同步", "Pause background sync for all servers"),
            device("unmeteredOnly", "仅在非计量网络同步", "Sync only on unmetered networks"),
            device("chargingOnly", "仅在充电时同步", "Sync only while charging"),
            device("respectPowerSaving", "省电模式下暂停同步", "Pause sync in power saving mode"),
            shared("status", "同步状态与提醒", "Sync status and alerts"),
            shared("messages", "同步叙述者消息正文", "Sync narrator messages"),
            shared("chat", "同步聊天室", "Sync chat rooms"),
            shared("git", "同步 Git 摘要", "Sync Git summaries"),
            shared("tasks", "同步计划任务", "Sync scheduled tasks"),
            shared("review", "同步知识审核", "Sync knowledge reviews"),
            shared("prefetch", "预取公共资源", "Prefetch public assets"),
            shared("hotLimit", "同步正文的会话上限", "Maximum sessions with message sync", Display.SESSIONS),
            shared("activityLimit", "同步状态的会话上限", "Maximum sessions with status sync", Display.SESSIONS),
            shared("gitLimit", "同步 Git 的工作区上限", "Maximum Git workspaces to sync", Display.WORKSPACES),
            shared("gitIntervalSeconds", "Git 摘要更新间隔", "Git summary update interval", Display.SECONDS),
            shared("taskIntervalSeconds", "任务摘要更新间隔", "Task summary update interval", Display.SECONDS),
        ),
        SettingsGroup.NOTIFICATIONS to listOf(
            shared("notifyDone", "任务完成提醒", "Task completion alerts"),
            shared("notifyWaiting", "等待处理提醒", "Waiting for input alerts"),
            shared("notifyChat", "聊天提醒", "Chat alerts"),
            shared("notifyReview", "审核提醒", "Review alerts"),
            shared("sound", "通知声音", "Notification sounds"),
            device("quietEnabled", "启用勿扰时段", "Enable quiet hours"),
            device("quietStart", "勿扰开始时间", "Quiet hours start", Display.CLOCK),
            device("quietEnd", "勿扰结束时间", "Quiet hours end", Display.CLOCK),
        ),
        SettingsGroup.STORAGE to listOf(
            shared("accelerate", "加速公共资源加载", "Accelerate public asset loading"),
            shared("cacheMessages", "缓存消息正文", "Cache message bodies"),
            device("publicBudgetMiB", "本机公共资源缓存上限", "Device public asset cache limit", Display.MIB),
            device("privateBudgetMiB", "本机私有缓存总上限", "Device private cache limit", Display.MIB),
            shared("messageBudgetMiB", "每个账号的消息缓存上限", "Message cache limit per account", Display.MIB),
            shared("retentionDays", "消息保留时间", "Message retention period", Display.DAYS),
            shared("offlineLeaseMinutes", "离线阅读时限", "Offline reading time limit", Display.MINUTES),
        ),
        SettingsGroup.ACCOUNT to listOf(
            shared("allowApprove", "允许在本机确认审批", "Allow on-device approval confirmation"),
        ),
        SettingsGroup.ABOUT to emptyList(),
    )
    private val byKey = sections.values.flatten().associateBy { it.key }

    fun keys(group: SettingsGroup, server: Boolean, rows: JSONObject): List<String> =
        sections.getValue(group).mapNotNull { item ->
            val row = rows.optJSONObject(item.key) ?: return@mapNotNull null
            // Never offer device keys on a server, even with an incomplete or inconsistent reply.
            if (server && (item.deviceOnly || row.optString("scope", "both") != "both" ||
                    row.optBoolean("globalOnly") || !row.optBoolean("editable", true))) null else item.key
        }

    fun groups(server: Boolean, rows: JSONObject): List<SettingsGroup> = SettingsGroup.values().filter { group ->
        // Host actions stay reachable even if the policy read fails.
        (server && group in setOf(SettingsGroup.STORAGE, SettingsGroup.ACCOUNT)) ||
            (!server && group in setOf(SettingsGroup.CONNECTION, SettingsGroup.NOTIFICATIONS, SettingsGroup.ABOUT)) ||
            keys(group, server, rows).isNotEmpty()
    }

    fun matches(group: SettingsGroup, query: String, server: Boolean, rows: JSONObject): Boolean {
        val term = query.trim().lowercase(Locale.ROOT)
        if (term.isEmpty()) return true
        if (!server && group == SettingsGroup.CONNECTION && term in setOf("http", "socks5", "端口", "ip")) return true
        val searchable = listOf(group.zh, group.en, group.hintZh, group.hintEn) +
            keys(group, server, rows).flatMap { key -> listOf(key, label(key, true), label(key, false)) }
        return searchable.any { term in it.lowercase(Locale.ROOT) }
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
            Display.CLOCK -> if (n in 0L..1439L) String.format(Locale.ROOT, "%02d:%02d", n / 60, n % 60) else unavailable
            Display.MIB -> "$n MiB"
            Display.DAYS -> count("天", "day")
            Display.MINUTES -> count("分钟", "minute")
            Display.SECONDS -> count("秒", "second")
            Display.PANES -> count("个窗口", "pane")
            Display.SESSIONS -> count("个会话", "session")
            Display.WORKSPACES -> count("个工作区", "workspace")
            else -> unavailable
        }
    }

    fun clockMinutes(hour: Int, minute: Int): Int {
        require(hour in 0..23 && minute in 0..59) { "Invalid time of day" }
        return hour * 60 + minute
    }
}
