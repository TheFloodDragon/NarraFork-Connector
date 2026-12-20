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

/** Ephemeral, already-authorized suggestions are not manual viewing history. Fail closed on
 * malformed replies rather than partially projecting an over-limit or mixed-type list. */
internal fun preparedUnread(data: JSONObject?): List<String> {
    val raw = data?.optJSONArray("preparedUnread") ?: return emptyList()
    if (raw.length() !in 1..50) return emptyList()
    val topics = linkedSetOf<String>()
    for (index in 0 until raw.length()) {
        val topic = raw.opt(index) as? String ?: return emptyList()
        if (!narratorId.matches(topic)) return emptyList()
        topics.add(topic)
    }
    return topics.toList()
}

/** The inbox projects only local labels, never the server-supplied detail or a text preview. */
internal fun inboxLabel(item: JSONObject, t: (String, String) -> String): String = when (item.optString("kind")) {
    "done" -> t("任务完成提醒", "Task completion alert")
    "waiting" -> when (item.optString("detail")) {
        "permission" -> t("权限请求", "Permission request")
        "question" -> t("有问题等待回答", "Question awaiting your reply")
        "plan" -> t("计划等待审阅", "Plan ready for review")
        "outline" -> t("大纲等待审阅", "Outline ready for review")
        else -> t("等待处理提醒", "Waiting for input")
    }
    "chat" -> t("聊天提醒", "Chat alert")
    "review" -> t("审核提醒", "Review alert")
    else -> t("提醒", "Alert")
}

internal class NativePages(private val a: MainActivity) {
    private val ui
        get() = a.ui

    private fun t(c: String, e: String) = a.t(c, e)

    private var token = 0L
    private var currentBody: LinearLayout? = null
    private var settingsView: NativeSettings? = null
    private var settingsBinding: String? = null
    private var settingsCore: CoreClient? = null
    private var settingsState = NativeSettings.ViewState()
    private var settingsRoute: String? = null
    private var settingsVisit = -1L
    private class ReadRoute(val server: Server, val topic: String, val generation: Long) {
        var before: Long? = null
        var busy = false
        var latestLocked = false
    }

    private var readRoute: ReadRoute? = null
    private val readerPane = ReaderPaneSlot { a.core.request(it.release()) {} }
    private var readerChooser: android.app.AlertDialog? = null
    private var actionSequence = 0L
    private var displayedWindow: ReaderWindow? = null
    private var readerStatus: android.widget.TextView? = null
    private var readerLeaseUntil = 0L
    private var refreshInbox: (() -> Unit)? = null
    private var networkStatus: android.widget.TextView? = null
    private var networkRetry: android.widget.Button? = null
    private var networkSave: android.widget.Button? = null
    private var clearNetworkCredentials: (() -> Unit)? = null
    private val timer = android.os.Handler(android.os.Looper.getMainLooper())
    private var expire: Runnable? = null

    private fun cancelExpiry() {
        expire?.let(timer::removeCallbacks)
        expire = null
    }

    fun needsDisplay() = currentBody == null || currentBody?.isAttachedToWindow == false

    // A load or save reply may have been dropped while paused. Re-read those forms on return.
    fun canResumeNetwork() = clearNetworkCredentials != null && currentBody?.isAttachedToWindow == true &&
        networkSave?.isEnabled == true

    /** Discard prompts and credentials without dropping non-secret form fields or scroll state. */
    fun pausePrompts() {
        clearNetworkCredentials?.invoke()
        readerChooser?.dismiss()
        readerChooser = null
        settingsView?.close()
        settingsView = null
        actionSequence++
    }

    fun invalidate() {
        cancelExpiry()
        token++
        clearNetworkCredentials?.invoke(); clearNetworkCredentials = null
        networkSave = null
        pausePrompts()
        currentBody?.removeAllViews()
        currentBody = null
        refreshInbox = null
        readerLeaseUntil = 0L
        readerPane.clear()
        readRoute = null
        displayedWindow = null
        readerStatus = null
        networkStatus = null
        networkRetry = null
        discardChangedSettingsScope()
        // navigate() advances its route after invalidate(); check the resulting scope on the next UI turn.
        timer.post { discardChangedSettingsScope() }
    }

    private fun settingsScope(s: Server?): String = JSONObject().put("lifecycle", a.policyGeneration)
        .put("server", a.current).put("profile", s?.profile).put("epoch", s?.epoch).put("user", s?.user)
        .put("url", s?.url).put("selected", s?.selected).put("cleanup", s?.cleanup).toString()

    private fun discardChangedSettingsScope() {
        if (settingsBinding != null && (!a.ready || settingsCore !== a.core ||
                settingsBinding != settingsScope(a.current?.let(a.servers::get)))) {
            settingsState.clear(); settingsState = NativeSettings.ViewState(); settingsBinding = null; settingsCore = null
            settingsRoute = null; settingsVisit = -1L
        }
    }

    fun settings(box: LinearLayout, s: Server?, categoryKey: String? = null) {
        clearNetworkCredentials?.invoke(); clearNetworkCredentials = null
        networkSave = null
        val stamp = ++token
        settingsView?.close()
        currentBody = box
        val binding = settingsScope(s)
        val sameScope = settingsBinding == binding && settingsCore === a.core
        val route = SettingsGroup.fromKey(categoryKey)?.key
        // Navigation generation is a motion trigger only, never part of the retained scope identity.
        val navigationMotion = sameScope && settingsVisit >= 0 && settingsVisit != a.generation && settingsRoute != route
        if (settingsBinding != binding || settingsCore !== a.core) {
            settingsState.clear(); settingsState = NativeSettings.ViewState(); settingsBinding = binding; settingsCore = a.core
        }
        settingsRoute = route; settingsVisit = a.generation
        settingsView = NativeSettings(a, box, s, categoryKey, settingsState, navigationMotion) { token == stamp && currentBody === box }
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
        clearNetworkCredentials?.invoke(); clearNetworkCredentials = null
        networkSave = null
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
        ui.gap(box, 10)
        val feedback = ui.note(t("正在读取设置…", "Loading settings…")).apply {
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        box.addView(feedback)
        fun report(message: String, warning: Boolean = false) {
            ui.styleNote(feedback, warning)
            feedback.text = message
        }
        a.core.request(cmd("network.get")) { reply ->
            if (token != stamp || !a.ready) return@request
            val state = runCatching {
                check(reply.optBoolean("ok"))
                HostNetworkState.parse(reply.getJSONObject("data"))
            }
                .getOrNull()
            if (state == null) {
                report(t("无法读取网络设置。请重试。", "Could not load network settings. Please retry."), warning = true)
                ui.gap(box, 8)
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
                val status = if (value.restartRequired) t(
                    "已保存，重启应用生效。当前连接继续使用上面的生效配置。",
                    "Saved. Restart the app to apply. Current connections keep the active configuration above.",
                ) else t("已保存的配置正在生效。", "The saved configuration is active.")
                report(status)
            }
            box.removeView(feedback)
            val connection = ui.panel()
            connection.addView(active)
            connection.addView(saved)
            ui.gap(connection, 6)
            ui.rule(connection)
            ui.gap(connection, 6)
            networkStatus = ui.text("", 14, false, true).also(connection::addView)
            networkRetry = ui.button(t("重试网页网络设置", "Retry WebView network settings")) {
                a.configureWebNetwork { if (token == stamp && a.ready) networkChanged() }
                networkChanged()
            }.also(connection::addView)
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
                    ui.option(this, name)
                    isFocusable = true
                }
                selector.addView(button, if (across) RadioGroup.LayoutParams(0, -2, if (mode == "direct") 2f else 1f)
                    else RadioGroup.LayoutParams(-1, -2))
                mode to button.id
            }
            selector.check(buttons.getValue(state.proxy.mode))
            val form = ui.panel().also(box::addView)
            form.addView(selector)
            val fields = ui.column()
            ui.rule(fields)
            ui.gap(fields, 10)
            val host = ui.field("", state.proxy.host.orEmpty(), max = 1024)
            ui.addField(fields, t("代理主机", "Proxy host"), host,
                t("主机名或 IP，不含协议和端口", "Hostname or IP, without scheme or port"))
            ui.gap(fields, 10)
            val port = ui.field("1–65535", state.proxy.port?.toString().orEmpty(), InputType.TYPE_CLASS_NUMBER, 5)
            ui.addField(fields, t("代理端口", "Proxy port"), port)
            val username = ui.field(
                "",
                type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS,
                max = 255,
            ).apply { id = View.generateViewId(); isSaveEnabled = false }
            val password = ui.field(
                "",
                type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
                max = 255,
            ).apply {
                id = View.generateViewId()
                transformationMethod = PasswordTransformationMethod.getInstance()
                isSaveEnabled = false
            }
            ui.gap(fields, 12)
            ui.rule(fields)
            ui.gap(fields, 10)
            ui.addField(fields, t("代理账号", "Proxy username"), username,
                t("无认证时留空", "Leave blank for no authentication"))
            ui.gap(fields, 10)
            ui.addField(fields, t("代理密码", "Proxy password"), password)
            val remove = CheckBox(ui.controlContext).apply {
                ui.option(this, t("移除已保存的凭证", "Remove saved credentials"))
                visibility = if (state.proxy.hasCredentials) View.VISIBLE else View.GONE
            }
            fields.addView(remove)
            fun clearCredentialInputs() {
                username.text.clear()
                password.text.clear()
            }
            clearNetworkCredentials = ::clearCredentialInputs
            remove.setOnCheckedChangeListener { _, checked ->
                if (checked) clearCredentialInputs()
                username.isEnabled = !checked
                password.isEnabled = !checked
            }
            fields.visibility = if (state.proxy.mode == "direct") View.GONE else View.VISIBLE
            form.addView(fields)
            selector.setOnCheckedChangeListener { _, checked ->
                val direct = checked == buttons.getValue("direct")
                if (direct) {
                    clearCredentialInputs()
                    remove.isChecked = false
                }
                fields.visibility = if (direct) View.GONE else View.VISIBLE
            }
            ui.gap(box, 8)
            box.addView(ui.text(t(
                "HTTP 和 SOCKS5 均支持账号密码。地址和连接方式未改动时，留空会保留已保存的凭证。",
                "HTTP and SOCKS5 accept proxy credentials. Leave both fields blank to keep saved credentials for the same route.",
            ), 14, muted = true))
            if (!BrowserEdition.bundled) {
                ui.gap(box, 4)
                box.addView(ui.text(t(
                    "系统版单独下载支持无需凭证的手动 HTTP 或 SOCKS5 代理。代理需要凭证，或选择直连但系统已配置代理时，下载会被阻止，不会绕过代理。",
                    "The system edition supports standalone downloads through a manual HTTP or SOCKS5 proxy without credentials. Downloads are blocked if credentials are required or if Direct is selected while a system proxy is configured. The proxy is never bypassed.",
                ), 14, muted = true))
            }
            ui.gap(box, 10)
            box.addView(feedback)
            ui.gap(box, 10)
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
                    report(t(
                        "请输入有效的主机和 1–65535 端口；不要包含协议、账号、路径或 PAC 地址。",
                        "Enter a valid host and port from 1 to 65535; omit schemes, credentials, paths and PAC URLs.",
                    ), warning = true)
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
                        report(t(
                            "请同时填写账号和密码，每项最多 255 个 UTF-8 字节。HTTP 代理账号不能包含冒号。",
                            "Enter both a username and password, up to 255 UTF-8 bytes each. HTTP proxy usernames cannot contain a colon.",
                        ), warning = true)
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
                        val message = if (result.optString("error") == "proxyCredentialsUnavailable") {
                            t(
                                "Android 凭证存储不可用，代理凭证未保存。",
                                "Android credential storage is unavailable. Proxy credentials could not be saved.",
                            )
                        } else t(
                            "未能保存网络设置，请检查输入后重试。",
                            "Network settings were not saved. Check the input and retry.",
                        )
                        report(message, warning = true)
                    } else {
                        clearCredentialInputs()
                        remove.isChecked = false
                        remove.visibility = if (value.proxy.hasCredentials) View.VISIBLE else View.GONE
                        show(value)
                    }
                }
            }
            box.addView(save)
            networkSave = save
            show(state)
        }
    }

    /** Refresh the projected inbox, never the entire shell. Old account or route callbacks cannot update it. */
    fun recheckInbox() { refreshInbox?.invoke() }

    fun inbox(box: LinearLayout, s: Server?) {
        val stamp = ++token
        currentBody = box
        refreshInbox = null
        if (s == null) {
            box.addView(ui.note(t("此服务器已不可用。请返回连接列表。", "This server is unavailable. Return to Connections."), true))
            return
        }
        fun current() = token == stamp && currentBody === box && a.ready && a.current == s.id && a.screen == "inbox" &&
            a.servers[s.id]?.let { it.epoch == s.epoch && it.profile == s.profile && it.url == s.url &&
                it.user == s.user && it.cleanup == null && it.selected == s.selected } == true
        box.addView(ui.heading(s.name))
        val summary = ui.text(t("正在读取提醒…", "Loading alerts…"), 14, muted = true).apply {
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }.also(box::addView)
        ui.gap(box, 8)
        val content = ui.column().also(box::addView)
        var last: String? = null
        var pending: Long? = null
        fun load() {
            if (!current() || pending == a.generation) return
            val generation = a.generation
            pending = generation
            a.core.request(cmd("inbox.list", "serverId" to s.id)) { reply ->
                if (pending != generation) return@request
                pending = null
                if (!current() || generation != a.generation) return@request
                val data = reply.optJSONObject("data").takeIf { reply.opt("ok") == true }
                val rows = data?.optJSONArray("items")
                val signature = data?.toString()
                if (signature != null && last == signature) return@request
                last = signature
                content.removeAllViews()
                if (data == null || rows == null) {
                    summary.text = t("无法读取收件箱。请重试。", "Could not load the inbox. Try again.")
                    content.addView(ui.button(t("重试", "Retry")) { if (current()) load() })
                    return@request
                }
                if (data.opt("locked") != false || !s.selected) {
                    summary.text = t("收件箱已锁定。请先验证当前账号。", "Inbox locked. Verify your account to read it.")
                    if (s.selected) content.addView(ui.button(t("原生身份验证", "Verify native identity")) {
                        if (current()) a.navigate("auth", s.id)
                    })
                    return@request
                }
                val alerts = ui.listPanel()
                var unread = 0
                for (i in 0 until rows.length()) {
                    val item = rows.optJSONObject(i) ?: continue
                    val id = item.opt("actionId") as? String ?: continue
                    if (!opaqueId.matches(id)) continue
                    val name = inboxLabel(item, ::t)
                    val resolved = item.opt("resolved") == true
                    val read = item.opt("read") == true
                    val status = when {
                        resolved -> t("已处理", "Resolved")
                        read -> t("已查看", "Viewed")
                        else -> { unread++; t("未读", "Unread") }
                    }
                    alerts.addView(ui.entry(name, status, unread = !resolved && !read) {
                        if (current() && last == signature) viewAction(id)
                    })
                }
                summary.text = if (alerts.childCount == 0) t("没有已确认的提醒。", "No confirmed notifications.")
                    else t("${alerts.childCount} 条提醒 · $unread 条未读", "${alerts.childCount} alerts · $unread unread")
                if (alerts.childCount > 0) content.addView(alerts)
                if (data.opt("truncated") == true) content.addView(ui.text(t("仅显示最近的提醒。", "Showing recent alerts only."), 14, muted = true))
            }
        }
        refreshInbox = ::load
        load()
    }

    fun viewAction(id: String) {
        if (!opaqueId.matches(id) || !a.canRequestWeb) return
        val sequence = ++actionSequence
        val generation = a.generation
        fun current() = a.canRequestWeb && generation == a.generation && actionSequence == sequence
        a.request(cmd("inbox.view", "actionId" to id)) { d ->
            if (!current()) return@request
            val item = d as? JSONObject ?: return@request
            val s = a.servers[item.optString("serverId")]
            if (
                item.optString("status") != "revalidate" || item.optString("actionId") != id ||
                    s == null || !s.selected || s.user == null || s.cleanup != null ||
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
                if (g != a.generation || !current() || !sameBinding(s, a.servers[s.id]) || s.user != a.servers[s.id]?.user)
                    return@nativeRequest
                val resolved = reply.optJSONObject("data").takeIf { reply.optBoolean("ok") }
                val target = resolved?.optString("targetId").orEmpty()
                if (
                    resolved?.optString("status") == "open" &&
                        resolved.optString("targetKind") == "narrator" && narratorId.matches(target)
                )
                    a.openReader(s, target)
                else {
                    // Outline targetId is a blockId, with spaceId/pendingId. Neither is a narrator
                    // route or a web URL; no verified native outline reader exists in this edition.
                    a.navigate("inbox", s.id)
                    if (resolved?.optString("status") == "open" && resolved.optString("targetKind") == "outline")
                        a.notice("大纲提醒已复核。请在此服务器的收件箱查看，或手动打开原页处理。", "Outline alert revalidated. View the server inbox or manually open the site to review it.")
                    else a.notice("无法打开已复核的会话阅读页。已返回此服务器的收件箱。", "No verified reader is available for this target. Showing the server inbox.")
                }
            }
        }
    }

    fun chooseReader(s: Server) {
        if (!a.canRequestWeb || !sameBinding(s, a.servers[s.id])) return
        readerChooser?.dismiss()
        val generation = a.generation
        val panel = ui.column()
        val input = ui.field("", max = 128).apply {
            imeOptions = android.view.inputmethod.EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
        // AlertDialog determines keyboard availability from the controls present at show time.
        ui.addField(panel, t("叙述者 ID", "Narrator ID"), input)
        ui.gap(panel, 8)
        val dialog = ui.dialog(ui.formDialog(t("打开会话历史", "Open history"), panel)
            .setNegativeButton(t("关闭", "Close"), null))
        readerChooser = dialog
        dialog.setOnDismissListener { if (readerChooser === dialog) readerChooser = null }
        fun current() = readerChooser === dialog && a.canRequestWeb && generation == a.generation &&
            webBinding(s, a.servers[s.id])
        fun open(topic: String) {
            if (!current()) return
            dialog.dismiss()
            a.openReader(s, topic)
        }
        panel.addView(ui.primary(t("按 ID 打开", "Open by ID")) {
            val topic = input.text.toString().trim()
            if (narratorId.matches(topic)) open(topic)
            else input.error = t("请输入有效的叙述者 ID。", "Enter a valid narrator ID.")
        })
        val suggestions = ui.column().also(panel::addView)
        panel.addView(ui.section(t("最近人工查看", "Recently viewed")))
        val list = ui.column().also(panel::addView)
        var loadId = 0L
        fun load() {
            val requestId = ++loadId
            a.core.request(cmd("reader.recent", "serverId" to s.id)) { reply ->
                if (!current() || requestId != loadId) return@request
                suggestions.removeAllViews()
                list.removeAllViews()
                val data = reply.optJSONObject("data").takeIf { reply.opt("ok") == true }
                val unread = preparedUnread(data)
                if (unread.isNotEmpty()) {
                    suggestions.addView(ui.section(t("已完成未读", "Completed unread")))
                    suggestions.addView(ui.text(t("最近消息已准备好，预取不会标记已读。",
                        "Recent messages are ready. Prefetching does not mark them read."), 14, muted = true))
                    ui.gap(suggestions, 6)
                    val ready = ui.listPanel().also(suggestions::addView)
                    unread.forEach { topic ->
                        ready.addView(ui.entry(topic, t("未读 · 点按查看", "Unread · Tap to read"), unread = true) {
                            if (requestId == loadId) open(topic)
                        })
                    }
                }
                val items = RecentNarrator.parse(data)
                if (items.isEmpty()) list.addView(ui.note(t("没有可显示的最近查看记录。", "No recent views to show.")))
                val format = DateFormat.getDateTimeInstance()
                fun forget(topic: String?) {
                    if (!current()) return
                    a.core.request(cmd("reader.forget", "serverId" to s.id, "narratorId" to topic)) { result ->
                        if (current() && result.optBoolean("ok")) load()
                        else if (current()) a.notice("未能清除查看记录。", "Could not forget recent views.")
                    }
                }
                items.forEach { item ->
                    val expiry = item.trackingUntil?.takeIf { it * 1000 > System.currentTimeMillis() }
                        ?.let { t(" · 跟踪至 ", " · Tracking until ") + format.format(Date(it * 1000)) }.orEmpty()
                    list.addView(ui.entry(item.id, format.format(Date(item.lastViewedAt * 1000)) + expiry) { open(item.id) })
                    list.addView(ui.button(t("忘记 ${item.id}", "Forget ${item.id}")) { forget(item.id) })
                }
                if (items.isNotEmpty()) list.addView(ui.button(t("忘记全部", "Forget all")) { forget(null) })
            }
        }
        load()
    }

    fun reader(box: LinearLayout, s: Server?, topic: String?, manual: Boolean) {
        cancelExpiry()
        token++
        currentBody?.takeUnless { it === box }?.removeAllViews()
        currentBody = box
        clearReader(box)
        if (s == null || topic == null || !narratorId.matches(topic) || !a.canRequestWeb || !sameBinding(s, a.servers[s.id])) {
            readerPane.clear()
            readRoute = null
            box.addView(ui.note(t("无法打开阅读页。请返回并重新验证当前服务器。", "Reader unavailable. Return and verify the server again."), true))
            return
        }
        val active = readRoute?.takeIf { it.server.id == s.id && it.topic == topic && readCurrent(it) }
        val route = active ?: ReadRoute(s, topic, a.generation).also { readRoute = it }
        readNote(route, t("正在检查只读权限…", "Checking read access…"))
        if (route.busy) return
        if (readerPane.pane == null || active == null) openRead(route, manual) else recheck()
    }

    private fun readCurrent(route: ReadRoute): Boolean = readRoute === route && a.canRequestWeb &&
        route.generation == a.generation && a.screen == "reader" && a.current == route.server.id && a.narrator == route.topic &&
        webBinding(route.server, a.servers[route.server.id])

    /** Keep the old, still-authorized window through ordinary app switches. Never promote a
     * callback from the previous visit, and never treat returning as a manual network read. */
    fun resumeReader(allowed: Boolean) {
        val previous = readRoute ?: return
        val box = currentBody ?: return
        if (a.screen != "reader" || !a.canRequestWeb) return
        if (previous.server.id != a.current || previous.topic != a.narrator ||
            !webBinding(previous.server, a.servers[previous.server.id])) {
            invalidate()
            return
        }
        if (allowed && previous.generation == a.generation) { recheck(); return }
        val route = ReadRoute(previous.server, previous.topic, a.generation).apply { before = previous.before }
        readRoute = route
        if (!allowed) {
            cancelExpiry()
            readerPane.clear()
            readNote(route, t("已锁定：需要重新验证授权。", "Locked. Verify access again."), true)
            return
        }
        if (readerLeaseUntil <= System.currentTimeMillis()) {
            clearReader(box)
            readNote(route, t("正在检查只读权限…", "Checking read access…"))
        } else scheduleExpiry(route, box, readerLeaseUntil)
        openRead(route, manual = false, before = route.before)
    }

    private fun openRead(route: ReadRoute, manual: Boolean, before: Long? = null) {
        if (!readCurrent(route) || route.busy) return
        route.before = before
        route.latestLocked = false
        route.busy = true
        readerPane.open(route.server.id, route.topic, manual, { readCurrent(route) }, a::restoreCurrent,
            a.core::request, display = { preview ->
                route.busy = false
                // reader.open returns the latest window. Do not replace an older anchored page with it.
                if (before != null && readerPane.pane != null) recheck() else displayRead(route, preview)
            }, readLatest = { readPage(route, null) })
    }

    // A shell redraw or timer observes the current projection, never implicitly fetches history.
    fun recheck() {
        val route = readRoute ?: return
        val pane = readerPane.pane ?: return
        if (!readCurrent(route) || route.busy) return
        route.busy = true
        a.core.request(pane.preview(route.before)) { reply ->
            if (!readCurrent(route) || readerPane.pane != pane) return@request
            route.busy = false
            displayRead(route, reply.optJSONObject("data").takeIf { reply.optBoolean("ok") })
        }
    }

    private fun clearReader(box: LinearLayout) {
        displayedWindow = null
        readerStatus = null
        readerLeaseUntil = 0L
        box.removeAllViews()
    }

    private fun scheduleExpiry(route: ReadRoute, box: LinearLayout, due: Long) {
        cancelExpiry()
        readerLeaseUntil = due
        expire = Runnable {
            if (readRoute === route && currentBody === box) {
                if (readCurrent(route)) readNote(route, t("已锁定：需要重新验证授权。", "Locked. Verify access again."), true)
                else clearReader(box) // Lease elapsed while away. Do not flash expired content on return.
            }
        }.also { timer.postDelayed(it, (due - System.currentTimeMillis()).coerceAtLeast(0L)) }
    }

    // A retained window may now belong to a newer visit. Resolve taps against the live route only.
    private fun activeReader(box: LinearLayout, original: ReadRoute) = readRoute?.takeIf {
        currentBody === box && it.topic == original.topic && webBinding(original.server, it.server) && readCurrent(it)
    }

    private fun readerActions(box: LinearLayout, route: ReadRoute) {
        ui.actionGroup(box,
            ui.button(t("刷新最新消息", "Refresh latest messages")) {
                val active = activeReader(box, route) ?: return@button
                if (readerPane.pane == null || active.latestLocked) openRead(active, manual = true) else readPage(active, null)
            },
            ui.button(t("打开在线原页", "Open original site")) { activeReader(box, route)?.let { a.open(it.server) } },
        )
    }

    private fun readNote(route: ReadRoute, marker: String, warning: Boolean = false) {
        if (!readCurrent(route)) return
        val box = currentBody ?: return
        if (displayedWindow == null && readerStatus?.text?.toString() == marker) return
        clearReader(box)
        box.addView(ui.heading(route.server.name + " / " + route.topic))
        readerStatus = ui.note(marker, warning).also(box::addView)
        readerActions(box, route)
    }

    private fun readPage(route: ReadRoute, before: Long?) {
        val pane = readerPane.pane ?: return
        if (!readCurrent(route) || route.busy) return
        route.busy = true
        if (before != route.before) {
            cancelExpiry()
            readNote(route, t("正在检查只读权限…", "Checking read access…"))
            (currentBody?.parent as? ScrollView)?.scrollTo(0, 0)
        }
        route.before = before
        a.core.request(pane.read(before)) { reply ->
            if (!readCurrent(route) || readerPane.pane != pane) return@request
            route.busy = false
            displayRead(route, reply.optJSONObject("data").takeIf { reply.optBoolean("ok") })
        }
    }

    private fun displayRead(route: ReadRoute, data: JSONObject?) {
        val box = currentBody ?: return
        cancelExpiry()
        val status = data?.opt("status") as? String
        if (route.before == null) route.latestLocked = status == "locked"
        val at = wireInteger(data?.opt("confirmedAt")) ?: 0L
        val expiresAt = if (data == null || data.isNull("expiresAt")) 0L else wireInteger(data.opt("expiresAt")) ?: -1L
        val source = data?.opt("source") as? String
        val now = System.currentTimeMillis()
        val locked = t("已锁定：需要重新验证授权。", "Locked. Verify access again.")
        val marker = when {
            status == "offline" -> t("缓存 · 离线", "Cached · offline")
            status in setOf("online", "syncing") && source == "online" && data?.opt("tracking") == "messages" && data.opt("gap") == false ->
                t("已确认 · 正文实时跟踪", "Verified · live message tracking")
            status == "syncing" && source == "online" -> t("在线授权快照 · 同步中", "Authorized online snapshot · synchronizing")
            status == "online" -> t("在线授权快照", "Authorized online snapshot")
            status == "syncing" -> t("缓存 · 同步中", "Cached · synchronizing")
            status == "lostAccess" -> t("失去访问", "Access lost")
            status == "firstSync" -> t("尚未取得授权历史", "No authorized history yet")
            status == null || status == "locked" -> locked
            else -> t("当前不可用", "Unavailable")
        }
        // Check the actual display deadline even when the next projection has identical rows.
        val due = ReaderWindow.leaseDue(status, source, at, expiresAt, now)
        if (due == 0L) {
            readNote(route, if (status in setOf("online", "offline", "syncing")) locked else marker, status != "firstSync")
            return
        }
        val window = data?.let { runCatching { ReaderWindow.parse(it) }.getOrNull() }
        if (window == null) { readNote(route, locked, true); return }
        val summary = marker + " · " + DateFormat.getDateTimeInstance().format(Date(at * 1000))
        if (displayedWindow == window && readerStatus != null) {
            scheduleExpiry(route, box, due)
            if (readerStatus?.text?.toString() != summary) readerStatus?.text = summary
            return // Preserve the exact TextViews, current scroll and text selection.
        }
        val scroll = box.parent as? ScrollView
        val y = scroll?.scrollY ?: 0
        clearReader(box)
        scheduleExpiry(route, box, due)
        displayedWindow = window
        box.addView(ui.heading(route.server.name + " / " + route.topic))
        readerStatus = ui.tag(summary).also(box::addView)
        readerActions(box, route)
        if (window.anchorLost) box.addView(ui.note(t("原阅读锚点已失效。", "The previous reading position is unavailable."), true))
        val before = route.before
        if (window.older > 0 && (before == null || window.older < before))
            box.addView(ui.button(t("查看更早消息", "Earlier messages")) {
                activeReader(box, route)?.let { readPage(it, window.older) }
            })
        if (window.rows.isEmpty()) box.addView(ui.note(t("本页没有可显示的消息。", "No messages on this page.")))
        window.rows.forEach { row ->
            val bubble = ui.messageBubble(row.role, row.time)
            row.blocks.forEach { block ->
                when (block.kind) {
                    "text" -> bubble.addView(ui.messageText(block.text))
                    "tool" -> bubble.addView(ui.tag(t("工具活动", "Tool activity")), -2, -2)
                    else -> bubble.addView(ui.tag(t("未支持的消息块", "Unsupported content block")), -2, -2)
                }
            }
            box.addView(bubble)
        }
        scroll?.post { if (readCurrent(route) && currentBody === box && displayedWindow === window) scroll.scrollTo(0, y) }
    }
}
