package dev.narrafork.connector

import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.os.UserManager
import androidx.annotation.OptIn
import java.lang.ref.WeakReference
import java.net.URI
import java.util.UUID
import org.json.JSONArray
import org.json.JSONObject
import org.mozilla.geckoview.AllowOrDeny
import org.mozilla.geckoview.ExperimentalGeckoViewApi
import org.mozilla.geckoview.GeckoPreferenceController
import org.mozilla.geckoview.GeckoResult
import org.mozilla.geckoview.GeckoRuntime
import org.mozilla.geckoview.GeckoRuntimeSettings
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoSessionSettings
import org.mozilla.geckoview.WebExtension
import org.mozilla.geckoview.WebExtensionController
import org.mozilla.geckoview.WebRequestError
import org.mozilla.geckoview.WebResponse

/** Safe diagnostic vocabulary; never include an exception message or a preference value. */
internal enum class EmbeddedTabState { CONNECTING, LOADING, LOADED, FAILED }

internal data class EmbeddedTabInfo(val id: String, val state: EmbeddedTabState, val progress: Int)

internal enum class EmbeddedFailure(val code: String) {
    STARTUP_TIMEOUT("startup_timeout"),
    LAUNCH_INVALID("launch_invalid"),
    RUNTIME_LINKAGE("runtime_linkage"),
    PROFILE_BUSY("profile_busy"),
    RUNTIME_START("runtime_start"),
    PREFS_MISMATCH("prefs_mismatch"),
    PREFS_READBACK("prefs_readback"),
    GUARD_IDENTITY("guard_identity"),
    GUARD_DISABLE("guard_disable"),
    GUARD_ENABLE("guard_enable"),
    GUARD_INSTALL("guard_install"),
    GUARD_SENDER("guard_sender"),
    GUARD_RECEIPT_INVALID("guard_receipt_invalid"),
    GUARD_DISCONNECTED("guard_disconnected"),
    GUARD_CONFIG_SEND("guard_config_send"),
    SESSION_OPEN("session_open"),
    CONTENT_CRASH("content_crash"),
    SHUTDOWN_RECEIPT_WRITE("shutdown_receipt_write"),
}

/** The only Gecko owner in :embeddedbrowser. All state transitions run on its main Looper. */
@OptIn(markerClass = [ExperimentalGeckoViewApi::class])
internal class EmbeddedPageOwner private constructor(
    private val app: Context,
    val launch: EmbeddedLaunch,
    val managed: Boolean,
    private var proxySource: IBinder?,
) {
    val token get() = launch.nonce
    val bound get() = managed
    private val main = Handler(Looper.getMainLooper())
    private val network = app.getSystemService(ConnectivityManager::class.java)
    private var window: EmbeddedBrowserActivity? = null
    private var everPresented = false
    private var renderingAttempted = false
    private var renderingRequested = false
    private var renderingEpoch = 0L
    // Finish a stopped task-stack entry on revocation without keeping its detached UI alive.
    private var lastWindow: WeakReference<EmbeddedBrowserActivity>? = null
    private var status = "正在验证网页网络配置…" to "Verifying browser network settings…"
    private var runtime: GeckoRuntime? = null
    private data class OwnedTab(
        val id: String,
        val session: GeckoSession,
        var state: EmbeddedTabState = EmbeddedTabState.CONNECTING,
        var progress: Int = 0,
        var canGoBack: Boolean = false,
        var message: Pair<String, String>? = null,
    )
    private val ownedTabs = linkedMapOf<String, OwnedTab>()
    val tabs: List<EmbeddedTabInfo> get() = ownedTabs.values.map { EmbeddedTabInfo(it.id, it.state, it.progress) }
    var currentTabId: String? = null
        private set
    private var port: WebExtension.Port? = null
    private var prefsReady = false
    private var guardReady = false
    private var guardConnectionsAllowed = false
    private var expectedPreferenceKeys: Set<String> = emptySet()
    private var failureReason: EmbeddedFailure? = null
    private var failedPreferenceKeys: List<String> = emptyList()
    var closing = false
        private set
    private var shutdownStarted = false
    private val guardStopTimeout = Runnable { finishClose() }
    private var screenRegistered = false
    private var networkRegistered = false
    private var admittedRoute: Network? = null
    private var routeConfirmed = false
    private var lastNotice = 0L
    private val startupTimeout = Runnable { fail(EmbeddedFailure.STARTUP_TIMEOUT, "网页安全配置未完成，已停止启动。", "Browser security setup timed out.") }
    private val shutdownTimeout = Runnable {
        emitState("shutdown-timeout")
        // A forced exit is not a storage-flush receipt. Only the real Gecko delegate writes one.
        EmbeddedBrowserProcess.exit(app)
    }
    private val screenReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF) closeBrowser()
        }
    }
    private val routes = object : ConnectivityManager.NetworkCallback() {
        // Use the event's identity, not a fresh snapshot: A -> B -> A is still a revocation,
        // even if both notifications wait behind Gecko startup on the main Looper.
        override fun onAvailable(network: Network) { if (network != admittedRoute) closeBrowser() }
        override fun onLost(network: Network) { if (network == admittedRoute) closeBrowser() }
        override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
            if (network != admittedRoute || !capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) {
                closeBrowser()
            } else if (!closing && !routeConfirmed) {
                routeConfirmed = true
                main.post { maybeOpenSession() } // let already-queued loss/replacement run first
            }
        }
    }

    private fun start() {
        try {
            // Install revocation listeners before the first eligibility check, not after navigation.
            val filter = IntentFilter(Intent.ACTION_SCREEN_OFF)
            if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(screenReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            else app.registerReceiver(screenReceiver, filter)
            screenRegistered = true
            val connectivity = requireNotNull(network)
            connectivity.registerDefaultNetworkCallback(routes, main)
            networkRegistered = true
            admittedRoute = connectivity.activeNetwork // captured once; this owner never migrates routes
            if (!enforceAdmission()) return
            main.postDelayed(startupTimeout, 45000)
            acquireAndStart(SystemClock.elapsedRealtime() + 3000)
        } catch (_: Exception) {
            fail(EmbeddedFailure.RUNTIME_START, "网页网络或安全配置不可用。", "Browser network or security settings are unavailable.")
        } catch (_: LinkageError) {
            fail(EmbeddedFailure.RUNTIME_LINKAGE, "内置引擎无法启动。", "The bundled engine could not start.")
        }
    }

    private fun enforceAdmission(): Boolean {
        if (closing || EmbeddedBrowserProcess.owner !== this) return false
        val sameRoute = runCatching {
            val original = admittedRoute ?: return@runCatching false
            val connectivity = network ?: return@runCatching false
            connectivity.activeNetwork == original && connectivity.getNetworkCapabilities(original)
                ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true
        }.getOrDefault(false)
        if (!unlocked(app) || !sameRoute || (managed && !EmbeddedPageBinding.isLive(token))) {
            closeBrowser()
            return false
        }
        return true
    }

    private fun acquireAndStart(deadline: Long) {
        if (!enforceAdmission()) return
        try {
            val lease = EmbeddedProfiles.tryLease(app)
            if (lease == null) {
                if (SystemClock.elapsedRealtime() < deadline) main.postDelayed({ acquireAndStart(deadline) }, 40)
                else fail(EmbeddedFailure.PROFILE_BUSY, "另一个网页仍在关闭，请稍后重试。", "Another browser is still closing. Try again shortly.")
                return
            }
            // A stale/cancelled launch may not claim or exit a PID that could serve a newer task.
            // Once claimed, however, keep this descriptor until process death, including on failure.
            try {
                if (managed) EmbeddedProfiles.claimTask(app, launch) else EmbeddedProfiles.claim(app, launch)
            } catch (e: Exception) {
                lease.close()
                throw e
            }
            EmbeddedBrowserProcess.lease = lease
            EmbeddedBrowserProcess.claimed = true
            if (!enforceAdmission()) return
            val expected = EmbeddedGeckoPreferences.expected(launch)
            expectedPreferenceKeys = expected.keys.toSet()
            EmbeddedGeckoPreferences.write(app, launch, expected)
            val settings = GeckoRuntimeSettings.Builder()
                .arguments(arrayOf("-profile", EmbeddedProfiles.profile(app, launch.server.profile).absolutePath))
                // Empty explicitly disables both DebugConfig logging and the default /tmp lookup.
                .configFilePath("")
                .remoteDebuggingEnabled(false)
                .debugLogging(false)
                .consoleOutput(false)
                .enterpriseRootsEnabled(true)
                .build()
            val engine = GeckoRuntime.create(app, settings)
            runtime = engine
            engine.setDelegate {
                // This callback runs only after nativeRun returns. Neither a close nor a timeout
                // records a completed shutdown. The lock is retained until the OS tears down this PID.
                try {
                    EmbeddedProfiles.recordShutdown(app, launch)
                } catch (_: Exception) {
                    failureReason = EmbeddedFailure.SHUTDOWN_RECEIPT_WRITE
                }
                closing = true
                shutdownStarted = true
                main.removeCallbacks(guardStopTimeout)
                finishWindow()
                releaseRendering()
                if (bound) EmbeddedPageBinding.end(app, token)
                emitState("shutdown")
                main.removeCallbacks(shutdownTimeout)
                EmbeddedBrowserProcess.exit(app)
            }
            emitState("starting")
            verifyPreferences(expected)
            prepareGuard(engine)
        } catch (_: Exception) {
            fail(EmbeddedFailure.RUNTIME_START, "内置引擎或独立存储无法启动。", "The bundled engine or its storage could not start.")
        } catch (_: LinkageError) {
            fail(EmbeddedFailure.RUNTIME_LINKAGE, "内置引擎无法加载。", "The bundled engine could not load.")
        }
    }

    private fun verifyPreferences(expected: Map<String, Any>) {
        // Main Looper satisfies @HandlerThread. No GeckoSession exists at this point.
        GeckoPreferenceController.getGeckoPrefs(expected.keys.toList()).accept({ preferences ->
            if (closing) return@accept
            val actual = preferences?.groupBy { it.pref }
            val mismatched = expected.filter { (name, value) ->
                val pref = actual?.get(name)?.singleOrNull()
                val type = when (value) {
                    is Boolean -> GeckoPreferenceController.PREF_TYPE_BOOL
                    is Int -> GeckoPreferenceController.PREF_TYPE_INT
                    is String -> GeckoPreferenceController.PREF_TYPE_STRING
                    else -> GeckoPreferenceController.PREF_TYPE_INVALID
                }
                pref == null || pref.type != type || pref.value != value
            }.keys
            if (preferences == null || preferences.size != expected.size || mismatched.isNotEmpty()) {
                fail(EmbeddedFailure.PREFS_MISMATCH, "代理配置读回不一致，网页未打开。", "Proxy readback did not match. The page was not opened.", mismatched)
                return@accept
            }
            prefsReady = true
            emitState("prefs-ready")
            maybeOpenSession()
        }, {
            if (!closing) fail(EmbeddedFailure.PREFS_READBACK, "无法核验代理配置，网页未打开。", "Proxy settings could not be verified.")
        })
    }

    private fun prepareGuard(engine: GeckoRuntime) {
        guardConnectionsAllowed = false
        val controller = engine.webExtensionController
        controller.ensureBuiltIn(GUARD_LOCATION, GUARD_ID).accept({ installed ->
            if (closing) return@accept
            if (installed == null || installed.id != GUARD_ID) {
                fail(EmbeddedFailure.GUARD_IDENTITY, "请求过滤器身份不符。", "Request guard identity did not match.")
                return@accept
            }
            // Gecko queues Connect until a delegate exists. Drain those old-background connects
            // with the admission gate closed BEFORE disabling; never configure a retired port.
            installed.setMessageDelegate(guardMessages, NATIVE_APP)
            emitState("guard-restarting")
            // Persisted APP_STARTUP backgrounds can wait for the first browser window. Cycling
            // the bundled extension starts it without opening an unguarded business session.
            controller.disable(installed, WebExtensionController.EnableSource.APP).accept(disabledStage@ { disabled ->
                if (closing) return@disabledStage
                if (disabled == null || disabled.id != GUARD_ID) {
                    fail(EmbeddedFailure.GUARD_DISABLE, "请求过滤器无法初始化。", "Request guard could not initialize.")
                    return@disabledStage
                }
                disabled.setMessageDelegate(guardMessages, NATIVE_APP)
                controller.enable(disabled, WebExtensionController.EnableSource.APP).accept(enabledStage@ { enabled ->
                    if (closing) return@enabledStage
                    if (enabled == null || enabled.id != GUARD_ID) {
                        fail(EmbeddedFailure.GUARD_ENABLE, "请求过滤器无法启用。", "Request guard could not be enabled.")
                        return@enabledStage
                    }
                    // Drain any queued Connect before opening admission. The fresh background's
                    // bounded retry then establishes a new port belonging to this enabled run.
                    enabled.setMessageDelegate(guardMessages, NATIVE_APP)
                    guardConnectionsAllowed = true
                    emitState("guard-enabled")
                }, { if (!closing) fail(EmbeddedFailure.GUARD_ENABLE, "请求过滤器无法启用。", "Request guard could not be enabled.") })
            }, { if (!closing) fail(EmbeddedFailure.GUARD_DISABLE, "请求过滤器无法初始化。", "Request guard could not initialize.") })
        }, { if (!closing) fail(EmbeddedFailure.GUARD_INSTALL, "随包请求过滤器无法载入。", "The bundled request guard could not load.") })
    }

    private fun trusted(sender: WebExtension.MessageSender): Boolean = runCatching {
        val uri = URI(sender.url)
        sender.webExtension.id == GUARD_ID && sender.session == null && sender.isTopLevel &&
            sender.environmentType == WebExtension.MessageSender.ENV_TYPE_EXTENSION &&
            uri.scheme == "moz-extension" && !uri.host.isNullOrEmpty() && uri.rawUserInfo == null &&
            uri.path == "/_generated_background_page.html" && uri.rawQuery == null && uri.rawFragment == null
    }.getOrDefault(false)

    private val guardMessages = object : WebExtension.MessageDelegate {
        override fun onConnect(connected: WebExtension.Port) {
            if (closing || !guardConnectionsAllowed) {
                connected.disconnect()
                return
            }
            if (connected.name != NATIVE_APP || !trusted(connected.sender)) {
                connected.disconnect()
                fail(EmbeddedFailure.GUARD_SENDER, "请求过滤器来源无法核验。", "Request guard sender could not be verified.")
                return
            }
            if (port != null) {
                connected.disconnect()
                return
            }
            port = connected
            connected.setDelegate(object : WebExtension.PortDelegate {
                override fun onPortMessage(message: Any, incoming: WebExtension.Port) {
                    if (incoming !== port) return
                    if (closing) {
                        val ack = message as? JSONObject ?: return
                        if (ack.length() == 3 && ack.opt("type") == "stopped" && ack.opt("version") == 1 &&
                            ack.opt("nonce") == token && trusted(incoming.sender)) finishClose()
                        return
                    }
                    try {
                        check(guardConnectionsAllowed && trusted(incoming.sender) && !guardReady)
                        val receipt = message as? JSONObject ?: throw IllegalArgumentException()
                        EmbeddedLaunch.exactKeys(receipt, setOf("type", "version", "nonce"))
                        check(receipt.get("type") == "ready" && receipt.get("version") == 1)
                        check(receipt.get("nonce") == token)
                        guardReady = true
                        emitState("guard-ready")
                        maybeOpenSession()
                    } catch (_: Exception) {
                        guardReady = false
                        fail(EmbeddedFailure.GUARD_RECEIPT_INVALID, "请求过滤器回执无效，网页已停止。", "Request guard verification failed.")
                    }
                }

                override fun onDisconnect(disconnected: WebExtension.Port) {
                    if (disconnected !== port) return
                    port = null
                    guardReady = false
                    if (closing) { finishClose(); return }
                    fail(EmbeddedFailure.GUARD_DISCONNECTED, "请求过滤器已断开，网页已停止。", "Request guard disconnected. The page was stopped.")
                }
            })
            try {
                val configuration = JSONObject().put("type", "configure").put("version", 1)
                    .put("nonce", token).put("mount", launch.server.url)
                    .put("neighbours", JSONArray(launch.mounts))
                if (launch.proxy.hasCredentials) {
                    if (!enforceAdmission()) return
                    val source = requireNotNull(proxySource)
                    proxySource = null
                    configuration.put("proxy", EmbeddedProxySource.copy(source, launch.proxy))
                }
                connected.postMessage(configuration)
            } catch (_: Exception) {
                fail(EmbeddedFailure.GUARD_CONFIG_SEND, "请求过滤器无法配置。", "Request guard configuration failed.")
            }
        }
        // No sendNativeMessage handler or content-message delegate is exposed to remote pages.
    }

    fun requestsRendering(): Boolean = bound && everPresented && renderingRequested && !closing

    fun renderPolicyChanged() {
        if (!enforceAdmission()) return
        if (ownedTabs.isEmpty()) { maybeOpenSession(); return }
        val activity = window
        val mode = if (bound) EmbeddedPageBinding.mode(token) else WebBackgroundMode.OFF
        val keep = everPresented && mode != WebBackgroundMode.OFF
        if (!keep) {
            releaseRendering()
            renderingAttempted = false
        } else if (!renderingAttempted && activity?.mayStartRenderingService() == true) {
            acquireRendering(activity)
        }
        val warm = bound && !everPresented && EmbeddedPageBinding.canWarm(token)
        val liveLease = renderingRequested && WebTaskService.isLive(token)
        try {
            ownedTabs.values.toList().forEach { tab ->
                val selected = tab.id == currentTabId
                tab.session.setActive(shouldRunWebDocument(activity != null || warm,
                    selected && activity?.showingPage() == true, selected && warm,
                    mode.keeps(opened = everPresented, current = selected), liveLease, pickerShield = false))
            }
        } catch (_: RuntimeException) {
            fail(EmbeddedFailure.SESSION_OPEN, "无法调整网页的活动状态。", "The browser tab could not change activity state.")
        }
    }

    private fun acquireRendering(activity: EmbeddedBrowserActivity) {
        renderingAttempted = true
        renderingRequested = true
        val epoch = ++renderingEpoch
        fun revoke(userClose: Boolean) {
            if (epoch != renderingEpoch || !renderingRequested || closing) return
            renderingRequested = false
            if (userClose) closeBrowser() else renderPolicyChanged()
        }
        WebTaskService.beginForRendering(activity, token,
            onReady = { if (renderingRequested && epoch == renderingEpoch && !closing) renderPolicyChanged() },
            onStopped = { revoke(false) }, onDenied = { revoke(false) }, onUserClose = { revoke(true) })
    }

    private fun releaseRendering() {
        if (!renderingRequested) return
        renderingRequested = false
        ++renderingEpoch
        WebTaskService.end(app, token)
    }

    private fun maybeOpenSession() {
        if (ownedTabs.isNotEmpty() || !routeConfirmed || !prefsReady || !guardConnectionsAllowed || !guardReady) return
        if (!enforceAdmission()) return
        if (window == null && (!bound || !EmbeddedPageBinding.canWarm(token))) {
            // Security setup is complete; a hidden manager is no reason to shut it down or load a page.
            main.removeCallbacks(startupTimeout)
            return
        }
        setStatus("正在连接本服务器…", "Connecting to this server…")
        if (openTab() != null) {
            main.removeCallbacks(startupTimeout)
            emitState("ready")
        }
    }

    /** The builder defaults to contextId=null: tabs share cookies and localStorage in this profile. */
    private fun sessionSettings() = GeckoSessionSettings.Builder()
        .usePrivateMode(false)
        .contextId(null)
        .suspendMediaWhenInactive(true)
        .build()

    /** Opens only the launch server's approved root in this owner's existing runtime. */
    private fun openTab(): String? {
        if (closing || !routeConfirmed || !prefsReady || !guardConnectionsAllowed || !guardReady || !enforceAdmission()) return null
        return try {
            val id = UUID.randomUUID().toString().replace("-", "")
            val next = GeckoSession(sessionSettings())
            val tab = OwnedTab(id, next)
            ownedTabs[id] = tab
            next.navigationDelegate = navigationFor(id)
            next.progressDelegate = progressFor(id)
            next.contentDelegate = contentFor(id)
            next.promptDelegate = promptsFor(id)
            next.permissionDelegate = object : GeckoSession.PermissionDelegate {
                override fun onContentPermissionRequest(
                    session: GeckoSession, perm: GeckoSession.PermissionDelegate.ContentPermission,
                ): GeckoResult<Int> = GeckoResult.fromValue(GeckoSession.PermissionDelegate.ContentPermission.VALUE_DENY)
            }
            next.open(requireNotNull(runtime))
            currentTabId = id
            window?.let { it.display(next); everPresented = true }
            renderPolicyChanged()
            refreshTabs()
            if (!enforceAdmission()) return null
            next.loadUri(launch.server.url)
            id
        } catch (_: Exception) {
            fail(EmbeddedFailure.SESSION_OPEN, "网页会话无法打开。", "The browser session could not open.")
            null
        }
    }

    /** User-created tabs inherit this owner; they cannot choose another server or mount. */
    fun createTab(): String? {
        if (window == null || closing || !prefsReady || !guardReady || !enforceAdmission()) return null
        return openTab()
    }

    fun selectTab(tabId: String): Boolean {
        if (window == null || closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        val tab = ownedTabs[tabId]?.takeIf { it.id == tabId } ?: return false
        if (currentTabId != tabId) currentTabId = tabId
        window?.display(tab.session)
        renderPolicyChanged()
        refreshTabs()
        return !closing
    }

    fun showOverview(activity: EmbeddedBrowserActivity): Boolean {
        if (window !== activity || closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        activity.showTabOverview(launch.server.name, tabs, currentTabId)
        renderPolicyChanged()
        return true
    }

    fun closeTab(tabId: String): Boolean {
        if (window == null || closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        return removeTab(tabId)
    }

    private fun removeTab(tabId: String): Boolean {
        val tab = ownedTabs[tabId]?.takeIf { it.id == tabId } ?: return false
        if (ownedTabs.size == 1) {
            closeBrowser()
            return true
        }
        val ids = ownedTabs.keys.toList()
        val index = ids.indexOf(tabId)
        val wasSelected = currentTabId == tabId
        ownedTabs.remove(tabId)
        if (wasSelected) {
            val nextId = ids.getOrNull(index - 1)?.takeIf { it != tabId }
                ?: ids.getOrNull(index + 1)?.takeIf { it != tabId }
            currentTabId = nextId
            nextId?.let { ownedTabs[it]?.session?.let { next -> window?.display(next) } }
        }
        runCatching { tab.session.setActive(false) }
        runCatching { tab.session.stop() }
        runCatching { tab.session.close() }
        renderPolicyChanged()
        refreshTabs()
        return true
    }

    private fun own(uri: String): Boolean = runCatching {
        val snapshot = requireNotNull(launch)
        requireNotNull(MountPolicy.parse(snapshot.server.url)).classify(
            uri, snapshot.mounts.map { requireNotNull(MountPolicy.parse(it)) },
        ) == LinkKind.OWN
    }.getOrDefault(false)

    /** Callback GUID plus session identity rejects late progress/navigation from closed tabs. */
    private fun liveTab(tabId: String, session: GeckoSession): OwnedTab? =
        ownedTabs[tabId]?.takeIf { !closing && it.id == tabId && it.session === session }

    private fun navigationFor(tabId: String) = object : GeckoSession.NavigationDelegate {
        override fun onLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> {
            val live = liveTab(tabId, session)
            val allowed = live != null && prefsReady && guardReady && enforceAdmission() &&
                request.target != GeckoSession.NavigationDelegate.TARGET_WINDOW_NEW && own(request.uri)
            if (!allowed && live != null) notice("该链接不在当前服务器的网页范围内。", "This link is outside the current server's page scope.")
            return GeckoResult.fromValue(if (allowed) AllowOrDeny.ALLOW else AllowOrDeny.DENY)
        }

        override fun onSubframeLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> {
            val live = liveTab(tabId, session)
            val allowed = live != null && prefsReady && guardReady && enforceAdmission() && own(request.uri)
            return GeckoResult.fromValue(if (allowed) AllowOrDeny.ALLOW else AllowOrDeny.DENY)
        }

        override fun onNewSession(session: GeckoSession, uri: String): GeckoResult<GeckoSession>? {
            if (liveTab(tabId, session) != null) notice("此版本暂不支持弹出新窗口。", "New browser windows are not supported in this edition.")
            return null
        }

        override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
            liveTab(tabId, session)?.canGoBack = canGoBack
        }

        override fun onLoadError(session: GeckoSession, uri: String?, error: WebRequestError): GeckoResult<String>? {
            val tab = liveTab(tabId, session) ?: return null
            val message = if (error.category == WebRequestError.ERROR_CATEGORY_SECURITY) {
                "TLS 证书验证失败，连接已停止。" to "TLS certificate validation failed. The connection was stopped."
            } else {
                "网页连接失败，请检查服务器与代理后重试。" to "Page connection failed. Check the server and proxy, then retry."
            }
            tab.state = EmbeddedTabState.FAILED
            tab.message = message
            refreshTabs()
            emitState("load-error", error.code)
            if (error.category == WebRequestError.ERROR_CATEGORY_SECURITY && currentTabId == tabId) window?.certificateError()
            // Null aborts the load; no error-page script, addCertException, or TLS override.
            return null
        }
    }

    private fun progressFor(tabId: String) = object : GeckoSession.ProgressDelegate {
        override fun onPageStart(session: GeckoSession, url: String) {
            val tab = liveTab(tabId, session) ?: return
            tab.state = EmbeddedTabState.LOADING
            tab.progress = 0
            tab.message = null
            refreshTabs()
        }

        override fun onProgressChange(session: GeckoSession, progress: Int) {
            val tab = liveTab(tabId, session) ?: return
            if (tab.state != EmbeddedTabState.LOADING) return
            val actual = progress.coerceIn(0, 100)
            if (tab.progress == actual) return
            tab.progress = actual
            window?.updateTabProgress(EmbeddedTabInfo(tab.id, tab.state, tab.progress))
            if (currentTabId == tabId) showCurrentTabStatus(tab)
        }

        override fun onPageStop(session: GeckoSession, success: Boolean) {
            val tab = liveTab(tabId, session) ?: return
            tab.state = if (success) EmbeddedTabState.LOADED else EmbeddedTabState.FAILED
            if (success) tab.progress = 100
            tab.message = if (success) "本服务器 · 独立持久存储" to "This server · separate persistent storage" else null
            refreshTabs()
            emitState(if (success) "loaded" else "load-stopped")
        }
    }

    private fun contentFor(tabId: String) = object : GeckoSession.ContentDelegate {
        override fun onExternalResponse(session: GeckoSession, response: WebResponse) {
            if (liveTab(tabId, session) == null) return
            runCatching { response.body?.close() }
            notice("此版本暂不支持网页下载。", "Page downloads are not supported in this edition.")
        }
        override fun onCloseRequest(session: GeckoSession) {
            if (liveTab(tabId, session) != null) removeTab(tabId)
        }
        override fun onCrash(session: GeckoSession) {
            if (liveTab(tabId, session) != null) fail(EmbeddedFailure.CONTENT_CRASH, "网页引擎异常退出，请重新打开。", "The browser engine stopped. Open the page again.")
        }
    }

    private fun promptsFor(tabId: String) = object : GeckoSession.PromptDelegate {
        override fun onFilePrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.FilePrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> {
            if (liveTab(tabId, session) != null) notice("此版本暂不支持网页文件选择。", "File selection is not supported in this edition.")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        override fun onPopupPrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.PopupPrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> {
            if (liveTab(tabId, session) != null) notice("此版本暂不支持弹出新窗口。", "New browser windows are not supported in this edition.")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        override fun onBeforeUnloadPrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.BeforeUnloadPrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> =
            GeckoResult.fromValue(prompt.confirm(AllowOrDeny.ALLOW))
    }

    private fun setStatus(cn: String, en: String) {
        status = cn to en
        window?.showStatus(cn, en)
    }

    private fun refreshTabs() {
        val snapshot = tabs
        window?.renderTabs(launch.server.name, snapshot, currentTabId)
        ownedTabs[currentTabId]?.let(::showCurrentTabStatus) ?: window?.showStatus(status.first, status.second)
    }

    private fun showCurrentTabStatus(tab: OwnedTab) {
        val message = tab.message ?: when (tab.state) {
            EmbeddedTabState.CONNECTING -> "正在连接本服务器…" to "Connecting to this server…"
            EmbeddedTabState.LOADING -> "正在加载本服务器网页… ${tab.progress}%" to "Loading this server's page… ${tab.progress}%"
            EmbeddedTabState.LOADED -> "本服务器 · 独立持久存储" to "This server · separate persistent storage"
            EmbeddedTabState.FAILED -> "网页连接失败，请检查服务器与代理后重试。" to "Page connection failed. Check the server and proxy, then retry."
        }
        window?.showStatus(message.first, message.second, tab.state, tab.progress)
    }

    private fun notice(cn: String, en: String) {
        val visible = window ?: return
        val now = SystemClock.elapsedRealtime()
        if (closing || now - lastNotice < 1500) return
        lastNotice = now
        visible.notice(cn, en)
    }

    private fun fail(reason: EmbeddedFailure, cn: String, en: String, prefKeys: Collection<String> = emptyList()) {
        if (closing) return
        failureReason = reason
        // Keys originate from our static expected map; no value or Gecko-supplied key is exported.
        failedPreferenceKeys = prefKeys.filter { it in expectedPreferenceKeys }.distinct().sorted()
        notice(cn, en)
        setStatus(cn, en)
        emitState("failed")
        closeBrowser()
    }

    private fun emitState(phase: String, errorCode: Int? = null) {
        val event = Intent(app.packageName + ".embedded.STATE").setPackage(app.packageName)
            .putExtra("profile", launch.server.profile).putExtra("nonce", token).putExtra("pid", Process.myPid())
            .putExtra("phase", phase).putExtra("prefsReady", prefsReady).putExtra("guardReady", guardReady)
            .putExtra("guardEnabled", guardConnectionsAllowed)
        failureReason?.let { event.putExtra("reason", it.code) }
        if (failedPreferenceKeys.isNotEmpty()) event.putStringArrayListExtra("prefKeys", ArrayList(failedPreferenceKeys))
        if (errorCode != null) event.putExtra("errorCode", errorCode)
        // Only app/signature-permission receivers can observe metadata; no page content or URL.
        // A delivery failure must never interrupt a terminal transition or hold a live document open.
        runCatching { app.sendBroadcast(event, app.packageName + ".permission.ENGINE_CONTROL") }
    }

    fun closeBrowser(target: EmbeddedCloseRequest) {
        if (target.matches(launch.server.profile, token)) closeBrowser()
    }

    fun closeBrowser() {
        if (closing || EmbeddedBrowserProcess.owner !== this) return
        closing = true
        main.removeCallbacksAndMessages(null)
        val activeGuard = port?.takeIf { guardReady && ownedTabs.isNotEmpty() }
        guardReady = false
        guardConnectionsAllowed = false
        if (screenRegistered) runCatching { app.unregisterReceiver(screenReceiver) }
        if (networkRegistered) runCatching { network?.unregisterNetworkCallback(routes) }
        finishWindow()
        releaseRendering()
        ownedTabs.values.forEach { tab -> runCatching { tab.session.setActive(false) } }
        // Stop may reject a pending fetch and let its error handler issue another request.
        // Keep the blocking listener installed until the sessions are closed.
        if (activeGuard != null) {
            main.postDelayed(guardStopTimeout, 1000)
            val stop = JSONObject().put("type", "stop").put("version", 1).put("nonce", token)
            if (runCatching { activeGuard.postMessage(stop) }.isSuccess) return
        }
        finishClose()
    }

    private fun finishClose() {
        if (shutdownStarted || EmbeddedBrowserProcess.owner !== this) return
        shutdownStarted = true
        main.removeCallbacks(guardStopTimeout)
        val activePort = port
        port = null
        runCatching { activePort?.disconnect() }
        ownedTabs.values.toList().forEach { tab ->
            runCatching { tab.session.stop() }
            runCatching { tab.session.close() }
        }
        ownedTabs.clear()
        currentTabId = null
        emitState("closing")
        if (bound) EmbeddedPageBinding.end(app, token)
        val engine = runtime
        if (engine != null) {
            main.postDelayed(shutdownTimeout, 10000)
            runCatching { engine.shutdown() }.onFailure { shutdownTimeout.run() }
        } else if (EmbeddedBrowserProcess.claimed) {
            // Profile claimed, but Gecko was not created. There is no shutdown receipt to write.
            EmbeddedBrowserProcess.exit(app)
        } else {
            EmbeddedBrowserProcess.owner = null
            runCatching { EmbeddedProfiles.cancelPending(app, launch.server.profile, token) }
            EmbeddedProfiles.retireIdle(app, token)
        }
    }

    private fun finishWindow() {
        val activity = window ?: lastWindow?.get()
        window = null
        lastWindow = null
        activity?.ownerClosed()
    }

    fun attach(activity: EmbeddedBrowserActivity): Boolean {
        if (!enforceAdmission()) return false
        val previous = window ?: lastWindow?.get()
        if (previous != null && previous !== activity) previous.ownerClosed()
        if (window !== activity) renderingAttempted = renderingRequested
        lastWindow = WeakReference(activity)
        window = activity
        activity.renderTabs(launch.server.name, tabs, currentTabId)
        val current = currentTabId?.let { ownedTabs[it]?.session }
        if (current != null) {
            activity.resumeDisplay(current)
            everPresented = true
            renderPolicyChanged()
            ownedTabs[currentTabId]?.let(::showCurrentTabStatus)
        } else maybeOpenSession()
        return !closing
    }

    fun detach(activity: EmbeddedBrowserActivity) {
        if (window !== activity) return
        window = null
        try {
            // The tab and overview survive Home. Only the owner controls background rendering.
            activity.pauseDisplay()
            renderPolicyChanged()
        } catch (_: Exception) { closeBrowser() }
    }

    fun forgetWindow(activity: EmbeddedBrowserActivity) {
        detach(activity)
        if (lastWindow?.get() === activity) lastWindow = null
    }

    fun windowStopped(activity: EmbeddedBrowserActivity, changingConfiguration: Boolean) {
        if (closing || lastWindow?.get()?.let { it !== activity } == true) return
        if ((!managed && !changingConfiguration) || !unlocked(app)) closeBrowser()
    }

    fun reload(activity: EmbeddedBrowserActivity) {
        val current = currentTabId?.let { ownedTabs[it] } ?: return
        if (window === activity && prefsReady && guardReady && enforceAdmission()) current.session.reload()
    }

    fun back(activity: EmbeddedBrowserActivity): Boolean {
        val current = currentTabId?.let { ownedTabs[it] } ?: return false
        if (window !== activity || !prefsReady || !guardReady || !enforceAdmission()) return false
        // Back at a tab's root must not tear down the other tabs and their unsaved documents.
        if (!current.canGoBack) return ownedTabs.size > 1 && removeTab(current.id)
        current.session.goBack()
        return true
    }

    companion object {
        private const val GUARD_ID = "embedded-guard@narrafork.dev"
        private const val GUARD_LOCATION = "resource://android/assets/embedded-guard/"
        private const val NATIVE_APP = "embedded_guard"

        fun unlocked(context: Context): Boolean = runCatching {
            context.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
                context.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true &&
                context.getSystemService(PowerManager::class.java)?.isInteractive == true
        }.getOrDefault(false)

        fun stage(context: Context, launch: EmbeddedLaunch, source: IBinder?): Boolean =
            EmbeddedPageBinding.isLive(launch.nonce) && obtain(context, launch, managed = true, source) != null

        fun legacy(context: Context, launch: EmbeddedLaunch, source: IBinder?): EmbeddedPageOwner? =
            obtain(context, launch, managed = false, source)

        private fun obtain(context: Context, launch: EmbeddedLaunch, managed: Boolean, source: IBinder?): EmbeddedPageOwner? {
            check(Looper.myLooper() == Looper.getMainLooper())
            if (!EmbeddedProfiles.inBrowserProcess(context) || !unlocked(context)) return null
            val previous = EmbeddedBrowserProcess.owner
            if (previous != null) return previous.takeIf { !it.closing && it.managed == managed && it.launch == launch }
            if (EmbeddedBrowserProcess.claimed || (!managed && (EmbeddedPageBinding.hasHandoffs() || WebTaskService.hasLiveTask() ||
                    !runCatching { EmbeddedProfiles.isReserved(context, launch) }.getOrDefault(false)))) return null
            if (launch.proxy.hasCredentials != (source != null)) return null
            val owner = EmbeddedPageOwner(context.applicationContext, launch, managed, source)
            EmbeddedBrowserProcess.owner = owner
            owner.start()
            return owner.takeUnless { it.closing }
        }
    }
}
