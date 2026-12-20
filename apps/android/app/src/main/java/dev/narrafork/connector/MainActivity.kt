package dev.narrafork.connector

import android.app.Activity
import android.app.KeyguardManager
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
    private val panes = mutableListOf<SitePane>() // presented ordinary panes only; never hidden preloads
    private val pageTasks = WebPageTasks(this)
    private val preloadPreference = WebPreloadPreference()
    private var restorePass = 0L
    private var preloadPolicyPass = -1L
    private var restoring = false
    private var launcherReturn = false
    private var pickerShield = false
    private var pageDialog: android.app.Dialog? = null
    private var configuredProxy: HostProxy? = null
    private var configuring = false
    private val configuredCallbacks = mutableListOf<() -> Unit>()
    private var rememberedWeb = mutableSetOf<Pair<String, Long>>()
    private companion object { val startup = WebStartupGate() }
    internal val canRequestWeb get() = ready && !blockedUntilReload
    internal val canPresentWeb get() = canRequestWeb && !restoring && !configuring && hasWindowFocus()
    internal val checkingWebNetwork get() = configuring
    internal val ordinaryWebForeground get() = canRequestWeb && !restoring && !configuring && !pickerShield &&
        webNetworkReady && webTransportUsable()
    internal fun webTransportUsable() = !isDestroyed && !isFinishing && !locked() && online &&
        network.activeNetwork == networkIdentity && hasNetwork()
    private val labels = mutableMapOf<SitePane, TextView>()
    private val tabButtons = mutableMapOf<String, Button>()
    private val tabProgressBars = mutableMapOf<String, ProgressBar>()
    private var tabCountButton: Button? = null
    private var activeTabId: String? = null
    internal val selectedTabId get() = activeTabId
    private val visiblePaneLimit get() = if (wide) minOf(maxPanes, PageRegistry.MAX_VISIBLE_TABLET) else PageRegistry.MAX_VISIBLE_MOBILE
    private val main = Handler(Looper.getMainLooper())
    private val preloadPump = Runnable { maybeAutomaticPreload() }
    private val maintenance = mutableSetOf<String>()
    private val attempted = mutableSetOf<Pair<String, Long>>()
    @Volatile private var foreground = false
    @Volatile private var online = false
    @Volatile private var screenedOff = false
    private var blockedUntilReload = true
    @Volatile private var networkIdentity: Network? = null
    private var pendingPicker: Triple<Int, Int, Intent?>? = null
    private var root: LinearLayout? = null
    private var global = JSONObject()
    private val noticeInFlight = mutableSetOf<String>()
    private val noticeSyncAt = mutableMapOf<String, Long>()
    internal val systemNotificationsEnabled get() = NotificationPolicy.enabled(global, "systemNotifications")
    internal val webBackgroundMode get() = WebBackgroundMode.parse(global.optJSONObject("backgroundWebRendering")?.opt("value"))
    private var maxPanes = 2
    private var restoreLayout = false
    private var checkingLayout = false
    private var autoLayoutBlocked = false
    private var paneLayoutDirty = false
    private var splitPercent = 50
    internal var screen = "home"
        private set

    internal var current: String? = null
        private set

    internal var narrator: String? = null
        private set

    private var settingsCategoryKey: String? = null
    private data class SettingsRoute(val screen: String, val serverId: String?, val category: String?)
    private var settingsDuringRecreation: SettingsRoute? = null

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
        get() = configuredProxy != null && configuredProxy == networkState?.activeProxy && proxyError == null && BrowserEdition.ready(proxyOwner)

    private val network by lazy { getSystemService(ConnectivityManager::class.java) }
    private val wide
        get() = resources.configuration.screenWidthDp >= 720
    internal val settingsCapabilities
        get() = SettingsCapabilities.android(bundledBrowser = BrowserEdition.bundled, wideLayout = wide)

    private val prefs by lazy { getSharedPreferences("pane-layout-v1", MODE_PRIVATE) }
    private val ticks =
        object : Runnable {
            override fun run() {
                if (!ready) return
                facts()
                if (screen == "reader") pages.recheck()
                // list is read-only: keep identity labels current without probing or signing in.
                reload(renderAfter = screen == "home") { serviceActions() }
                main.postDelayed(this, 15_000)
            }
        }
    private val deviceEvents =
        object : BroadcastReceiver() {
            override fun onReceive(c: Context, i: Intent) {
                if (i.action == Intent.ACTION_SCREEN_OFF) screenedOff = true
                if (i.action == Intent.ACTION_USER_PRESENT || i.action == Intent.ACTION_SCREEN_ON) screenedOff = false
                if (locked()) privacyBarrier()
                else if (i.action == Proxy.PROXY_CHANGE_ACTION) {
                    // Ignore only the initial sticky OS proxy announcement (not a route change).
                    if (!isInitialStickyBroadcast) {
                        protectionReset(); if (screen == "web") screen = "home"
                        if (ready) enter() else render()
                    }
                } else if (ready && blockedUntilReload && !restoring) enter()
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
                        protectionReset() // A lost/replaced network revokes work even behind Home.
                        if (screen == "web") screen = "home"
                        facts(); scopes()
                        if (ready) enter() else render()
                    } else facts()
                }
            }
        }

    override fun onCreate(saved: Bundle?) {
        super.onCreate(null) // never restore WebView bundles or field values from the OS
        startup.onCreate(isLauncher(intent) && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0,
            savedState = saved != null, retained = lastNonConfigurationInstance != null)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        (lastNonConfigurationInstance as? SettingsRoute)?.let {
            screen = it.screen
            current = it.serverId
            settingsCategoryKey = it.category
        }
        ui = NativeUi(this)
        core = CoreClient(this)
        proxyOwner = BrowserEdition.claim()
        secrets = PlatformSecrets(this)
        notifications = HostNotifications(this)
        files =
            HostFiles(
                this,
                { s ->
                    canRequestWeb &&
                        panes.any {
                            interactive(it) && it.fileScope == s && webBinding(it.server, servers[s.serverId])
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
        configuredCallbacks += done
        if (configuring) return
        configuring = true
        if (configuredProxy == null) proxyError = null
        fun finish(error: String?) {
            configuring = false
            proxyError = error
            if (error != null) { configuredProxy = null; revokeWeb() }
            val waiting = configuredCallbacks.toList(); configuredCallbacks.clear()
            waiting.forEach { it() }
            pageTasks.advance()
            if (canRequestWeb && screen == "home") { render(); maybeRestoreLayout() }
            maybeAutomaticPreload()
            if (canRequestWeb && screen == "network") pages.networkChanged()
        }
        core.request(cmd("network.get")) { reply ->
            if (isDestroyed || isFinishing) return@request
            val state = runCatching {
                check(reply.optBoolean("ok"))
                HostNetworkState.parse(reply.getJSONObject("data"))
            }
                .getOrNull()
            if (state == null) { networkState = null; finish("networkSettingsUnavailable"); return@request }
            if (configuredProxy != null && configuredProxy != state.activeProxy) revokeWeb()
            networkState = state
            if (configuredProxy == state.activeProxy && BrowserEdition.ready(proxyOwner)) {
                finish(null); return@request // do not interrupt a live, unchanged process-wide override
            }
            configuredProxy = null
            BrowserEdition.configure(this, proxyOwner, state.activeProxy) { error ->
                if (isDestroyed || isFinishing) return@configure
                configuredProxy = state.activeProxy.takeIf { error == null }
                finish(error)
            }
        }
    }

    internal fun networkErrorText() =
        when (proxyError) {
            "browserProxyCredentialsUnsupported" ->
                t(
                    "此网页引擎不支持需要账号密码的代理，无法加载原页。",
                    "This browser engine cannot load sites through a proxy that requires credentials.",
                )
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
            getSystemService(KeyguardManager::class.java).let { it.isDeviceLocked || it.isKeyguardLocked } ||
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
        notifications.setPostingAllowed(ready && online && systemNotificationsEnabled)
        if (locked() || !online || !notifications.permissionGranted()) notifications.withdrawAll()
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
                "notificationPermission" to notifications.permissionGranted(),
                "minuteOfDay" to (cal.get(Calendar.HOUR_OF_DAY) * 60 + cal.get(Calendar.MINUTE)),
            ),
        )
    }

    internal fun scopes() {
        sentScopes.retain(servers.keys)
        val visible = canRequestWeb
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
                            panes.count { screen == "web" && it.server.id == s.id && !it.publicPage } +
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
        pageTasks.enterRenderingVisit()
        screenedOff = !getSystemService(PowerManager::class.java).isInteractive
        if (ready) enter()
        else {
            facts()
            privacyBarrier()
        }
    }

    private fun enter() {
        if (!ready) return
        val pass = ++restorePass
        blockedUntilReload = true
        restoring = true
        main.removeCallbacks(ticks)
        facts(); scopes(); render()
        // Keep the old document detached until both native snapshots have returned in this visit.
        reload(renderAfter = false) {
            if (!ready || restorePass != pass) return@reload
            // The native connection list can accept a visible gesture before the provider finishes.
            // Never reveal a retained page (or consume a requested presentation) at this point.
            if (screen == "home" && panes.isEmpty()) { blockedUntilReload = false; render() }
            configureWebNetwork {
                if (!ready || restorePass != pass) return@configureWebNetwork
                if (!webTransportUsable() || !webNetworkReady) revokeWeb()
                pageTasks.reconcile()
                if (pickerShield) {
                    allOrdinaryPanes().forEach { it.pickerPause(false) }
                    pickerShield = false
                }
                restoring = false
                blockedUntilReload = false
                scopes()
                render() // reattaches the validated views before returning any file grant
                pendingPicker?.let { files.onActivityResult(it.first, it.second, it.third) }
                pendingPicker = null
                restoreCurrent()
                val decision = notifications.takePendingDecision()
                val notification = notifications.takePendingAction()
                pageTasks.managerReturned(launcherReturn && notification == null && decision == null)
                launcherReturn = false
                if (decision != null || notification != null) {
                    startup.cancel(); preloadPreference.clearPending()
                    pageTasks.cancelPendingWindows()
                    if (decision != null) decideNotice(decision) else pages.viewAction(notification!!)
                }
                serviceActions()
                pageTasks.advance(); maybeRestoreLayout(); maybeAutomaticPreload()
            }
        }
        core.request(cmd("policy.get", "scope" to "global")) { r ->
            if (ready && restorePass == pass && r.optBoolean("ok")) applyGlobal(r.getJSONObject("data").getJSONObject("settings"))
        }
        main.postDelayed(ticks, 15_000)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus && canRequestWeb) {
            pageTasks.advance(); refreshWebRendering()
            if (!restoring) maybeAutomaticPreload()
        }
    }

    override fun onPause() {
        if (screen == "web") panes.firstOrNull { it.web.hasFocus() }?.let(::noteViewedPane)
        startup.cancel()
        // Drop native foreground rights before onStop (including multi-window and picker transitions).
        settingsDuringRecreation = if (ready && !blockedUntilReload && screen in setOf("settings", "settingsCategory", "network"))
            SettingsRoute(screen, current, settingsCategoryKey) else null
        foreground = false
        blockedUntilReload = true
        restorePass++; restoring = false
        main.removeCallbacks(ticks)
        facts()
        if (locked() || !webTransportUsable()) privacyBarrier() else {
            pickerShield = files.isPicking
            pageDialog?.dismiss(); pageDialog = null
            allOrdinaryPanes().forEach { it.setPresented(false) }
            pageTasks.hide()
            panes.toList().filter { !it.canKeepInBackground || !pageTasks.contains(it) && !pickerShield }.forEach(::discard)
            if (pickerShield) allOrdinaryPanes().forEach { it.pickerPause(true) } else files.cancel()
            auth.abort(); verified.clear(); attempted.clear(); pages.invalidate(); generation++
            render(); scopes()
        }
        super.onPause()
    }

    override fun onStop() {
        if (!isChangingConfigurations) settingsDuringRecreation = null
        if (locked() || !webTransportUsable()) privacyBarrier()
        super.onStop()
    }

    private fun allOrdinaryPanes() = (panes + pageTasks.allPanes()).distinct()

    internal fun refreshWebRendering() {
        if (isDestroyed) return
        val canRender = ordinaryWebForeground
        val visible = if (canRender && screen == "web") panes.toSet() else emptySet()
        pageTasks.updateRendering(webBackgroundMode, canRender, canRender && hasWindowFocus(), visible, pickerShield)
    }

    internal fun closeFromWebTaskNotification() {
        revokeWeb()
        if (!isDestroyed && !isFinishing) { render(); scopes() }
    }

    private fun revokeWeb() {
        preloadPreference.clearPending()
        startup.cancel()
        checkingLayout = false
        launcherReturn = false
        pageDialog?.dismiss(); pageDialog = null
        pageTasks.revokeAll()
        dropPanes(false)
        files.cancel(); pendingPicker = null; pickerShield = false
        if (screen == "web") { screen = "home"; current = null }
    }

    private fun protectionReset() {
        notifications.setPostingAllowed(false)
        notifications.withdrawAll()
        startup.cancel()
        restorePass++; restoring = false; blockedUntilReload = true
        auth.abort()
        verified.clear()
        attempted.clear()
        revokeWeb()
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
            settingsCategoryKey = null
        }
        render()
        scopes()
    }

    override fun onDestroy() {
        foreground = false
        main.removeCallbacksAndMessages(null)
        auth.abort()
        pages.invalidate()
        revokeWeb()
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

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (permissions.contains(android.Manifest.permission.POST_NOTIFICATIONS)) {
            facts()
            if (ready) { serviceActions(); render() }
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (files.isPicking && !locked()) {
            if (canRequestWeb) files.onActivityResult(requestCode, resultCode, data)
            else pendingPicker = Triple(requestCode, resultCode, data)
        } else files.onActivityResult(requestCode, RESULT_CANCELED, null)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        startup.cancel()
        launcherReturn = isLauncher(intent)
        // A notification hop can use the same launcher Intent: the private handoff always wins.
        if (canRequestWeb) {
            val decision = notifications.takePendingDecision()
            val notification = notifications.takePendingAction()
            pageTasks.managerReturned(launcherReturn && notification == null && decision == null)
            launcherReturn = false
            if (decision != null || notification != null) {
                preloadPreference.clearPending()
                pageTasks.cancelPendingWindows()
                if (decision != null) decideNotice(decision) else pages.viewAction(notification!!)
            }
            pageTasks.advance()
        }
    }

    private fun isLauncher(i: Intent?) = i?.action == Intent.ACTION_MAIN && i.hasCategory(Intent.CATEGORY_LAUNCHER) && i.data == null

    override fun onSaveInstanceState(outState: Bundle) {
        /* No remote routes, file grants, form state, or private previews. */
    }

    override fun onRetainNonConfigurationInstance(): Any? = settingsDuringRecreation

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        while (panes.size > visiblePaneLimit) {
            panes.removeAt(panes.lastIndex).setPresented(false)
        }
        panes.lastOrNull()?.let { active ->
            activeTabId = pageTasks.tabId(active) ?: activeTabId
            current = active.server.id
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
        val pane = panes.firstOrNull { pageTasks.tabId(it) == activeTabId }
            ?: panes.firstOrNull { it.web.hasFocus() } ?: panes.lastOrNull()
        if (screen == "web" && pane != null) {
            if (!pane.verifiedBack()) confirmClose(pane)
        } else if (screen == "settingsCategory") navigate("settings", current)
        else if (screen == "network") navigate("settingsCategory", null, SettingsGroup.CONNECTION.key)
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
        fun unavailable(code: String) {
            notifications.setPostingAllowed(false)
            notifications.withdrawAll()
            lastError = code
            revokeWeb()
            if (restoring && ready) {
                restorePass++; restoring = false; blockedUntilReload = false
                screen = "home"; current = null; narrator = null
            }
            if (ready) render()
            scopes()
        }
        core.request(cmd("list")) { r ->
            if (!r.optBoolean("ok")) {
                unavailable(r.optString("error"))
                return@request
            }
            val values = runCatching {
                val a = r.getJSONArray("data")
                (0 until a.length())
                    .map { Server.parse(a.getJSONObject(it), loginSnapshot = true) }
                    .also { entries ->
                        require(
                            entries.distinctBy { it.id }.size == entries.size &&
                                entries.distinctBy { it.profile }.size == entries.size
                        )
                    }
            }
                .getOrElse {
                    unavailable("invalidServerRecords")
                    return@request
                }
            lastError = null
            val settingsChanged = current?.let { id ->
                (screen == "settings" || screen == "settingsCategory") &&
                    servers[id] != values.firstOrNull { it.id == id }
            } == true
            if (settingsChanged) pages.invalidate()
            val reading = if (screen == "reader") current?.let(servers::get) else null
            if (reading != null) {
                val replacement = values.find { it.id == reading.id }
                if (!sameBinding(reading, replacement) || reading.user != replacement?.user)
                    pages.invalidate()
            }
            servers.values.filter { old ->
                val next = values.firstOrNull { it.id == old.id }
                next == null || !sameBinding(old, next) || next.profile != old.profile || next.url != old.url || next.user != old.user || next.loginState != "verified"
            }.forEach { old ->
                notifications.withdrawServer(old.id)
                noticeSyncAt.remove(old.id)
            }
            val oldMounts = servers.mapValues { it.value.url }
            servers.values.filter { old -> !webBinding(old, values.firstOrNull { it.id == old.id }) }
                .forEach { preloadPreference.forget(it.id); rememberedWeb.remove(it.id to it.epoch) }
            servers.clear()
            values.forEach { servers[it.id] = it }
            val mountsChanged = oldMounts != servers.mapValues { it.value.url }
            pageTasks.reconcile()
            panes
                .toList()
                .filter { mountsChanged || !webBinding(it.server, servers[it.server.id]) }
                .forEach(::discard)
            verified.removeAll { (id, e) ->
                servers[id]?.let { it.epoch != e || !it.selected || it.cleanup != null } != false
            }
            if (screen == "web" && panes.isEmpty()) screen = "home"
            scopes()
            values.filter { it.cleanup != null }.forEach(::cleanup)
            if (ready) {
                if (settingsChanged || (renderAfter && screen != "web" && (screen != "reader" || pages.needsDisplay())))
                    render()
                if (canRequestWeb) restoreCurrent()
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
        val newReduceMotion = global.optJSONObject("reduceMotion")?.optBoolean("value") == true
        val changed =
            newLang != ui.language ||
                newTheme != ui.theme ||
                newReduceMotion != ui.reduceMotion ||
                restoreLayout !=
                    (global.optJSONObject("restoreLayout")?.optBoolean("value") == true)
        ui.language = newLang
        ui.theme = newTheme
        ui.reduceMotion = newReduceMotion
        maxPanes = (global.optJSONObject("maxPanes")?.optInt("value", 2) ?: 2).coerceIn(1, 2)
        restoreLayout = global.optJSONObject("restoreLayout")?.optBoolean("value") == true
        if (!restoreLayout) prefs.edit().remove("layout").apply()
        if (changed || panes.size > visiblePaneLimit) {
            while (panes.size > visiblePaneLimit) {
                panes.removeAt(panes.lastIndex).setPresented(false)
            }
            if (activeTabId == null || pageTasks.tab(activeTabId!!) == null)
                activeTabId = panes.lastOrNull()?.let(pageTasks::tabId)
            render()
        }
    }

    private fun applyGlobal(settings: JSONObject, enablePreload: Boolean = false) {
        global = settings
        notifications.setEnabled(systemNotificationsEnabled)
        notifications.setPostingAllowed(ready && online && systemNotificationsEnabled)
        serviceActions()
        preloadPolicyPass = restorePass
        preloadPreference.update(global.optJSONObject("preloadWebPage")?.opt("value") == true, enablePreload, unopenedServers())
        refreshWebRendering()
        if (!preloadPreference.enabled) pageTasks.cancelAutomaticPreloads()
        applyAppearance()
        maybeRestoreLayout()
        maybeAutomaticPreload()
    }

    internal val policyGeneration get() = restorePass

    internal fun policyChanged(enablePreload: Boolean = false, expectedGeneration: Long = restorePass) {
        if (expectedGeneration != restorePass) return
        val pass = expectedGeneration
        core.request(cmd("policy.get", "scope" to "global")) { r ->
            if (r.optBoolean("ok") && ready && restorePass == pass) {
                applyGlobal(r.getJSONObject("data").getJSONObject("settings"), enablePreload)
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
                !canRequestWeb || !byUser && autoLayoutBlocked ||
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
            if (!checkingLayout || i == saved.size || !canRequestWeb) {
                checkingLayout = false
                return
            }
            if (byUser) open(saved[i], true) { next(i + 1) }
            else pageTasks.start(saved[i], present = true, beside = true, existingOnly = true) { next(i + 1) }
        }
        next(0)
    }

    internal fun navigate(
        dest: String,
        id: String? = null,
        topic: String? = null,
        confirmed: Boolean = false,
        readerIntent: Server? = null,
    ) {
        if (!canRequestWeb || (dest == "settingsCategory" && topic.isNullOrBlank())) return
        if (readerIntent != null && (dest != "reader" || readerIntent.id != id ||
                !sameBinding(readerIntent, servers[id]) || readerIntent.user != servers[id]?.user)) return
        if (restoring && dest in setOf("auth", "reader", "inbox", "web")) {
            notice("正在核对连接，请稍后重试。", "Checking the connection. Retry shortly."); return
        }
        if (dest != "web" && !confirmed && panes.any { !it.canKeepInBackground || !pageTasks.contains(it) }) {
            ui.confirm(
                t("离开网页？", "Leave the page?"),
                t(
                    "未提交的输入可能丢失。登录和站点数据将保留。",
                    "Unsubmitted input may be lost. Sign-in and site storage are kept.",
                ),
                t("离开", "Leave"),
            ) {
                navigate(dest, id, topic, true, readerIntent)
            }
            return
        }
        if (screen == "auth" && (dest != "auth" || current != id)) auth.abort()
        if (current != id || dest !in setOf("auth", "reader", "inbox"))
            current?.let { previous ->
                verified.removeIf { it.first == previous }
                attempted.removeIf { it.first == previous }
            }
        pages.invalidate()
        if (dest != "web") {
            pageTasks.cancelPendingWindows()
            if (panes.isNotEmpty()) {
                rememberLayout()
                panes.toList().filter { !it.canKeepInBackground || !pageTasks.contains(it) }.forEach(::discard)
                panes.forEach { it.setPresented(false) }
                panes.clear()
            }
        }
        generation++
        screen = dest
        current = id
        narrator = if (dest == "reader") topic else null
        settingsCategoryKey = if (dest == "settingsCategory") topic else null
        scopes()
        render(manualReader = readerIntent != null)
        restoreCurrent()
    }

    internal fun openSettingsCategory(key: String) {
        if (screen != "settings" && screen != "settingsCategory") return
        navigate("settingsCategory", current, key)
    }

    internal fun openReader(server: Server, topic: String) {
        if (narratorId.matches(topic)) navigate("reader", server.id, topic, readerIntent = server)
    }

    internal fun render(manualReader: Boolean = false) {
        if (isDestroyed) return
        refreshWebRendering()
        paneLayoutDirty = false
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
        tabButtons.clear(); tabProgressBars.clear(); tabCountButton = null
        if (!ready || blockedUntilReload) {
            ui.page(shell).addView(ui.note(if (ready) t("正在核对连接…", "Checking connection…")
                else t("网页已隐藏。", "Site hidden.")))
            return
        }
        val bar = ui.toolbar()
        shell.addView(bar)
        if (screen == "home") {
            val mark = ImageView(this).apply {
                setImageResource(applicationInfo.icon)
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }
            bar.addView(mark, LinearLayout.LayoutParams(ui.dp(32), ui.dp(32)).apply {
                marginStart = ui.dp(4)
                marginEnd = ui.dp(10)
            })
        } else {
            bar.addView(ui.icon(android.R.drawable.ic_menu_revert, t("返回", "Back"), ::back))
        }
        val activePane = panes.firstOrNull { pageTasks.tabId(it) == activeTabId } ?: panes.lastOrNull()
        val titleText = when (screen) {
            "home" -> BrowserEdition.label
            "web" -> activePane?.server?.name ?: pageTasks.tabs().firstOrNull { it.id == activeTabId }?.serverName
                ?: t("工作区", "Workspace")
            "settings", "settingsCategory" -> t("设置", "Settings")
            "network" -> t("网络与代理", "Network and proxy")
            "inbox" -> t("收件箱", "Inbox")
            "auth" -> t("连接验证", "Verify connection")
            else -> t("只读历史", "Read-only history")
        }
        val title = ui.text(titleText, if (screen == "web") 16 else 20, true).apply {
            maxLines = 1
            ellipsize = android.text.TextUtils.TruncateAt.END
        }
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
            bar.addView(ui.icon(android.R.drawable.ic_menu_agenda, t("服务器与来源", "Servers and sources")) {
                navigate("home")
            })
            tabCountButton = (ui.button("0") { showTabOverview() } as Button).apply {
                layoutParams = LinearLayout.LayoutParams(ui.dp(48), ui.dp(48))
                minimumWidth = ui.dp(48); minimumHeight = ui.dp(48)
                setPadding(0, 0, 0, 0); setTextSize(14f)
                contentDescription = t("打开标签总览", "Open tab overview")
            }
            bar.addView(tabCountButton)
            bar.addView(ui.icon(android.R.drawable.ic_menu_more, t("网页操作", "Page actions")) {
                activePane?.let(::paneMenu) ?: showTabOverview()
            })
            if (wide && panes.size < visiblePaneLimit)
                bar.addView(ui.icon(android.R.drawable.ic_input_add, t("并排打开新标签", "Open a new tab beside")) {
                    chooseServer(newTab = true, beside = true)
                })
        }
        ui.rule(shell)
        if (screen == "web") {
            webLayout(shell)
            refreshTabChrome()
            return
        }
        val body = ui.page(shell)
        when (screen) {
            "home" -> home(body)
            "settings", "settingsCategory" -> {
                val id = current
                val server = id?.let(servers::get)
                if (id != null && server == null) {
                    pages.invalidate()
                    body.addView(ui.note(t(
                        "这台服务器已不在清单中，无法显示它的设置。",
                        "This server is no longer listed. Its settings are unavailable.",
                    ), warning = true))
                    body.addView(ui.button(t("返回服务器列表", "Back to connections")) { navigate("home") })
                } else {
                    pages.settings(body, server, if (screen == "settingsCategory") settingsCategoryKey else null)
                }
            }
            "network" -> pages.network(body)
            "inbox" -> pages.inbox(body, current?.let(servers::get))
            "reader" -> pages.reader(body, current?.let(servers::get), narrator, manualReader)
            "auth" -> auth.page(body, current?.let(servers::get))
        }
    }

    private fun home(body: LinearLayout) {
        val header = ui.row()
        header.addView(ui.heading(t("服务器", "Connections")).also(ui::stretch))
        if (lastError == null && servers.isNotEmpty())
            header.addView(ui.text(t("共 ${servers.size} 台", "${servers.size} saved"), 14, false, true))
        body.addView(header)
        ui.gap(body, 8)
        if (lastError != null) {
            body.addView(ui.note(t(
                "本机连接库不可用，未读取或更改服务器记录。",
                "Local storage is unavailable. No server records were changed.",
            ), warning = true))
            body.addView(ui.button(t("重试", "Retry")) { reload() }, -2, -2)
            return
        }
        if (servers.isEmpty()) {
            body.addView(ui.text(t("尚未添加服务器。", "No servers yet."), 17))
            ui.gap(body, 8)
            body.addView(ui.primary(t("添加服务器", "Add server"), ::add), -2, -2)
            ui.gap(body, 16)
        }
        if (!BrowserEdition.available()) {
            body.addView(ui.note(t(
                "当前 WebView 不支持独立持久分区，不能打开原页。",
                "This WebView cannot isolate persistent site storage. Original pages are disabled.",
            ), warning = true))
            ui.gap(body, 8)
        }
        if (!webNetworkReady) {
            body.addView(ui.note(networkErrorText(), warning = proxyError != null))
            if (proxyError != null)
                body.addView(ui.button(t("重试网络设置", "Retry network settings")) { configureWebNetwork() }, -2, -2)
            ui.gap(body, 8)
        }
        if (!online && servers.values.none { it.selected && it.cleanup == null }) {
            body.addView(ui.note(t("设备离线，暂时无法打开原页。", "This device is offline. Sites cannot be opened.")))
            ui.gap(body, 8)
        }
        servers.values.forEach { serverRow(body, it) }
        if (!BrowserEdition.bundled) {
            val saved = savedLayout()
            if (saved.isNotEmpty()) body.addView(ui.button(
                t("恢复工作区：", "Restore workspace: ") + saved.joinToString(" + ") { it.name }
            ) { maybeRestoreLayout(true) }, -2, -2)
        } else {
            body.addView(ui.text(t(
                "内置浏览器引擎，不依赖系统 WebView。每台服务器独立保存登录数据，一次打开一个网页窗口。",
                "Bundled browser engine. Independent site storage for each server; one site window at a time.",
            ), 14, false, true))
        }
    }

    private fun serverRow(body: LinearLayout, s: Server) {
        ui.rule(body)
        ui.gap(body, 12)
        val identity = ui.column().apply {
            addView(ui.section(s.name).apply { setPadding(0, 0, 0, ui.dp(2)) })
            addView(ui.text(s.url, 14, muted = true))
        }
        val row = ui.row().apply { gravity = Gravity.TOP }
        ui.stretch(identity)
        row.addView(identity)
        row.addView(ui.icon(android.R.drawable.ic_menu_more, t("管理 ", "Manage ") + s.name) { actions(s) })
        body.addView(row)
        val chinese = t("zh", "en") == "zh"
        val loginState = LoginStatus.state(s, locked(), online)
        val connection = when {
            s.cleanup != null -> t("清理中", "Cleaning up")
            !s.selected -> t("未选择", "Not selected")
            !online -> t("已选择，离线", "Selected, offline")
            else -> t("已选择", "Selected")
        }
        val label = connection + " · " + LoginStatus.label(loginState, s.user, chinese)
        val mark = when (loginState) {
            "verified" -> NativeUi.ConnectionMark.VERIFIED
            "disconnected" -> NativeUi.ConnectionMark.INACTIVE
            "unverified", "webUnknown", "checking" -> NativeUi.ConnectionMark.SELECTED
            else -> NativeUi.ConnectionMark.ATTENTION
        }
        ui.transportWarning(s.url)?.let(body::addView)
        ui.gap(body, 6)
        val state = ui.connectionState(label, mark)
        val action = when {
            s.cleanup != null -> t("继续清理", "Retry cleanup")
            pageTasks.hasPreload(s.id) -> t("打开预加载网页", "Open preloaded site")
            s.selected -> t("打开原页", "Open site")
            else -> t("连接", "Connect")
        }
        val openButton = ui.primary(action) {
            if (s.cleanup != null) cleanup(s)
            else if (s.selected) open(s)
            else connect(s)
        }
        val config = resources.configuration
        if (config.screenWidthDp >= 340 && config.fontScale <= 1.3f) {
            body.addView(ui.row().apply {
                addView(state.also(ui::stretch))
                addView(openButton, LinearLayout.LayoutParams(-2, -2).apply { marginStart = ui.dp(12) })
            })
        } else {
            body.addView(state)
            ui.gap(body, 6)
            body.addView(openButton, -2, -2)
        }
        body.addView(ui.text(LoginStatus.source(s.loginMode, chinese) + " · " + LoginStatus.checkedAt(s.verifiedAt, chinese), 14, muted = true))
        body.addView(ui.text(notificationState(s), 14, muted = true))
        pageTasks.status(s.id)?.let { body.addView(ui.text(it, 14, muted = true)) }
        ui.gap(body, 12)
    }

    private fun connect(s: Server) {
        if (!canRequestWeb || servers[s.id]?.selected != false) return
        request(cmd("connect", "serverId" to s.id)) { data ->
            val connected = runCatching { Server.parse(data as JSONObject) }.getOrNull()
            reload {
                val current = servers[s.id]
                if (connected != null && current != null && webBinding(connected, current) && !pageTasks.hasPage(current.id)) {
                    preloadPreference.offer(current)
                    maybeAutomaticPreload()
                }
            }
        }
    }

    private fun add() {
        val b = ui.column()
        b.setPadding(ui.dp(22), ui.dp(8), ui.dp(22), ui.dp(8))
        val url =
            ui.field(
                "https://nf.example/team/",
                "",
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI,
                2048,
            ).apply { id = View.generateViewId() }
        val name = ui.field("").apply { id = View.generateViewId() }
        b.addView(ui.text(t("服务器地址", "Server address"), 14, true).apply { labelFor = url.id })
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
        ui.gap(b, 8)
        b.addView(ui.text(t("名称（可选）", "Name (optional)"), 14, true).apply { labelFor = name.id })
        b.addView(name)
        val addDialog = ui.dialog(
            ui.dialogBuilder().setTitle(t("添加服务器", "Add server"))
                .setView(ScrollView(ui.controlContext).apply { addView(b) })
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(t("添加", "Add"), null)
        )
        addDialog.getButton(android.content.DialogInterface.BUTTON_POSITIVE).setOnClickListener {
            val u = url.text.toString().trim()
            if (MountPolicy.parse(u) == null) {
                url.error = t("请输入无账号、查询串或片段的 HTTP 或 HTTPS 挂载地址。",
                    "Enter an HTTP or HTTPS mount without credentials, query or fragment.")
                url.requestFocus()
            } else {
                addDialog.dismiss()
                request(cmd("add", "url" to u, "name" to name.text.toString().trim().ifEmpty {
                    MountPolicy.networkUri(u)?.host ?: "NF"
                })) { reload() }
            }
        }
    }

    private fun actions(s: Server) {
        if (!canRequestWeb) return
        if (s.cleanup != null) {
            cleanup(s)
            return
        }
        val options = linkedMapOf<String, () -> Unit>()
        if (s.selected) {
            if (pageTasks.hasPreload(s.id)) {
                options[t("打开预加载网页", "Open preloaded site")] = { open(s) }
                options[t("取消预加载", "Cancel preload")] = { cancelPreload(s) }
            } else {
                options[t("打开原页", "Open site")] = { open(s) }
                options[t("预加载网页", "Preload site")] = {
                    if (s.id to s.epoch in rememberedWeb) preload(s)
                    else ui.confirm(t("预加载网页？", "Preload this site?"), t(
                        "将使用这台服务器的网页分区。首次使用会选定网页登录；改用原生验证须先退出账号。",
                        "The site will use its own storage. The first load chooses website sign-in. To switch to native sign-in, sign out first."),
                        t("预加载网页", "Preload site")) { preload(s) }
                }
            }
            options[t("原生身份验证", "Verify native identity")] = { navigate("auth", s.id) }
            options[t("只读历史", "Read-only history")] = { pages.chooseReader(s) }
            options[t("断开连接", "Disconnect")] = {
                generation++ // Invalidate an earlier asynchronous open before revoking this server.
                revokeServerWeb(s)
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
        options[t("刷新登录状态", "Refresh sign-in status")] = { reload { serviceActions() } }
        options[t("此服务器提醒", "Server alerts")] = { navigate("settingsCategory", s.id, SettingsGroup.NOTIFICATIONS.key) }
        options[t("此服务器设置", "Server settings")] = { navigate("settings", s.id) }
        options[t("收件箱", "Inbox")] = { navigate("inbox", s.id) }
        options[t("重命名", "Rename")] = {
            ui.prompt(t("重命名", "Rename"), s.name, s.name) {
                request(cmd("rename", "serverId" to s.id, "name" to it)) { reload() }
            }
        }
        options[t("退出此账号", "Sign out")] = { retire(s, false) }
        options[t("移除服务器", "Remove server")] = { retire(s, true) }
        if (!s.selected) menu(s.name, options)
        else menu(s.name, options.mapValues { (_, action) ->
            { if (webBinding(s, servers[s.id])) action() }
        })
    }

    internal fun menu(title: String, options: Map<String, () -> Unit>) {
        ui.dialog(
            ui.dialogBuilder().setTitle(title).setItems(options.keys.toTypedArray()) { _, i
                ->
                if (canRequestWeb) options.values.elementAt(i)()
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
            revokeServerWeb(s)
            BrowserEdition.requestClose(this, s.profile)
            core.request(cmd(if (remove) "remove" else "logout", "serverId" to s.id)) { r ->
                if (!r.optBoolean("ok")) error(r) else reload()
            }
        }
    }

    private fun cleanup(s: Server) {
        if (s.cleanup == null || !maintenance.add(s.id)) return
        generation++
        revokeServerWeb(s)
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

    internal fun open(s: Server, beside: Boolean = false, newTab: Boolean = false, done: () -> Unit = {}) {
        startup.cancel()
        if (s.id to s.epoch !in rememberedWeb && !pageTasks.hasPreload(s.id)) notice(
            "首次打开会选定网页登录；改用原生验证前须先退出账号。",
            "The first open chooses website sign-in. Sign out before switching to native sign-in.")
        pageTasks.start(s, present = true, beside = beside, newTab = newTab, done = done)
    }

    internal fun preload(s: Server) {
        startup.cancel()
        pageTasks.start(s, present = false)
    }

    internal fun cancelPreload(s: Server) {
        preloadPreference.skip(s.id)
        startup.cancel()
        pageTasks.cancelPreload(s.id)
    }

    private fun unopenedServers() = servers.values.filterNot { pageTasks.hasPage(it.id) }

    internal fun skipAutomaticPreload(serverId: String) = preloadPreference.skip(serverId)

    private fun maybeAutomaticPreload() {
        if (preloadPolicyPass != restorePass || !canPresentWeb || !webTransportUsable() || !webNetworkReady || lastError != null) return
        if (startup.take(true) && screen == "home") unopenedServers().forEach(preloadPreference::offer)
        if (!preloadPreference.enabled || checkingLayout) return
        while (pageTasks.canStartAutomaticPreload()) {
            val target = preloadPreference.take(servers, pageTasks::hasPage) ?: return
            pageTasks.start(target, present = false, existingOnly = true, automatic = true)
        }
    }

    private fun revokeServerWeb(s: Server) {
        startup.cancel()
        preloadPreference.forget(s.id)
        rememberedWeb.remove(s.id to s.epoch)
        pageTasks.revoke(s.id)
        panes.filter { it.server.id == s.id }.forEach(::discard)
        files.cancelServer(s.id)
    }

    internal fun createTaskPane(s: Server, taskToken: String, silentPreload: Boolean): SitePane =
        SitePane.new(this, s, servers.values.toList(), this, proxyOwner, taskToken = taskToken,
            silentPreload = silentPreload, grant = ::webTransportUsable)

    internal fun cancelLayoutContinuation() { checkingLayout = false; autoLayoutBlocked = true }

    internal fun presentTaskPane(p: SitePane, beside: Boolean): Boolean {
        if (!canRequestWeb || !webNetworkReady || !webBinding(p.server, servers[p.server.id]) || p.closed) return false
        if (p !in panes) {
            if (beside && wide) {
                if (panes.size >= visiblePaneLimit) return false
            } else {
                panes.forEach { it.setPresented(false) }
                panes.clear()
            }
            if (screen == "auth") auth.abort()
            pages.invalidate()
            panes += p
        }
        activeTabId = pageTasks.tabId(p) ?: activeTabId
        generation++
        screen = "web"; current = p.server.id; narrator = null; settingsCategoryKey = null
        render(); scopes(); rememberLayout()
        return true
    }

    internal fun webReserved(s: Server) { rememberedWeb += s.id to s.epoch }

    internal fun destroyTaskPane(p: SitePane) {
        files.invalidateView(p.web)
        if (panes.remove(p)) paneLayoutDirty = true
        labels.remove(p); p.destroy()
    }

    internal fun webStateChanged() {
        if (activeTabId != null && pageTasks.tab(activeTabId!!) == null) {
            val visible = panes.lastOrNull()
            val fallback = visible?.let(pageTasks::tabId) ?: pageTasks.tabs().lastOrNull { pageTasks.wasOpened(it.id) }?.id
            activeTabId = fallback
            if (visible != null) current = visible.server.id
        }
        if (screen == "web" && panes.isEmpty()) {
            val next = pageTasks.tabs().lastOrNull { pageTasks.wasOpened(it.id) }
            if (canRequestWeb && next != null) {
                activeTabId = next.id
                pageTasks.activate(next.id)
            } else if (next == null) {
                screen = "home"; current = null; activeTabId = null
            }
        }
        if (canRequestWeb && (screen == "home" || screen == "web" && paneLayoutDirty)) render() else refreshWebRendering()
        refreshTabChrome()
        if (!isDestroyed) {
            scopes()
            main.removeCallbacks(preloadPump)
            if (preloadPreference.enabled) main.post(preloadPump)
        }
    }

    override fun interactive(pane: SitePane) = canRequestWeb && !restoring && screen == "web" && !pickerShield &&
        webNetworkReady && pane in panes && pane.web.isAttachedToWindow && pane.web.isShown &&
        webBinding(pane.server, servers[pane.server.id]) && pane.grant()

    private fun chooseServer(newTab: Boolean = false, beside: Boolean = false) {
        val selected = servers.values.filter { it.selected && it.cleanup == null }
        ui.dialog(
            ui.dialogBuilder().setTitle(t("并排打开新标签", "Open a new tab beside")).setItems(
                selected.map { it.name + "\n" + it.url }.toTypedArray()
            ) { _, i ->
                open(selected[i], beside = beside, newTab = newTab)
            }
        )
    }

    private fun tabStatus(tab: PageTab): String {
        val value = when (tab.state) {
            PageTabState.OPENED -> t("已打开", "Opened")
            PageTabState.PRELOAD -> t("预载", "Preloaded")
            PageTabState.LOADING -> t("加载中", "Loading")
            PageTabState.ERROR -> t("加载失败", "Error")
        }
        return if (tab.id == activeTabId) t("当前 · $value", "Current · $value") else value
    }

    private fun tabBackground(selected: Boolean) = android.graphics.drawable.GradientDrawable().apply {
        setColor(if (selected) ui.tint else ui.surface)
        cornerRadius = ui.dp(6).toFloat()
        setStroke(ui.dp(if (selected) 2 else 1), if (selected) ui.accent else ui.line)
    }

    internal fun refreshTabChrome(tabId: String? = null) {
        val tabs = pageTasks.tabs()
        tabCountButton?.apply {
            text = tabs.size.toString()
            contentDescription = t("${tabs.size} 个标签页，打开标签总览", "${tabs.size} tabs, open overview")
        }
        val targets = if (tabId == null) (tabButtons.keys + tabProgressBars.keys).toSet() else setOf(tabId)
        targets.forEach { id ->
            val tab = tabs.firstOrNull { it.id == id }
            if (tab == null) {
                tabButtons[id]?.visibility = View.GONE
                tabProgressBars[id]?.visibility = View.GONE
                tabButtons.remove(id); tabProgressBars.remove(id)
            }
            tabButtons[id]?.let { button ->
                if (tab == null) {
                    button.visibility = View.GONE
                } else {
                    button.text = "${tab.serverName}\n${tabStatus(tab)}"
                    button.contentDescription = "${tab.serverName}, ${tabStatus(tab)}"
                    button.isSelected = tab.id == activeTabId
                    button.background = tabBackground(button.isSelected)
                }
            }
            tabProgressBars[id]?.let { progress ->
                if (tab == null) progress.visibility = View.GONE
                else {
                    progress.progress = tab.progress
                    progress.visibility = if (tab.id == activeTabId && tab.state == PageTabState.LOADING) View.VISIBLE else View.GONE
                }
            }
        }
    }

    private fun showTabOverview() {
        val content = ui.column().apply { setPadding(ui.dp(16), ui.dp(8), ui.dp(16), ui.dp(8)) }
        val scroll = ScrollView(ui.controlContext).apply {
            isFillViewport = false
            addView(content)
        }
        val snapshot = pageTasks.tabs()
        if (snapshot.isEmpty()) content.addView(ui.note(t("尚无打开的网页标签。", "No site tabs are open.")))
        var dialog: android.app.AlertDialog? = null
        snapshot.forEach { tab ->
            val item = ui.column().apply { minimumHeight = ui.dp(96) }
            val identity = ui.column()
            identity.addView(ui.text(tab.serverName, 16, true).apply { maxLines = 2 })
            identity.addView(ui.text(tabStatus(tab), 14, muted = true))
            item.addView(identity)
            val actions = ui.row().apply { gravity = Gravity.END or Gravity.CENTER_VERTICAL }
            val server = servers[tab.serverId]
            actions.addView(ui.button(t("打开", "Open")) {
                dialog?.dismiss()
                pageTasks.activate(tab.id)
            })
            actions.addView(ui.button("+") {
                dialog?.dismiss()
                if (server != null) open(server, newTab = true)
            }.apply {
                contentDescription = server?.let { t("在 ${it.name} 新建标签", "New tab on ${it.name}") }
                    ?: t("新建标签", "New tab")
            })
            actions.addView(ui.icon(android.R.drawable.ic_menu_close_clear_cancel,
                t("关闭标签 ", "Close tab ") + tab.serverName) {
                dialog?.dismiss()
                ui.confirm(t("关闭网页标签？", "Close site tab?"), t(
                    "未提交的输入可能丢失。关闭不会退出此账号。",
                    "Unsubmitted input may be lost. Closing does not sign you out."), t("关闭", "Close")) {
                    pageTasks.closeTab(tab.id)
                }
            })
            item.addView(actions)
            item.contentDescription = "${tab.serverName}, ${tabStatus(tab)}"
            content.addView(item)
            ui.rule(content)
        }
        dialog = ui.dialog(ui.dialogBuilder()
            .setTitle(t("标签总览", "Tab overview"))
            .setView(scroll)
            .setNegativeButton(android.R.string.cancel, null))
    }

    private fun addTabStrip(shell: LinearLayout) {
        val scroll = HorizontalScrollView(this).apply {
            isHorizontalScrollBarEnabled = false
            overScrollMode = View.OVER_SCROLL_IF_CONTENT_SCROLLS
        }
        val row = ui.row().apply { setPadding(ui.dp(8), ui.dp(4), ui.dp(8), ui.dp(4)) }
        pageTasks.tabs().forEach { tab ->
            val button = Button(ui.controlContext).apply {
                isAllCaps = false
                setTextSize(14f)
                gravity = Gravity.CENTER
                maxLines = 2
                minWidth = ui.dp(112); minimumWidth = ui.dp(112)
                minHeight = ui.dp(48); minimumHeight = ui.dp(48)
                setPadding(ui.dp(12), ui.dp(5), ui.dp(12), ui.dp(5))
                setTextColor(ui.ink)
                contentDescription = "${tab.serverName}, ${tabStatus(tab)}"
                setOnClickListener { pageTasks.activate(tab.id) }
            }
            tabButtons[tab.id] = button
            row.addView(button, LinearLayout.LayoutParams(-2, -2).apply { marginEnd = ui.dp(6) })
            button.post {
                if (tab.id == activeTabId && button.right > scroll.width)
                    scroll.smoothScrollTo((button.right - scroll.width + ui.dp(8)).coerceAtLeast(0), 0)
            }
        }
        scroll.addView(row, ViewGroup.LayoutParams(-2, -2))
        shell.addView(scroll, LinearLayout.LayoutParams(-1, -2))
        val active = pageTasks.tabs().firstOrNull { it.id == activeTabId }
        addProgressIndicator(shell, active)
        refreshTabChrome()
    }

    private fun addProgressIndicator(shell: LinearLayout, active: PageTab? = pageTasks.tabs().firstOrNull { it.id == activeTabId }) {
        if (active == null) return
        val progress = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            this.progress = active.progress
            progressTintList = android.content.res.ColorStateList.valueOf(ui.accent)
            isIndeterminate = false
            visibility = if (active.state == PageTabState.LOADING) View.VISIBLE else View.INVISIBLE
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            contentDescription = t("网页加载进度", "Site loading progress")
        }
        tabProgressBars[active.id] = progress
        shell.addView(progress, LinearLayout.LayoutParams(-1, ui.dp(3)))
    }

    private fun noteViewedPane(pane: SitePane) {
        val tab = pageTasks.tabId(pane) ?: return
        if (activeTabId == tab || !interactive(pane)) return
        activeTabId = tab
        current = pane.server.id
        refreshTabChrome()
        refreshWebRendering()
    }
    private fun webLayout(shell: LinearLayout) {
        if (wide) addTabStrip(shell) else addProgressIndicator(shell)
        val work = ui.row()
        if (panes.size == 2) {
            val divider =
                SeekBar(ui.controlContext).apply {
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
            val bar = ui.toolbar()
            box.addView(bar)
            val identity = ui.column()
            ui.stretch(identity)
            identity.addView(ui.text(p.server.name, 16, true).apply {
                maxLines = 2
                ellipsize = android.text.TextUtils.TruncateAt.END
            })
            val label = ui.text("", 13, false, true)
            labels[p] = label
            identity.addView(label)
            bar.addView(identity)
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
            p.web.setOnTouchListener { _, event ->
                if (event.actionMasked == android.view.MotionEvent.ACTION_DOWN) noteViewedPane(p)
                false
            }
            p.setPresented(true)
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
        destroyTaskPane(p)
        pageTasks.forget(p)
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
        if (!panes.contains(pane) && !pageTasks.contains(pane)) return
        if (pane !in panes) { pageTasks.failedHidden(pane); return }
        val closingId = pageTasks.tabId(pane)
        discard(pane)
        if (closingId == activeTabId) activeTabId = pageTasks.tabs().lastOrNull { pageTasks.wasOpened(it.id) }?.id
        rememberLayout()
        if (panes.isEmpty() && pageTasks.tabs().isEmpty()) {
            screen = "home"
            current = null
            activeTabId = null
        }
        generation++
        scopes()
        render()
    }

    override fun changed(pane: SitePane) {
        if (!pane.committed) files.invalidateView(pane.web)
        labels[pane]?.text = when {
            pane.publicPage -> t("公开页，临时分区", "Public page, temporary profile")
            pane.atIdentityProvider -> t("外部身份提供者", "External identity provider")
            else -> t("原页身份未验证", "Site identity unverified")
        }
        pane.taskToken?.let { pageTasks.paneChanged(pane, it) }
    }

    override fun loadFailed(pane: SitePane) { if (pane !in panes) pageTasks.failedHidden(pane) }

    override fun popup(parent: SitePane, result: Message): Boolean {
        if (!interactive(parent) || !wide || panes.size >= visiblePaneLimit)
            return false
        val tx = result.obj as? WebView.WebViewTransport ?: return false
        return runCatching {
                val p = SitePane.new(this, parent.server, servers.values.toList(), this, proxyOwner,
                    taskToken = parent.taskToken, grant = parent.grant)
                pageTasks.adopt(parent, p)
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
        if (!interactive(parent)) return
        val doc = parent.doc.get()
        pageDialog?.dismiss()
        pageDialog = ui.confirm(
            t("打开公开分享？", "Open public share?"),
            t(
                "分享页将使用独立临时分区，不带当前身份。",
                "The share opens in a temporary profile without your identity.",
            ),
            t("打开", "Open"),
        ) {
            if (!interactive(parent) || parent.doc.get() != doc) return@confirm
            runCatching {
                val p =
                    SitePane.new(
                        this,
                        parent.server,
                        servers.values.toList(),
                        this,
                        proxyOwner,
                        true,
                        grant = { ready && webTransportUsable() },
                    )
                if (!wide || panes.size >= maxPanes) discard(parent)
                panes += p
                screen = "web"; current = p.server.id
                render()
                p.load(url)
                scopes()
            }
                .onFailure { notice("无法建立临时分区。", "Temporary profile unavailable.") }
        }
    }

    override fun downloadPublicMarkdown(parent: SitePane, url: String) {
        if (!interactive(parent)) return
        val scope = parent.fileScope
        if (scope == null || !parent.ownsPublicMarkdown(url)) {
            notice("无法验证此 Markdown 分享链接。文件未请求。", "Could not verify this Markdown share link. No file was requested.")
            return
        }
        files.saveGet(parent.web, scope, url, ownerProven = true, repeatable = true)
    }

    override fun external(parent: SitePane, url: String) {
        if (!interactive(parent)) return
        val uri = MountPolicy.secureUri(url) ?: return
        val doc = parent.doc.get()
        pageDialog?.dismiss()
        pageDialog = ui.confirm(
            t("转到外部身份提供者？", "Continue to external sign-in?"),
            "https://${uri.rawAuthority}\n" +
                t(
                    "仅在你认识这个域名时继续。此页不能访问连接器。",
                    "Continue only if you recognize this domain. This page has no connector access.",
                ),
            t("继续", "Continue"),
        ) {
            if (interactive(parent) && parent.doc.get() == doc) parent.allowIdpOnce(url)
        }
    }

    override fun choose(
        pane: SitePane,
        params: WebChromeClient.FileChooserParams,
        reply: ValueCallback<Array<Uri>>,
    ): Boolean {
        if (!interactive(pane)) { reply.onReceiveValue(null); return true }
        return files.chooseUpload(pane.web, pane.fileScope, params, reply, ownerProven = false)
    }

    override fun download(url: String?) = files.unsupportedWebDownload(url)

    internal fun notificationState(server: Server? = null): String {
        val state = when {
            !systemNotificationsEnabled -> t("本机系统通知已关闭", "Device system notifications are off")
            !notifications.permissionGranted() -> t("Android 通知权限未开启", "Android notification permission is off")
            !ready -> t("接收已暂停；仅前台接收", "Reception paused; foreground only")
            !online -> t("离线，回前台后补读", "Offline; catch up when the app is active")
            server != null && (!server.selected || server.cleanup != null || server.loginState != "verified") ->
                t("账号待核验，提醒暂停", "Account needs verification; alerts paused")
            else -> t("仅前台接收；离开应用后暂停", "Foreground delivery only; pauses outside the app")
        }
        val last = (if (server == null) noticeSyncAt.values.maxOrNull() else noticeSyncAt[server.id]) ?: return state
        val at = java.text.DateFormat.getTimeInstance(java.text.DateFormat.SHORT).format(java.util.Date(last))
        return state + "\n" + t("最后成功读取提醒：$at", "Last successful alert sync: $at")
    }

    internal fun notificationPolicyChanged(server: Server?, rows: JSONObject) {
        notifications.invalidateDelivery()
        if (server == null) {
            notifications.setEnabled(NotificationPolicy.enabled(rows, "systemNotifications"))
            notifications.withdrawAll()
        } else notifications.withdrawServer(server.id)
    }

    /** A button handoff is already one-shot. Every read/submit is bounded to that explicit gesture. */
    private fun decideNotice(decision: NoticeDecision) {
        val pass = restorePass
        val stamp = generation
        val s = servers[decision.serverId]
        fun current() = ready && online && canRequestWeb && pass == restorePass && stamp == generation &&
            decision.fresh(SystemClock.elapsedRealtime()) && s != null && sameBinding(s, servers[s.id]) &&
            s.user == servers[s.id]?.user && s.url == servers[s.id]?.url && s.epoch == decision.epoch
        fun result(status: String) {
            if (!ready) return
            val chinese = t("zh", "en") == "zh"
            val text = NoticeDecision.result(status, chinese)
            tell(text)
            if (s != null && sameBinding(s, servers[s.id]) && s.epoch == decision.epoch) {
                val version = notifications.deliveryVersion
                storage.execute { notifications.post(s.id, decision.noticeId, false, s.epoch,
                    NoticeContent("result", chinese, result = text), version) }
            }
        }
        if (!current()) { result("unavailable"); return }
        // Read the current device switch and server-specific consent; neither old OS data nor a
        // defaults reset can authorize a direct decision. No write or retry is performed here.
        core.request(cmd("policy.get", "scope" to "global")) globalRead@{ globalReply ->
            if (!current()) { result("unavailable"); return@globalRead }
            val defaults = globalReply.optJSONObject("data")?.optJSONObject("settings")
            if (globalReply.opt("ok") != true || defaults == null) { result("unavailable"); return@globalRead }
            if (!NotificationPolicy.enabled(defaults, "systemNotifications")) {
                notifications.setEnabled(false)
                result("denied"); return@globalRead
            }
            core.request(cmd("policy.get", "scope" to "server", "serverId" to decision.serverId)) serverRead@{ serverReply ->
                if (!current()) { result("unavailable"); return@serverRead }
                val rows = serverReply.optJSONObject("data")?.optJSONObject("settings")
                if (serverReply.opt("ok") != true || rows == null) { result("unavailable"); return@serverRead }
                if (!NotificationPolicy.quickAllowed(decision.detail, rows)) { result("denied"); return@serverRead }
                core.nativeRequest(decision.request(), maySubmit = {
                    ready && online && decision.fresh(SystemClock.elapsedRealtime())
                }) { reply ->
                    // The core revalidates authEpoch, ownership, permission and shown version.
                    // Unknown/unavailable is a terminal local result, never another submission.
                    if (pass != restorePass || stamp != generation || !ready) return@nativeRequest
                    result(NoticeDecision.status(reply))
                    reload()
                }
            }
        }
    }

    internal fun serviceActions() {
        if (!ready || !online || !systemNotificationsEnabled) return
        val pass = restorePass
        val stamp = generation
        val chinese = t("zh", "en") == "zh"
        servers.values.filter { it.selected && it.cleanup == null && it.user != null && it.loginState == "verified" }
            .forEach { s ->
                val key = "${s.id}:${s.epoch}"
                if (!noticeInFlight.add(key)) return@forEach
                val version = notifications.deliveryVersion
                core.nativeRequest(cmd("service.actions", "serverId" to s.id, "authEpoch" to s.epoch)) { reply ->
                    noticeInFlight.remove(key)
                    val data = reply.optJSONObject("data").takeIf { reply.opt("ok") == true } ?: return@nativeRequest
                    if (!ready || !online || pass != restorePass || stamp != generation || !webBinding(s, servers[s.id]) ||
                        servers[s.id]?.loginState != "verified" || version != notifications.deliveryVersion)
                        return@nativeRequest
                    noticeSyncAt[s.id] = System.currentTimeMillis()
                    val withdrawn = data.optJSONArray("withdrawnActionIds") ?: JSONArray()
                    val removed = (0 until withdrawn.length()).mapNotNull { (withdrawn.opt(it) as? String)?.takeIf(opaqueId::matches) }
                    val post = data.optJSONArray("notifications") ?: JSONArray()
                    val events = (0 until post.length()).mapNotNull { i ->
                        val item = post.optJSONObject(i) ?: return@mapNotNull null
                        val id = (item.opt("actionId") as? String)?.takeIf(opaqueId::matches) ?: return@mapNotNull null
                        Triple(id, item.opt("sound") == true, NoticeContent.parse(item, chinese))
                    }
                    storage.execute {
                        removed.forEach(notifications::cancel)
                        events.filterNot { it.first in removed }.forEach { (id, sound, content) ->
                            notifications.post(s.id, id, sound, s.epoch, content, version)
                        }
                    }
                }
            }
    }
}
