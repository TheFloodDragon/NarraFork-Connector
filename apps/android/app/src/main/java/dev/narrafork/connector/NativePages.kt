package dev.narrafork.connector

import android.text.InputType
import android.text.method.PasswordTransformationMethod
import android.view.View
import android.widget.CheckBox
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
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
    private var settingsView: NativeSettings? = null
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
        settingsView?.close()
        settingsView = null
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

    fun settings(box: LinearLayout, s: Server?, categoryKey: String? = null) {
        val stamp = ++token
        settingsView?.close()
        currentBody = box
        settingsView = NativeSettings(a, box, s, categoryKey) { token == stamp && currentBody === box }
            .also { it.show() }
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
                    "应用于全部服务器。保存后，关闭并重新打开应用生效。",
                    "Applies to every server. Close and reopen the app after saving.",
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
                    ui.primary(t("重试", "Retry")) {
                        box.removeAllViews()
                        network(box)
                    }
                )
                return@request
            }
            fun describe(proxy: HostProxy): String {
                val route = when (proxy.mode) {
                    "direct" -> t("直连（忽略系统代理）", "Direct (ignores system proxy)")
                    "http" -> "HTTP · ${proxy.authority}"
                    else -> "SOCKS5 · ${proxy.authority}"
                }
                return if (proxy.hasCredentials) route + t(" · 已配置凭证", " · Credentials set") else route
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
            val connection = ui.panel()
            connection.addView(active)
            connection.addView(saved)
            networkStatus = ui.text("", 14, false, true).also(connection::addView)
            networkRetry =
                ui.button(t("重试网页网络设置", "Retry WebView network settings")) {
                        a.configureWebNetwork { if (token == stamp && a.ready) networkChanged() }
                        networkChanged()
                    }
                    .also(connection::addView)
            box.addView(connection)
            networkChanged()
            val modes = listOf("direct" to t("直连（忽略系统代理）", "Direct (ignores system proxy)"), "http" to "HTTP", "socks5" to "SOCKS5")
            val config = a.resources.configuration
            val across = config.screenWidthDp >= 600 && config.fontScale <= 1.2f
            val selector = RadioGroup(ui.controlContext).apply {
                id = View.generateViewId()
                orientation = if (across) LinearLayout.HORIZONTAL else LinearLayout.VERTICAL
                isSaveEnabled = false
            }
            box.addView(ui.section(t("连接方式", "Connection mode")).apply { labelFor = selector.id })
            val buttons = modes.associate { (mode, name) ->
                val button = RadioButton(ui.controlContext).apply {
                    id = View.generateViewId()
                    text = name
                    isAllCaps = false
                    isSingleLine = false
                    isFocusable = true
                    isSaveEnabled = false
                    setTextColor(ui.ink)
                    minHeight = ui.dp(48)
                    minimumHeight = ui.dp(48)
                    setPaddingRelative(ui.dp(4), ui.dp(5), ui.dp(8), ui.dp(5))
                }
                selector.addView(button, if (across) RadioGroup.LayoutParams(0, -2, if (mode == "direct") 2f else 1f)
                    else RadioGroup.LayoutParams(-1, -2))
                mode to button.id
            }
            selector.check(buttons.getValue(state.proxy.mode))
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
            val username = ui.field(
                t("无认证时留空", "Leave blank for no authentication"),
                type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS,
                max = 255,
            ).apply { id = View.generateViewId() }
            val password = ui.field(
                t("无认证时留空", "Leave blank for no authentication"),
                type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
                max = 255,
            ).apply {
                id = View.generateViewId()
                transformationMethod = PasswordTransformationMethod.getInstance()
            }
            fields.addView(ui.text(t("代理账号", "Proxy username"), 15, true).apply { labelFor = username.id })
            fields.addView(username)
            fields.addView(ui.text(t("代理密码", "Proxy password"), 15, true).apply { labelFor = password.id })
            fields.addView(password)
            val remove = CheckBox(ui.controlContext).apply {
                text = t("移除已保存的凭证", "Remove saved credentials")
                setTextColor(ui.ink)
                minHeight = ui.dp(48)
                isSaveEnabled = false
                visibility = if (state.proxy.hasCredentials) View.VISIBLE else View.GONE
            }
            fields.addView(remove)
            fun clearCredentialInputs() {
                username.text.clear()
                password.text.clear()
            }
            remove.setOnCheckedChangeListener { _, checked ->
                if (checked) clearCredentialInputs()
                username.isEnabled = !checked
                password.isEnabled = !checked
            }
            fields.visibility =
                if (state.proxy.mode == "direct") android.view.View.GONE
                else android.view.View.VISIBLE
            box.addView(fields)
            selector.setOnCheckedChangeListener { _, checked ->
                val direct = checked == buttons.getValue("direct")
                if (direct) {
                    clearCredentialInputs()
                    remove.isChecked = false
                }
                fields.visibility = if (direct) View.GONE else View.VISIBLE
            }
            box.addView(
                ui.text(
                    t(
                        "HTTP 和 SOCKS5 均支持账号密码。地址和连接方式未改动时，留空会保留已保存的凭证。",
                        "HTTP and SOCKS5 accept proxy credentials. Leave both fields blank to keep saved credentials for the same route.",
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
            val save = ui.primary(t("保存，重启应用生效", "Save for next app start")) {}
            save.setOnClickListener {
                val selected = runCatching {
                    HostProxy.input(
                        buttons.entries.first { it.value == selector.checkedRadioButtonId }.key,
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
                val request = cmd("network.set", "proxy" to selected.routeJson())
                if (selected.mode != "direct") {
                    try {
                        val user = username.text.toString()
                        val pass = password.text.toString()
                        when {
                            remove.isChecked -> request.put("credentials", JSONObject.NULL)
                            user.isNotEmpty() || pass.isNotEmpty() ->
                                request.put("credentials", selected.credentialInput(user, pass))
                        }
                    } catch (_: Exception) {
                        feedback.text = t(
                            "请同时填写账号和密码，每项最多 255 个 UTF-8 字节。HTTP 代理账号不能包含冒号。",
                            "Enter both a username and password, up to 255 UTF-8 bytes each. HTTP proxy usernames cannot contain a colon.",
                        )
                        return@setOnClickListener
                    }
                }
                save.isEnabled = false
                a.core.request(request) saveReply@{ result ->
                    if (token != stamp || !a.ready) return@saveReply
                    save.isEnabled = true
                    val value = runCatching {
                        check(result.optBoolean("ok"))
                        HostNetworkState.parse(result.getJSONObject("data"))
                    }
                        .getOrNull()
                    if (value == null) {
                        feedback.text = if (result.optString("error") == "proxyCredentialsUnavailable") {
                            t(
                                "Android 凭证存储不可用，代理凭证未保存。",
                                "Android credential storage is unavailable. Proxy credentials could not be saved.",
                            )
                        } else t(
                                "未能保存网络设置，请检查输入后重试。",
                                "Network settings were not saved. Check the input and retry.",
                            )
                    } else {
                        clearCredentialInputs()
                        remove.isChecked = false
                        remove.visibility = if (value.proxy.hasCredentials) View.VISIBLE else View.GONE
                        show(value)
                    }
                }
            }
            box.addView(save)
            show(state)
        }
    }

    fun inbox(box: LinearLayout, s: Server?) {
        val stamp = ++token
        currentBody = box
        if (s == null) {
            box.addView(ui.note(t("此服务器已不可用。请返回连接列表。", "This server is unavailable. Return to Connections."), true))
            return
        }
        val generation = a.generation
        fun current() = token == stamp && a.ready && generation == a.generation && a.current == s.id && a.screen == "inbox" &&
            a.servers[s.id]?.let { it.epoch == s.epoch && it.profile == s.profile && it.user == s.user && it.cleanup == null && it.selected == s.selected } == true
        box.addView(ui.heading(s.name))
        val loading = ui.text(t("正在读取提醒…", "Loading alerts…"), 14, false, true).also(box::addView)
        a.core.request(cmd("inbox.list", "serverId" to s.id)) { reply ->
            if (!current()) return@request
            box.removeView(loading)
            val v = reply.optJSONObject("data").takeIf { reply.optBoolean("ok") }
            val rows = v?.optJSONArray("items")
            if (v == null || rows == null) {
                box.addView(ui.note(t("无法读取收件箱。请重试。", "Could not load the inbox. Try again."), true))
                box.addView(ui.button(t("重试", "Retry")) { if (current()) a.render() })
                return@request
            }
            if (v.optBoolean("locked", true) || !s.selected) {
                box.addView(ui.note(t("收件箱已锁定。请先验证当前账号。", "Inbox locked. Verify your account to read it."), true))
                return@request
            }
            var shown = 0
            for (i in 0 until rows.length()) {
                val item = rows.optJSONObject(i) ?: continue
                val id = item.optString("actionId")
                if (!opaqueId.matches(id)) continue
                val name = when (item.optString("kind")) {
                    "done" -> t("任务完成提醒", "Task completion alert")
                    "waiting" -> t("等待处理提醒", "Waiting for input")
                    "chat" -> t("聊天提醒", "Chat alert")
                    "review" -> t("审核提醒", "Review alert")
                    else -> t("提醒", "Alert")
                }
                val status =
                    if (item.optBoolean("resolved")) t("已处理", "Resolved")
                    else if (item.optBoolean("read")) t("已查看", "Viewed") else t("未读", "Unread")
                box.addView(ui.entry(name, status) { if (current()) viewAction(id) })
                shown++
            }
            if (shown == 0) box.addView(ui.note(t("没有已确认的提醒。", "No confirmed notifications.")))
            if (v.optBoolean("truncated")) box.addView(ui.text(t("仅显示最近的提醒。", "Showing recent alerts only."), 14, false, true))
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
            box.addView(ui.note(t("无法打开阅读页。请返回并重新验证当前服务器。", "Reader unavailable. Return and verify the server again."), true))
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
        target.box.addView(ui.note(t("已锁定：需要重新验证授权。", "Locked. Verify access again."), true))
        target.box.addView(
            ui.primary(t("重新验证", "Recheck access")) {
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
                box.addView(ui.note(marker, status != "firstSync"))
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
        if (window.rows.isEmpty()) box.addView(ui.note(t("本页没有可显示的消息。", "No messages on this page.")))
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
}
