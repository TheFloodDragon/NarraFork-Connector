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

    private data class ReadTarget(
        val server: Server,
        val topic: String,
        val before: Long?,
        val box: LinearLayout,
        val generation: Long,
        val token: Long,
    )

    private val reads = LatestRead<ReadTarget>()
    private var displayedWindow: ReaderWindow? = null
    private var readerStatus: android.widget.TextView? = null
    private var networkStatus: android.widget.TextView? = null
    private var networkRetry: android.widget.Button? = null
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
        reads.cancel()
        displayedWindow = null
        readerStatus = null
        networkStatus = null
        networkRetry = null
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
        if (s != null) ui.transportWarning(s.url)?.let(box::addView)
        if (s == null) {
            if (BrowserEdition.bundled) box.addView(ui.button(t("内置引擎与许可", "Bundled engine and licenses")) { BrowserEdition.showInfo(a) })
            box.addView(ui.button(t("网络与代理", "Network and proxy")) { a.navigate("network") })
            box.addView(
                ui.button(t("系统通知权限", "System notification permission")) {
                    a.notifications.requestPermission(a)
                }
            )
        } else {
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

    fun networkChanged() {
        networkStatus?.text =
            if (a.webNetworkReady) {
                if (BrowserEdition.bundled) t(
                    "内置引擎已取得当前配置，每次打开网页前会再核对实际代理与请求规则。",
                    "The bundled engine has the active configuration; each site checks its proxy and request rules before loading.",
                ) else t("网页网络配置已生效。", "WebView network settings are active.")
            } else a.networkErrorText()
        networkRetry?.visibility =
            if (a.proxyError == null) android.view.View.GONE else android.view.View.VISIBLE
    }

    fun network(box: LinearLayout) {
        val stamp = ++token
        currentBody = box
        box.addView(ui.heading(t("网络与代理", "Network and proxy")))
        box.addView(
            ui.text(
                t(
                    "应用于全部服务器和原网页。保存后，关闭并重新打开应用生效。",
                    "Applies to every server and original site. Close and reopen the app after saving.",
                ),
                14,
                false,
                true,
            )
        )
        val feedback = ui.text(t("正在读取设置…", "Loading settings…"))
        box.addView(feedback)
        a.core.request(cmd("network.get")) { reply ->
            if (token != stamp || !a.ready) return@request
            val state = runCatching {
                check(reply.optBoolean("ok"))
                HostNetworkState.parse(reply.getJSONObject("data"))
            }
                .getOrNull()
            if (state == null) {
                feedback.text = t("无法读取网络设置。请重试。", "Could not load network settings. Please retry.")
                box.addView(
                    ui.button(t("重试", "Retry")) {
                        box.removeAllViews()
                        network(box)
                    }
                )
                return@request
            }
            fun describe(proxy: HostProxy) =
                when (proxy.mode) {
                    "direct" -> t("直连（忽略系统代理）", "Direct (ignores system proxy)")
                    "http" -> "HTTP · ${proxy.authority}"
                    else -> "SOCKS5 · ${proxy.authority}"
                }
            val saved = ui.text("", 14, false, true)
            val active = ui.text("", 14, true)
            fun show(value: HostNetworkState) {
                saved.text = t("已保存：", "Saved: ") + describe(value.proxy)
                active.text = t("当前生效：", "Active: ") + describe(value.activeProxy)
                feedback.text =
                    if (value.restartRequired)
                        t(
                            "已保存，重启应用生效。当前连接继续使用上面的生效配置。",
                            "Saved. Restart the app to apply. Current connections keep the active configuration above.",
                        )
                    else t("已保存的配置正在生效。", "The saved configuration is active.")
            }
            box.addView(active)
            box.addView(saved)
            networkStatus = ui.text("", 14, false, true).also(box::addView)
            networkRetry =
                ui.button(t("重试网页网络设置", "Retry WebView network settings")) {
                        a.configureWebNetwork { if (token == stamp && a.ready) networkChanged() }
                        networkChanged()
                    }
                    .also(box::addView)
            networkChanged()
            ui.rule(box)
            box.addView(ui.text(t("连接方式", "Connection mode"), 15, true))
            val modes = listOf("direct", "http", "socks5")
            val selector =
                android.widget.Spinner(a).apply {
                    adapter =
                        android.widget.ArrayAdapter(
                            a,
                            android.R.layout.simple_spinner_dropdown_item,
                            listOf(
                                t("直连（忽略系统代理）", "Direct (ignores system proxy)"),
                                "HTTP",
                                "SOCKS5",
                            ),
                        )
                    setSelection(modes.indexOf(state.proxy.mode))
                    contentDescription = t("连接方式", "Connection mode")
                }
            box.addView(selector)
            val fields = ui.column()
            fields.addView(ui.text(t("代理主机", "Proxy host"), 15, true))
            val host =
                ui.field(
                    t("主机名或 IP，不含协议和端口", "Hostname or IP, without scheme or port"),
                    state.proxy.host.orEmpty(),
                    max = 1024,
                )
            fields.addView(host)
            fields.addView(ui.text(t("代理端口", "Proxy port"), 15, true))
            val port =
                ui.field(
                    "1–65535",
                    state.proxy.port?.toString().orEmpty(),
                    InputType.TYPE_CLASS_NUMBER,
                    5,
                )
            fields.addView(port)
            fields.visibility =
                if (state.proxy.mode == "direct") android.view.View.GONE
                else android.view.View.VISIBLE
            box.addView(fields)
            selector.onItemSelectedListener =
                object : android.widget.AdapterView.OnItemSelectedListener {
                    override fun onItemSelected(
                        parent: android.widget.AdapterView<*>?,
                        view: android.view.View?,
                        position: Int,
                        id: Long,
                    ) {
                        fields.visibility =
                            if (position == 0) android.view.View.GONE else android.view.View.VISIBLE
                    }

                    override fun onNothingSelected(parent: android.widget.AdapterView<*>?) {}
                }
            box.addView(
                ui.text(
                    t(
                        "仅支持无认证 HTTP / SOCKS5 代理，不支持密码或 PAC。代理失败时不会改为直连。",
                        "Only unauthenticated HTTP / SOCKS5 proxies are supported; no passwords or PAC. Proxy failures never fall back to direct.",
                    ),
                    14,
                    false,
                    true,
                )
            )
            box.addView(
                ui.text(
                    t(
                        "宿主公开文件保存暂不支持代理；启用手动或系统代理时，此功能停用。",
                        "Native public-file saving does not support proxies yet and is disabled when a manual or system proxy is present.",
                    ),
                    14,
                    false,
                    true,
                )
            )
            val save = ui.button(t("保存，重启应用生效", "Save for next app start")) {}
            save.setOnClickListener {
                val selected = runCatching {
                    HostProxy.input(
                        modes[selector.selectedItemPosition],
                        host.text.toString().trim(),
                        port.text.toString().trim(),
                    )
                }
                    .getOrNull()
                if (selected == null) {
                    feedback.text =
                        t(
                            "请输入有效的主机和 1–65535 端口；不要包含协议、账号、路径或 PAC 地址。",
                            "Enter a valid host and port from 1 to 65535; omit schemes, credentials, paths and PAC URLs.",
                        )
                    return@setOnClickListener
                }
                save.isEnabled = false
                a.core.request(cmd("network.set", "proxy" to selected.json())) saveReply@{ result ->
                    if (token != stamp || !a.ready) return@saveReply
                    save.isEnabled = true
                    val value = runCatching {
                        check(result.optBoolean("ok"))
                        HostNetworkState.parse(result.getJSONObject("data"))
                    }
                        .getOrNull()
                    if (value == null)
                        feedback.text =
                            t(
                                "未能保存网络设置，请检查输入后重试。",
                                "Network settings were not saved. Check the input and retry.",
                            )
                    else show(value)
                }
            }
            box.addView(save)
            show(state)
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
        cancelExpiry()
        token++
        currentBody?.takeUnless { it === box }?.removeAllViews()
        currentBody = box
        clearReader(box)
        if (s == null || topic == null || !sameBinding(s, a.servers[s.id])) {
            reads.cancel()
            return
        }
        readPage(s, topic, pageBefore, box, fromTick = false)
    }

    fun recheck() {
        if (reads.busy) return
        val box = currentBody ?: return
        val s = a.servers[a.current] ?: return
        val topic = a.narrator ?: return
        if (a.screen == "reader") readPage(s, topic, pageBefore, box, true)
    }

    private fun clearReader(box: LinearLayout) {
        displayedWindow = null
        readerStatus = null
        box.removeAllViews()
    }

    private fun coverReader(target: ReadTarget) {
        cancelExpiry()
        reads.cancel()
        token++ // An in-flight success from before expiry cannot uncover the page.
        clearReader(target.box)
        a.core.request(
            cmd("reader.release", "serverId" to target.server.id, "narratorId" to target.topic)
        ) {}
        target.box.addView(ui.heading(target.server.name))
        target.box.addView(ui.text(t("已锁定：需要重新验证授权。", "Locked. Verify access again.")))
        target.box.addView(
            ui.button(t("重新验证", "Recheck access")) {
                reader(target.box, a.servers[target.server.id], target.topic)
            }
        )
    }

    private fun readPage(
        s: Server,
        topic: String,
        before: Long?,
        box: LinearLayout,
        fromTick: Boolean,
    ) {
        if (!sameBinding(s, a.servers[s.id])) {
            clearReader(box)
            return
        }
        if (!fromTick) {
            cancelExpiry()
            clearReader(box)
            box.addView(ui.heading(s.name))
            box.addView(ui.text(t("正在检查只读权限…", "Checking read access…")))
            (box.parent as? ScrollView)?.scrollTo(0, 0)
        }
        reads.request(ReadTarget(s, topic, before, box, a.generation, token))?.let(::launchRead)
    }

    private fun launchRead(ticket: LatestRead.Ticket<ReadTarget>) {
        val target = ticket.value
        val s = target.server
        val op = if (target.before == null) "reader.view" else "reader.page"
        a.core.request(
            cmd(op, "serverId" to s.id, "narratorId" to target.topic, "beforeSeq" to target.before)
        ) { reply ->
            val finished = reads.complete(ticket) ?: return@request
            if (!a.ready) {
                invalidate()
                return@request
            }
            // A shell redraw can replace the desired view while this request is still running.
            val desired = finished.next?.value ?: target
            if (
                desired.token != token ||
                    desired.generation != a.generation ||
                    a.screen != "reader" ||
                    currentBody !== desired.box
            ) {
                if (finished.next != null) reads.cancel()
                return@request
            }
            if (!sameBinding(desired.server, a.servers[desired.server.id])) {
                coverReader(desired)
                return@request
            }
            if (finished.next != null) {
                launchRead(finished.next)
                return@request
            }
            // Privacy and binding checks above remain mandatory even for a cancellation notice.
            if (finished.display && reply.optString("error") != "readerCancelled")
                displayRead(target, reply)
        }
    }

    private fun displayRead(target: ReadTarget, reply: JSONObject) {
        val (s, topic, before, box) = target
        cancelExpiry()
        val data = reply.optJSONObject("data")
        val status = if (reply.optBoolean("ok")) data?.optString("status") else "unavailable"
        val at = data?.optLong("confirmedAt", 0) ?: 0
        val expiresAt = data?.optLong("expiresAt", 0) ?: 0
        val now = System.currentTimeMillis()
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
        // Visibility is checked before equality: unchanged private rows never defeat revocation.
        if (!ReaderWindow.visible(status, at, expiresAt, now)) {
            if (status in setOf("online", "offline", "syncing")) coverReader(target)
            else {
                clearReader(box)
                box.addView(ui.heading(s.name + " / " + topic))
                box.addView(ui.text(marker, 15, true))
                box.addView(ui.button(t("打开在线原页", "Open original site")) { a.open(s) })
            }
            return
        }
        val window = data?.let { runCatching { ReaderWindow.parse(it) }.getOrNull() }
        if (window == null) {
            coverReader(target)
            return
        }
        val due = ReaderWindow.due(expiresAt)
        if (due > now) {
            expire =
                Runnable {
                    if (target.token == token && currentBody === box && a.screen == "reader")
                        coverReader(target)
                }
                    .also { timer.postDelayed(it, due - now) }
        }
        val summary = marker + " · " + DateFormat.getDateTimeInstance().format(Date(at * 1000))
        if (displayedWindow == window && readerStatus != null) {
            if (readerStatus?.text?.toString() != summary) readerStatus?.text = summary
            return // Preserve the exact TextViews, current scroll and text selection.
        }
        val scroll = box.parent as? ScrollView
        val y = scroll?.scrollY ?: 0
        clearReader(box)
        displayedWindow = window
        box.addView(ui.heading(s.name + " / " + topic))
        readerStatus = ui.text(summary, 15, true).also(box::addView)
        box.addView(ui.button(t("打开在线原页", "Open original site")) { a.open(s) })
        if (window.anchorLost)
            box.addView(ui.text(t("原阅读锚点已失效。", "The previous reading position is unavailable.")))
        if (window.older > 0 && (before == null || window.older < before))
            box.addView(
                ui.button(t("查看更早消息", "Earlier messages")) {
                    pageBefore = window.older
                    readPage(s, topic, pageBefore, box, false)
                }
            )
        if (before != null)
            box.addView(
                ui.button(t("回到最近消息", "Latest messages")) {
                    pageBefore = null
                    readPage(s, topic, null, box, false)
                }
            )
        window.rows.forEach { row ->
            ui.rule(box)
            box.addView(ui.text(row.role + " · " + row.time, 14, true))
            row.blocks.forEach { block ->
                val text =
                    when (block.kind) {
                        "text" -> block.text
                        "tool" -> t("工具活动", "Tool activity")
                        else -> t("未支持的消息块", "Unsupported content block")
                    }
                box.addView(ui.text(text).apply { setTextIsSelectable(true) })
            }
        }
        scroll?.post { if (target.token == token && currentBody === box) scroll.scrollTo(0, y) }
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
