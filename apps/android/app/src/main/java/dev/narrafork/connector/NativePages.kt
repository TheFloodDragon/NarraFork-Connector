package dev.narrafork.connector

import android.text.InputType
import android.widget.LinearLayout
import android.widget.ScrollView
import java.text.DateFormat
import java.util.Date
import org.json.JSONObject

internal class NativePages(private val a: MainActivity) {
    private val ui
        get() = a.ui

    private fun t(c: String, e: String) = a.t(c, e)

    private var token = 0L
    private var currentBody: LinearLayout? = null
    private var pageBefore: Long? = null
    private var checkBusy = false
    private val timer = android.os.Handler(android.os.Looper.getMainLooper())
    private var expire: Runnable? = null

    private fun cancelExpiry() {
        expire?.let(timer::removeCallbacks)
        expire = null
    }

    fun needsDisplay() = currentBody == null || currentBody?.isAttachedToWindow == false

    fun invalidate() {
        cancelExpiry()
        token++
        currentBody?.removeAllViews()
        currentBody = null
        pageBefore = null
        checkBusy = false
    }

    private fun describe(v: Any?) =
        when (v) {
            true -> t("开启", "On")
            false -> t("关闭", "Off")
            null,
            JSONObject.NULL -> t("继承", "Inherited")
            else -> v.toString()
        }

    private val names =
        mapOf(
            "restoreSelected" to "启动时恢复已选择的服务器",
            "pauseAll" to "暂停全部后台",
            "unmeteredOnly" to "仅不限量网络",
            "chargingOnly" to "仅充电时",
            "respectPowerSaving" to "遵循省电模式",
            "quietEnabled" to "启用勿扰时段",
            "quietStart" to "勿扰开始（当天分钟）",
            "quietEnd" to "勿扰结束（当天分钟）",
            "theme" to "主题",
            "language" to "语言",
            "reduceMotion" to "减少动画",
            "restoreLayout" to "恢复布局",
            "maxPanes" to "窗口数上限",
            "shortcutMode" to "键盘快捷键",
            "publicBudgetMiB" to "公共资源上限 (MiB)",
            "privateBudgetMiB" to "私有缓存总上限 (MiB)",
            "background" to "允许后台同步",
            "status" to "状态与提醒",
            "messages" to "叙述者正文",
            "chat" to "聊天",
            "git" to "Git 摘要",
            "tasks" to "计划任务",
            "review" to "知识审核",
            "prefetch" to "资源预取",
            "notifyDone" to "完成提醒",
            "notifyWaiting" to "等待提醒",
            "notifyChat" to "聊天提醒",
            "notifyReview" to "审核提醒",
            "sound" to "通知声音",
            "allowApprove" to "允许确认批准",
            "accelerate" to "公共资源加速",
            "cacheMessages" to "缓存消息",
            "messageBudgetMiB" to "消息上限 (MiB)",
            "retentionDays" to "保留天数",
            "offlineLeaseMinutes" to "离线授权期限（分钟）",
            "hotLimit" to "正文会话上限",
            "activityLimit" to "状态会话上限",
            "gitLimit" to "Git 工作区上限",
            "gitIntervalSeconds" to "Git 更新间隔（秒）",
            "taskIntervalSeconds" to "任务更新间隔（秒）",
        )

    fun settings(box: LinearLayout, s: Server?) {
        val stamp = ++token
        currentBody = box
        val scope = if (s == null) "global" else "server"
        box.addView(ui.heading(s?.name ?: t("全局设置", "Device defaults")))
        if (s != null)
            box.addView(
                ui.text(
                    s.url + "\n" + (s.user ?: t("身份未验证", "Unverified identity")),
                    14,
                    false,
                    true,
                )
            )
        box.addView(
            ui.text(
                t(
                    "此设备没有消息后台运行资格。离开应用时暂停同步。",
                    "Background messaging is not enabled on this device. Sync pauses outside the app.",
                ),
                14,
                false,
                true,
            )
        )
        if (s == null)
            box.addView(
                ui.button(t("系统通知权限", "System notification permission")) {
                    a.notifications.requestPermission(a)
                }
            )
        else {
            box.addView(ui.button(t("网站与缓存用量", "Storage and cache")) { storage(s) })
            box.addView(
                ui.button(t("忘记此账号的密码", "Forget saved password")) {
                    a.storage.execute {
                        val ok = a.secrets.forgetPassword(s.id, s.epoch)
                        a.runOnUiThread {
                            if (ok) a.notice("已忘记保存的密码。", "Saved password removed.")
                            else a.notice("未能清除密码。", "Could not remove the password.")
                        }
                    }
                }
            )
        }
        a.request(cmd("policy.get", "scope" to scope, "serverId" to s?.id)) { data ->
            if (token != stamp) return@request
            val o = data as? JSONObject ?: return@request
            val rev = o.getLong("revision")
            val rows = o.getJSONObject("settings")
            val reasons = o.optJSONArray("blockedReasons")
            if (reasons != null && reasons.length() > 0)
                box.addView(
                    ui.text(
                        t("当前限制：", "Current restrictions: ") +
                            (0 until reasons.length()).joinToString(", ") { reasons.optString(it) },
                        14,
                        false,
                        true,
                    )
                )
            fun change(k: String, v: Any?) {
                val q =
                    cmd(
                        "policy.set",
                        "scope" to scope,
                        "serverId" to s?.id,
                        "expectedRevision" to rev,
                        "patch" to JSONObject().put(k, v ?: JSONObject.NULL),
                    )
                a.core.request(q) { res ->
                    if (token == stamp && a.ready) {
                        if (!res.optBoolean("ok")) a.error(res)
                        a.policyChanged()
                        a.render()
                    }
                }
            }
            for (k in names.keys) {
                val r = rows.optJSONObject(k) ?: continue
                if (
                    s != null &&
                        (r.optBoolean("globalOnly") ||
                            !r.optBoolean("editable", true) ||
                            k in deviceOnly)
                )
                    continue
                val v = r.opt("value")
                val label =
                    t(
                        names.getValue(k),
                        k.replace(Regex("([a-z])([A-Z])"), "$1 $2").replaceFirstChar {
                            it.uppercase()
                        },
                    )
                val parent = describe(r.opt("parentValue"))
                val src =
                    when (r.optString("source")) {
                        "server" -> t("此服务器", "Server override")
                        "global" -> t("本机默认", "Device default")
                        else -> t("内置默认", "Built-in default")
                    }
                ui.rule(box)
                val row = ui.row()
                val info = ui.column()
                ui.stretch(info)
                info.addView(ui.text(label, 15, true))
                info.addView(ui.text(describe(v) + " · " + src, 13, false, true))
                row.addView(info)
                row.addView(
                    ui.icon(android.R.drawable.ic_menu_edit, t("修改 ", "Edit ") + label) {
                        val opts = linkedMapOf<String, () -> Unit>()
                        opts[t("恢复继承：", "Inherit: ") + parent] = { change(k, null) }
                        when (v) {
                            is Boolean -> {
                                opts[t("开启", "On")] = { change(k, true) }
                                opts[t("关闭", "Off")] = { change(k, false) }
                            }
                            is Number -> opts[t("自定义数值", "Custom value")] = {
                                    ui.prompt(
                                        label,
                                        k,
                                        v.toString(),
                                        InputType.TYPE_CLASS_NUMBER,
                                        10,
                                    ) { x ->
                                        x.toLongOrNull()?.let { change(k, it) }
                                    }
                                }
                            is String -> {
                                val choices =
                                    when (k) {
                                        "theme" -> listOf("system", "light", "dark")
                                        "language" -> listOf("system", "zh-CN", "en")
                                        "shortcutMode" -> listOf("standard", "disabled")
                                        else -> emptyList()
                                    }
                                choices.forEach { opts[it] = { change(k, it) } }
                            }
                        }
                        a.menu(label, opts)
                    }
                )
                box.addView(row)
            }
            box.addView(
                ui.button(t("重置此范围的覆盖", "Reset these overrides")) {
                    ui.confirm(
                        t("恢复继承？", "Restore inherited values?"),
                        t(
                            "只重置此范围的设置，不删除登录、网站数据或收件箱。",
                            "Only these overrides will be removed. Sign-in, site data and inbox items are kept.",
                        ),
                        t("重置", "Reset"),
                    ) {
                        a.request(
                            cmd(
                                "policy.reset",
                                "scope" to scope,
                                "serverId" to s?.id,
                                "expectedRevision" to rev,
                            )
                        ) {
                            a.policyChanged()
                            a.render()
                        }
                    }
                }
            )
        }
    }

    private fun storage(s: Server) {
        a.request(cmd("assets.usage", "serverId" to s.id)) { d ->
            val v = d as? JSONObject ?: return@request
            val n = v.optLong("bytes")
            val count = v.optInt("items")
            val menu = linkedMapOf<String, () -> Unit>()
            menu[t("重建公共索引", "Rebuild public index")] = {
                a.request(cmd("assets.rebuild", "serverId" to s.id)) {
                    a.notice(
                        "已登记重建；新版本完整后才切换。",
                        "Rebuild requested. The current version remains until the replacement is complete.",
                    )
                }
            }
            menu[t("清除公共资源", "Clear public resources")] = {
                ui.confirm(
                    s.name,
                    t(
                        "只清本实例公共引用，不清登录或其他服务器数据。",
                        "Clear only this server’s public references, keeping sign-in and other servers.",
                    ),
                    t("清除", "Clear"),
                ) {
                    a.request(cmd("assets.clear", "serverId" to s.id)) { storage(s) }
                }
            }
            menu[t("清除私有消息", "Clear private history")] = {
                ui.confirm(
                    s.name,
                    t("这不会退出账号或清除原页存储。", "This keeps the account and original site storage."),
                    t("清除", "Clear"),
                ) {
                    a.request(cmd("reader.clear", "serverId" to s.id)) { storage(s) }
                }
            }
            a.menu(
                s.name +
                    "\n" +
                    t("公共资源", "Public assets") +
                    ": $count / $n B\n" +
                    t("原页提供网络响应", "Responses come from the original site"),
                menu,
            )
        }
    }

    fun inbox(box: LinearLayout, s: Server?) {
        val stamp = ++token
        currentBody = box
        if (s == null) return
        box.addView(ui.heading(s.name))
        a.request(cmd("inbox.list", "serverId" to s.id)) { d ->
            if (token != stamp) return@request
            val v = d as? JSONObject ?: return@request
            if (v.optBoolean("locked", true)) {
                box.addView(
                    ui.text(t("收件箱已锁定。请先验证当前账号。", "Inbox locked. Verify your account to read it."))
                )
                return@request
            }
            val rows = v.optJSONArray("items") ?: return@request
            if (rows.length() == 0)
                box.addView(ui.text(t("没有已确认的提醒。", "No confirmed notifications.")))
            for (i in 0 until rows.length()) {
                val item = rows.getJSONObject(i)
                val id = item.optString("actionId")
                if (!opaqueId.matches(id)) continue
                val status =
                    if (item.optBoolean("resolved")) t("已处理", "Resolved")
                    else if (item.optBoolean("read")) t("已查看", "Viewed") else t("未读", "Unread")
                box.addView(ui.button(item.optString("kind") + " · " + status) { viewAction(id) })
            }
        }
    }

    fun viewAction(id: String) {
        if (!opaqueId.matches(id) || !a.ready) return
        a.request(cmd("inbox.view", "actionId" to id)) { d ->
            val item = d as? JSONObject ?: return@request
            val s = a.servers[item.optString("serverId")]
            if (
                item.optString("status") != "revalidate" ||
                    s == null ||
                    !s.selected ||
                    s.epoch != item.optLong("authEpoch", -1)
            ) {
                a.notice(
                    "提醒已失效或尚未验证。请从该服务器的收件箱重新查看。",
                    "This alert is unavailable or unverified. Reopen the server inbox.",
                )
                return@request
            }
            val g = a.generation
            a.core.nativeRequest(
                cmd("service.notice", "serverId" to s.id, "authEpoch" to s.epoch, "actionId" to id)
            ) { reply ->
                if (g != a.generation || !a.ready || !sameBinding(s, a.servers[s.id]))
                    return@nativeRequest
                val resolved = reply.optJSONObject("data")
                val target = resolved?.optString("targetId").orEmpty()
                if (
                    resolved?.optString("status") == "open" &&
                        resolved.optString("targetKind") == "narrator" &&
                        target.matches(Regex("[A-Za-z0-9_-]{1,128}"))
                )
                    a.navigate("reader", s.id, target)
                else {
                    a.navigate("inbox", s.id)
                    a.notice(
                        "无法打开已复核的会话阅读页。已返回此服务器的收件箱。",
                        "No verified reader is available for this target. Showing the server inbox.",
                    )
                }
            }
        }
    }

    fun reader(box: LinearLayout, s: Server?, topic: String?) {
        if (s == null || topic == null) return
        currentBody = box
        readPage(s, topic, pageBefore, box, fromTick = false)
    }

    fun recheck() {
        if (checkBusy) return
        val box = currentBody ?: return
        val s = a.servers[a.current] ?: return
        val topic = a.narrator ?: return
        if (a.screen == "reader") readPage(s, topic, pageBefore, box, true)
    }

    private fun readPage(
        s: Server,
        topic: String,
        before: Long?,
        box: LinearLayout,
        fromTick: Boolean,
    ) {
        val stamp = ++token
        checkBusy = true
        val scroll = box.parent as? ScrollView
        val y = if (fromTick) scroll?.scrollY ?: 0 else 0
        if (!fromTick) {
            box.removeAllViews()
            box.addView(ui.heading(s.name))
            box.addView(ui.text(t("正在检查只读权限…", "Checking read access…")))
        }
        val op = if (before == null) "reader.view" else "reader.page"
        val g = a.generation
        a.core.request(cmd(op, "serverId" to s.id, "narratorId" to topic, "beforeSeq" to before)) {
            r ->
            if (stamp != token || g != a.generation || !a.ready || a.screen != "reader")
                return@request
            checkBusy = false
            cancelExpiry()
            box.removeAllViews()
            val d = r.optJSONObject("data")
            val status = if (r.optBoolean("ok")) d?.optString("status") else "unavailable"
            val marker =
                when (status) {
                    "offline" -> t("缓存 · 离线", "Cached · offline")
                    "syncing" -> t("缓存 · 同步中", "Cached · synchronizing")
                    "online" -> t("在线授权快照", "Authorized online snapshot")
                    "locked" -> t("已锁定", "Locked")
                    "lostAccess" -> t("失去访问", "Access lost")
                    "firstSync" -> t("尚未取得授权历史", "No authorized history yet")
                    else -> t("当前不可用", "Unavailable")
                }
            val at = d?.optLong("confirmedAt", 0) ?: 0
            val whenText =
                if (at in 1..32503680000L)
                    " · " + DateFormat.getDateTimeInstance().format(Date(at * 1000))
                else ""
            box.addView(ui.heading(s.name + " / " + topic))
            box.addView(ui.text(marker + whenText, 15, true))
            box.addView(ui.button(t("打开在线原页", "Open original site")) { a.open(s) })
            val rows = d?.optJSONArray("rows")
            if (status !in setOf("offline", "syncing", "online") || at <= 0 || rows == null) {
                return@request
            }
            val expiry = d.optLong("expiresAt", 0)
            val now = System.currentTimeMillis()
            val due = if (expiry in 1..32503680000L) expiry * 1000L else 0L
            fun cover() {
                box.removeAllViews()
                box.addView(ui.heading(s.name))
                box.addView(ui.text(t("已锁定：需要重新验证授权。", "Locked. Verify access again.")))
                box.addView(ui.button(t("重新验证", "Recheck access")) { reader(box, s, topic) })
            }
            if ((status == "offline" && due == 0L) || (due != 0L && due <= now)) {
                cover()
                return@request
            }
            if (due > now) {
                expire =
                    Runnable { if (currentBody === box && a.screen == "reader") cover() }
                        .also { timer.postDelayed(it, due - now) }
            }
            if (d.optBoolean("anchorLost"))
                box.addView(
                    ui.text(t("原阅读锚点已失效。", "The previous reading position is unavailable."))
                )
            val older = d.optLong("beforeSeq", -1)
            if (older > 0 && (before == null || older < before))
                box.addView(
                    ui.button(t("查看更早消息", "Earlier messages")) {
                        pageBefore = older
                        readPage(s, topic, older, box, false)
                    }
                )
            if (before != null)
                box.addView(
                    ui.button(t("回到最近消息", "Latest messages")) {
                        pageBefore = null
                        readPage(s, topic, null, box, false)
                    }
                )
            for (i in 0 until rows.length().coerceAtMost(100)) {
                val row = rows.getJSONObject(i)
                ui.rule(box)
                box.addView(
                    ui.text(row.optString("role") + " · " + row.optString("time"), 14, true)
                )
                val blocks = row.optJSONArray("blocks") ?: continue
                for (j in 0 until blocks.length().coerceAtMost(256)) {
                    val b = blocks.optJSONObject(j) ?: continue
                    val text =
                        when (b.optString("kind")) {
                            "text" -> b.optString("text")
                            "tool" -> t("工具活动", "Tool activity")
                            else -> t("未支持的消息块", "Unsupported content block")
                        }
                    box.addView(ui.text(text).apply { setTextIsSelectable(true) })
                }
            }
            // Preserve the reader's position on revalidation. Never inject markup or auto-scroll to
            // the tail.
            scroll?.post { if (stamp == token) scroll.scrollTo(0, y) }
        }
    }

    companion object {
        private val deviceOnly =
            setOf(
                "restoreSelected",
                "pauseAll",
                "unmeteredOnly",
                "chargingOnly",
                "respectPowerSaving",
                "quietEnabled",
                "quietStart",
                "quietEnd",
                "theme",
                "language",
                "reduceMotion",
                "restoreLayout",
                "maxPanes",
                "shortcutMode",
                "publicBudgetMiB",
                "privateBudgetMiB",
            )
    }
}
