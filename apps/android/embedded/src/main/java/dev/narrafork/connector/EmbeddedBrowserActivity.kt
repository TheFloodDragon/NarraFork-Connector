package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import androidx.annotation.OptIn
import java.net.URI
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
import org.mozilla.geckoview.GeckoView
import org.mozilla.geckoview.WebExtension
import org.mozilla.geckoview.WebExtensionController
import org.mozilla.geckoview.WebRequestError
import org.mozilla.geckoview.WebResponse

/** One Activity, one disk profile, one runtime, and one lifetime of :embeddedbrowser. */
@OptIn(markerClass = [ExperimentalGeckoViewApi::class])
class EmbeddedBrowserActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())
    private var launch: EmbeddedLaunch? = null
    private var runtime: GeckoRuntime? = null
    private var session: GeckoSession? = null
    private var port: WebExtension.Port? = null
    private var prefsReady = false
    private var guardReady = false
    private var closing = false
    private var resumed = false
    private var canGoBack = false
    private var screenReceiverRegistered = false
    private var lastNotice = 0L
    private var ui: NativeUi? = null
    private var view: GeckoView? = null
    private var status: TextView? = null
    private val startupTimeout = Runnable { fail("网页安全配置未完成，已停止启动。", "Browser security setup timed out.") }
    private val shutdownTimeout = Runnable {
        emitState("shutdown-timeout")
        // A forced exit is not a storage-flush receipt. The next start must recover the profile.
        finish()
        EmbeddedBrowserProcess.exit(this)
    }
    private val screenReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF) closeBrowser()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(null)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        if (!EmbeddedProfiles.inBrowserProcess(this)) {
            finish()
            return
        }
        if (EmbeddedBrowserProcess.claimed) {
            // This rejected instance must not kill the PID while its owner is still shutting down.
            closing = true
            EmbeddedBrowserProcess.activity?.closeBrowser()
            finish()
            return
        }
        EmbeddedBrowserProcess.claimed = true
        EmbeddedBrowserProcess.activity = this
        try {
            launch = EmbeddedLaunch.fromIntent(this, intent)
            createUi(requireNotNull(launch))
            if (Build.VERSION.SDK_INT >= 33) onBackInvokedDispatcher.registerOnBackInvokedCallback(
                android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::back,
            )
            val filter = IntentFilter(Intent.ACTION_SCREEN_OFF)
            if (Build.VERSION.SDK_INT >= 33) registerReceiver(screenReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            else registerReceiver(screenReceiver, filter)
            screenReceiverRegistered = true
            main.postDelayed(startupTimeout, 45000)
            acquireAndStart(SystemClock.elapsedRealtime() + 3000)
        } catch (_: Exception) {
            fail("网页启动参数无效，已停止启动。", "Invalid browser launch configuration.")
        } catch (_: LinkageError) {
            fail("内置引擎无法启动。", "The bundled engine could not start.")
        }
    }

    private fun createUi(launch: EmbeddedLaunch) {
        val native = NativeUi(this).also {
            it.theme = launch.theme
            it.language = launch.language
            it.paintWindow()
        }
        ui = native
        val root = native.column().apply { setBackgroundColor(native.paper) }
        val bar = native.row()
        bar.addView(native.icon(android.R.drawable.ic_media_previous, native.t("后退", "Back")) { back() })
        bar.addView(native.column().apply {
            layoutParams = LinearLayout.LayoutParams(0, -2, 1f)
            addView(native.text(launch.server.name, 17, true))
            addView(native.text(native.t("GeckoView · 内置引擎", "GeckoView · bundled engine"), 12, false, true))
        })
        bar.addView(native.icon(android.R.drawable.ic_popup_sync, native.t("刷新", "Reload")) {
            if (prefsReady && guardReady && !closing) session?.reload()
        })
        bar.addView(native.button(native.t("关闭", "Close")) { closeBrowser() })
        root.addView(bar)
        native.rule(root)
        status = native.text(native.t("正在验证网页网络配置…", "Verifying browser network settings…"), 13, false, true)
            .apply { setPadding(native.dp(14), native.dp(5), native.dp(14), native.dp(5)) }
        root.addView(status)
        native.transportWarning(launch.server.url)?.let(root::addView)
        view = GeckoView(this).apply {
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            setBackgroundColor(native.paper)
        }
        root.addView(view, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(root)
    }

    private fun acquireAndStart(deadline: Long) {
        if (closing) return
        try {
            val lease = EmbeddedProfiles.tryLease(this)
            if (lease == null) {
                if (SystemClock.elapsedRealtime() < deadline) main.postDelayed({ acquireAndStart(deadline) }, 40)
                else fail("另一个网页仍在关闭，请稍后重试。", "Another browser is still closing. Try again shortly.")
                return
            }
            // Never call lease.close in this process, even when startup or shutdown fails.
            EmbeddedBrowserProcess.lease = lease
            val snapshot = requireNotNull(launch)
            EmbeddedProfiles.claim(this, snapshot)
            val expected = EmbeddedGeckoPreferences.expected(snapshot)
            val config = EmbeddedGeckoPreferences.write(this, snapshot, expected)
            val settings = GeckoRuntimeSettings.Builder()
                .arguments(arrayOf("-profile", EmbeddedProfiles.profile(this, snapshot.server.profile).absolutePath))
                .configFilePath(config.absolutePath)
                .remoteDebuggingEnabled(false)
                .debugLogging(false)
                .consoleOutput(false)
                .enterpriseRootsEnabled(true)
                .build()
            val engine = GeckoRuntime.create(applicationContext, settings)
            runtime = engine
            engine.setDelegate {
                emitState("shutdown")
                main.removeCallbacks(shutdownTimeout)
                finish()
                // Keep the lease reachable until this PID is killed, not merely until onShutdown.
                EmbeddedBrowserProcess.exit(this)
            }
            emitState("starting")
            verifyPreferences(expected)
            prepareGuard(engine)
        } catch (_: Exception) {
            fail("内置引擎或独立存储无法启动。", "The bundled engine or its storage could not start.")
        } catch (_: LinkageError) {
            fail("内置引擎无法加载。", "The bundled engine could not load.")
        }
    }

    private fun verifyPreferences(expected: Map<String, Any>) {
        // Main Looper satisfies @HandlerThread. No GeckoSession exists at this point.
        GeckoPreferenceController.getGeckoPrefs(expected.keys.toList()).accept({ preferences ->
            if (closing) return@accept
            val actual = preferences?.associateBy { it.pref }
            val matches = preferences != null && actual != null && actual.size == expected.size &&
                preferences.size == expected.size && expected.all { (name, value) ->
                    val pref = actual[name]
                    val type = when (value) {
                        is Boolean -> GeckoPreferenceController.PREF_TYPE_BOOL
                        is Int -> GeckoPreferenceController.PREF_TYPE_INT
                        is String -> GeckoPreferenceController.PREF_TYPE_STRING
                        else -> GeckoPreferenceController.PREF_TYPE_INVALID
                    }
                    pref != null && pref.type == type && pref.value == value
                }
            if (!matches) {
                fail("代理配置读回不一致，网页未打开。", "Proxy readback did not match. The page was not opened.")
                return@accept
            }
            prefsReady = true
            emitState("prefs-ready")
            maybeOpenSession()
        }, {
            if (!closing) fail("无法核验代理配置，网页未打开。", "Proxy settings could not be verified.")
        })
    }

    private fun prepareGuard(engine: GeckoRuntime) {
        val controller = engine.webExtensionController
        controller.ensureBuiltIn(GUARD_LOCATION, GUARD_ID).accept({ installed ->
            if (closing) return@accept
            if (installed == null || installed.id != GUARD_ID) {
                fail("请求过滤器身份不符。", "Request guard identity did not match.")
                return@accept
            }
            // Persisted APP_STARTUP backgrounds may wait for the first browser window. An app
            // disable/enable cycle starts this bundled persistent background before any session.
            controller.disable(installed, WebExtensionController.EnableSource.APP).accept({ disabled ->
                if (closing) return@accept
                if (disabled == null) {
                    fail("请求过滤器无法初始化。", "Request guard could not initialize.")
                    return@accept
                }
                disabled.setMessageDelegate(guardMessages, NATIVE_APP)
                controller.enable(disabled, WebExtensionController.EnableSource.APP).accept({ enabled ->
                    if (closing) return@accept
                    if (enabled == null || enabled.id != GUARD_ID) {
                        fail("请求过滤器无法启用。", "Request guard could not be enabled.")
                    } else enabled.setMessageDelegate(guardMessages, NATIVE_APP)
                }, { if (!closing) fail("请求过滤器无法启用。", "Request guard could not be enabled.") })
            }, { if (!closing) fail("请求过滤器无法初始化。", "Request guard could not initialize.") })
        }, { if (!closing) fail("随包请求过滤器无法载入。", "The bundled request guard could not load.") })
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
            if (closing || connected.name != NATIVE_APP || !trusted(connected.sender) || port != null) {
                connected.disconnect()
                return
            }
            port = connected
            connected.setDelegate(object : WebExtension.PortDelegate {
                override fun onPortMessage(message: Any, incoming: WebExtension.Port) {
                    if (closing) return
                    try {
                        check(incoming === port && trusted(incoming.sender) && !guardReady)
                        val receipt = message as? JSONObject ?: throw IllegalArgumentException()
                        EmbeddedLaunch.exactKeys(receipt, setOf("type", "version", "nonce"))
                        check(receipt.get("type") == "ready" && receipt.get("version") == 1)
                        check(receipt.get("nonce") == requireNotNull(launch).nonce)
                        guardReady = true
                        emitState("guard-ready")
                        maybeOpenSession()
                    } catch (_: Exception) {
                        guardReady = false
                        fail("请求过滤器回执无效，网页已停止。", "Request guard verification failed.")
                    }
                }

                override fun onDisconnect(disconnected: WebExtension.Port) {
                    if (disconnected !== port || closing) return
                    port = null
                    guardReady = false
                    fail("请求过滤器已断开，网页已停止。", "Request guard disconnected. The page was stopped.")
                }
            })
            val snapshot = requireNotNull(launch)
            try {
                connected.postMessage(JSONObject().put("type", "configure").put("version", 1)
                    .put("nonce", snapshot.nonce).put("mount", snapshot.server.url)
                    .put("neighbours", JSONArray(snapshot.mounts)))
            } catch (_: Exception) {
                fail("请求过滤器无法配置。", "Request guard configuration failed.")
            }
        }
        // No sendNativeMessage handler or content-message delegate is exposed to remote pages.
    }

    private fun maybeOpenSession() {
        if (closing || !resumed || !prefsReady || !guardReady || session != null) return
        try {
            val snapshot = requireNotNull(launch)
            val next = GeckoSession(GeckoSessionSettings.Builder()
                .usePrivateMode(false)
                .suspendMediaWhenInactive(true).build())
            next.navigationDelegate = navigation
            next.progressDelegate = progress
            next.contentDelegate = content
            next.promptDelegate = prompts
            next.permissionDelegate = object : GeckoSession.PermissionDelegate {
                override fun onContentPermissionRequest(
                    session: GeckoSession, perm: GeckoSession.PermissionDelegate.ContentPermission,
                ): GeckoResult<Int> = GeckoResult.fromValue(GeckoSession.PermissionDelegate.ContentPermission.VALUE_DENY)
            }
            session = next
            next.open(requireNotNull(runtime))
            view?.setSession(next)
            next.setActive(true)
            main.removeCallbacks(startupTimeout)
            status?.text = ui?.t("正在连接本服务器…", "Connecting to this server…")
            emitState("ready")
            next.loadUri(snapshot.server.url)
        } catch (_: Exception) {
            fail("网页会话无法打开。", "The browser session could not open.")
        }
    }

    private fun own(uri: String): Boolean = runCatching {
        val snapshot = requireNotNull(launch)
        requireNotNull(MountPolicy.parse(snapshot.server.url)).classify(
            uri, snapshot.mounts.map { requireNotNull(MountPolicy.parse(it)) },
        ) == LinkKind.OWN
    }.getOrDefault(false)

    private val navigation = object : GeckoSession.NavigationDelegate {
        override fun onLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> {
            val allowed = !closing && prefsReady && guardReady &&
                request.target != GeckoSession.NavigationDelegate.TARGET_WINDOW_NEW && own(request.uri)
            if (!allowed) notice("该链接不在当前服务器的网页范围内。", "This link is outside the current server's page scope.")
            return GeckoResult.fromValue(if (allowed) AllowOrDeny.ALLOW else AllowOrDeny.DENY)
        }

        override fun onSubframeLoadRequest(
            session: GeckoSession, request: GeckoSession.NavigationDelegate.LoadRequest,
        ): GeckoResult<AllowOrDeny> = GeckoResult.fromValue(
            if (!closing && prefsReady && guardReady && own(request.uri)) AllowOrDeny.ALLOW else AllowOrDeny.DENY,
        )

        override fun onNewSession(session: GeckoSession, uri: String): GeckoResult<GeckoSession>? {
            notice("此版本暂不支持弹出新窗口。", "New browser windows are not supported in this edition.")
            return null
        }

        override fun onCanGoBack(session: GeckoSession, canGoBack: Boolean) {
            this@EmbeddedBrowserActivity.canGoBack = canGoBack
        }

        override fun onLoadError(session: GeckoSession, uri: String?, error: WebRequestError): GeckoResult<String>? {
            if (closing) return null
            emitState("load-error", error.code)
            if (error.category == WebRequestError.ERROR_CATEGORY_SECURITY) {
                status?.text = ui?.t("TLS 证书验证失败，连接已停止。", "TLS certificate validation failed. The connection was stopped.")
                ui?.let { native -> native.dialog(AlertDialog.Builder(this@EmbeddedBrowserActivity)
                    .setTitle(native.t("无法验证服务器证书", "Server certificate could not be verified"))
                    .setMessage(native.t("连接已停止。请检查服务器证书和设备时间后重试。", "The connection was stopped. Check the server certificate and device time before retrying."))
                    .setPositiveButton(android.R.string.ok, null)) }
            } else status?.text = ui?.t("网页连接失败，请检查服务器与代理后重试。", "Page connection failed. Check the server and proxy, then retry.")
            // Null aborts the load; no error-page script, addCertException, or TLS override.
            return null
        }
    }

    private val progress = object : GeckoSession.ProgressDelegate {
        override fun onPageStart(session: GeckoSession, url: String) {
            if (!closing) emitState("ready")
        }
        override fun onPageStop(session: GeckoSession, success: Boolean) {
            if (closing) return
            if (success) status?.text = ui?.t("本服务器 · 独立持久存储", "This server · separate persistent storage")
            emitState(if (success) "loaded" else "load-stopped")
        }
    }

    private val content = object : GeckoSession.ContentDelegate {
        override fun onExternalResponse(session: GeckoSession, response: WebResponse) {
            runCatching { response.body?.close() }
            notice("此版本暂不支持网页下载。", "Page downloads are not supported in this edition.")
        }
        override fun onCloseRequest(session: GeckoSession) = closeBrowser()
        override fun onCrash(session: GeckoSession) = fail("网页引擎异常退出，请重新打开。", "The browser engine stopped. Open the page again.")
    }

    private val prompts = object : GeckoSession.PromptDelegate {
        override fun onFilePrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.FilePrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> {
            notice("此版本暂不支持网页文件选择。", "File selection is not supported in this edition.")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        override fun onPopupPrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.PopupPrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> {
            notice("此版本暂不支持弹出新窗口。", "New browser windows are not supported in this edition.")
            return GeckoResult.fromValue(prompt.dismiss())
        }
        override fun onBeforeUnloadPrompt(session: GeckoSession, prompt: GeckoSession.PromptDelegate.BeforeUnloadPrompt): GeckoResult<GeckoSession.PromptDelegate.PromptResponse> =
            GeckoResult.fromValue(prompt.confirm(AllowOrDeny.ALLOW))
    }

    private fun notice(cn: String, en: String) {
        val now = SystemClock.elapsedRealtime()
        if (closing || now - lastNotice < 1500) return
        lastNotice = now
        Toast.makeText(this, ui?.t(cn, en) ?: cn, Toast.LENGTH_LONG).show()
    }

    private fun fail(cn: String, en: String) {
        if (closing) return
        notice(cn, en)
        status?.text = ui?.t(cn, en) ?: cn
        emitState("failed")
        closeBrowser()
    }

    private fun emitState(phase: String, errorCode: Int? = null) {
        val snapshot = launch ?: return
        val event = Intent(packageName + ".embedded.STATE").setPackage(packageName)
            .putExtra("profile", snapshot.server.profile).putExtra("pid", Process.myPid())
            .putExtra("phase", phase).putExtra("prefsReady", prefsReady).putExtra("guardReady", guardReady)
        if (errorCode != null) event.putExtra("errorCode", errorCode)
        // Only app/signature-permission receivers can observe metadata; no page content or URL.
        sendBroadcast(event, packageName + ".permission.ENGINE_CONTROL")
    }

    internal fun closeBrowser(target: EmbeddedCloseRequest) {
        val snapshot = launch ?: return
        if (target.matches(snapshot.server.profile, snapshot.nonce)) closeBrowser()
    }

    internal fun closeBrowser() {
        if (closing) return
        closing = true
        if (EmbeddedBrowserProcess.activity !== this) {
            finish()
            return
        }
        main.removeCallbacks(startupTimeout)
        emitState("closing")
        view?.visibility = View.INVISIBLE
        runCatching { session?.stop() }
        runCatching { session?.setActive(false) }
        runCatching { view?.releaseSession() }
        runCatching { session?.close() }
        session = null
        guardReady = false
        runCatching { port?.disconnect() }
        port = null
        main.postDelayed(shutdownTimeout, 10000)
        val engine = runtime
        if (engine == null) {
            main.removeCallbacks(shutdownTimeout)
            finish()
            EmbeddedBrowserProcess.exit(this)
        } else runCatching { engine.shutdown() }.onFailure { shutdownTimeout.run() }
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        if ((getSystemService(Context.KEYGUARD_SERVICE) as KeyguardManager).isKeyguardLocked) {
            closeBrowser()
            return
        }
        if (!closing) {
            view?.visibility = View.VISIBLE
            session?.setActive(true)
            maybeOpenSession()
        }
    }

    override fun onPause() {
        resumed = false
        view?.visibility = View.INVISIBLE
        runCatching { session?.stop() }
        runCatching { session?.setActive(false) }
        super.onPause()
    }

    override fun onStop() {
        closeBrowser()
        super.onStop()
    }

    override fun onDestroy() {
        if (screenReceiverRegistered) runCatching { unregisterReceiver(screenReceiver) }
        closeBrowser()
        super.onDestroy()
    }

    // API 33+ uses the platform dispatcher registered in onCreate; this serves API 26–32.
    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("API 26–32 back dispatcher")
    override fun onBackPressed() {
        if (Build.VERSION.SDK_INT < 33) back()
    }

    private fun back() {
        if (!closing && canGoBack && prefsReady && guardReady) session?.goBack()
        else closeBrowser()
    }

    companion object {
        private const val GUARD_ID = "embedded-guard@narrafork.dev"
        private const val GUARD_LOCATION = "resource://android/assets/embedded-guard/"
        private const val NATIVE_APP = "embedded_guard"
    }
}
