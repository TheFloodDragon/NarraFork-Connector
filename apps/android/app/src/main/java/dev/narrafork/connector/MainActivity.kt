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
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

internal class MainActivity : Activity(), SitePane.Events {
    internal lateinit var ui: NativeUi
    internal lateinit var core: CoreClient
    private val localManager by lazy { LocalManager(this) }
    private var nativeHome = false
    private var tearingDownPages = false
    private data class SiteRequest(val server: Server, val url: String, val deadline: Long, val sourceCurrent: () -> Boolean)
    private var pendingSite: SiteRequest? = null
    private var pendingDownloads = false
    private lateinit var sync: NativeSync
    private var retainedContent = false
    private var noticeVisit = 0L
    private val parents = mutableMapOf<SitePane, SitePane>()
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
    private companion object {
        val startup = WebStartupGate()
        val nativeStartup = NativeStartupGate()
        var taskRoot: java.lang.ref.WeakReference<MainActivity>? = null
    }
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
    private var webTitle: TextView? = null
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
    private val nativeBrowserForeground = NativeBrowserForeground()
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
                if (isDestroyed || isFinishing) return
                facts()
if (canRequestWeb && screen == "reader") pages.recheck()
if (canRequestWeb && screen == "inbox") pages.recheckInbox()
if (foreground) reload(renderAfter=screen=="home") { serviceActions() } else serviceActions()
if (foreground || sync.hasWork) main.postDelayed(this, if(NativeSyncJob.inWindow)5_000L else 15_000L)
            }
        }
    private val deviceEvents =
        object : BroadcastReceiver() {
            override fun onReceive(c: Context, i: Intent) {
                if (i.action == Intent.ACTION_SCREEN_OFF || i.action == Intent.ACTION_USER_BACKGROUND) screenedOff = true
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
        // Some launchers push a second Main above the browser. Do not replace the root's
        // connection and page binding for a duplicate launcher entry in the same live task.
        val previous = taskRoot?.get()
        if (isLauncher(intent) && !isTaskRoot && previous != null && previous.taskId == taskId &&
            !previous.isDestroyed && !previous.isFinishing && !previous.isChangingConfigurations) {
            finish()
            return
        }
        taskRoot = java.lang.ref.WeakReference(this)
        startup.onCreate(isLauncher(intent) && intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY == 0,
            savedState = saved != null, retained = lastNonConfigurationInstance != null)
        (lastNonConfigurationInstance as? SettingsRoute)?.let {
            screen = it.screen
            current = it.serverId
            settingsCategoryKey = it.category
        }
        ui = NativeUi(this)
        core = NativeSyncJob.attach(this)
        sync = NativeSync(this, core, ::backgroundEligible)
        proxyOwner = BrowserEdition.claim()
        secrets = PlatformSecrets(this)
        notifications = HostNotifications(this)
        files =
            HostFiles(
                this,
                { s ->
                    canRequestWeb && (
                        panes.any { interactive(it) && it.fileScope == s && webBinding(it.server, servers[s.serverId]) } ||
                        files.isTransferring(s) && pageTasks.allPanes().any { it.ownsTransfer(s) && webBinding(it.server, servers[s.serverId]) }
                    )
                },
                ::tell,
                {
                    webNetworkReady && FileRules.permitsNativeDownload(networkState?.activeProxy, network.defaultProxy != null)
                },
                ui = ui,
                // A transferred native download outlives its document, but never its account/mount binding.
                isBindingCurrent = { scope ->
                    webNetworkReady && webTransportUsable() && servers[scope.serverId]?.let {
                        it.selected && it.cleanup == null && it.epoch == scope.authEpoch && it.url == scope.mountUrl &&
                            (scope.publicPage || it.profile == scope.profileName)
                    } == true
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
                addAction(Intent.ACTION_USER_BACKGROUND)
                addAction(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED)
                addAction(ConnectivityManager.ACTION_RESTRICT_BACKGROUND_CHANGED)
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
            if (canRequestWeb && screen == "home") render()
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
        screenedOff || getSystemService(UserManager::class.java)?.isUserUnlocked != true ||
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

    private fun backgroundEligible() = !isDestroyed && !isFinishing && taskRoot?.get() === this &&
        syncEligible(this, foreground, NativeSyncJob.inWindow, locked(), online && hasNetwork())

    private fun browserScopeCurrent(key: NativeBrowserForeground.Key): Boolean {
        val row = servers[key.serverId] ?: return false
        return webTransportUsable() && row.selected && row.cleanup == null && row.epoch == key.epoch &&
            row.profile == key.profile && row.url == key.mount
    }

    // This runs on the manager Looper. Only the native Binder adapter can present evidence
    // from the foreground browser. Neither ready nor the manager's foreground bit is changed.
    private val browserExpiry = Runnable {
        if (!isDestroyed && !isFinishing) facts()
    }
    private fun scheduleBrowserExpiry() {
        main.removeCallbacks(browserExpiry)
        main.postDelayed(browserExpiry, NativeBrowserForeground.TTL)
    }
    internal fun nativeBrowserCurrent(key: NativeBrowserForeground.Key) = browserScopeCurrent(key) &&
        nativeBrowserForeground.holds(key, android.os.SystemClock.elapsedRealtime())

    internal fun nativeBrowserClaim(key: NativeBrowserForeground.Key, callback: (Boolean) -> Unit) {
        if (!browserScopeCurrent(key) || !nativeBrowserForeground.claim(key, android.os.SystemClock.elapsedRealtime())) {
            callback(false); return
        }
        scheduleBrowserExpiry()
        // Force an acknowledged, ordered update even when another activity sent matching facts.
        // Keep the deduplication cache in sync so revocation always sends the inverse transition.
        val payload = deviceFacts()
        val value = payload.toString()
        sentFacts.changed("device", value)
        core.nativeRequest(payload) { reply ->
            val accepted = reply.opt("ok") == true && nativeBrowserCurrent(key)
            if (!accepted) {
                sentFacts.failed("device", value)
                nativeBrowserRevoke(key)
            }
            callback(accepted)
        }
    }

    internal fun nativeBrowserRenew(key: NativeBrowserForeground.Key): Boolean {
        if (!browserScopeCurrent(key) || !nativeBrowserForeground.renew(key, android.os.SystemClock.elapsedRealtime())) return false
        scheduleBrowserExpiry()
        return true
    }
    internal fun nativeBrowserRevoke(key: NativeBrowserForeground.Key) {
        if (nativeBrowserForeground.revoke(key) || nativeBrowserForeground.key(android.os.SystemClock.elapsedRealtime()) == null) {
            main.removeCallbacks(browserExpiry)
            if (!isDestroyed && !isFinishing) facts()
        }
    }

    private fun deviceFacts(): JSONObject {
        val key = nativeBrowserForeground.key(android.os.SystemClock.elapsedRealtime())
        val browserVisible = key != null && browserScopeCurrent(key)
        if (key != null && !browserVisible) nativeBrowserForeground.revoke(key)
        return syncFacts(this, foreground || browserVisible, locked(), online, backgroundEligible(), notifications)
    }
    private fun facts() {
        notifications.setPostingAllowed(ready && online && systemNotificationsEnabled)
        if (locked() || !online || !notifications.permissionGranted()) notifications.withdrawAll()
        sendChanged(sentFacts, "device", deviceFacts())
    }
    internal fun syncWindowChanged() {
        if (!::sync.isInitialized || isDestroyed || isFinishing) return
        facts(); scopes(); serviceActions()
        if (!foreground && sync.hasWork) {
            main.removeCallbacks(ticks)
            main.postDelayed(ticks, if (NativeSyncJob.inWindow) 5_000L else 15_000L)
        }
    }
    private fun configureSync(force: Boolean = false) {
        sync.configure(servers.values, force) {
            if (isDestroyed || isFinishing) return@configure
            val scheduled = NativeSyncJob.schedule(this, sync.hasWork)
            if (!scheduled && force && ready) notice("系统暂未接受后台同步任务。应用运行时仍会尝试同步。", "Android could not schedule sync. Sync can still run while the app is active.")
            syncWindowChanged()
        }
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
                ),
            )
        }
    }

    override fun onResume() {
        super.onResume()
        foreground = true
        sync.resume()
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
        facts(); scopes()
        // Preserve the last frame while revalidating, but keep native gestures and web input
        // disabled until both registry and route snapshots have been checked for this visit.
        if (!retainedContent) render()
        reload(renderAfter = false) {
            if (!ready || restorePass != pass) return@reload
            // The native connection list can accept a visible gesture before the provider finishes.
            // Never reveal a retained page (or consume a requested presentation) at this point.
            if (screen == "home" && panes.isEmpty() && !pageTasks.hasBundledWindow) {
                blockedUntilReload = false
                render()
            }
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
                auth.startup(online, nativeStartup)
                val continuingReader = retainedContent && screen == "reader" && !pages.needsDisplay()
                val continuingNetwork = retainedContent && screen == "network" && pages.canResumeNetwork()
                val continuingWeb = retainedContent && screen == "web" && !paneLayoutDirty &&
                    panes.isNotEmpty() && panes.all { !it.closed && it.web.parent != null }
                retainedContent = false
                if (continuingWeb) {
                    panes.forEach { it.setPresented(true) }
                    refreshWebRendering(); refreshTabChrome()
                } else if (!continuingReader && !continuingNetwork) render()
                pendingPicker?.let { files.onActivityResult(it.first, it.second, it.third) }
                pendingPicker = null
                if (continuingReader) restoreCurrent { allowed ->
                    if (ready && pass == restorePass) pages.resumeReader(allowed)
                } else restoreCurrent()
                val decision = notifications.takePendingDecision()
                val notification = notifications.takePendingAction()
                pageTasks.managerReturned(launcherReturn && notification == null && decision == null)
                launcherReturn = false
                if (decision != null || notification != null) {
                    pendingSite = null
                    startup.cancel(); preloadPreference.clearPending()
                    pageTasks.cancelPendingWindows()
                    if (decision != null) decideNotice(decision) else handleNotification(notification!!)
                }
                serviceActions()
                consumePendingSite()
                pageTasks.advance(); maybeAutomaticPreload()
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
            facts()
            consumePendingSite()
            pageTasks.advance(); refreshWebRendering()
            if (!restoring) maybeAutomaticPreload()
        }
    }

    override fun onPause() {
        localManager.close()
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
        if (locked()) privacyBarrier() else if (!webTransportUsable() && (pageTasks.any || panes.isNotEmpty())) {
            protectionReset()
            render(); scopes()
        } else {
            pickerShield = files.isPicking
            pageDialog?.dismiss(); pageDialog = null
            // The existing view is the recents preview. Drop input, prompts and media, not its
            // parent, JS state, draft or scroll position. Never retain a sign-in surface.
            allOrdinaryPanes().forEach { it.setPresented(false) }
            pageTasks.hide()
            panes.toList().filter { !it.canKeepInBackground && !pickerShield }.forEach(::discard)
            if (pickerShield) allOrdinaryPanes().forEach { it.pickerPause(true) } else files.cancelDocument()
            pages.pausePrompts()
            auth.abort(); verified.clear(); attempted.clear(); generation++
            retainedContent = screen != "auth" && !isFinishing
            if (!retainedContent) { pages.invalidate(); root?.removeAllViews() }
            refreshWebRendering(); scopes()
            if (sync.hasWork) main.post(ticks)
        }
        super.onPause()
    }

    override fun onStop() {
        if (!isChangingConfigurations) settingsDuringRecreation = null
        if (locked()) privacyBarrier()
        else if (!webTransportUsable() && (pageTasks.any || panes.isNotEmpty())) {
            protectionReset()
            render(); scopes()
        }
        super.onStop()
    }

    private fun allOrdinaryPanes() = (panes + pageTasks.allPanes()).distinct()

    internal fun refreshWebRendering() {
        if (isDestroyed) return
        val canRender = ordinaryWebForeground
        val visible = if (canRender && screen == "web") panes.toSet() else emptySet()
        pageTasks.updateRendering(webBackgroundMode, canRender, visible, pickerShield)
    }

    private fun secureIfSensitive() {
        if (locked() || screen in setOf("auth", "network") || panes.any { it.atIdentityProvider })
            window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        else window.clearFlags(WindowManager.LayoutParams.FLAG_SECURE)
    }

    private fun revokeWeb() {
        preloadPreference.clearPending()
        startup.cancel()
        checkingLayout = false
        launcherReturn = false
        pageDialog?.dismiss(); pageDialog = null
        pendingSite = null; pendingDownloads = false
        tearingDownPages = true
        try { pageTasks.revokeAll(); panes.toList().forEach(::discard) } finally { tearingDownPages = false }
        activeTabId = null
        files.cancel(); pendingPicker = null; pickerShield = false
        if (screen == "web") { screen = "home"; current = null }
    }

    private fun protectionReset() {
        localManager.close()
        nativeBrowserForeground.clear()
        notifications.setPostingAllowed(false); notifications.withdrawAll()
        retainedContent = false; notifications.revokeChoices(); sync.resume()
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
        prefs.edit().remove("layout").apply()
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
        if (!::core.isInitialized) { super.onDestroy(); return }
        localManager.close()
        if (taskRoot?.get() === this) taskRoot = null
        nativeBrowserForeground.clear()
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
        sync.stop()
        notifications.revokeChoices()
        NativeSyncJob.detach(this)
        core.close()
        storage.shutdown()
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
if(requestCode!=HostNotifications.PERMISSION_REQUEST||isDestroyed||isFinishing)return
facts()
if(canRequestWeb&&screen in setOf("settings","settingsCategory"))render()
serviceActions()
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (!files.acceptsResult(requestCode)) return
        if (!locked()) {
            if (canRequestWeb) files.onActivityResult(requestCode, resultCode, data)
            else pendingPicker = Triple(requestCode, resultCode, data)
        } else files.onActivityResult(requestCode, RESULT_CANCELED, null)
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        pendingSite = null
        startup.cancel()
        launcherReturn = isLauncher(intent)
        // A notification hop can use the same launcher Intent: the private handoff always wins.
        if (canRequestWeb && !restoring) {
            val decision = notifications.takePendingDecision()
            val notification = notifications.takePendingAction()
            pageTasks.managerReturned(launcherReturn && notification == null && decision == null)
            launcherReturn = false
            if (decision != null || notification != null) {
                preloadPreference.clearPending()
                pageTasks.cancelPendingWindows()
                if (decision != null) decideNotice(decision) else handleNotification(notification!!)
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
        fitVisiblePanes()
        render()
    }

    private fun selectedPane() = panes.firstOrNull { pageTasks.tabId(it) == activeTabId } ?: panes.lastOrNull()

    // The active pane is not necessarily the first (or last) pane. Keep it visible when
    // the window narrows or a new layout policy reduces the number of side-by-side panes.
    private fun fitVisiblePanes() {
        val active = selectedPane() ?: return
        while (panes.size > visiblePaneLimit) {
            val index = panes.indexOfLast { it !== active }
            panes.removeAt(index).setPresented(false)
        }
        activeTabId = pageTasks.tabId(active)
        current = active.server.id
    }

    // API 33+ is handled by the platform OnBackInvokedDispatcher registered in onCreate.
    // The legacy callback is required on API 26–32, including Android 9's Back button.
    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("API 26–32 back dispatcher")
    override fun onBackPressed() {
        if (Build.VERSION.SDK_INT < 33) back()
    }

    private fun back() {
        if (screen == "home" && localManager.mounted) { localManager.back(); return }
        val pane = panes.firstOrNull { pageTasks.tabId(it) == activeTabId }
            ?: panes.firstOrNull { it.web.hasFocus() } ?: panes.lastOrNull()
        if (screen == "web" && pane != null) {
            if (!pane.verifiedBack()) navigate("home")
        } else if (screen == "settingsCategory") navigate("settings", current)
        else if (screen == "network") navigate("settingsCategory", null, SettingsGroup.CONNECTION.key)
        else if (screen != "home") navigate("home") else moveTaskToBack(true)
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

    internal fun managerRequest(q: JSONObject, handoff: (() -> Unit) -> Unit, done: (JSONObject) -> Unit) {
        val invalid = MobileManagerContract.validate(q)
        if (invalid != null) { done(managerFailure(invalid)); return }
        if (!canRequestWeb || !localManager.active) { done(managerFailure("hostUnavailable")); return }
        val op = q.getString("op")
        val id = q.opt("serverId") as? String
        val server = id?.let(servers::get)
        if (id != null && server == null) { done(managerFailure("unknownServer")); return }
        fun success(data: Any) = done(JSONObject().put("ok", true).put("data", data))
        fun reject() = done(managerFailure("operationNotAllowed"))
        // Reconstruct every core request. No arbitrary web-supplied operation or host-only fields cross JNI.
        when (op) {
            "edition" -> success(JSONObject().put("standalone", false).put("mobile", JSONObject()
                .put("platform", "android").put("web", BrowserEdition.available())
                .put("tabs", BrowserEdition.available()).put("downloads", true).put("nativeNavigation", true)))
            "panes" -> success(managerTabs())
            "paneGeometry" -> success(JSONObject().put("ratio", splitPercent).put("focusedPane", activeTabId ?: JSONObject.NULL))
            "focusPane", "closePane" -> {
                val tabId = q.getString("paneId")
                if (pageTasks.openedTabs().none { it.id == tabId }) { done(managerFailure("paneClosed")); return }
                if (op == "focusPane") handoff { cancelLayoutContinuation(); pageTasks.activate(tabId) }
                else confirmManagerClose(tabId, done)
            }
            "downloads.list", "downloads.cancel", "downloads.clear" ->
                DownloadCenter.request(this, op, q.opt("id") as? String, done)
            "focusManager" -> success(JSONObject.NULL)
            "list" -> core.request(cmd("list"), done)
            "policy.get" -> core.request(cmd("policy.get", "scope" to q.getString("scope"), "serverId" to id), done)
            "network.inspect" -> core.request(cmd("network.inspect", "url" to q.getString("url")), done)
            "add" -> changeRegistration(cmd("add", "url" to q.getString("url"), "name" to q.opt("name")), done)
            "rename" -> if (server == null || server.cleanup != null) reject() else
                changeRegistration(cmd("rename", "serverId" to server.id, "name" to q.getString("name")), done)
            "connect" -> if (server == null) reject() else connect(server, done = done)
            "disconnect" -> if (server == null) reject() else disconnect(server, done)
            "logout", "remove" -> if (server == null || server.cleanup != null) reject() else {
                // Retire revokes stale connections before requesting the existing native cleanup intent.
                retire(server, op == "remove", done)
            }
            "open" -> {
                if (server == null || !server.selected || server.cleanup != null || restoring || configuring ||
                    !webNetworkReady || !webTransportUsable() || !BrowserEdition.available()) { reject(); return }
                handoff {
                    if (webBinding(server, servers[server.id])) open(server, newTab = q.optString("mode") == "tab")
                }
            }
            "mobile.navigate" -> {
                val page = q.getString("page")
                if (restoring || (page !in setOf("settings", "home") && server == null) ||
                    (page in setOf("auth", "reader", "inbox") && (server?.selected != true || server.cleanup != null))) {
                    reject(); return
                }
                handoff {
                    // A refresh may replace object instances while the manager's JS reply is queued.
                    val currentServer = id?.let(servers::get)
                    if (server != null && (currentServer == null || currentServer.epoch != server.epoch ||
                        currentServer.profile != server.profile || currentServer.url != server.url ||
                        currentServer.user != server.user || currentServer.selected != server.selected ||
                        currentServer.cleanup != server.cleanup)) return@handoff
                    when (page) {
                        "home" -> useNativeHome()
                        "settings" -> navigate("settings", id)
                        "auth" -> navigate("auth", id)
                        "inbox" -> navigate("inbox", id)
                        "reader" -> currentServer?.let(pages::chooseReader)
                        "management" -> currentServer?.let(::actions)
                    }
                }
            }
            else -> reject()
        }
    }

    private fun managerTabs(): JSONArray = JSONArray().apply {
        for (tab in pageTasks.openedTabs()) {
            val server = servers[tab.serverId] ?: continue
            val row = JSONObject().put("paneId", tab.id).put("serverId", server.id).put("authEpoch", server.epoch)
                .put("slot", "left").put("mainTab", true).put("active", false).put("detached", false)
                .put("ready", tab.state == PageTabState.OPENED)
            if (tab.state == PageTabState.ERROR) row.put("error", "loadFailed")
            put(row)
        }
    }

    private fun confirmManagerClose(id: String, done: (JSONObject) -> Unit) {
        var accepted = false
        val confirmation = ui.confirm(t("关闭网页标签？", "Close site tab?"),
            t("未提交的输入可能丢失。关闭不会退出此账号。", "Unsaved input may be lost. Closing does not sign you out."),
            t("关闭", "Close")) {
            if (!localManager.active) return@confirm
            accepted = true
            val closed = pageTasks.closeTab(id)
            done(if (closed) JSONObject().put("ok", true).put("data", JSONObject.NULL) else managerFailure("paneClosed"))
        }
        localManager.trackConfirmation(confirmation) { if (!accepted) done(managerFailure("cancelled")) }
    }
    private fun managerFailure(code: String) = JSONObject().put("ok", false).put("error", code)

    private fun changeRegistration(q: JSONObject, done: ((JSONObject) -> Unit)? = null, afterReload: (JSONObject) -> Unit = {}) {
        core.request(q) { reply ->
            if (!ready) return@request
            if (reply.opt("ok") != true) {
                if (done == null) error(reply) else done(reply)
                return@request
            }
            reload(failed = { done?.invoke(managerFailure("hostUnavailable")) }) {
                afterReload(reply)
                done?.invoke(reply)
            }
        }
    }

    internal fun reload(renderAfter: Boolean = true, failed: () -> Unit = {}, done: () -> Unit = {}) {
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
            failed()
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
            val recordsChanged = servers.values.toList() != values
            val oldMounts = servers.values.map { it.url }
            servers.values.filter { old -> !webBinding(old, values.firstOrNull { it.id == old.id }) }
                .forEach { preloadPreference.forget(it.id); rememberedWeb.remove(it.id to it.epoch) }
            servers.clear()
            values.forEach { servers[it.id] = it }
            auth.reconcile()
            val newMounts = values.map { it.url }
            val mountsChanged = oldMounts.toSet() != newMounts.toSet()
            if (mountsChanged) allOrdinaryPanes().forEach { it.updateMounts(values) }
            pageTasks.reconcile(mountsChanged)
            panes
                .toList()
                .filter { !webBinding(it.server, servers[it.server.id]) ||
                    MountPolicy.nestedMounts(it.server.url, oldMounts) != MountPolicy.nestedMounts(it.server.url, newMounts) }
                .forEach(::discard)
            verified.removeAll { (id, e) ->
                servers[id]?.let { it.epoch != e || !it.selected || it.cleanup != null } != false
            }
            if (screen == "web" && panes.isEmpty()) {
                // A renderer may have exited while presentation was suspended. Reuse a surviving
                // displayed tab, never an unshown preload. The resume checks still gate attachment.
                val retained = pageTasks.retainedPane(activeTabId)
                if (retained == null) {
                    screen = "home"; current = null; activeTabId = null
                } else {
                    panes += retained
                    activeTabId = pageTasks.tabId(retained)
                    current = retained.server.id
                }
            }
            scopes()
            configureSync()
            values.filter { it.cleanup != null }.forEach(::cleanup)
            if (ready) {
                if (settingsChanged || (renderAfter && screen != "web" && (screen != "reader" || pages.needsDisplay())))
                    render()
                if (recordsChanged) localManager.refreshServers()
                if (canRequestWeb) restoreCurrent()
                done()
            }
        }
    }

    internal fun restoreCurrent(readerReady: ((Boolean) -> Unit)? = null) {
        val s = current?.let(servers::get) ?: return
        if (!canRequestWeb || screen !in setOf("reader", "inbox", "auth") || !s.selected || s.cleanup != null) return
        if (online && s.user != null) {
            val firstAttempt = attempted.add(s.id to s.epoch)
            if (!firstAttempt && readerReady == null) return
        }
        auth.restore(s, online, readerReady)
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
        val wasRestoring = restoreLayout
        restoreLayout = global.optJSONObject("restoreLayout")?.optBoolean("value") == true
        if (!restoreLayout) prefs.edit().remove("layout").apply()
        else if (!wasRestoring && pageTasks.openedTabs().isNotEmpty()) rememberLayout()
        if (wasRestoring && !restoreLayout) cancelLayoutContinuation()
        if (changed || panes.size > visiblePaneLimit) {
            fitVisiblePanes()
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
        maybeAutomaticPreload()
    }

    internal val policyGeneration get() = restorePass

    internal fun policyChanged(enablePreload: Boolean = false, expectedGeneration: Long = restorePass) {
        if (expectedGeneration != restorePass) return
        val pass = expectedGeneration
        core.request(cmd("policy.get", "scope" to "global")) { r ->
            if (r.optBoolean("ok") && ready && restorePass == pass) {
                applyGlobal(r.getJSONObject("data").getJSONObject("settings"), enablePreload)
                scopes(); facts(); sync.resume(); configureSync(force = true)
            }
        }
    }

    private fun rememberLayout(manager: Boolean = screen != "web") {
        if (!restoreLayout || checkingLayout || tearingDownPages || isDestroyed || isFinishing) return
        val tabs = pageTasks.layoutTabs()
        val editor = prefs.edit()
        if (tabs.isEmpty()) editor.remove("layout")
        else {
            val ids = tabs.map { it.id }.toSet()
            val visible = panes.mapNotNull(pageTasks::tabId).filter { it in ids }
            editor.putString("layout", MobileLayout(tabs, activeTabId?.takeIf { it in ids }, visible, manager, splitPercent).encode())
        }
        editor.apply()
    }

    internal fun tabRemoved() {
        if (!tearingDownPages) rememberLayout(manager = screen != "web" && !pageTasks.hasBundledWindow)
    }

    internal fun bundledTabsChanged(id: String?, presented: Boolean) {
        if (id != null) activeTabId = id
        rememberLayout(manager = !presented)
    }

    private fun savedLayout(): MobileLayout? = if (restoreLayout)
        MobileLayout.decode(prefs.getString("layout", null), servers) else null

    private fun maybeRestoreLayout(byUser: Boolean = false) {
        if (checkingLayout || !canRequestWeb || !byUser && autoLayoutBlocked || screen != "home" ||
            pageTasks.any || !online || !webNetworkReady) return
        val saved = savedLayout() ?: return
        checkingLayout = true
        splitPercent = saved.split
        val groups = if (BrowserEdition.bundled) saved.tabs.groupBy { it.server.id }.values.toList()
            else saved.tabs.map { listOf(it) }
        pageTasks.restoringOrder(saved.tabs.map { it.id })
        // Restore the full ordered tab set without stealing focus, never choosing a login mode.
        fun next(index: Int) {
            if (!checkingLayout || !canRequestWeb || screen != "home") { checkingLayout = false; return }
            if (index < groups.size) {
                val group = groups[index]
                val tab = group.first()
                pageTasks.start(tab.server, present = false, existingOnly = true, savedId = tab.id,
                    group = group.map { it.id }, selected = saved.active) { next(index + 1) }
                return
            }
            val live = pageTasks.layoutTabs().map { it.id }
            val focus = saved.active?.takeIf { it in live } ?: live.lastOrNull()
            activeTabId = focus
            if (focus != null && (!saved.manager || byUser)) {
                val visible = saved.visible.filter { it in live }
                if (!BrowserEdition.bundled && visiblePaneLimit > 1 && focus in visible && visible.size == 2) {
                    pageTasks.activate(visible.first())
                    pageTasks.activate(visible.last(), beside = true)
                    if (focus == visible.first()) pageTasks.activate(focus)
                } else pageTasks.activate(focus)
            }
            checkingLayout = false
            if (live.isNotEmpty()) rememberLayout(manager = saved.manager && !byUser)
            localManager.refreshTabs()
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
        if (readerIntent != null && (dest != "reader" || readerIntent.id != id || !webBinding(readerIntent, servers[id]))) return
        if (restoring && dest in setOf("auth", "reader", "inbox", "web")) {
            notice("正在核对连接，请稍后重试。", "Checking the connection. Retry shortly."); return
        }
        if (dest != "web" && !confirmed && panes.any { !it.canKeepInBackground || !pageTasks.contains(it) }) {
            val visit = generation
            ui.confirm(
                t("离开网页？", "Leave the page?"),
                t(
                    "未提交的输入可能丢失。登录和站点数据将保留。",
                    "Unsubmitted input may be lost. Sign-in and site storage are kept.",
                ),
                t("离开", "Leave"),
            ) {
                if (readerIntent == null || visit == generation) navigate(dest, id, topic, true, readerIntent)
            }
            return
        }
        if (screen in setOf("reader", "inbox") || (screen == "auth" && (dest != "auth" || current != id))) auth.abort()
        current?.let { previous ->
            if (current != id || dest !in setOf("auth", "reader", "inbox")) verified.removeIf { it.first == previous }
            attempted.removeIf { it.first == previous }
        }
        pages.invalidate()
        if (dest != "web") {
            cancelLayoutContinuation()
            pageTasks.cancelPendingWindows()
            if (panes.isNotEmpty()) {
                rememberLayout(manager = true)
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
        secureIfSensitive()
        refreshWebRendering()
        if (retainedContent && !locked() && (!ready || blockedUntilReload)) return
        if (screen == "home" && canRequestWeb && !nativeHome && localManager.mounted) return
        if (localManager.mounted) localManager.close()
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
        webTitle = null
        if (!ready) return
        if (blockedUntilReload || (launcherReturn && pageTasks.hasBundledWindow)) {
            val progress = ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
                isIndeterminate = true
                indeterminateTintList = android.content.res.ColorStateList.valueOf(ui.accent)
                contentDescription = t("正在核对连接…", "Checking connection…")
            }
            shell.addView(progress, LinearLayout.LayoutParams(-1, ui.dp(4)))
            return
        }
        if (screen == "home" && !nativeHome && localManager.attach(shell)) {
            if (pendingDownloads) { pendingDownloads = false; localManager.downloads() }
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
        val activePane = selectedPane()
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
            bar.addView(ui.icon(android.R.drawable.ic_menu_view, t("本机管理工作台", "Local manager"), localManager::retry))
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
            webTitle = title
            tabCountButton = ui.button("0") { showTabOverview() }.apply {
                layoutParams = LinearLayout.LayoutParams(ui.dp(48), ui.dp(48))
                minimumWidth = ui.dp(48); minimumHeight = ui.dp(48)
                setPadding(0, 0, 0, 0); setTextSize(14f)
                background = tabBackground(true)
                contentDescription = t("打开标签总览", "Open tab overview")
            }
            bar.addView(tabCountButton)
            bar.addView(ui.icon(android.R.drawable.ic_menu_more, t("网页操作", "Page actions")) {
                selectedPane()?.let(::paneMenu) ?: showTabOverview()
            })
            if (wide && panes.size < visiblePaneLimit)
                bar.addView(ui.icon(android.R.drawable.ic_input_add, t("并排打开新标签", "Open a new tab beside")) {
                    chooseServer(newTab = true, beside = true)
                })
            else bar.addView(ui.icon(android.R.drawable.ic_input_add, t("新建网页标签", "New site tab")) {
                chooseServer(newTab = true)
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

    internal fun useManager() {
        nativeHome = false
        render()
    }

    internal fun useNativeHome(downloads: Boolean = false) {
        if (!canRequestWeb || screen != "home") return
        nativeHome = true
        render()
        if (downloads) pageDialog = DownloadCenter.show(this)
    }

    private fun showDownloads() {
        if (!canRequestWeb) return
        if (screen != "home") {
            pendingDownloads = true
            navigate("home")
        }
        if (screen != "home") return
        if (!localManager.mounted) {
            pendingDownloads = false
            pageDialog = DownloadCenter.show(this)
        } else if (pendingDownloads) {
            pendingDownloads = false
            localManager.downloads()
        }
    }
    private fun home(body: LinearLayout) {
        val shortcuts = ui.row()
        shortcuts.addView(ui.button(t("下载中心", "Downloads"), ::showDownloads).also(ui::stretch))
        val count = pageTasks.openedTabs().size
        if (count > 0) shortcuts.addView(ui.button(t("网页标签 ($count)", "Site tabs ($count)"), ::showTabOverview).also(ui::stretch))
        body.addView(shortcuts)
        if (count > 0) addTabStrip(body)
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
            body.addView(ui.panel().apply {
                addView(ui.text(t("尚未添加服务器。", "No servers yet."), 17, true))
                addView(ui.text(t("添加服务器地址，即可在应用内打开网页。",
                    "Add a server address to open its site in the app."), 14, muted = true))
                ui.gap(this, 12)
                addView(ui.primary(t("添加服务器", "Add server"), ::add), -1, -2)
            })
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
        val saved = if (!pageTasks.any) savedLayout() else null
        if (saved != null) body.addView(ui.button(
            t("恢复工作区：", "Restore workspace: ") + saved.tabs.joinToString(" + ") { it.server.name }
        ) { maybeRestoreLayout(true) }, -2, -2)
        if (BrowserEdition.bundled) {
            body.addView(ui.text(t(
                "内置 GeckoView，无需系统 WebView。各服务器独立保存登录状态。",
                "Bundled GeckoView. Sign-in is stored separately for each server.",
            ), 14, false, true))
        }
    }

    private fun serverRow(body: LinearLayout, s: Server) {
        val card = ui.panel()
        body.addView(card, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = ui.dp(12) })
        val identity = ui.column().apply {
            addView(ui.section(s.name).apply {
                setPadding(0, 0, 0, ui.dp(2))
                maxLines = 2
                ellipsize = android.text.TextUtils.TruncateAt.END
            })
            addView(ui.text(s.url, 14, muted = true).apply {
                maxLines = 2
                ellipsize = android.text.TextUtils.TruncateAt.END
            })
        }
card.addView(ui.row().apply {
    gravity=Gravity.TOP
    addView(identity.also(ui::stretch))
    addView(ui.icon(android.R.drawable.ic_menu_more,t("管理 ","Manage ")+s.name){actions(s)})
})
val chinese=t("zh","en")=="zh"
val loginState=LoginStatus.state(s,locked(),online)
val connection=when { s.cleanup!=null -> t("清理中","Cleaning up"); !s.selected -> t("未连接","Disconnected"); !online -> t("已选择，离线","Selected, offline"); else -> t("已选择","Selected") }
val label=connection+" · "+LoginStatus.label(loginState,s.user,chinese)
val mark=when(loginState) {
    "verified" -> NativeUi.ConnectionMark.VERIFIED
    "disconnected" -> NativeUi.ConnectionMark.INACTIVE
    "unverified","webUnknown","checking" -> NativeUi.ConnectionMark.SELECTED
    else -> NativeUi.ConnectionMark.ATTENTION
        }
        ui.gap(card, 6)
        card.addView(ui.connectionState(label, mark))
        ui.transportWarning(s)?.let { ui.gap(card, 8); card.addView(it) }
        pageTasks.status(s.id)?.let { card.addView(ui.text(it, 14, muted = true)) }
        ui.gap(card, 10)
        val action = when {
            s.cleanup != null -> t("继续清理", "Retry cleanup")
            pageTasks.hasPreload(s.id) -> t("打开预加载网页", "Open preloaded site")
            else -> t("打开网页", "Open site")
        }
        val primary = ui.primary(action) {
            when {
                s.cleanup != null -> cleanup(s)
                s.selected -> open(s)
                else -> connect(s, openAfter = true)
            }
        }.apply {
            tag = s.id
            contentDescription = "$action, ${s.name}"
        }
        if (s.selected || s.cleanup != null) {
            card.addView(primary, -1, -2)
        } else {
            val connectOnly = ui.button(t("仅连接", "Connect only")) { connect(s) }
            val config = resources.configuration
            if (config.screenWidthDp < 360 || config.fontScale > 1.15f) {
                card.addView(primary, -1, -2)
                card.addView(connectOnly, -1, -2)
            } else card.addView(ui.row().apply {
                addView(primary, LinearLayout.LayoutParams(0, -2, 1.25f).apply { marginEnd = ui.dp(8) })
                addView(connectOnly.also(ui::stretch))
            })
        }
        if (s.cleanup == null) card.addView(ui.button(
            if (!s.selected) t("连接并原生登录", "Connect and sign in natively")
            else if (loginState == "verified") t("账号与自动登录", "Account and startup sign-in")
            else t("原生登录", "Native sign-in")) { openAccount(s) })
card.addView(ui.text(LoginStatus.source(s.loginMode,chinese)+" · "+LoginStatus.checkedAt(s.verifiedAt,chinese),14,muted=true))
card.addView(ui.text(notificationState(s),14,muted=true))
    }

    internal fun openAccount(s: Server) {
        if (!canRequestWeb || s.cleanup != null || !sameAccountScope(s, servers[s.id])) return
        if (s.selected) navigate("auth", s.id) else connect(s, authAfter = true)
    }

    private fun connect(s: Server, openAfter: Boolean = false, authAfter: Boolean = false,
                        done: ((JSONObject) -> Unit)? = null) {
        if (!canRequestWeb || s.cleanup != null || servers[s.id] != s || s.selected) {
            done?.invoke(managerFailure("operationNotAllowed")); return
        }
        val visit = generation
        if (openAfter) {
            startup.cancel()
            skipAutomaticPreload(s.id)
        }
        changeRegistration(cmd("connect", "serverId" to s.id), done) { reply ->
            val connected = runCatching { Server.parse(reply.getJSONObject("data")) }.getOrNull()
            val current = servers[s.id] ?: return@changeRegistration
            if (visit != generation || !canRequestWeb || connected == null || !webBinding(s, current) ||
                !webBinding(connected, current)) return@changeRegistration
            when {
                authAfter -> navigate("auth", current.id)
                openAfter -> open(current)
                !pageTasks.hasPage(current.id) -> {
                    preloadPreference.offer(current)
                    maybeAutomaticPreload()
                }
            }
        }
    }

    private fun disconnect(s: Server, done: ((JSONObject) -> Unit)? = null) {
        if (!canRequestWeb || !webBinding(s, servers[s.id])) {
            done?.invoke(managerFailure("operationNotAllowed")); return
        }
        generation++ // Invalidate an earlier asynchronous open before revoking this server.
        revokeServerWeb(s)
        BrowserEdition.requestClose(this, s.profile)
        changeRegistration(cmd("disconnect", "serverId" to s.id), done) {
            if (current == s.id) auth.abort()
            verified.remove(s.id to s.epoch)
        }
    }

    private fun add() {
        val b = ui.column()
        val url =
            ui.field(
                "https://nf.example/team/",
                "",
                InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI,
                2048,
            ).apply { id = View.generateViewId() }
        val name = ui.field("", max = 192).apply { id = View.generateViewId() }
        b.addView(ui.text(t("挂载地址", "Mount address"), 14, true).apply { labelFor = url.id })
        b.addView(url)
        val warning = ui.transportWarning().apply {
            visibility = View.GONE
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        b.addView(warning)
        val inspect = Runnable {
            val draft = url.text.toString().trim()
            if (!url.isAttachedToWindow || !showHttpWarning(draft)) return@Runnable
            if (MountPolicy.parse(draft) == null) {
                warning.visibility = View.VISIBLE
                return@Runnable
            }
            core.request(cmd("network.inspect", "url" to draft)) { reply ->
                if (url.isAttachedToWindow && url.text.toString().trim() == draft) {
                    val result = reply.optJSONObject("data").takeIf { reply.opt("ok") == true }
                    warning.visibility = if (showHttpWarning(draft, result)) View.VISIBLE else View.GONE
                }
            }
        }
        url.addTextChangedListener(object : android.text.TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) = Unit
            override fun afterTextChanged(s: android.text.Editable?) {
                url.removeCallbacks(inspect)
                warning.visibility = View.GONE
                url.postDelayed(inspect, 150)
            }
        })
        ui.gap(b, 8)
        b.addView(ui.text(t("显示名称（可选）", "Display name (optional)"), 14, true).apply { labelFor = name.id })
        b.addView(name)
        val addDialog = ui.dialog(
            ui.formDialog(t("添加服务器", "Add server"), b)
                .setNegativeButton(android.R.string.cancel, null)
                .setPositiveButton(t("保存服务器", "Save server"), null)
        )
        addDialog.getButton(android.content.DialogInterface.BUTTON_POSITIVE).setOnClickListener {
            if (!canRequestWeb) return@setOnClickListener
            val label = name.text.toString().trim().ifEmpty { null }
            val command = cmd("add", "url" to url.text.toString().trim(), "name" to label)
            when (MobileManagerContract.validate(command)) {
                "invalidName" -> {
                    name.error = t("显示名称最多 96 个字符，不能包含控制字符。", "Use up to 96 characters without control characters.")
                    name.requestFocus()
                }
                null -> { addDialog.dismiss(); changeRegistration(command) }
                else -> {
                    url.error = t("请输入无账号、查询串或片段的 HTTP 或 HTTPS 挂载地址。",
                        "Enter an HTTP or HTTPS mount without credentials, query or fragment.")
                    url.requestFocus()
                }
            }
        }
    }

    private fun rename(s: Server) {
        val name = ui.field("", s.name, max = 192).apply { id = View.generateViewId() }
        val content = ui.column().apply {
            addView(ui.text(s.url, 14, muted = true))
            ui.gap(this, 8)
            addView(ui.text(t("显示名称", "Display name"), 14, true).apply { labelFor = name.id })
            addView(name)
        }
        val dialog = ui.dialog(ui.formDialog(t("重命名服务器", "Rename server"), content)
            .setNegativeButton(android.R.string.cancel, null)
            .setPositiveButton(t("保存名称", "Save name"), null))
        dialog.getButton(android.content.DialogInterface.BUTTON_POSITIVE).setOnClickListener {
            val request = cmd("rename", "serverId" to s.id, "name" to name.text.toString().trim())
            if (MobileManagerContract.validate(request) != null) {
                name.error = t("请输入 1–96 个字符的显示名称。", "Enter a display name of 1–96 characters.")
                return@setOnClickListener
            }
            dialog.dismiss()
            if (canRequestWeb && servers[s.id] == s) changeRegistration(request)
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
                options[t("打开网页", "Open site")] = { open(s) }
                options[t("预加载网页", "Preload site")] = {
                    if (s.id to s.epoch in rememberedWeb) preload(s)
                    else ui.confirm(t("预加载网页？", "Preload this site?"), t(
                        "将使用这台服务器的独立网页分区。网页会话需单独核验，可与原生登录并用。",
                        "The site will use its own isolated storage. Website sessions require independent verification and may coexist with native sign-in."),
                        t("预加载网页", "Preload site")) { preload(s) }
                }
            }
            options[t("原生登录与自动登录", "Native and startup sign-in")] = { openAccount(s) }
            options[t("只读历史", "Read-only history")] = { pages.chooseReader(s) }
            options[t("断开连接", "Disconnect")] = { disconnect(s) }
        }
        if (!s.selected) options[t("连接并原生登录", "Connect and sign in natively")] = { openAccount(s) }
        options[t("刷新登录状态", "Refresh sign-in status")] = { reload { serviceActions() } }
        options[t("此服务器提醒", "Server alerts")] = { navigate("settingsCategory", s.id, SettingsGroup.NOTIFICATIONS.key) }
        options[t("此服务器设置", "Server settings")] = { navigate("settings", s.id) }
        options[t("收件箱", "Inbox")] = { navigate("inbox", s.id) }
        options[t("重命名", "Rename")] = { rename(s) }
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

    private fun retire(s: Server, remove: Boolean, done: ((JSONObject) -> Unit)? = null) {
        val label = if (remove) t("移除服务器", "Remove server") else t("退出此账号", "Sign out")
        var confirmed = false
        val confirmation = ui.confirm(
            label,
            s.name + "\n" + s.url + "\n" + t(
                "将清除此服务器的登录、站点数据和私有缓存。其他服务器不受影响。",
                "This removes this server’s sign-in, site data and private cache. Other servers are unaffected.",
            ),
            label,
        ) {
            confirmed = true
            val currentServer = servers[s.id]
            if (!canRequestWeb || (done != null && !localManager.active) || currentServer == null ||
                currentServer.profile != s.profile || currentServer.epoch != s.epoch || currentServer.user != s.user ||
                currentServer.name != s.name || currentServer.url != s.url || currentServer.cleanup != null) {
                done?.invoke(managerFailure("decisionCancelled")); return@confirm
            }
            generation++ // A stale open must not reserve the old profile after this action.
            revokeServerWeb(s)
            BrowserEdition.requestClose(this, s.profile)
            // Registry reload owns the cleanup intent. Only cleanup() can acknowledge a retired partition.
            changeRegistration(cmd(if (remove) "remove" else "logout", "serverId" to s.id), done)
        }
        if (done != null) localManager.trackConfirmation(confirmation) {
            if (!confirmed) done(managerFailure("decisionCancelled"))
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
        cancelLayoutContinuation()
        if (s.id to s.epoch !in rememberedWeb && !pageTasks.hasPreload(s.id)) notice(
            "首次打开会选定网页登录；改用原生验证前须先退出账号。",
            "The first open chooses website sign-in. Sign out before switching to native sign-in.")
        pageTasks.start(s, present = true, beside = beside, newTab = newTab || !pageTasks.hasPreload(s.id), done = done)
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
        if (startup.take(true) && screen == "home") {
            maybeRestoreLayout()
            unopenedServers().forEach(preloadPreference::offer)
        }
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

    internal fun cancelLayoutContinuation() {
        checkingLayout = false; autoLayoutBlocked = true
        pendingSite = null
    }

    internal fun presentTaskPane(p: SitePane, beside: Boolean): Boolean {
        if (!canRequestWeb || !webNetworkReady || !webBinding(p.server, servers[p.server.id]) || p.closed) return false
        if (p !in panes) {
            val retiring = if (beside && wide) {
                if (panes.size >= visiblePaneLimit) return false
                emptyList()
            } else {
                // Temporary shares and identity-provider windows cannot be parked as ordinary tabs.
                val sensitive = panes.filterNot { it.canKeepInBackground && pageTasks.contains(it) }
                panes.forEach { it.setPresented(false) }
                panes.clear()
                sensitive
            }
            if (screen == "auth") auth.abort()
            pages.invalidate()
            panes += p
            retiring.forEach(::discard)
        }
        activeTabId = pageTasks.tabId(p) ?: activeTabId
        generation++
        screen = "web"; current = p.server.id; narrator = null; settingsCategoryKey = null
        render(); scopes(); rememberLayout()
        return true
    }

    internal fun webReserved(s: Server) { rememberedWeb += s.id to s.epoch }

    internal fun destroyTaskPane(p: SitePane) {
        parents.remove(p)
        parents.entries.removeIf { it.value === p }
        files.invalidateView(p.web)
        if (panes.remove(p)) paneLayoutDirty = true
        labels.remove(p); p.destroy()
    }

    internal fun refreshManagerTabs() = localManager.refreshTabs()
    internal fun webStateChanged() {
        if (tearingDownPages) return
        localManager.refreshTabs()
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
            ui.dialogBuilder().setTitle(if (beside) t("并排打开新标签", "Open a new tab beside")
                else t("新建网页标签", "New site tab")).setItems(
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
            val item = ui.panel().apply {
                minimumHeight = ui.dp(96)
                isSelected = tab.id == activeTabId
                if (isSelected) background = tabBackground(true)
            }
            val identity = ui.column()
            identity.addView(ui.text(tab.serverName, 16, true).apply {
                maxLines = 2
                ellipsize = android.text.TextUtils.TruncateAt.END
            })
            identity.addView(ui.text(tabStatus(tab), 14, muted = true))
            item.addView(identity)
            val actions = ui.row().apply { gravity = Gravity.END or Gravity.CENTER_VERTICAL }
            val server = servers[tab.serverId]
            actions.addView(ui.button(t("打开", "Open")) {
                dialog?.dismiss()
                pageTasks.activate(tab.id)
            }.also(ui::stretch))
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
            content.addView(item, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = ui.dp(8) })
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
                maxWidth = ui.dp(200)
                ellipsize = android.text.TextUtils.TruncateAt.END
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
        webTitle?.text = pane.server.name
        refreshTabChrome()
        rememberLayout()
        refreshWebRendering()
    }
    private fun webLayout(shell: LinearLayout) {
        // In short landscape windows keep the tab counter and overview in the toolbar;
        // the two-line strip would otherwise leave less than 200 dp for the document.
        if (resources.configuration.screenHeightDp in 1..419) addProgressIndicator(shell) else addTabStrip(shell)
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
            val label = ui.text("", 13, false, true)
            labels[p] = label
            if (wide) {
                val bar = ui.toolbar()
                val identity = ui.column()
                ui.stretch(identity)
                identity.addView(ui.text(p.server.name, 16, true).apply {
                    maxLines = 2
                    ellipsize = android.text.TextUtils.TruncateAt.END
                })
                identity.addView(label)
                bar.addView(identity)
                bar.addView(ui.icon(android.R.drawable.ic_menu_more, t("网页操作", "Page actions")) { paneMenu(p) })
                bar.addView(ui.icon(android.R.drawable.ic_menu_close_clear_cancel, t("关闭窗格", "Close pane")) { confirmClose(p) })
                box.addView(bar)
            } else {
                // Keep the identity warning without duplicating the page title and menu on phones.
                label.setBackgroundColor(ui.surface)
                label.setPaddingRelative(ui.dp(16), ui.dp(3), ui.dp(16), ui.dp(5))
                box.addView(label)
            }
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
        options[t("下载中心", "Downloads")] = { showDownloads() }
        options[t("设置", "Settings")] = { navigate("settings", p.server.id) }
        options[t("刷新原页", "Reload site")] = { p.web.reload() }
        if (!p.publicPage) options[t("同步网页登录", "Sync website sign-in")] = { p.retryWebSessionSync() }
        if (!p.publicPage)
            options[t("保存公开文件", "Save public file")] = {
                ui.prompt(t("保存公开文件", "Save public file"), p.server.url, max = 2048) {
                    val scope = p.fileScope
                    if (scope != null && p.ownsPublicGet(it))
                        files.saveGet(p.web, scope, it, ownerProven = true, repeatable = true)
                    else notice("文件不属于此服务器的挂载。", "File outside this server mount.")
                }
            }
        if (!wide) options[t("关闭网页", "Close page")] = { confirmClose(p) }
        menu(p.server.name, options)
    }

    private fun discard(p: SitePane) {
        destroyTaskPane(p)
        pageTasks.forget(p)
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
        if (pane !in panes) {
            // Retain a retryable error for a failed preload, never a dead, previously shown WebView.
            if (!pageTasks.failUnpresented(pane)) discard(pane)
            return
        }
        val closingId = pageTasks.tabId(pane)
        val opener = parents[pane]?.takeIf { !it.closed && pageTasks.contains(it) && webBinding(it.server, servers[it.server.id]) }
        if (opener != null && panes.size == 1) panes += opener
        discard(pane)
        if (opener != null && opener in panes) {
            current = opener.server.id
            activeTabId = pageTasks.tabId(opener)
        } else if (closingId == activeTabId) activeTabId = pageTasks.tabs().lastOrNull { pageTasks.wasOpened(it.id) }?.id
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
        if (pane in panes) secureIfSensitive()
        if (!pane.committed) files.invalidateView(pane.web)
        labels[pane]?.text = when {
            pane.publicPage -> t("公开页，临时分区", "Public page, temporary profile")
            pane.atIdentityProvider -> t("外部身份提供者", "External identity provider")
            else -> t("原页身份未验证", "Site identity unverified")
        }
        pane.taskToken?.let { pageTasks.paneChanged(pane, it) }
    }

    override fun loadFailed(pane: SitePane) { if (pane !in panes) pageTasks.failUnpresented(pane) }

    override fun popup(parent: SitePane, result: Message): Boolean {
        if (!interactive(parent) || !pageTasks.contains(parent) || pageTasks.allPanes().size >= PageRegistry.MAX_LIVE_TABS) return false
        val tx = result.obj as? WebView.WebViewTransport ?: return false
        val child = runCatching {
            SitePane.new(this, parent.server, servers.values.toList(), this, proxyOwner,
                taskToken = java.util.UUID.randomUUID().toString().replace("-", ""), grant = parent.grant)
        }.getOrNull() ?: return false
        return runCatching {
            child.armPopup(parent)
            check(pageTasks.adopt(parent, child))
            showChild(parent, child)
            tx.webView = child.web
            result.sendToTarget()
            true
        }.getOrElse {
            if (pageTasks.contains(child)) close(child) else child.destroy()
            false
        }
    }

    private fun showChild(parent: SitePane, child: SitePane) {
        parents[child] = parent
        if (panes.size >= visiblePaneLimit) {
            panes.toList().filterNot(pageTasks::contains).forEach(::discard)
            panes.forEach { it.setPresented(false) }
            panes.clear()
        }
        panes += child
        activeTabId = pageTasks.tabId(child)
        current = child.server.id
        screen = "web"
        render(); scopes()
        if (!child.publicPage) rememberLayout()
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
                showChild(parent, p)
                p.load(url)
            }
                .onFailure { notice("无法建立临时分区。", "Temporary profile unavailable.") }
        }
    }

    override fun downloadPublicMarkdown(parent: SitePane, url: String) {
        if (!interactive(parent)) return
        val scope = parent.fileScope
        if (scope == null || !parent.ownsPublicDownload(url)) {
            notice("无法验证此文件链接。文件未请求。", "Could not verify this file link. No file was requested.")
            return
        }
        files.saveGet(parent.web, scope, url, ownerProven = true, repeatable = true)
    }

    override fun siteLink(parent: SitePane, url: String) {
        if (!interactive(parent) || !parent.committed || !parent.canKeepInBackground) return
        val document = parent.doc.get()
        openRegisteredPage(url) { interactive(parent) && parent.doc.get() == document && parent.canKeepInBackground }
    }

    // Gecko may hand off a user gesture before the manager is resumed. Keep it only in
    // memory, and recheck the exact binding and longest mount after the refresh.
    internal fun openRegisteredPage(url: String, sourceCurrent: () -> Boolean) {
        if (locked() || isDestroyed || isFinishing) return
        val mounts = servers.values.map { it.url }
        val mount = MountPolicy.registeredMount(url, mounts) ?: return
        val server = servers.values.singleOrNull { it.url == mount } ?: return
        if (!MountPolicy.siteLink(mount, url, mounts)) return
        pendingSite = SiteRequest(server, url, android.os.SystemClock.elapsedRealtime() + 15_000, sourceCurrent)
        consumePendingSite()
    }

    private fun consumePendingSite() {
        val request = pendingSite ?: return
        if (!canPresentWeb || !webNetworkReady) return
        pendingSite = null
        if (android.os.SystemClock.elapsedRealtime() > request.deadline || !webTransportUsable() || !request.sourceCurrent()) return
        val server = request.server
        if (!webBinding(server, servers[server.id]) ||
            !MountPolicy.siteLink(server.url, request.url, servers.values.map { it.url })) {
            notice("请先连接目标服务器。", "Connect to the destination server first.")
            return
        }
        startup.cancel(); cancelLayoutContinuation()
        pageTasks.start(server, present = true, newTab = true, target = request.url)
    }

    override fun external(parent: SitePane, url: String) {
        if (!interactive(parent)) return
        val uri = MountPolicy.networkUri(url) ?: return
        val owner = MountPolicy.parse(parent.server.url) ?: return
        val others = servers.values.filter { it.id != parent.server.id }.mapNotNull { MountPolicy.parse(it.url) }
        if (owner.sameOrigin(uri) || others.any { it.sameOrigin(uri) }) return
        val browser = owner.externalBrowserUrl(url, others) != null
        val identity = MountPolicy.secureUri(url) != null
        if (!browser && !identity) return
        val doc = parent.doc.get()
        pageDialog?.dismiss()
        val prompt = ui.dialogBuilder().setTitle(t("打开外部链接？", "Open external link?"))
            .setMessage("${uri.scheme}://${uri.rawAuthority}\n" + t(
                "仅在认识该域名时继续。外部浏览器使用自己的账号与网络设置。",
                "Continue only if you recognize this domain. Your browser uses its own accounts and network settings."))
            .setNegativeButton(android.R.string.cancel, null)
        if (identity) prompt.setNeutralButton(t("在此登录", "Sign in here")) { _, _ ->
            if (interactive(parent) && parent.doc.get() == doc) parent.allowIdpOnce(url)
        }
        if (browser) prompt.setPositiveButton(t("外部浏览器", "Open browser")) { _, _ ->
            if (interactive(parent) && parent.doc.get() == doc) parent.openExternal(url)
        }
        pageDialog = ui.dialog(prompt)
    }

    override fun choose(
        pane: SitePane,
        params: WebChromeClient.FileChooserParams,
        reply: ValueCallback<Array<Uri>>,
    ): Boolean {
        if (!interactive(pane)) { reply.onReceiveValue(null); return true }
        return files.chooseUpload(pane.web, pane.fileScope, params, reply, ownerProven = pane.consumeFileGesture())
    }

    override fun download(url: String?) = files.unsupportedWebDownload(url)

    internal fun notificationState(server: Server? = null): String {
        val state = when {
            !systemNotificationsEnabled -> t("本机系统通知已关闭", "Device system notifications are off")
            !notifications.permissionGranted() -> t("Android 通知权限未开启", "Android notification permission is off")
            !ready && !backgroundEligible() -> t("接收已暂停，等待系统调度或返回前台", "Reception paused; awaiting an Android job or foreground return")
            !online -> t("离线，回前台后补读", "Offline; catch up when the app is active")
            server != null && (!server.selected || server.cleanup != null || server.loginState != "verified") ->
                t("账号待核验，提醒暂停", "Account needs verification; alerts paused")
            else -> t("前台接收；后台由 Android 调度，可能暂停", "Foreground delivery; Android schedules and may pause background sync")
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

    private fun handleNotification(open: NoticeOpen) {
        val server = servers.values.singleOrNull(open::owns)
        if (server == null) {
            // Cold start without restoreSelected: never connect implicitly or redirect a stale
            // card to a replacement account. A matching offline inbox remains locked.
            servers.values.singleOrNull { s ->
                !s.selected && s.cleanup == null && s.user != null &&
                    NoticeId.epochOf(open.owner, SecretScope.serverHash(s.id)) == s.epoch
            }?.let { navigate("inbox", it.id) }
            notice("提醒的账号已不可用，请重新连接。", "The alert's account is no longer available. Reconnect first.")
            return
        }
        val visit = ++noticeVisit
        val stamp = generation
        fun current() = canRequestWeb && stamp == generation && visit == noticeVisit && webBinding(server, servers[server.id])
        fun inbox() {
            if (!current()) return
            navigate("inbox", server.id)
            notice("请在收件箱复核此提醒。不会自动重试。", "Review this alert in the inbox. It will not be retried.")
        }
        if (!online || open.expiredButton) { inbox(); return }
        sync.verify(server, ::current) { ok ->
            if (!ok || !current()) { inbox(); return@verify }
            if (open.verb == null) { pages.viewAction(open.id); return@verify }
            // The action button itself was the user's single-item gesture. Re-read the effective
            // server override, not the global default. Rust rechecks ownership and consumes once.
            core.request(cmd("policy.get", "scope" to "server", "serverId" to server.id)) { policy ->
                val data = policy.optJSONObject("data")
                if (!current() || !online || !notifications.allowed() || policy.opt("ok") != true ||
                    data?.opt("serverId") != server.id || data.optJSONObject("settings")?.enabled("allowApprove") != true ||
                    !open.canDecide(server, SystemClock.elapsedRealtime())) { inbox(); return@request }
                core.nativeRequest(cmd("service.decision", "serverId" to server.id, "authEpoch" to server.epoch,
                    "actionId" to open.id, "verb" to open.verb)) { reply ->
                    if (!current()) return@nativeRequest
                    val result = reply.optJSONObject("data")
                    if (reply.opt("ok") == true && result?.opt("status") == "success" && result.opt("retry") == false) {
                        notice("此权限请求已处理。", "Permission request handled.")
                        serviceActions()
                        if (screen == "inbox") pages.recheckInbox()
                    } else inbox()
                }
            }
        }
    }

    internal fun serviceActions() {
        val owner = if (foreground && screen in setOf("reader", "inbox", "auth")) current else null
        sync.tick(foreground, owner)
    }
}
