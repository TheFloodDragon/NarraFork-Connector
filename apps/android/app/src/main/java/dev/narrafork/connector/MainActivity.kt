package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.app.KeyguardManager
import android.app.NotificationManager
import android.content.*
import android.content.res.Configuration
import android.net.*
import android.os.*
import android.text.InputType
import android.view.*
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import android.widget.*
import java.util.Calendar
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

internal class MainActivity : Activity(), SitePane.Events {
    internal lateinit var ui: NativeUi
    internal lateinit var core: CoreClient
    internal lateinit var files: HostFiles
    internal lateinit var notifications: HostNotifications
    internal lateinit var secrets: PlatformSecrets
    internal val storage = Executors.newSingleThreadExecutor()
    internal val servers = linkedMapOf<String, Server>()
    internal val verified = mutableSetOf<Pair<String, Long>>()
    internal val ready
        get() = foreground && !locked() && !isFinishing && !isDestroyed

    internal lateinit var pages: NativePages
    internal lateinit var auth: NativeAuth
    private val panes = mutableListOf<SitePane>()
    private val labels = mutableMapOf<SitePane, TextView>()
    private val main = Handler(Looper.getMainLooper())
    private val maintenance = mutableSetOf<String>()
    private val attempted = mutableSetOf<Pair<String, Long>>()
    private var foreground = false
    private var online = false
    private var screenedOff = false
    private var blockedUntilReload = true
    private var networkIdentity: Network? = null
    private var pendingPicker: Triple<Int, Int, Intent?>? = null
    private var root: LinearLayout? = null
    private var global = JSONObject()
    private var maxPanes = 2
    private var restoreLayout = false
    private var checkingLayout = false
    private var splitPercent = 50
    internal var screen = "home"
        private set

    internal var current: String? = null
        private set

    internal var narrator: String? = null
        private set

    internal var generation = 0L
        private set

    private var lastError: String? = null
    private val sentFacts = ChangedPayloads()
    private val sentScopes = ChangedPayloads()
    private var proxyOwner = 0L
    @Volatile
    internal var networkState: HostNetworkState? = null
        private set

    internal var proxyError: String? = null
        private set

    internal val webNetworkReady
        get() = BrowserEdition.ready(proxyOwner)

    private val network by lazy { getSystemService(ConnectivityManager::class.java) }
    private val wide
        get() = resources.configuration.screenWidthDp >= 720

    private val prefs by lazy { getSharedPreferences("pane-layout-v1", MODE_PRIVATE) }
    private val ticks =
        object : Runnable {
            override fun run() {
                if (!ready) return
                facts()
                if (screen == "reader") pages.recheck()
                serviceActions()
                main.postDelayed(this, 15_000)
            }
        }
    private val deviceEvents =
        object : BroadcastReceiver() {
            override fun onReceive(c: Context, i: Intent) {
                if (i.action == Proxy.PROXY_CHANGE_ACTION) files.cancel()
                if (i.action == Intent.ACTION_SCREEN_OFF) screenedOff = true
                if (i.action == Intent.ACTION_USER_PRESENT || i.action == Intent.ACTION_SCREEN_ON)
                    screenedOff = false
                if (!ready) privacyBarrier() else if (blockedUntilReload) enter()
                facts()
            }
        }
    private val networkEvents =
        object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(n: Network) = onNetwork()

            override fun onLost(n: Network) = onNetwork()

            override fun onCapabilitiesChanged(n: Network, c: NetworkCapabilities) = onNetwork()

            private fun onNetwork() {
                main.post {
                    if (isDestroyed || isFinishing) return@post
                    val active = network.activeNetwork
                    val was = online
                    val changed = networkIdentity != active
                    networkIdentity = active
                    online = hasNetwork()
                    if (changed || was != online) {
                        if (changed && was) {
                            sentFacts.forget("device")
                            core.nativeRequest(cmd("device.update", "online" to false))
                        }
                        if (ready) {
                            protectionReset()
                            if (screen == "web") screen = "home"
                            render()
                            facts()
                            scopes()
                            if (online) reload()
                        } else facts()
                    } else facts()
                }
            }
        }

    override fun onCreate(saved: Bundle?) {
        super.onCreate(null) // never restore WebView bundles or field values from the OS
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        ui = NativeUi(this)
        core = CoreClient(this)
        proxyOwner = BrowserEdition.claim()
        secrets = PlatformSecrets(this)
        notifications = HostNotifications(this)
        files =
            HostFiles(
                this,
                { s ->
                    ready &&
                        panes.any {
                            it.fileScope == s && sameBinding(it.server, servers[s.serverId])
                        }
                },
                ::tell,
                {
                    webNetworkReady &&
                        FileRules.permitsSystemDownload(
                            networkState?.activeProxy?.mode,
                            network.defaultProxy != null,
                        )
                },
            )
        pages = NativePages(this)
        auth = NativeAuth(this)
        networkIdentity = network.activeNetwork
        online = hasNetwork()
        val f =
            IntentFilter().apply {
                addAction(Proxy.PROXY_CHANGE_ACTION)
                addAction(Intent.ACTION_SCREEN_OFF)
                addAction(Intent.ACTION_SCREEN_ON)
                addAction(Intent.ACTION_USER_PRESENT)
                addAction(Intent.ACTION_POWER_CONNECTED)
                addAction(Intent.ACTION_POWER_DISCONNECTED)
                addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED)
            }
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(deviceEvents, f, RECEIVER_NOT_EXPORTED)
        else @Suppress("DEPRECATION") registerReceiver(deviceEvents, f)
        network.registerDefaultNetworkCallback(networkEvents)
        if (Build.VERSION.SDK_INT >= 33)
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                ::back,
            )
        notifications.ensureChannel()
        BrowserEdition.sweep(this)
        configureWebNetwork()
        render()
    }

    internal fun configureWebNetwork(done: () -> Unit = {}) {
        proxyError = null
        if (ready && screen == "home") render()
        core.request(cmd("network.get")) { reply ->
            if (isDestroyed || isFinishing) return@request
            val state = runCatching {
                check(reply.optBoolean("ok"))
                HostNetworkState.parse(reply.getJSONObject("data"))
            }
                .getOrNull()
            if (state == null) {
                proxyError = "networkSettingsUnavailable"
                if (ready && screen == "home") render()
                if (screen == "network") pages.networkChanged()
                done()
                return@request
            }
            networkState = state
            BrowserEdition.configure(this, proxyOwner, state.activeProxy) { error ->
                if (isDestroyed || isFinishing) return@configure
                proxyError = error
                if (ready && screen == "home") {
                    render()
                    if (error == null) maybeRestoreLayout()
                }
                if (screen == "network") pages.networkChanged()
                done()
            }
        }
    }

    internal fun networkErrorText() =
        when (proxyError) {
            "proxyOverrideUnavailable" ->
                t(
                    "当前 WebView 不支持统一网络设置，已阻止原页加载。请更新 Android System WebView。",
                    "This WebView cannot apply the network settings. Site loading is blocked. Update Android System WebView.",
                )
            "proxyOverrideFailed" ->
                t(
                    "WebView 网络设置失败，已阻止原页加载。",
                    "WebView network settings failed. Site loading is blocked.",
                )
            "networkSettingsUnavailable" ->
                t(
                    "无法读取网络设置，已阻止原页加载。",
                    "Network settings could not be read. Site loading is blocked.",
                )
            else -> t("正在应用网络设置，完成后才能打开原页。", "Applying network settings before opening sites.")
        }

    private fun locked() =
        screenedOff ||
            getSystemService(KeyguardManager::class.java).isDeviceLocked ||
            !getSystemService(PowerManager::class.java).isInteractive

    private fun hasNetwork() =
        network
            .getNetworkCapabilities(network.activeNetwork)
            ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true

    private fun sendChanged(cache: ChangedPayloads, key: String, payload: JSONObject) {
        val value = payload.toString()
        if (cache.changed(key, value))
            core.nativeRequest(payload) { reply ->
                if (!reply.optBoolean("ok")) cache.failed(key, value)
            }
    }

    private fun facts() {
        val cal = Calendar.getInstance()
        sendChanged(
            sentFacts,
            "device",
            cmd(
                "device.update",
                "foreground" to foreground,
                "locked" to locked(),
                "eligible" to false,
                "online" to online,
                "metered" to network.isActiveNetworkMetered,
                "powerSaving" to getSystemService(PowerManager::class.java).isPowerSaveMode,
                "charging" to getSystemService(BatteryManager::class.java).isCharging,
                "notificationPermission" to
                    getSystemService(NotificationManager::class.java).areNotificationsEnabled(),
                "minuteOfDay" to (cal.get(Calendar.HOUR_OF_DAY) * 60 + cal.get(Calendar.MINUTE)),
            ),
        )
    }

    internal fun scopes() {
        sentScopes.retain(servers.keys)
        val visible = ready
        servers.values.forEach { s ->
            sendChanged(
                sentScopes,
                s.id,
                cmd(
                    "device.scope",
                    "serverId" to s.id,
                    "selected" to (s.selected && s.cleanup == null),
                    "visiblePanes" to
                        (if (visible)
                            panes.count { it.server.id == s.id && !it.publicPage } +
                                (if (current == s.id && screen in setOf("reader", "inbox", "auth"))
                                    1
                                else 0)
                        else 0),
                    "userId" to s.user,
                    "authEpoch" to s.epoch,
                    "verified" to (visible && online && s.id to s.epoch in verified),
                ),
            )
        }
    }

    override fun onResume() {
        super.onResume()
        foreground = true
        screenedOff = !getSystemService(PowerManager::class.java).isInteractive
        if (ready) enter()
        else {
            facts()
            privacyBarrier()
        }
    }

    private fun enter() {
        if (!ready) return
        blockedUntilReload = false
        main.removeCallbacks(ticks)
        facts()
        scopes()
        panes.forEach { it.pickerPause(false) }
        pendingPicker?.let { files.onActivityResult(it.first, it.second, it.third) }
        pendingPicker = null
        reload { if (ready) notifications.takePendingAction()?.let(pages::viewAction) }
        core.request(cmd("policy.get", "scope" to "global")) { r ->
            if (ready && r.optBoolean("ok")) {
                global = r.getJSONObject("data").getJSONObject("settings")
                applyAppearance()
                maybeRestoreLayout()
            }
        }
        main.postDelayed(ticks, 15_000)
    }

    override fun onStop() {
        foreground = false
        main.removeCallbacks(ticks)
        facts()
        if (files.isPicking && !locked()) {
            panes.forEach { it.pickerPause(true) }
            verified.clear()
            attempted.clear()
            auth.abort()
            scopes()
        } else privacyBarrier()
        super.onStop()
    }

    private fun protectionReset() {
        auth.abort()
        verified.clear()
        attempted.clear()
        files.cancel()
        dropPanes(false)
        pages.invalidate()
        generation++
    }

    private fun privacyBarrier() {
        blockedUntilReload = true
        protectionReset()
        if (screen != "reader") {
            screen = "home"
            current = null
            narrator = null
        }
        render()
        scopes()
    }

    override fun onDestroy() {
        foreground = false
        main.removeCallbacksAndMessages(null)
        auth.abort()
        pages.invalidate()
        dropPanes(false)
        BrowserEdition.release(proxyOwner)
        if (isFinishing && BrowserEdition.bundled) BrowserEdition.requestClose(this)
        files.close()
        facts()
        scopes()
        unregisterReceiver(deviceEvents)
        network.unregisterNetworkCallback(networkEvents)
        core.close()
        storage.shutdown()
        super.onDestroy()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (files.isPicking && !locked()) {
            if (ready) files.onActivityResult(requestCode, resultCode, data)
            else pendingPicker = Triple(requestCode, resultCode, data)
        } else files.onActivityResult(requestCode, RESULT_CANCELED, null)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (ready) notifications.takePendingAction()?.let(pages::viewAction)
    }

    override fun onSaveInstanceState(outState: Bundle) {
        /* No remote routes, file grants, form state, or private previews. */
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        if (!wide && panes.size > 1) {
            close(panes.last())
            tell(t("窄屏已关闭第二窗，站点数据保留。", "The second pane closed; site data is retained."))
        }
        render()
    }

    // API 33+ is handled by the platform OnBackInvokedDispatcher registered in onCreate.
    // The legacy callback is required on API 26–32, including Android 9's Back button.
    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("API 26–32 back dispatcher")
    override fun onBackPressed() {
        if (Build.VERSION.SDK_INT < 33) back()
    }

    private fun back() {
        val pane = panes.firstOrNull { it.web.hasFocus() } ?: panes.lastOrNull()
        if (screen == "web" && pane != null) {
            if (!pane.verifiedBack()) confirmClose(pane)
        } else if (screen == "network") navigate("settings")
        else if (screen != "home") navigate("home") else finish()
    }

    internal fun t(c: String, en: String) = ui.t(c, en)

    internal fun tell(msg: String) {
        if (ready) Toast.makeText(this, msg, Toast.LENGTH_LONG).show()
    }

    override fun notice(zh: String, en: String) = tell(t(zh, en))

    internal fun error(r: JSONObject) {
        val code =
            r.optString("error", "unavailable").takeIf { it.matches(Regex("[A-Za-z0-9_-]{1,60}")) }
                ?: "unavailable"
        tell(t("操作未完成", "Action not completed") + ": " + code)
    }

    internal fun request(q: JSONObject, done: (Any) -> Unit) {
        val stamp = generation
        core.request(q) { r ->
            if (stamp == generation && ready) {
                if (!r.optBoolean("ok")) error(r) else r.opt("data")?.let(done)
            }
        }
    }

    internal fun reload(renderAfter: Boolean = true, done: () -> Unit = {}) {
        core.request(cmd("list")) { r ->
            if (!r.optBoolean("ok")) {
                lastError = r.optString("error")
                if (ready) render()
                return@request
            }
            val values = runCatching {
                val a = r.getJSONArray("data")
                (0 until a.length())
                    .map { Server.parse(a.getJSONObject(it)) }
                    .also { entries ->
                        require(
                            entries.distinctBy { it.id }.size == entries.size &&
                                entries.distinctBy { it.profile }.size == entries.size
                        )
                    }
            }
                .getOrElse {
                    lastError = "invalidServerRecords"
                    render()
                    return@request
                }
            lastError = null
            val reading = if (screen == "reader") current?.let(servers::get) else null
            if (reading != null) {
                val replacement = values.find { it.id == reading.id }
                if (!sameBinding(reading, replacement) || reading.user != replacement?.user)
                    pages.invalidate()
            }
            servers.clear()
            values.forEach { servers[it.id] = it }
            panes
                .toList()
                .filterNot { sameBinding(it.server, servers[it.server.id]) }
                .forEach(::discard)
            verified.removeAll { (id, e) ->
                servers[id]?.let { it.epoch != e || !it.selected || it.cleanup != null } != false
            }
            if (screen == "web" && panes.isEmpty()) screen = "home"
            scopes()
            values.filter { it.cleanup != null }.forEach(::cleanup)
            if (ready) {
                if (renderAfter && screen != "web" && (screen != "reader" || pages.needsDisplay()))
                    render()
                restoreCurrent()
                done()
                maybeRestoreLayout()
            }
        }
    }

    private fun restoreCurrent() {
        val s = current?.let(servers::get) ?: return
        if (
            ready &&
                online &&
                screen in setOf("reader", "inbox", "auth") &&
                s.selected &&
                s.cleanup == null &&
                s.user != null &&
                (s.id to s.epoch) !in verified &&
                attempted.add(s.id to s.epoch)
        )
            auth.restore(s)
    }

    private fun applyAppearance() {
        fun value(k: String) = global.optJSONObject(k)?.optString("value", "system") ?: "system"
        val newLang = value("language")
        val newTheme = value("theme")
        val changed =
            newLang != ui.language ||
                newTheme != ui.theme ||
                restoreLayout !=
                    (global.optJSONObject("restoreLayout")?.optBoolean("value") == true)
        ui.language = newLang
        ui.theme = newTheme
        maxPanes = (global.optJSONObject("maxPanes")?.optInt("value", 2) ?: 2).coerceIn(1, 2)
        restoreLayout = global.optJSONObject("restoreLayout")?.optBoolean("value") == true
        if (!restoreLayout) prefs.edit().remove("layout").apply()
        if (changed || panes.size > maxPanes) {
            while (panes.size > maxPanes) discard(panes.last())
            render()
        }
    }

    internal fun policyChanged() {
        core.request(cmd("policy.get", "scope" to "global")) { r ->
            if (r.optBoolean("ok") && ready) {
                global = r.getJSONObject("data").getJSONObject("settings")
                applyAppearance()
                scopes()
            }
        }
    }

    private fun rememberLayout() {
        if (!restoreLayout) return
        val a = JSONArray()
        panes
            .filterNot { it.publicPage || it.atIdentityProvider }
            .forEach { a.put(JSONObject().put("id", it.server.id).put("epoch", it.server.epoch)) }
        prefs
            .edit()
            .putString(
                "layout",
                JSONObject()
                    .put("version", 1)
                    .put("split", splitPercent)
                    .put("panes", a)
                    .toString(),
            )
            .apply()
    }

    private fun savedLayout(): List<Server> {
        if (!restoreLayout) return emptyList()
        val saved =
            runCatching { JSONObject(prefs.getString("layout", null) ?: return emptyList()) }
                .getOrNull() ?: return emptyList()
        if (saved.optInt("version") != 1) return emptyList()
        val entries = saved.optJSONArray("panes") ?: return emptyList()
        val rows =
            (0 until entries.length().coerceAtMost(if (wide) maxPanes else 1)).mapNotNull { i ->
                val row = entries.optJSONObject(i) ?: return@mapNotNull null
                servers[row.optString("id")]?.takeIf {
                    it.epoch == row.optLong("epoch", -1) && it.selected && it.cleanup == null
                }
            }
        if (rows.isNotEmpty()) splitPercent = saved.optInt("split", 50).coerceIn(25, 75)
        return rows
    }

    private fun maybeRestoreLayout(byUser: Boolean = false) {
        if (BrowserEdition.bundled) return // A bundled runtime is opened by an explicit server action.
        if (
            checkingLayout ||
                !ready ||
                screen != "home" ||
                panes.isNotEmpty() ||
                !online ||
                !webNetworkReady
        )
            return
        val saved = savedLayout()
        if (saved.isEmpty() || (!byUser && saved.any { it.id to it.epoch !in verified })) return
        checkingLayout = true
        fun next(i: Int) {
            if (i == saved.size || !ready) {
                checkingLayout = false
                return
            }
            open(saved[i], true) { next(i + 1) }
        }
        next(0)
    }

    internal fun navigate(
        dest: String,
        id: String? = null,
        topic: String? = null,
        confirmed: Boolean = false,
    ) {
        if (!ready) return
        if (panes.isNotEmpty() && dest != "web" && !confirmed) {
            ui.confirm(
                t("离开网页？", "Leave the page?"),
                t(
                    "未提交的输入可能丢失。登录和站点数据将保留。",
                    "Unsubmitted input may be lost. Sign-in and site storage are kept.",
                ),
                t("离开", "Leave"),
            ) {
                navigate(dest, id, topic, true)
            }
            return
        }
        if (screen == "reader" && (dest != "reader" || id != current || topic != narrator))
            releaseReader()
        if (screen == "auth" && (dest != "auth" || current != id)) auth.abort()
        if (current != id || dest !in setOf("auth", "reader", "inbox"))
            current?.let { previous ->
                verified.removeIf { it.first == previous }
                attempted.removeIf { it.first == previous }
            }
        pages.invalidate()
        if (dest != "web" && panes.isNotEmpty()) dropPanes(true)
        generation++
        screen = dest
        current = id
        narrator = topic
        scopes()
        render()
        restoreCurrent()
    }

    private fun releaseReader() {
        val id = current ?: return
        val topic = narrator ?: return
        core.request(cmd("reader.release", "serverId" to id, "narratorId" to topic)) {}
    }

    internal fun render() {
        if (isDestroyed) return
        val shell = ui.column()
        shell.setBackgroundColor(ui.paper)
        ui.paintWindow()
        shell.setOnApplyWindowInsetsListener { v, ins ->
            @Suppress("DEPRECATION")
            v.setPadding(
                ins.systemWindowInsetLeft,
                ins.systemWindowInsetTop,
                ins.systemWindowInsetRight,
                ins.systemWindowInsetBottom,
            )
            ins
        }
        root = shell
        setContentView(shell)
        labels.clear()
        if (!ready || blockedUntilReload) {
            shell.addView(ui.text(t("已暂停；解锁后返回。", "Paused. Unlock to return.")))
            return
        }
        val bar = ui.row().apply { setPadding(ui.dp(8), 0, ui.dp(6), 0) }
        shell.addView(bar)
        if (screen != "home")
            bar.addView(ui.icon(android.R.drawable.ic_menu_revert, t("返回", "Back"), ::back))
        val title =
            ui.text(
                when (screen) {
                    "home" -> BrowserEdition.label
                    "web" -> t("工作区", "Workspace")
                    "settings" -> t("设置", "Settings")
                    "network" -> t("网络与代理", "Network and proxy")
                    "inbox" -> t("收件箱", "Inbox")
                    "auth" -> t("连接验证", "Verify connection")
                    else -> t("只读历史", "Read-only history")
                },
                20,
                true,
            )
        ui.stretch(title)
        bar.addView(title)
        if (screen == "home") {
            bar.addView(ui.icon(android.R.drawable.ic_input_add, t("添加服务器", "Add server"), ::add))
            bar.addView(
                ui.icon(android.R.drawable.ic_menu_preferences, t("全局设置", "Global settings")) {
                    navigate("settings")
                }
            )
        }
        if (screen == "web") {
            bar.addView(
                ui.icon(android.R.drawable.ic_menu_agenda, t("服务器列表", "Connections")) {
                    navigate("home")
                }
            )
            if (wide && panes.size < maxPanes)
                bar.addView(
                    ui.icon(android.R.drawable.ic_input_add, t("并排打开", "Open beside")) {
                        chooseServer()
                    }
                )
        }
        ui.rule(shell)
        if (screen == "web") {
            webLayout(shell)
            return
        }
        val body = ui.page(shell)
        when (screen) {
            "home" -> home(body)
            "settings" -> pages.settings(body, current?.let(servers::get))
            "network" -> pages.network(body)
            "inbox" -> pages.inbox(body, current?.let(servers::get))
            "reader" -> pages.reader(body, current?.let(servers::get), narrator)
            "auth" -> auth.page(body, current?.let(servers::get))
        }
    }

    private fun home(body: LinearLayout) {
        body.addView(ui.heading(t("服务器", "Connections")))
        if (BrowserEdition.bundled) body.addView(ui.text(t(
            "内置浏览器引擎 · 不依赖系统 WebView。每台服务器独立保存登录数据，一次打开一个网页窗口。",
            "Bundled browser engine. Independent site storage for each server; one site window at a time.",
        ), 14, false, true))
        val saved = savedLayout()
        if (saved.isNotEmpty())
            body.addView(
                ui.button(
                    t("恢复工作区：", "Restore workspace: ") + saved.joinToString(" + ") { it.name }
                ) {
                    maybeRestoreLayout(true)
                }
            )
        if (lastError != null) {
            body.addView(
                ui.text(
                    t(
                        "本机连接库不可用，未读取或更改服务器记录。",
                        "Local storage is unavailable. No server records were changed.",
                    )
                )
            )
            body.addView(ui.button(t("重试", "Retry")) { reload() })
            return
        }
        if (!BrowserEdition.available())
            body.addView(
                ui.text(
                    t(
                        "当前 WebView 不支持独立持久分区，不能打开原页。",
                        "This WebView cannot isolate persistent site storage. Original pages are disabled.",
                    )
                )
            )
        if (!webNetworkReady) {
            body.addView(ui.text(networkErrorText()))
            if (proxyError != null)
                body.addView(
                    ui.button(t("重试网络设置", "Retry network settings")) { configureWebNetwork() }
                )
        }
        if (servers.isEmpty()) {
            body.addView(ui.text(t("尚未添加服务器。", "No servers yet.")))
            body.addView(ui.button(t("添加服务器", "Add server"), ::add))
        }
        servers.values.forEach { s ->
            val row = ui.row()
            val info = ui.column()
            ui.stretch(info)
            info.addView(ui.text(s.name, 18, true))
            info.addView(ui.text(s.url, 14, false, true))
            ui.transportWarning(s.url)?.let(info::addView)
            info.addView(
                ui.text(
                    when {
                        s.cleanup != null -> t("清理待完成", "Cleanup pending")
                        !s.selected -> t("未选择", "Not selected")
                        !online -> t("已选择，离线", "Selected, offline")
                        s.id to s.epoch in verified -> t("已验证：", "Verified: ") + (s.user ?: "")
                        else -> t("已选择，身份未验证", "Selected, identity unverified")
                    },
                    14,
                )
            )
            row.addView(info)
            row.addView(
                ui.icon(android.R.drawable.ic_menu_more, t("管理 ", "Manage ") + s.name) {
                    actions(s)
                }
            )
            body.addView(row)
            body.addView(
                ui.button(
                    if (s.cleanup != null) t("继续清理", "Retry cleanup")
                    else if (s.selected) t("打开原页", "Open site") else t("连接", "Connect")
                ) {
                    if (s.cleanup != null) cleanup(s)
                    else if (s.selected) open(s)
                    else request(cmd("connect", "serverId" to s.id)) { reload() }
                }
            )
            ui.rule(body)
        }
    }

    private fun add() {
        val b = ui.column()
        b.setPadding(ui.dp(22), 0, ui.dp(22), 0)
        val url =
            ui.field(
                "https://nf.example/team/",
                "",
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI,
                2048,
            )
        val name = ui.field(t("名称（可选）", "Name (optional)"))
        b.addView(url)
        b.addView(
            ui.text(
                t(
                    "支持 HTTPS 和 HTTP。HTTP 是明文连接，账号和内容可能被网络中的其他人读取或修改。",
                    "HTTPS and HTTP are supported. HTTP sends account data and content without encryption; others on the network may read or change them.",
                ),
                14,
                false,
                true,
            )
        )
        b.addView(name)
        ui.dialog(
            AlertDialog.Builder(this)
                .setTitle(t("添加服务器", "Add server"))
                .setView(b)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(t("添加", "Add")) { _, _ ->
                    val u = url.text.toString().trim()
                    if (MountPolicy.parse(u) == null)
                        notice(
                            "请输入无账号、查询串或片段的 HTTP 或 HTTPS 挂载地址。",
                            "Enter an HTTP or HTTPS mount without credentials, query or fragment.",
                        )
                    else
                        request(
                            cmd(
                                "add",
                                "url" to u,
                                "name" to
                                    name.text.toString().trim().ifEmpty {
                                        MountPolicy.networkUri(u)?.host ?: "NF"
                                    },
                            )
                        ) {
                            reload()
                        }
                }
        )
    }

    private fun actions(s: Server) {
        if (s.cleanup != null) {
            cleanup(s)
            return
        }
        val options = linkedMapOf<String, () -> Unit>()
        if (s.selected) {
            options[t("打开原页", "Open site")] = { open(s) }
            options[t("原生身份验证", "Verify native identity")] = { navigate("auth", s.id) }
            options[t("只读历史", "Read-only history")] = {
                ui.prompt(t("打开会话历史", "Open history"), t("叙述者 ID", "Narrator ID"), max = 128) {
                    if (it.matches(Regex("[A-Za-z0-9_-]{1,128}"))) navigate("reader", s.id, it)
                }
            }
            options[t("断开连接", "Disconnect")] = {
                generation++ // Invalidate an earlier asynchronous open before revoking this server.
                BrowserEdition.requestClose(this, s.profile)
                request(cmd("disconnect", "serverId" to s.id)) {
                    if (current == s.id) auth.abort()
                    files.cancelServer(s.id)
                    panes.filter { it.server.id == s.id }.forEach(::discard)
                    verified.remove(s.id to s.epoch)
                    reload()
                }
            }
        }
        options[t("此服务器设置", "Server settings")] = { navigate("settings", s.id) }
        options[t("收件箱", "Inbox")] = { navigate("inbox", s.id) }
        options[t("重命名", "Rename")] = {
            ui.prompt(t("重命名", "Rename"), s.name, s.name) {
                request(cmd("rename", "serverId" to s.id, "name" to it)) { reload() }
            }
        }
        options[t("退出此账号", "Sign out")] = { retire(s, false) }
        options[t("移除服务器", "Remove server")] = { retire(s, true) }
        menu(s.name, options)
    }

    internal fun menu(title: String, options: Map<String, () -> Unit>) {
        ui.dialog(
            AlertDialog.Builder(this).setTitle(title).setItems(options.keys.toTypedArray()) { _, i
                ->
                options.values.elementAt(i)()
            }
        )
    }

    private fun retire(s: Server, remove: Boolean) {
        val label = if (remove) t("移除服务器", "Remove server") else t("退出此账号", "Sign out")
        ui.confirm(
            label,
            s.name +
                "\n" +
                s.url +
                "\n" +
                t(
                    "将清除此服务器的登录、站点数据和私有缓存。其他服务器不受影响。",
                    "This removes this server’s sign-in, site data and private cache. Other servers are unaffected.",
                ),
            label,
        ) {
            generation++ // A stale open must not reserve the old profile after this action.
            BrowserEdition.requestClose(this, s.profile)
            core.request(cmd(if (remove) "remove" else "logout", "serverId" to s.id)) { r ->
                if (!r.optBoolean("ok")) error(r) else reload()
            }
        }
    }

    private fun cleanup(s: Server) {
        if (s.cleanup == null || !maintenance.add(s.id)) return
        generation++
        BrowserEdition.requestClose(this, s.profile)
        verified.removeIf { it.first == s.id }
        if (current == s.id) auth.abort()
        files.cancelServer(s.id)
        panes.filter { it.server.id == s.id }.forEach(::discard)
        val retiredEpoch = (s.epoch - 1).coerceAtLeast(0)
        core.nativeRequest(cmd("device.revoke", "serverId" to s.id, "authEpoch" to s.epoch))
        // The bundled edition waits for the browser process to release its exclusive runtime lock.
        // Only a completed, scoped deletion may acknowledge the core's persisted cleanup intent.
        BrowserEdition.clear(this, s.profile) { partitionGone ->
            if (isDestroyed) return@clear
            storage.execute {
                val notificationsGone = notifications.cancelServer(s.id, retiredEpoch)
                val vaultGone = runCatching { secrets.clear(s.id, retiredEpoch) }.getOrDefault(false)
                main.post {
                    if (isDestroyed) return@post
                    if (!partitionGone || !vaultGone || !notificationsGone) {
                        maintenance.remove(s.id)
                        if (ready) notice(
                            "清理尚未完成。关闭网页后重试；旧分区不会挂载。",
                            "Cleanup is pending. Close the site and retry; its retired profile cannot open.",
                        )
                        return@post
                    }
                    core.nativeRequest(cmd("cleaned", "serverId" to s.id,
                        "authEpoch" to s.epoch, "profile" to s.profile)) { reply ->
                        maintenance.remove(s.id)
                        if (reply.optBoolean("ok")) reload() else error(reply)
                    }
                }
            }
        }
    }

    internal fun open(s: Server, beside: Boolean = false, done: () -> Unit = {}) {
        val stamp = generation
        if (!webNetworkReady) {
            tell(networkErrorText())
            done()
            return
        }
        if (!ready || !online || !sameBinding(s, servers[s.id]) || !BrowserEdition.available()) {
            notice(
                "当前不能打开原页。请检查连接和 WebView。",
                "Cannot open this site. Check the connection and WebView.",
            )
            done()
            return
        }
        core.request(cmd("open", "serverId" to s.id)) { r ->
            if (stamp != generation || !ready) {
                done()
                return@request
            }
            if (!r.optBoolean("ok")) {
                error(r)
                done()
                return@request
            }
            try {
                val now = Server.parse(r.getJSONObject("data"))
                check(sameBinding(now, servers[s.id]))
                if (BrowserEdition.bundled) {
                    val active = networkState?.activeProxy
                    if (active == null || !BrowserEdition.open(this, now, servers.values.toList(), active)) {
                        notice("内置网页尚未退出或无法启动，请稍后重试。", "The bundled site is still closing or could not start. Retry shortly.")
                    }
                    done()
                    return@request
                }
                if (screen == "reader") releaseReader()
                pages.invalidate()
                if (!beside || !wide) dropPanes(false)
                if (panes.size >= maxPanes) {
                    done()
                    return@request
                }
                val p = SitePane.new(this, now, servers.values.toList(), this, proxyOwner)
                panes += p
                generation++
                screen = "web"
                current = s.id
                narrator = null
                render()
                p.load(now.url)
                scopes()
                rememberLayout()
            } catch (_: Exception) {
                notice(
                    "独立分区或安全导航不可用，未使用默认分区。",
                    "The isolated profile could not open. The default profile was not used.",
                )
            }
            done()
        }
    }

    private fun chooseServer() {
        val selected = servers.values.filter { it.selected && it.cleanup == null }
        ui.dialog(
            AlertDialog.Builder(this).setTitle(t("并排打开", "Open beside")).setItems(
                selected.map { it.name + "\n" + it.url }.toTypedArray()
            ) { _, i ->
                open(selected[i], true)
            }
        )
    }

    private fun webLayout(shell: LinearLayout) {
        val work = ui.row()
        if (panes.size == 2) {
            val divider =
                SeekBar(this).apply {
                    max = 50
                    progress = splitPercent - 25
                    contentDescription = t("调整左右窗格宽度", "Resize left and right panes")
                    setOnSeekBarChangeListener(
                        object : SeekBar.OnSeekBarChangeListener {
                            override fun onProgressChanged(
                                b: SeekBar,
                                value: Int,
                                fromUser: Boolean,
                            ) {
                                if (!fromUser || work.childCount != 2) return
                                splitPercent = 25 + value
                                for (i in 0..1) {
                                    val child = work.getChildAt(i)
                                    child.layoutParams =
                                        LinearLayout.LayoutParams(
                                            0,
                                            -1,
                                            (if (i == 0) splitPercent else 100 - splitPercent)
                                                .toFloat(),
                                        )
                                }
                            }

                            override fun onStartTrackingTouch(b: SeekBar) {}

                            override fun onStopTrackingTouch(b: SeekBar) {
                                rememberLayout()
                            }
                        }
                    )
                }
            shell.addView(divider, -1, ui.dp(48))
        }
        shell.addView(work, LinearLayout.LayoutParams(-1, 0, 1f))
        panes.forEachIndexed { index, p ->
            val box = ui.column()
            val weight = if (index == 0) splitPercent else 100 - splitPercent
            work.addView(box, LinearLayout.LayoutParams(0, -1, weight.toFloat()))
            val bar = ui.row()
            box.addView(bar)
            val label = ui.text(p.server.name, 15, true)
            labels[p] = label
            ui.stretch(label)
            bar.addView(label)
            bar.addView(
                ui.icon(android.R.drawable.ic_menu_more, t("网页操作", "Page actions")) { paneMenu(p) }
            )
            bar.addView(
                ui.icon(android.R.drawable.ic_menu_close_clear_cancel, t("关闭窗格", "Close pane")) {
                    confirmClose(p)
                }
            )
            ui.rule(box)
            (p.web.parent as? ViewGroup)?.removeView(p.web)
            box.addView(p.web, LinearLayout.LayoutParams(-1, 0, 1f))
            changed(p)
        }
    }

    private fun paneMenu(p: SitePane) {
        val options = linkedMapOf<String, () -> Unit>()
        options[t("后退", "Back")] = {
            p.verifiedBack()
            Unit
        }
        options[t("刷新原页", "Reload site")] = { p.web.reload() }
        if (!p.publicPage)
            options[t("保存公开文件", "Save public file")] = {
                ui.prompt(t("保存公开文件", "Save public file"), p.server.url, max = 2048) {
                    val scope = p.fileScope
                    if (scope != null && p.ownsPublicGet(it))
                        files.saveGet(p.web, scope, it, ownerProven = true, repeatable = true)
                    else notice("文件不属于此服务器的挂载。", "File outside this server mount.")
                }
            }
        menu(p.server.name, options)
    }

    private fun discard(p: SitePane) {
        files.invalidateView(p.web)
        panes.remove(p)
        labels.remove(p)
        p.destroy()
    }

    private fun dropPanes(remember: Boolean) {
        panes.toList().forEach(::discard)
        if (remember) rememberLayout()
    }

    private fun confirmClose(p: SitePane) {
        ui.confirm(
            t("关闭窗格？", "Close pane?"),
            t(
                "未提交的输入可能丢失。关闭不会退出此账号。",
                "Unsubmitted input may be lost. Closing does not sign you out.",
            ),
            t("关闭", "Close"),
        ) {
            close(p)
        }
    }

    override fun close(pane: SitePane) {
        if (!panes.contains(pane)) return
        discard(pane)
        rememberLayout()
        if (panes.isEmpty()) {
            screen = "home"
            current = null
        }
        generation++
        scopes()
        render()
    }

    override fun changed(pane: SitePane) {
        if (!pane.committed) files.invalidateView(pane.web)
        labels[pane]?.text =
            pane.server.name +
                "\n" +
                when {
                    pane.publicPage -> t("公开页，临时分区", "Public page, temporary profile")
                    pane.atIdentityProvider -> t("外部身份提供者", "External identity provider")
                    else -> t("原页身份未验证", "Site identity unverified")
                }
    }

    override fun popup(parent: SitePane, result: Message): Boolean {
        if (!ready || !webNetworkReady || !wide || panes.size >= maxPanes || parent !in panes)
            return false
        val tx = result.obj as? WebView.WebViewTransport ?: return false
        return runCatching {
                val p = SitePane.new(this, parent.server, servers.values.toList(), this, proxyOwner)
                panes += p
                render()
                tx.webView = p.web
                result.sendToTarget()
                scopes()
                true
            }
            .getOrDefault(false)
    }

    override fun share(parent: SitePane, url: String) {
        if (!ready || parent !in panes) return
        ui.confirm(
            t("打开公开分享？", "Open public share?"),
            t(
                "分享页将使用独立临时分区，不带当前身份。",
                "The share opens in a temporary profile without your identity.",
            ),
            t("打开", "Open"),
        ) {
            if (parent !in panes || !ready || !webNetworkReady) return@confirm
            runCatching {
                val p =
                    SitePane.new(
                        this,
                        parent.server,
                        servers.values.toList(),
                        this,
                        proxyOwner,
                        true,
                    )
                if (!wide || panes.size >= maxPanes) discard(parent)
                panes += p
                render()
                p.load(url)
                scopes()
            }
                .onFailure { notice("无法建立临时分区。", "Temporary profile unavailable.") }
        }
    }

    override fun external(parent: SitePane, url: String) {
        val uri = MountPolicy.secureUri(url) ?: return
        ui.confirm(
            t("转到外部身份提供者？", "Continue to external sign-in?"),
            "https://${uri.rawAuthority}\n" +
                t(
                    "仅在你认识这个域名时继续。此页不能访问连接器。",
                    "Continue only if you recognize this domain. This page has no connector access.",
                ),
            t("继续", "Continue"),
        ) {
            if (ready && parent in panes) parent.allowIdpOnce(url)
        }
    }

    override fun choose(
        pane: SitePane,
        params: WebChromeClient.FileChooserParams,
        reply: ValueCallback<Array<Uri>>,
    ): Boolean = files.chooseUpload(pane.web, pane.fileScope, params, reply, ownerProven = false)

    override fun download(url: String?) = files.unsupportedWebDownload(url)

    private fun serviceActions() {
        if (!ready || !online) return
        servers.values
            .filter { it.selected && it.cleanup == null && (it.id to it.epoch) in verified }
            .forEach { s ->
                core.nativeRequest(
                    cmd("service.actions", "serverId" to s.id, "authEpoch" to s.epoch)
                ) { reply ->
                    val data = reply.optJSONObject("data") ?: return@nativeRequest
                    if (!ready || !sameBinding(s, servers[s.id]) || (s.id to s.epoch) !in verified)
                        return@nativeRequest
                    val withdrawn = data.optJSONArray("withdrawnActionIds") ?: JSONArray()
                    val post = data.optJSONArray("notifications") ?: JSONArray()
                    storage.execute {
                        for (i in 0 until withdrawn.length()) withdrawn
                            .optString(i)
                            .takeIf(opaqueId::matches)
                            ?.let(notifications::cancel)
                        for (i in 0 until post.length()) {
                            val item = post.optJSONObject(i) ?: continue
                            val actionId = item.optString("actionId")
                            if (opaqueId.matches(actionId))
                                notifications.post(
                                    s.id,
                                    actionId,
                                    item.optBoolean("sound", false),
                                    s.epoch,
                                )
                        }
                    }
                }
            }
    }
}
