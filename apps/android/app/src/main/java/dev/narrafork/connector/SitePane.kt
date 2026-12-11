package dev.narrafork.connector

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Bitmap
import android.net.Uri
import android.net.http.SslError
import android.os.Message
import android.view.ActionMode
import android.view.View
import android.view.ViewGroup
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.webkit.*
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong

/** Hidden site documents stay detached and cannot acquire an IME, Android selection, or accessibility actions. */
@SuppressLint("ViewConstructor")
private class SiteWebView(activity: Activity) : WebView(activity) {
    private var inputAllowed = false
    private var selection: ActionMode? = null
    fun allowInput(value: Boolean) {
        if (!value) {
            inputAllowed = false
            selection?.finish(); selection = null
            if (hasFocus()) {
                context.getSystemService(InputMethodManager::class.java).hideSoftInputFromWindow(windowToken, 0)
                clearFocus()
            }
            isFocusableInTouchMode = false; isFocusable = false
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
        } else {
            inputAllowed = true; isFocusable = true; isFocusableInTouchMode = true
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_AUTO
        }
    }
    private fun inputLive() = inputAllowed && isAttachedToWindow && isShown && hasWindowFocus()
    override fun startActionMode(callback: ActionMode.Callback): ActionMode? =
        if (inputLive()) super.startActionMode(callback).also { selection = it } else null
    override fun startActionMode(callback: ActionMode.Callback, type: Int): ActionMode? =
        if (inputLive()) super.startActionMode(callback, type).also { selection = it } else null
    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? =
        if (inputLive()) super.onCreateInputConnection(outAttrs) else null
    override fun performAccessibilityAction(action: Int, arguments: android.os.Bundle?): Boolean =
        inputLive() && super.performAccessibilityAction(action, arguments)
}

/** A worker belongs to a profile, not to the last pane that installed its client. */
private class WorkerGrants {
    @Volatile var grants: List<() -> Boolean> = emptyList()
    fun allowed() = grants.any { it() }
}

/** Each document is unprivileged, including child windows. No JavaScript/native bridge. */
internal class SitePane
private constructor(
    val server: Server,
    val taskToken: String?,
    val profileName: String,
    val publicPage: Boolean,
    val web: WebView,
    private val mount: MountPolicy,
    private val neighbours: List<MountPolicy>,
    private val host: Events,
    private val networkOwner: Long,
    private var silentPreload: Boolean,
    private val workerGate: WorkerGrants,
    val grant: () -> Boolean,
) {
    interface Events {
        fun notice(zh: String, en: String)

        /** Visible, unlocked, revalidated and still attached; never true for a preload. */
        fun interactive(pane: SitePane): Boolean

        fun popup(parent: SitePane, result: Message): Boolean

        fun share(parent: SitePane, url: String)

        fun downloadPublicMarkdown(parent: SitePane, url: String)

        fun external(parent: SitePane, url: String)

        fun close(pane: SitePane)

        fun changed(pane: SitePane)

        fun loadFailed(pane: SitePane)

        fun choose(
            pane: SitePane,
            params: WebChromeClient.FileChooserParams,
            reply: ValueCallback<Array<Uri>>,
        ): Boolean

        fun download(url: String?)
    }

    val doc = AtomicLong(next.incrementAndGet())
    @Volatile
    var closed = false
        private set

    @Volatile private var suspended = false // external system picker only; never for Home
    private var renderEnabled = true
    private var enginePaused = false
    @Volatile private var presented = false
    private var jsDialog: android.app.AlertDialog? = null
    private fun canShowUi() = presented && !closed && !suspended && host.interactive(this)
    val canKeepInBackground get() = !publicPage && !atIdentityProvider && idpOrigin == null

    fun setPresented(value: Boolean) {
        presented = value && !closed
        if (presented && silentPreload) {
            runCatching { WebViewCompat.setAudioMuted(web, false) }.onSuccess { silentPreload = false }
        }
        (web as SiteWebView).allowInput(presented)
        if (!presented) { jsDialog?.dismiss(); jsDialog = null }
    }
    @Volatile private var idpOrigin: String? = null
    private var waitingForTarget = true
    var committed = false
        private set

    @Volatile var loading = true
        private set
    @Volatile var loadError = false
        private set
    @Volatile var loadProgress = 0
        private set

    var atIdentityProvider = false
        private set

    val fileScope: FileScope?
        get() =
            if (
                closed ||
                    publicPage ||
                    atIdentityProvider ||
                    !committed ||
                    suspended || !presented ||
                    !WebViewNetwork.ready(networkOwner)
            )
                null
            else FileScope(server.id, server.epoch, profileName, server.url, doc.get())

    private fun isIdp(url: String): Boolean {
        val uri = MountPolicy.secureUri(url) ?: return false
        return idpOrigin != null &&
            idpOrigin == "https://${uri.host.lowercase()}:${MountPolicy.port(uri)}"
    }

    private fun allowed(url: String, top: Boolean): Boolean {
        if (closed || suspended || workerGate.grants.isEmpty() || !grant() || !WebViewNetwork.ready(networkOwner)) return false
        if (publicPage && !presented) return false
        if (url == "about:blank") return waitingForTarget && top
        return when (mount.classify(url, neighbours)) {
            LinkKind.OWN -> !publicPage || !top
            LinkKind.PUBLIC -> publicPage
            LinkKind.EXTERNAL -> presented && !publicPage && isIdp(url)
            LinkKind.BLOCK -> false
        }
    }

    fun allowIdpOnce(url: String) {
        val uri = MountPolicy.secureUri(url) ?: return
        if (
            closed ||
                suspended ||
                !WebViewNetwork.ready(networkOwner) ||
                publicPage ||
                !canShowUi() || mount.classify(url, neighbours) != LinkKind.EXTERNAL
        )
            return
        idpOrigin = "https://${uri.host.lowercase()}:${MountPolicy.port(uri)}"
        web.loadUrl(url)
    }

    fun load(url: String) {
        require(allowed(url, true))
        web.loadUrl(url)
    }

    fun ownsPublicGet(url: String) =
        !publicPage &&
            !atIdentityProvider &&
            committed &&
            !closed &&
            canShowUi() &&
            mount.classify(url, neighbours) == LinkKind.OWN

    fun ownsPublicMarkdown(url: String) =
        !publicPage &&
            !atIdentityProvider &&
            committed &&
            !closed &&
            canShowUi() &&
            mount.classify(url, neighbours) == LinkKind.PUBLIC &&
            url.substringBefore('?').substringBefore('#').substringAfterLast('/').endsWith(".md", ignoreCase = true)

    fun verifiedBack(): Boolean {
        if (!canShowUi()) return false
        val h = web.copyBackForwardList()
        val index = h.currentIndex - 1
        if (index < 0 || !allowed(h.getItemAtIndex(index).url, true)) return false
        web.goBack()
        return true
    }

    private fun noticeBlocked() {
        if (canShowUi()) host.notice("已阻止离开此服务器或未经确认的跳转。", "Navigation outside this server was blocked.")
    }

    /** Own the window so hiding/revoking a page also dismisses any already-open script prompt. */
    private fun scriptDialog(message: String?, result: JsResult, default: String? = null): Boolean {
        if (!canShowUi() || !web.hasWindowFocus() || jsDialog != null) { result.cancel(); return true }
        val a = web.context as MainActivity
        val prompt = if (result is JsPromptResult) a.ui.field("", default.orEmpty().take(1024), max = 1024) else null
        val builder = a.ui.dialogBuilder().setTitle(server.name).setMessage(message.orEmpty().take(2048))
        if (prompt != null) builder.setView(prompt)
        var settled = false
        builder.setPositiveButton(android.R.string.ok) { _, _ ->
            if (!settled) {
                settled = true
                if (!canShowUi()) result.cancel()
                else if (result is JsPromptResult) result.confirm(prompt?.text?.toString().orEmpty()) else result.confirm()
            }
        }.setNegativeButton(android.R.string.cancel, null).setOnDismissListener {
            jsDialog = null
            if (!settled) { settled = true; result.cancel() }
        }
        jsDialog = a.ui.dialog(builder)
        return true
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun install() {
        web.settings.apply {
            javaScriptEnabled = true
            domStorageEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            @Suppress("DEPRECATION") setAllowFileAccessFromFileURLs(false)
            @Suppress("DEPRECATION") setAllowUniversalAccessFromFileURLs(false)
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
            safeBrowsingEnabled = true
            setGeolocationEnabled(false)
            setSupportMultipleWindows(true)
            javaScriptCanOpenWindowsAutomatically = false
            mediaPlaybackRequiresUserGesture = true
            disabledActionModeMenuItems = WebSettings.MENU_ITEM_SHARE or WebSettings.MENU_ITEM_WEB_SEARCH or WebSettings.MENU_ITEM_PROCESS_TEXT
        }
        web.isSaveEnabled =
            false // never persist a ticket, private URL, form or screenshot in Activity state
        web.importantForAutofill = WebView.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        web.webViewClient =
            object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    v: WebView,
                    request: WebResourceRequest,
                ): Boolean {
                    val url = request.url.toString()
                    val name = url.substringBefore('?').substringBefore('#').substringAfterLast('/')
                    if (
                        !publicPage && canShowUi() && request.isForMainFrame && request.hasGesture() &&
                            !request.isRedirect && request.method == "GET" &&
                            mount.classify(url, neighbours) == LinkKind.PUBLIC && name.endsWith(".md", ignoreCase = true)
                    ) {
                        host.downloadPublicMarkdown(this@SitePane, url)
                        return true
                    }
                    if (allowed(url, request.isForMainFrame)) return false
                    if (
                        canShowUi() &&
                            request.isForMainFrame &&
                            request.hasGesture() &&
                            !request.isRedirect &&
                            request.method == "GET"
                    ) {
                        when (mount.classify(url, neighbours)) {
                            LinkKind.PUBLIC ->
                                if (!publicPage) {
                                    host.share(this@SitePane, url)
                                    return true
                                }
                            LinkKind.EXTERNAL ->
                                if (!publicPage) {
                                    host.external(this@SitePane, url)
                                    return true
                                }
                            else -> Unit
                        }
                    }
                    if (request.isForMainFrame) noticeBlocked()
                    return true
                }

                override fun shouldInterceptRequest(
                    v: WebView,
                    request: WebResourceRequest,
                ): WebResourceResponse? =
                    if (allowed(request.url.toString(), request.isForMainFrame)) null else denied()

                override fun onPageStarted(v: WebView, url: String, favicon: Bitmap?) {
                    if (closed) return
                    doc.set(next.incrementAndGet())
                    committed = false
                    loading = true; loadError = false; loadProgress = 0
                    if (!allowed(url, true)) {
                        v.stopLoading()
                        host.close(this@SitePane)
                        noticeBlocked()
                        return
                    }
                    if (url != "about:blank") {
                        if (atIdentityProvider && !isIdp(url)) idpOrigin = null
                        atIdentityProvider = isIdp(url)
                        waitingForTarget = false
                    }
                    host.changed(this@SitePane)
                }

                override fun onPageCommitVisible(v: WebView, url: String) {
                    if (closed || !allowed(url, true) || url == "about:blank") return
                    // Commit is a display fact only; it does not prove /me, ACL, frame ownership or
                    // an online sync.
                    committed = true
                    host.changed(this@SitePane)
                }

                override fun onPageFinished(v: WebView, url: String) {
                    if (closed || url == "about:blank") return
                    loading = false; loadProgress = 100
                    host.changed(this@SitePane)
                }

                override fun onReceivedError(v: WebView, request: WebResourceRequest, error: WebResourceError) {
                    if (!closed && request.isForMainFrame) {
                        loading = false; loadError = true; loadProgress = 0
                        host.changed(this@SitePane); host.loadFailed(this@SitePane)
                    }
                }

                override fun onReceivedHttpError(v: WebView, request: WebResourceRequest, response: WebResourceResponse) {
                    if (!closed && request.isForMainFrame && response.statusCode >= 400) {
                        loading = false; loadError = true; loadProgress = 0
                        host.changed(this@SitePane); host.loadFailed(this@SitePane)
                    }
                }

                override fun onReceivedSslError(
                    v: WebView,
                    handler: SslErrorHandler,
                    error: SslError,
                ) {
                    handler.cancel()
                    if (!closed && v.url == error.url) host.loadFailed(this@SitePane)
                    if (canShowUi())
                        host.notice(
                            "证书验证失败。未发送新的登录请求。",
                            "Certificate validation failed. Check the server trust chain.",
                        )
                }

                override fun onReceivedClientCertRequest(v: WebView, request: ClientCertRequest) =
                    request.cancel()

                override fun onReceivedHttpAuthRequest(
                    v: WebView,
                    handler: HttpAuthHandler,
                    h: String,
                    realm: String,
                ) = handler.cancel()

                override fun onRenderProcessGone(
                    v: WebView,
                    detail: RenderProcessGoneDetail,
                ): Boolean {
                    if (!closed) {
                        val visible = canShowUi()
                        host.close(this@SitePane)
                        if (visible) host.notice(
                            "网页进程已停止。可从服务器列表重新打开。",
                            "The web renderer stopped. Reopen the server from Connections.",
                        )
                    }
                    return true
                }
            }
        web.webChromeClient =
            object : WebChromeClient() {
                override fun onProgressChanged(v: WebView, progress: Int) {
                    if (closed) return
                    loadProgress = progress.coerceIn(0, 100)
                    if (!loadError) loading = progress < 100
                    host.changed(this@SitePane)
                }
                override fun onJsAlert(v: WebView, url: String?, message: String?, result: JsResult) = scriptDialog(message, result)
                override fun onJsConfirm(v: WebView, url: String?, message: String?, result: JsResult) = scriptDialog(message, result)
                override fun onJsPrompt(v: WebView, url: String?, message: String?, default: String?, result: JsPromptResult) =
                    scriptDialog(message, result, default)
                override fun onJsBeforeUnload(v: WebView, url: String?, message: String?, result: JsResult) = scriptDialog(message, result)
                override fun onShowCustomView(view: View?, callback: CustomViewCallback) = callback.onCustomViewHidden()
                override fun onCreateWindow(
                    view: WebView,
                    dialog: Boolean,
                    gesture: Boolean,
                    msg: Message,
                ): Boolean =
                    canShowUi() &&
                        !publicPage &&
                        !atIdentityProvider &&
                        committed &&
                        gesture &&
                        host.popup(this@SitePane, msg)

                override fun onCloseWindow(window: WebView) {
                    if (!closed) host.close(this@SitePane)
                }

                override fun onPermissionRequest(request: PermissionRequest) {
                    request.deny()
                    if (canShowUi())
                        host.notice(
                            "未授予网页摄像头或麦克风权限。",
                            "Camera and microphone permission was not granted.",
                        )
                }

                override fun onGeolocationPermissionsShowPrompt(
                    origin: String,
                    callback: GeolocationPermissions.Callback,
                ) = callback.invoke(origin, false, false)

                override fun onShowFileChooser(
                    v: WebView,
                    reply: ValueCallback<Array<Uri>>,
                    params: FileChooserParams,
                ): Boolean {
                    if (canShowUi()) return host.choose(this@SitePane, params, reply)
                    reply.onReceiveValue(null); return true
                }

                // Diagnostics must not collect remote page strings, request URLs or credentials.
                override fun onConsoleMessage(message: ConsoleMessage): Boolean = true
            }
        web.setDownloadListener { url, _, _, _, _ -> if (canShowUi()) host.download(url) }
    }

    fun setRenderingEnabled(enabled: Boolean) {
        if (closed || renderEnabled == enabled) return
        renderEnabled = enabled
        updateEnginePause()
    }

    private fun updateEnginePause() {
        val pause = suspended || !renderEnabled
        if (pause == enginePaused) return
        // WebView can best-effort pause this view, not its JS timers. Never pauseTimers() here:
        // it affects every WebView, including visible tabs. Don't stop or reload the document.
        if (pause) web.onPause() else web.onResume()
        enginePaused = pause
    }
    fun pickerPause(pause: Boolean) {
        if (closed || suspended == pause) return
        suspended = pause
        restrictWorkers()
        if (pause) web.stopLoading()
        web.settings.blockNetworkLoads = pause
        updateEnginePause()
    }

    fun destroy() {
        if (closed) return
        closed = true
        runCatching { setPresented(false) }
        committed = false
        doc.set(next.incrementAndGet())
        live[profileName]?.remove(this)
        restrictWorkers()
        if (live[profileName].isNullOrEmpty()) live.remove(profileName)
        (web.parent as? ViewGroup)?.removeView(web)
        runCatching {
            web.stopLoading()
            if (!enginePaused) web.onPause()
            web.settings.blockNetworkLoads = true
        }
        web.removeAllViews()
        web.destroy()
        if (publicPage) deleteTemporary(profileName)
    }

    private fun restrictWorkers() {
        val permitted = live[profileName]?.let { it.isNotEmpty() && it.none { p -> p.suspended || p.closed } } == true
        workerGate.grants = if (permitted) live[profileName].orEmpty().map { it.grant } else emptyList()
        runCatching { WebViewCompat.getProfile(web).serviceWorkerController.serviceWorkerWebSettings.blockNetworkLoads = !permitted }
    }

    companion object {
        private val next = AtomicLong(0)
        private val live = HashMap<String, MutableSet<SitePane>>() // UI thread; interceptor only reads its atomic gate
        private val temporary = Regex("nf_share_[0-9a-f]{32}")

        private fun denied() =
            WebResourceResponse(
                "text/plain",
                "utf-8",
                403,
                "Blocked",
                mapOf("Cache-Control" to "no-store"),
                ByteArrayInputStream(byteArrayOf()),
            )

        fun available(): Boolean = runCatching {
            WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE)
        }
            .getOrDefault(false)

        fun preloadSilentlySupported(): Boolean = runCatching {
            WebViewFeature.isFeatureSupported(WebViewFeature.MUTE_AUDIO)
        }.getOrDefault(false)
        fun new(
            activity: Activity,
            server: Server,
            others: List<Server>,
            host: Events,
            networkOwner: Long,
            publicPage: Boolean = false,
            taskToken: String? = null,
            silentPreload: Boolean = false,
            grant: () -> Boolean,
        ): SitePane {
            require(
                available() &&
                    WebViewNetwork.ready(networkOwner) &&
                    server.selected &&
                    server.cleanup == null &&
                    opaqueId.matches(server.profile)
            )
            val mount = requireNotNull(MountPolicy.parse(server.url))
            val neighbours =
                others.filter { it.id != server.id }.map { requireNotNull(MountPolicy.parse(it.url)) }
            val name =
                if (publicPage) "nf_share_" + UUID.randomUUID().toString().replace("-", "")
                else server.profile
            val view = SiteWebView(activity)
            val gate = live[name]?.firstOrNull()?.workerGate ?: WorkerGrants()
            try {
                WebViewCompat.setProfile(
                    view,
                    name,
                ) // the very first call on this WebView; no fallback to Default
                val p = WebViewCompat.getProfile(view)
                check(p.name == name)
                val sw = p.serviceWorkerController
                sw.serviceWorkerWebSettings.apply {
                    allowFileAccess = false
                    allowContentAccess = false
                    blockNetworkLoads = gate.grants.isEmpty()
                }
                sw.setServiceWorkerClient(
                    object : ServiceWorkerClient() {
                        override fun shouldInterceptRequest(
                            request: WebResourceRequest
                        ): WebResourceResponse? {
                            val kind = mount.classify(request.url.toString(), neighbours)
                            return if (
                                gate.allowed() && WebViewNetwork.ready(networkOwner) &&
                                    (kind == LinkKind.OWN ||
                                        (publicPage && kind == LinkKind.PUBLIC))
                            )
                                null
                            else denied()
                        }
                    }
                )
                p.cookieManager.setAcceptThirdPartyCookies(view, false)
                if (silentPreload) {
                    check(preloadSilentlySupported())
                    WebViewCompat.setAudioMuted(view, true)
                }
                val pane =
                    SitePane(server, taskToken, name, publicPage, view, mount, neighbours, host, networkOwner, silentPreload, gate, grant)
                view.allowInput(false)
                pane.install()
                live.getOrPut(name) { linkedSetOf() }.add(pane)
                pane.restrictWorkers()
                return pane
            } catch (e: Exception) {
                view.destroy()
                if (publicPage) deleteTemporary(name)
                throw e
            }
        }

        fun deletePrivate(name: String): Boolean = opaqueId.matches(name) && delete(name)

        private fun deleteTemporary(name: String): Boolean = temporary.matches(name) && delete(name)

        private fun delete(name: String): Boolean = runCatching {
            if (!available() || live.containsKey(name)) return false
            val store = ProfileStore.getInstance()
            // Don't call getProfile to inspect; that may itself load a profile and prevent deletion
            // this process.
            !store.allProfileNames.contains(name) ||
                (store.deleteProfile(name) && !store.allProfileNames.contains(name))
        }
            .getOrDefault(false)

        fun sweepTemporary() {
            if (available())
                runCatching {
                    ProfileStore.getInstance()
                        .allProfileNames
                        .filter(temporary::matches)
                        .forEach(::deleteTemporary)
                }
        }
    }
}
