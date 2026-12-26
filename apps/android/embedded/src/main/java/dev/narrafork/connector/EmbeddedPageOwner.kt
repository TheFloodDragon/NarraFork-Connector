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

internal data class EmbeddedTabInfo(val id: String, val state: EmbeddedTabState, val progress: Int, val publicPage: Boolean = false)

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
    credentialSource: IBinder?,
) {
    val token get() = launch.nonce
    val bound get() = managed
    private val main = Handler(Looper.getMainLooper())
    private val network = app.getSystemService(ConnectivityManager::class.java)
    private var window: EmbeddedBrowserActivity? = null
    private var everPresented = false
    private val mount = requireNotNull(MountPolicy.parse(launch.server.url))
    private var registeredMounts = launch.mounts
    private var neighbours = launch.mounts.filter { it != launch.server.url }.map { requireNotNull(MountPolicy.parse(it)) }
    private val retainedTransfers = linkedSetOf<HostFiles>()
    private var nextDocument = 0L
    private var privateGuardReady = false
    // Finish a stopped task-stack entry on revocation without keeping its detached UI alive.
    private var lastWindow: WeakReference<EmbeddedBrowserActivity>? = null
    private var status = "正在验证网页网络配置…" to "Verifying browser network settings…"
    private var runtime: GeckoRuntime? = null
    private var guardExtension: WebExtension? = null
    private val credentials = credentialSource?.let { EmbeddedCredentials(app, launch, it, ::credentialScope, ::notice) }
    private data class OwnedTab(
        val id: String,
        val session: GeckoSession,
        var state: EmbeddedTabState = EmbeddedTabState.CONNECTING,
        var progress: Int = 0,
        val publicPage: Boolean = false,
        val opener: String? = null,
        val gesture: DocumentGesture = DocumentGesture(),
        var document: Long = 0,
        var location: String? = null,
        var pendingWindow: WindowGrant? = null,
        var reservation: WindowGrant? = null,
        var attachment: WindowGrant? = null,
        // An API attachment opened from a normal tab gets its own temporary jar. The
        // initiating document stays visible until the already-returned body is handed off.
        var publicDownload: WindowGrant? = null,
        var media: org.mozilla.geckoview.MediaSession? = null,
        var canGoBack: Boolean = false,
        var message: Pair<String, String>? = null,
    )
    private data class WindowGrant(val uri: String, val document: Long, val expires: Long)
    private val ownedTabs = linkedMapOf<String, OwnedTab>()
    private var hydratingTabs = false
    private val responseBindings = mutableMapOf<FileScope, Int>() // Native response ownership, not document permission.
    val tabs: List<EmbeddedTabInfo> get() = ownedTabs.values.filter { it.publicDownload == null }
        .map { EmbeddedTabInfo(it.id, it.state, it.progress, it.publicPage) }
    var currentTabId: String? = null
        private set
    val currentPublicPage get() = ownedTabs[currentTabId]?.publicPage == true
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
            sweepEngineUploads(app, launch.server.profile)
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
                fun enableGuard(extension: WebExtension) {
                    if (closing) return
                    extension.setMessageDelegate(guardMessages, NATIVE_APP)
                    controller.enable(extension, WebExtensionController.EnableSource.APP).accept(enabledStage@ { enabled ->
                        if (closing) return@enabledStage
                        if (enabled == null || enabled.id != GUARD_ID) {
                            fail(EmbeddedFailure.GUARD_ENABLE, "请求过滤器无法启用。", "Request guard could not be enabled.")
                            return@enabledStage
                        }
                        // No private session is created if this engine cannot guard private requests.
                        privateGuardReady = enabled.metaData.allowedInPrivateBrowsing
                        enabled.setMessageDelegate(guardMessages, NATIVE_APP)
                        guardExtension = enabled
                        guardConnectionsAllowed = true
                        emitState("guard-enabled")
                    }, { if (!closing) fail(EmbeddedFailure.GUARD_ENABLE, "请求过滤器无法启用。", "Request guard could not be enabled.") })
                }
                if (disabled.metaData.allowedInPrivateBrowsing) enableGuard(disabled)
                else controller.setAllowedInPrivateBrowsing(disabled, true).accept({ updated ->
                    enableGuard(updated?.takeIf { it.id == GUARD_ID } ?: disabled)
                }, { enableGuard(disabled) })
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
        // This background control channel has no sendNativeMessage or content delegate.
        // Credentials use a different native-app name and a per-session delegate only.
    }

    fun renderPolicyChanged() {
        if (!enforceAdmission()) return
        credentials?.scopeChanged()
        if (ownedTabs.isEmpty()) { maybeOpenSession(); return }
        val activity = window
        val mode = if (bound) EmbeddedPageBinding.mode(token) else WebBackgroundMode.OFF
        val live = bound && EmbeddedPageBinding.isLive(token)
        val warm = live && !everPresented && EmbeddedPageBinding.canWarm(token)
        val picking = lastWindow?.get()?.pickingFile == true
        try {
            ownedTabs.values.toList().forEach { tab ->
                if (!tab.session.isOpen) return@forEach // Gecko opens child sessions after onNewSession returns.
                val selected = tab.id == currentTabId
                val visible = selected && activity?.showingPage() == true && !picking
                val keep = live && !tab.publicPage && mode.keeps(opened = everPresented, current = selected)
                val audible = visible && activity?.hasWindowFocus() == true
                tab.media?.muteAudio(!audible)
                if (!audible) tab.session.setFocused(false)
                tab.session.setActive(shouldRunWebDocument(activity != null || warm, visible, selected && warm, keep, picking))
            }
        } catch (_: RuntimeException) {
            fail(EmbeddedFailure.SESSION_OPEN, "无法调整网页的活动状态。", "The browser tab could not change activity state.")
        }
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
        val restore = launch.restoreTabs
        val ids = if (restore.isEmpty()) listOf(UUID.randomUUID().toString().replace("-", "")) else restore
        hydratingTabs = true
        try {
            for ((index, id) in ids.withIndex()) {
                val url = if (index == 0) launch.target ?: launch.server.url else launch.server.url
                if (openTab(url, tabId = id, select = index == 0) == null) return
            }
            val selected = launch.selectedTab ?: ids.first()
            if (window != null) selectTab(selected) else currentTabId = selected
        } finally { hydratingTabs = false }
        refreshTabs()
        main.removeCallbacks(startupTimeout)
        emitState("ready")
    }

    /** Signed-in tabs stay in this one profile. A public share has neither the normal jar nor
     * another share's jar. It is never opened before the guard is verified in private browsing. */
    private fun newTab(publicPage: Boolean, opener: String?, id: String? = null): OwnedTab {
        check(!publicPage || privateGuardReady)
        val tabId = id ?: UUID.randomUUID().toString().replace("-", "")
        check(opaqueId.matches(tabId) && !ownedTabs.containsKey(tabId))
        val settings = GeckoSessionSettings.Builder().usePrivateMode(publicPage)
            .contextId(if (publicPage) "nf_share_$tabId" else null).suspendMediaWhenInactive(true).build()
        val next = GeckoSession(settings)
        val tab = OwnedTab(tabId, next, publicPage = publicPage, opener = opener)
        if (!publicPage) guardExtension?.let { credentials?.register(next, it) }
        next.navigationDelegate = navigationFor(tabId)
        next.progressDelegate = progressFor(tabId)
        next.contentDelegate = contentFor(tabId)
        next.promptDelegate = promptsFor(tabId)
        next.mediaSessionDelegate = object : org.mozilla.geckoview.MediaSession.Delegate {
            override fun onActivated(session: GeckoSession, mediaSession: org.mozilla.geckoview.MediaSession) {
                val live = liveTab(tabId, session)
                live?.media = mediaSession
                mediaSession.muteAudio(live == null || !interactive(live))
            }
            override fun onPlay(session: GeckoSession, mediaSession: org.mozilla.geckoview.MediaSession) =
                onActivated(session, mediaSession)
        }
        next.permissionDelegate = object : GeckoSession.PermissionDelegate {
            // The SDK rejects Android and camera/mic callbacks by default. Never forward a site
            // permission (including notifications) to the native Connector permission flow.
            override fun onContentPermissionRequest(
                session: GeckoSession, perm: GeckoSession.PermissionDelegate.ContentPermission,
            ): GeckoResult<Int> = GeckoResult.fromValue(GeckoSession.PermissionDelegate.ContentPermission.VALUE_DENY)
        }
        ownedTabs[tabId] = tab
        return tab
    }

    private fun openTab(url: String = launch.server.url, share: Boolean = false, opener: String? = null,
                        tabId: String? = null, select: Boolean = true): String? {
        if (closing || !routeConfirmed || !prefsReady || !guardConnectionsAllowed || !guardReady || !enforceAdmission()) return null
        if (mount.classify(url, neighbours) != (if (share) LinkKind.PUBLIC else LinkKind.OWN)) return null
        if (ownedTabs.size >= MAX_TABS) { notice("已达到标签上限。", "Tab limit reached."); return null }
        return try {
            val tab = newTab(share, opener, tabId)
            tab.session.open(requireNotNull(runtime))
            if (select || currentTabId == null) {
                leaveTab()
                currentTabId = tab.id
                window?.let { it.display(tab.session); everPresented = true }
            }
            renderPolicyChanged()
            refreshTabs()
            if (!enforceAdmission()) return null
            tab.session.loadUri(url)
            tab.id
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

    /** Re-present, select, or create only within this exact profile's registered mount. */
    fun presentAction(activity: EmbeddedBrowserActivity, newTab: Boolean, target: String?, tabId: String?): Boolean {
        if (window !== activity || closing || !prefsReady || !guardReady || !activity.hasWindowFocus() || !enforceAdmission()) return false
        if (target != null) {
            val registered = MountPolicy.registeredMount(target, registeredMounts) ?: return false
            if (registered != launch.server.url || !MountPolicy.siteLink(registered, target, registeredMounts)) return false
        }
        if (tabId != null && !selectTab(tabId)) return false
        if (newTab) return openTab(target ?: launch.server.url) != null
        if (target != null) {
            val current = currentTabId?.let(ownedTabs::get) ?: return false
            if (current.publicPage || !owns(current, target)) return false
            current.session.loadUri(target)
        }
        return true
    }

    fun updateMounts(mounts: List<String>): Boolean {
        if (closing || !managed || !EmbeddedPageBinding.isLive(token) || mounts.size !in 1..256 ||
            mounts.distinct().size != mounts.size || launch.server.url !in mounts) return false
        if (MountPolicy.nestedMounts(launch.server.url, mounts) !=
            MountPolicy.nestedMounts(launch.server.url, launch.mounts)) return false
        val parsed = mounts.filter { it != launch.server.url }.map { MountPolicy.parse(it) ?: return false }
        registeredMounts = mounts.toList()
        neighbours = parsed
        ownedTabs.values.forEach { tab ->
            tab.pendingWindow = null
            tab.reservation = null
            tab.attachment = null
            tab.gesture.clear()
        }
        refreshTabs()
        return true
    }

    internal fun ownsTransfer(scope: FileScope): Boolean {
        if (closing || !managed || !EmbeddedPageBinding.isLive(token) || !prefsReady || !guardReady ||
            !enforceAdmission() || scope.profileName != launch.server.profile || scope.serverId != launch.server.id ||
            scope.authEpoch != launch.server.epoch || scope.mountUrl != launch.server.url) return false
        return ownedTabs.values.any { tab ->
            !tab.publicPage && tab.document == scope.documentEpoch && tab.document > 0 &&
                mount.classify(tab.location.orEmpty(), neighbours) == LinkKind.OWN &&
                liveTab(tab.id, tab.session) === tab
        }
    }

    // Only closeWindow(true) can hand us a validated, running response. Its
    // completion always runs on this same looper, including cancellation.
    internal fun retainTransfer(files: HostFiles) { if (!closing) retainedTransfers.add(files) }

    fun selectTab(tabId: String): Boolean {
        if (window == null || closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        val tab = ownedTabs[tabId]?.takeIf { it.id == tabId && it.publicDownload == null } ?: return false
        if (!tab.session.isOpen) return false
        if (currentTabId != tabId) { leaveTab(); currentTabId = tabId }
        window?.display(tab.session)
        renderPolicyChanged()
        refreshTabs()
        return !closing
    }

    fun showOverview(activity: EmbeddedBrowserActivity): Boolean {
        if (window !== activity || closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        leaveTab()
        activity.showTabOverview(launch.server.name, tabs, currentTabId)
        renderPolicyChanged()
        return true
    }

    fun closeTab(tabId: String): Boolean {
        if (closing || !prefsReady || !guardReady || !enforceAdmission()) return false
        return removeTab(tabId)
    }

    private fun removeTab(tabId: String): Boolean {
        val tab = ownedTabs[tabId]?.takeIf { it.id == tabId } ?: return false
        if (tab.publicDownload == null && ownedTabs.values.count { it.publicDownload == null } == 1) {
            closeBrowser()
            return true
        }
        val ids = ownedTabs.values.filter { it.publicDownload == null }.map { it.id }
        val index = ids.indexOf(tabId)
        val wasSelected = currentTabId == tabId
        if (wasSelected) leaveTab()
        ownedTabs.remove(tabId)
        if (wasSelected) {
            val nextId = tab.opener?.takeIf { ownedTabs[it]?.let { next -> next.publicDownload == null && next.session.isOpen } == true }
                ?: ids.getOrNull(index - 1)?.takeIf { ownedTabs[it]?.session?.isOpen == true }
                ?: ownedTabs.values.firstOrNull { it.publicDownload == null && it.session.isOpen }?.id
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

    /** Callback GUID plus object identity rejects late messages from closed or replaced sessions. */
    private fun liveTab(tabId: String, session: GeckoSession): OwnedTab? =
        ownedTabs[tabId]?.takeIf { !closing && it.id == tabId && it.session === session }

    private fun interactive(tab: OwnedTab) = currentTabId == tab.id && window?.interactive(tab.session) == true &&
        liveTab(tab.id, tab.session) === tab && prefsReady && guardReady && enforceAdmission()

    private fun owns(tab: OwnedTab, url: String) = mount.classify(url, neighbours) ==
        (if (tab.publicPage) LinkKind.PUBLIC else LinkKind.OWN)

    private fun credentialScope(): EmbeddedCredentials.Scope? {
        val tab = ownedTabs[currentTabId] ?: return null
        val location = tab.location ?: return null
        if (tab.publicPage || tab.document <= 0 || tab.state != EmbeddedTabState.LOADED ||
            !owns(tab, location) || !interactive(tab)) return null
        return EmbeddedCredentials.Scope(tab.session, tab.document, location)
    }

    internal fun syncCredentials(activity: EmbeddedBrowserActivity) {
        val bridge = credentials
        val scope = credentialScope()
        val tab = ownedTabs[currentTabId]
        if (window !== activity || bridge == null || scope == null || tab == null) {
            notice("请在当前服务器的已载入登录页面同步，公开分享不可用。", "Use the loaded sign-in page for this server. Public shares cannot synchronize accounts.")
            return
        }
        val file = fileScope(tab) ?: return
        activity.confirmCredentials(launch.server.url) {
            if (ownsFile(activity, file) && tab.document == scope.document && tab.session === scope.session && !tab.publicPage)
                bridge.authorize(scope)
        }
    }

    private fun ownsDownload(tab: OwnedTab, url: String): Boolean {
        if (FileRules.blob(launch.server.url, url)) return tab.document > 0 && owns(tab, tab.location.orEmpty())
        val kind = FileRules.downloadKind(launch.server.url, url) ?: return false
        val route = mount.classify(url, neighbours)
        return when (kind) {
            DownloadKind.Share -> tab.publicPage && route == LinkKind.OWN
            DownloadKind.FsTicket, DownloadKind.ExportTicket -> !tab.publicPage && route == LinkKind.OWN
            DownloadKind.PublicFile -> route == (if (tab.publicPage) LinkKind.PUBLIC else LinkKind.OWN)
        }
    }

    private fun fileScope(tab: OwnedTab): FileScope? {
        if (tab.document == 0L || !owns(tab, tab.location.orEmpty()) ||
            tab.id != currentTabId || !prefsReady || !guardReady || !enforceAdmission()) return null
        return with(launch.server) {
            FileScope(id, epoch, if (tab.publicPage) "nf_share_${tab.id}" else profile, url, tab.document, tab.publicPage)
        }
    }

    private fun publicDownloadScope(tab: OwnedTab, source: OwnedTab): FileScope? {
        val grant = tab.publicDownload ?: return null
        if (!tab.publicPage || tab.document != 0L || tab.opener != source.id ||
            grant.document != source.document || SystemClock.elapsedRealtime() > grant.expires) return null
        return fileScope(source)?.copy(profileName = "nf_share_${tab.id}", publicPage = true)
    }

    internal fun ownsFile(activity: EmbeddedBrowserActivity, scope: FileScope): Boolean {
        val tab = ownedTabs[currentTabId] ?: return false
        if (window !== activity || !activity.showingPage()) return false
        if (fileScope(tab) == scope) return true
        return scope.publicPage && ownedTabs.values.any { child -> publicDownloadScope(child, tab) == scope }
    }

    internal fun ownsFileBinding(scope: FileScope): Boolean = !closing && EmbeddedBrowserProcess.owner === this &&
        responseBindings.containsKey(scope) && scope.serverId == launch.server.id && scope.authEpoch == launch.server.epoch &&
        scope.mountUrl == launch.server.url && (if (scope.publicPage) FileRules.publicProfile(scope.profileName)
            else scope.profileName == launch.server.profile) && unlocked(app) && enforceAdmission()

    internal fun recordGesture(activity: EmbeddedBrowserActivity, session: GeckoSession?) {
        val tab = ownedTabs[currentTabId] ?: return
        if (window === activity && session === tab.session && interactive(tab) && fileScope(tab) != null)
            tab.gesture.record(tab.document, SystemClock.elapsedRealtime())
    }

    private fun expireGestures() {
        val current = ownedTabs[currentTabId] ?: return
        current.gesture.clear()
        current.pendingWindow = null
        current.attachment = null
        // A transient popup or a not-yet-returned attachment cannot outlive its authorizing
        // document. Don't terminate a stream already handed to the native system picker.
        ownedTabs.values.filter { it.opener == current.id && it.document == 0L &&
            (it.reservation != null || it.attachment != null) }.forEach { tab ->
            tab.reservation = null
            tab.attachment = null
            main.post { if (!closing && ownedTabs[tab.id] === tab && tab.document == 0L) removeTab(tab.id) }
        }
    }

    private fun leaveTab() {
        credentials?.revoke()
        expireGestures()
        lastWindow?.get()?.cancelFiles()
    }

    private fun documentChanged(tab: OwnedTab, url: String?) {
        if (tab.id == currentTabId) leaveTab()
        tab.document = ++nextDocument
        tab.location = url
        tab.reservation = null
        tab.attachment = null
    }

    private fun offerLink(tab: OwnedTab, url: String, share: Boolean) {
        val activity = window ?: return
        val target = if (share) MountPolicy.networkUri(url) else mount.externalBrowserUrl(url, neighbours)
        if (target == null || (share && !privateGuardReady)) {
            notice("无法安全打开此链接。", "This link cannot be opened safely.")
            return
        }
        val scope = fileScope(tab) ?: return
        val deadline = SystemClock.elapsedRealtime() + 30_000L
        activity.confirmLink(share, target) {
            if (SystemClock.elapsedRealtime() > deadline || !ownsFile(activity, scope)) return@confirmLink
            if (share && FileRules.downloadKind(launch.server.url, url) in setOf(DownloadKind.Share, DownloadKind.PublicFile)) openPublicDownload(tab, url)
            else if (share) openTab(url, share = true, opener = tab.id)
            else if (mount.externalBrowserUrl(url, neighbours) != target || !openBrowserLink(activity, target))
                notice("无法将此链接交给浏览器。", "Could not open this link in a browser.")
        }
    }

    private fun openPublicDownload(source: OwnedTab, url: String) {
        val kind = FileRules.downloadKind(launch.server.url, url)
        val route = mount.classify(url, neighbours)
        val allowed = kind == DownloadKind.Share && route == LinkKind.OWN || kind == DownloadKind.PublicFile && route == LinkKind.PUBLIC
        if (!interactive(source) || fileScope(source) == null || !privateGuardReady || !allowed || ownedTabs.size >= MAX_TABS) return
        val child = newTab(publicPage = true, opener = source.id)
        val grant = WindowGrant(url, source.document, SystemClock.elapsedRealtime() + 60_000L)
        child.publicDownload = grant
        child.attachment = grant
        try {
            child.session.open(requireNotNull(runtime))
            // This fresh private session, not a replay through a URL loader, performs the first
            // request. The parent's private cookie jar and credentials never enter that request.
            child.session.loadUri(url)
            main.postDelayed({
                if (liveTab(child.id, child.session) === child && child.attachment != null) removeTab(child.id)
            }, 60_000L)
        } catch (_: Exception) {
            removeTab(child.id)
            notice("无法安全打开此分享附件。", "This shared attachment could not open safely.")
        }
    }

    private fun navigationFor(tabId: String) = object : GeckoSession.NavigationDelegate {
        override fun onLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> {
            val tab = liveTab(tabId, session)
            val deny = GeckoResult.fromValue(AllowOrDeny.DENY)
            if (tab == null || !prefsReady || !guardReady || !enforceAdmission()) return deny
            val url = request.uri
            val newWindow = request.target == GeckoSession.NavigationDelegate.TARGET_WINDOW_NEW
            val blank = url.isEmpty() || url == "about:blank"
            val now = SystemClock.elapsedRealtime()
            val ticket = owns(tab, url) && !tab.publicPage && FileRules.ticket(launch.server.url, url) != null
            val share = mount.classify(url, neighbours) == LinkKind.OWN && FileRules.share(launch.server.url, url) != null
            val blob = FileRules.blob(launch.server.url, url) && ownsDownload(tab, url)
            val reserved = tab.reservation ?: tab.attachment?.takeIf { tab.opener != null && tab.document == 0L }
            if (reserved != null) {
                if (blank && !newWindow) return GeckoResult.fromValue(AllowOrDeny.ALLOW)
                val wasBlank = tab.reservation != null
                tab.reservation = null
                val parent = ownedTabs[tab.opener]
                if (newWindow || request.isRedirect || parent == null || !interactive(parent) ||
                    parent.document != reserved.document || now > reserved.expires ||
                    (if (wasBlank) !ticket else reserved.uri != url) ||
                    !(owns(tab, url) || tab.publicDownload != null && share && ownsDownload(tab, url))) {
                    main.post { if (liveTab(tabId, session) === tab && tab.document == 0L) removeTab(tabId) }
                    return deny
                }
                tab.attachment = WindowGrant(url, reserved.document, reserved.expires)
                return GeckoResult.fromValue(AllowOrDeny.ALLOW)
            }
            if (share && !tab.publicPage) {
                if (!request.isRedirect && request.hasUserGesture && interactive(tab) && fileScope(tab) != null &&
                    tab.gesture.consume(tab.document, now)) offerLink(tab, url, share = true)
                return deny
            }
            if (!newWindow && (ticket || blob || share && tab.publicPage)) {
                if (request.isRedirect || !interactive(tab) || fileScope(tab) == null ||
                    !tab.gesture.consume(tab.document, now, exactTicket = ticket)) return deny
                tab.attachment = WindowGrant(url, tab.document, now + 60_000L)
                return GeckoResult.fromValue(AllowOrDeny.ALLOW)
            }
            if (!newWindow && owns(tab, url) && !FileRules.ticketPath(launch.server.url, url)) {
                // Never turn an automatic route, hash change, file response, or sign-in
                // continuation into a new navigation. Explicit NF documents get a fresh tab.
                if (!tab.publicPage && request.hasUserGesture && !request.isRedirect && interactive(tab) &&
                    tab.location?.substringBefore('#') != url.substringBefore('#') &&
                    FileRules.target(launch.server.url, url) == null &&
                    MountPolicy.siteLink(launch.server.url, url, registeredMounts) &&
                    fileScope(tab) != null && tab.gesture.consume(tab.document, now)) {
                    val document = tab.document
                    main.post {
                        if (liveTab(tabId, session) === tab && tab.document == document && interactive(tab) &&
                            MountPolicy.siteLink(launch.server.url, url, registeredMounts)) openTab(url)
                    }
                    return deny
                }
                return GeckoResult.fromValue(AllowOrDeny.ALLOW)
            }
            val registered = MountPolicy.registeredMount(url, registeredMounts)
            if (registered != null && registered != launch.server.url &&
                MountPolicy.siteLink(registered, url, registeredMounts) && !tab.publicPage &&
                request.hasUserGesture && !request.isRedirect && interactive(tab) && fileScope(tab) != null &&
                tab.gesture.consume(tab.document, now)) {
                if (EmbeddedPageBinding.requestRegisteredPage(token, url)) window?.finish()
                return deny
            }
            if (tab.publicPage || !request.hasUserGesture || request.isRedirect || !interactive(tab) || fileScope(tab) == null) return deny
            if (newWindow && (blank || owns(tab, url)) && ownedTabs.size < MAX_TABS &&
                (!FileRules.ticketPath(launch.server.url, url) || ticket)) {
                tab.pendingWindow = WindowGrant(url, tab.document, now + 3_000L)
                tab.gesture.clear()
                return GeckoResult.fromValue(AllowOrDeny.ALLOW)
            }
            when (mount.classify(url, neighbours)) {
                LinkKind.PUBLIC -> offerLink(tab, url, share = true)
                LinkKind.EXTERNAL -> offerLink(tab, url, share = false)
                else -> notice("无法安全打开此链接。", "This link cannot be opened safely.")
            }
            return deny
        }

        override fun onSubframeLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> {
            val tab = liveTab(tabId, session)
            val allowed = tab != null && prefsReady && guardReady && enforceAdmission() && owns(tab, request.uri) &&
                !FileRules.ticketPath(launch.server.url, request.uri) && request.target != GeckoSession.NavigationDelegate.TARGET_WINDOW_NEW
            return GeckoResult.fromValue(if (allowed) AllowOrDeny.ALLOW else AllowOrDeny.DENY)
        }

        override fun onLocationChange(session: GeckoSession, url: String?,
            perms: List<GeckoSession.PermissionDelegate.ContentPermission>, hasUserGesture: Boolean) {
            val tab = liveTab(tabId, session) ?: return
            if (url == "about:blank" && tab.location == null) return
            // A download-only public session must never display an HTML or login fallback.
            if (tab.publicDownload != null || url == null || !owns(tab, url)) { removeTab(tabId); return }
            val opener = ownedTabs[tab.opener]
            val initialChild = tab.document == 0L && !tab.publicPage && opener != null && tab.attachment?.let {
                it.document == opener.document && it.expires >= SystemClock.elapsedRealtime() && interactive(opener)
            } == true
            documentChanged(tab, url) // A reload of the same URL is also a new document.
            if (initialChild && session.isOpen) selectTab(tabId)
        }

        override fun onNewSession(session: GeckoSession, uri: String): GeckoResult<GeckoSession>? {
            val source = liveTab(tabId, session) ?: return null
            val grant = source.pendingWindow
            source.pendingWindow = null
            val now = SystemClock.elapsedRealtime()
            val blank = uri.isEmpty() || uri == "about:blank"
            if (!interactive(source) || source.publicPage || (!blank && !owns(source, uri)) || ownedTabs.size >= MAX_TABS ||
                grant == null || grant.document != source.document || grant.uri != uri || now > grant.expires) return null
            val child = newTab(publicPage = false, opener = source.id)
            // A blank reserved by NF may later receive one exact ticket via location.replace.
            // Keep its initiator visible; never manufacture a GET from a Gecko navigation.
            if (blank) child.reservation = grant.copy(expires = now + 60_000L)
            else child.attachment = grant.copy(expires = now + 60_000L)
            main.postDelayed({
                if (liveTab(child.id, child.session) === child && child.document == 0L &&
                    (child.reservation != null || !child.session.isOpen)) removeTab(child.id)
            }, if (blank) 60_000L else 5_000L)
            return GeckoResult.fromValue(child.session)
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
            if (tab.id == currentTabId) credentials?.revoke()
            if (tab.document == 0L && tab.opener != null && tab.location == null) {
                // Keep the opener selected until we know this is a real document rather than a
                // download-only child. The latter must never steal input or replace its opener.
                if (tab.reservation != null || tab.attachment != null) return
            }
            // A provisional load may turn into an attachment. Keep the committed location and
            // gesture until Gecko reports the actual document, but revoke any prior file lease.
            if (tab.id == currentTabId) lastWindow?.get()?.cancelFiles()
            tab.pendingWindow = null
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
            window?.updateTabProgress(EmbeddedTabInfo(tab.id, tab.state, tab.progress, tab.publicPage))
            if (currentTabId == tabId) showCurrentTabStatus(tab)
        }

        override fun onPageStop(session: GeckoSession, success: Boolean) {
            val tab = liveTab(tabId, session) ?: return
            tab.state = if (success) EmbeddedTabState.LOADED else EmbeddedTabState.FAILED
            if (success) tab.progress = 100
            tab.message = when {
                !success -> null
                tab.publicPage -> "公开分享 · 临时分区" to "Public share · temporary profile"
                else -> "本服务器 · 独立持久存储" to "This server · separate persistent storage"
            }
            refreshTabs()
            emitState(if (success) "loaded" else "load-stopped")
        }
    }

    private fun contentFor(tabId: String) = object : GeckoSession.ContentDelegate {
        override fun onExternalResponse(session: GeckoSession, response: WebResponse) {
            val tab = liveTab(tabId, session)
            val activity = window
            val grant = tab?.attachment
            tab?.attachment = null
            val child = tab?.takeIf { it.opener != null && it.document == 0L }
            val source = if (child == null) tab else ownedTabs[child.opener]
            val scope = source?.let { if (child?.publicDownload != null) publicDownloadScope(child, it) else fileScope(it) }
            val now = SystemClock.elapsedRealtime()
            val approved = if (grant != null) grant.document == source?.document && grant.uri == response.uri && now <= grant.expires
                else child == null && tab != null && tab.gesture.consume(tab.document, now)
            fun finishChild() {
                if (child != null) main.post {
                    if (liveTab(tabId, session) === child && child.document == 0L) removeTab(tabId)
                }
            }
            val body = response.body
            if (body == null || source == null || tab == null || scope == null || activity == null || !interactive(source) ||
                !ownsDownload(tab, response.uri) || !approved) {
                runCatching { body?.close() }
                finishChild()
                if (source != null && interactive(source)) notice("仅能保存当前页面点选的站内文件。", "Select a file in the current server page to save it.")
                return
            }
            responseBindings[scope] = (responseBindings[scope] ?: 0) + 1
            var released = false
            val hostFiles = activity.hostFiles()
            retainedTransfers.add(hostFiles)
            val finished: () -> Unit = {
                main.post {
                    if (!released) {
                        released = true
                        val count = responseBindings[scope] ?: 0
                        if (count <= 1) responseBindings.remove(scope) else responseBindings[scope] = count - 1
                        retainedTransfers.remove(hostFiles)
                        finishChild()
                    }
                }
            }
            try {
                hostFiles.saveResponse(scope, response.uri, response.statusCode, response.headers, response.redirected, body, finished)
            } catch (_: Exception) {
                runCatching { body.close() }
                finished()
            }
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
            val tab = liveTab(tabId, session)
            val activity = window
            val scope = tab?.let(::fileScope)
            val multiple = prompt.type == GeckoSession.PromptDelegate.FilePrompt.Type.MULTIPLE
            if (tab == null || tab.publicPage || scope == null || activity == null || !interactive(tab) ||
                !tab.gesture.consume(tab.document, SystemClock.elapsedRealtime()) ||
                prompt.capture != GeckoSession.PromptDelegate.FilePrompt.Capture.NONE ||
                (!multiple && prompt.type != GeckoSession.PromptDelegate.FilePrompt.Type.SINGLE)) {
                if (tab != null && interactive(tab)) notice("请点选本机文件，不支持拍摄或目录上传。", "Choose local files, not a camera or folder.")
                return GeckoResult.fromValue(prompt.dismiss())
            }
            val result = GeckoResult<GeckoSession.PromptDelegate.PromptResponse>()
            prompt.delegate = object : GeckoSession.PromptDelegate.PromptInstanceDelegate {
                override fun onPromptDismiss(dismissed: GeckoSession.PromptDelegate.BasePrompt) {
                    if (dismissed === prompt && !prompt.isComplete) activity.cancelFiles()
                }
            }
            activity.hostFiles().chooseEngineUpload(scope, multiple, prompt.mimeTypes) { uris ->
                prompt.delegate = null
                if (prompt.isComplete) { result.complete(null); return@chooseEngineUpload }
                if (uris == null || !ownsFile(activity, scope) || !interactive(tab)) {
                    result.complete(prompt.dismiss())
                } else {
                    val response = runCatching { prompt.confirm(app, uris) }.getOrElse {
                        activity.cancelFiles()
                        if (!prompt.isComplete) prompt.dismiss() else null
                    }
                    result.complete(response)
                }
            }
            return result
        }
        override fun onPopupPrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.PopupPrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> {
            // Gecko only prompts here for a popup its own blocker rejected. User-initiated windows
            // use onLoadRequest + onNewSession instead; a site cannot promote a script popup.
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
        if (hydratingTabs) return
        val snapshot = tabs
        if (bound) {
            // A blank popup may become a one-use download. It is not a restorable page.
            val normal = ownedTabs.values.filter { !it.publicPage && (it.opener == null || it.document != 0L) }.map { it.id }
            // Empty is an authoritative close of the last restorable page. The manager
            // retires this group rather than retaining an ordinary tab behind a temporary share.
            EmbeddedPageBinding.publishTabs(token, normal, currentTabId?.takeIf { it in normal })
        }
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
        credentials?.close()
        main.removeCallbacksAndMessages(null)
        val activeGuard = port?.takeIf { guardReady && ownedTabs.isNotEmpty() }
        guardReady = false
        guardConnectionsAllowed = false
        if (screenRegistered) runCatching { app.unregisterReceiver(screenReceiver) }
        if (networkRegistered) runCatching { network?.unregisterNetworkCallback(routes) }
        finishWindow()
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
        retainedTransfers.toList().forEach { runCatching { it.closeWindow(preserveAcceptedDownload = false) } }
        retainedTransfers.clear()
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
        credentials?.revoke()
        window = null
        try {
            expireGestures()
            // The tab and overview survive Home. Only the owner controls background rendering.
            activity.pauseDisplay()
            renderPolicyChanged()
        } catch (_: Exception) { closeBrowser() }
    }

    fun forgetWindow(activity: EmbeddedBrowserActivity) {
        detach(activity)
        if (lastWindow?.get() === activity) {
            lastWindow = null
            if (!managed && !activity.isChangingConfigurations) closeBrowser()
        }
    }

    fun windowStopped(activity: EmbeddedBrowserActivity, changingConfiguration: Boolean) {
        if (closing || lastWindow?.get()?.let { it !== activity } == true) return
        if (!unlocked(app) || (!managed && !changingConfiguration && activity.isFinishing)) closeBrowser()
        else if (window == null) {
            // Android can deactivate a Gecko surface after onPause. Reapply the selected background
            // policy once that transition has finished, only to this still-owned window.
            main.post {
                if (!closing && window == null && lastWindow?.get() === activity) renderPolicyChanged()
            }
        }
    }

    fun reload(activity: EmbeddedBrowserActivity) {
        val current = currentTabId?.let { ownedTabs[it] } ?: return
        if (window === activity && prefsReady && guardReady && enforceAdmission()) current.session.reload()
    }

    fun back(activity: EmbeddedBrowserActivity): Boolean {
        val current = currentTabId?.let { ownedTabs[it] } ?: return false
        if (window !== activity || !prefsReady || !guardReady || !enforceAdmission()) return false
        // Back at a tab's root must not tear down the other tabs and their unsaved documents.
        if (!current.canGoBack) {
            if (current.publicPage && ownedTabs.size > 1) return removeTab(current.id)
            return false
        }
        current.session.goBack()
        return true
    }

    companion object {
        private const val MAX_TABS = PageRegistry.MAX_LIVE_TABS
        private const val GUARD_ID = "embedded-guard@narrafork.dev"
        private const val GUARD_LOCATION = "resource://android/assets/embedded-guard/"
        private const val NATIVE_APP = "embedded_guard"

        fun unlocked(context: Context): Boolean = runCatching {
            context.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
                context.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true &&
                context.getSystemService(PowerManager::class.java)?.isInteractive == true
        }.getOrDefault(false)

        fun stage(context: Context, launch: EmbeddedLaunch, source: IBinder?, credentials: IBinder? = null): Boolean =
            EmbeddedPageBinding.isLive(launch.nonce) && obtain(context, launch, managed = true, source, credentials) != null

        fun legacy(context: Context, launch: EmbeddedLaunch, source: IBinder?, credentials: IBinder? = null): EmbeddedPageOwner? =
            obtain(context, launch, managed = false, source, credentials)

        private fun obtain(context: Context, launch: EmbeddedLaunch, managed: Boolean, source: IBinder?, credentials: IBinder?): EmbeddedPageOwner? {
            check(Looper.myLooper() == Looper.getMainLooper())
            if (!EmbeddedProfiles.inBrowserProcess(context) || !unlocked(context)) return null
            val previous = EmbeddedBrowserProcess.owner
            if (previous != null) return previous.takeIf { !it.closing && it.managed == managed && it.launch == launch }
            if (EmbeddedBrowserProcess.claimed || (!managed && (EmbeddedPageBinding.hasHandoffs() ||
                    !runCatching { EmbeddedProfiles.isReserved(context, launch) }.getOrDefault(false)))) return null
            if (launch.proxy.hasCredentials != (source != null)) return null
            val owner = EmbeddedPageOwner(context.applicationContext, launch, managed, source, credentials)
            EmbeddedBrowserProcess.owner = owner
            owner.start()
            return owner.takeUnless { it.closing }
        }
    }
}
