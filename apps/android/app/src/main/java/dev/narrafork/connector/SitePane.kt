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

internal fun android.view.KeyEvent.isActivation() = action == android.view.KeyEvent.ACTION_UP && !isCanceled &&
    keyCode in setOf(android.view.KeyEvent.KEYCODE_ENTER, android.view.KeyEvent.KEYCODE_DPAD_CENTER,
        android.view.KeyEvent.KEYCODE_NUMPAD_ENTER, android.view.KeyEvent.KEYCODE_SPACE)

/** User-initiated browser handoff only. Never forward headers, cookies, Intent extras or grants. */
internal fun openBrowserLink(activity: Activity, uri: java.net.URI): Boolean = runCatching {
    require(!activity.isFinishing && !activity.isDestroyed && MountPolicy.networkUri(uri.toString()) == uri)
    activity.startActivity(android.content.Intent(android.content.Intent.ACTION_VIEW, Uri.parse(uri.toASCIIString()))
        .addCategory(android.content.Intent.CATEGORY_BROWSABLE))
    true
}.getOrDefault(false)

/** Hidden site documents may remain attached for Recents but cannot acquire an IME or selection. */
@SuppressLint("ViewConstructor")
private class SiteWebView(activity: Activity) : WebView(activity) {
    private var inputAllowed = false
    private var selection: ActionMode? = null
    var userAction: (() -> Unit)? = null
    override fun dispatchTouchEvent(event: android.view.MotionEvent): Boolean {
        if (inputLive() && event.actionMasked == android.view.MotionEvent.ACTION_UP &&
            event.flags and android.view.MotionEvent.FLAG_WINDOW_IS_OBSCURED == 0) userAction?.invoke()
        return super.dispatchTouchEvent(event)
    }
    override fun dispatchKeyEvent(event: android.view.KeyEvent): Boolean {
        if (inputLive() && event.isActivation()) userAction?.invoke()
        return super.dispatchKeyEvent(event)
    }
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

/** Documents never receive CoreClient or vault access. A capability-checked, top-frame-only
 * message bridge can hand off known downloads and a separately authorized session candidate. */
internal class SitePane
private constructor(
    val server: Server,
    val taskToken: String?,
    val profileName: String,
    val publicPage: Boolean,
    val web: WebView,
    private val mount: MountPolicy,
    @Volatile private var neighbours: List<MountPolicy>,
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

        fun siteLink(parent: SitePane, url: String)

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
    private val fileGesture = DocumentGesture()
    @Volatile private var presented = false
    private var jsDialog: android.app.AlertDialog? = null
    private var credentialDialog: android.app.AlertDialog? = null
    private var credentialLease: java.util.concurrent.atomic.AtomicBoolean? = null
    private var documentBridge: WebDocumentBridge? = null
    private fun canShowUi() = presented && !closed && !suspended && host.interactive(this)
    val canKeepInBackground get() = !publicPage && !atIdentityProvider && idpOrigin == null
    val allowBackgroundRendering get() = !presented && silentPreload && !suspended && !closed && canKeepInBackground

    fun setPresented(value: Boolean) {
        presented = value && !closed
        // This controls the individual profile view, never Android's system-wide volume.
        silentPreload = preloadSilentlySupported() && runCatching {
            WebViewCompat.setAudioMuted(web, !presented)
            !presented && WebViewCompat.isAudioMuted(web)
        }.getOrDefault(false)
        (web as SiteWebView).allowInput(presented)
        if (!presented) {
            fileGesture.clear(); opener = null; jsDialog?.dismiss(); jsDialog = null
            documentBridge?.pause(keepTransfer = (web.context as? MainActivity)?.files?.isPicking == true)
        } else if (committed) documentBridge?.activate()
        if (!closed) updateEnginePause()
    }

    fun consumeFileGesture(exactTicket: Boolean = false): Boolean =
        fileGesture.consume(doc.get(), android.os.SystemClock.elapsedRealtime(), exactTicket) &&
        canShowUi() && web.hasWindowFocus() && fileScope != null && idpOrigin == null && !loadError &&
        mount.classify(web.url.orEmpty(), neighbours) == if (publicPage) LinkKind.PUBLIC else LinkKind.OWN

    fun updateMounts(servers: Collection<Server>) {
        neighbours = servers.filter { it.id != server.id }.mapNotNull { MountPolicy.parse(it.url) }
    }

    /** No input permission: this only rechecks the scope of an already authorized transfer. */
    fun ownsTransfer(scope: FileScope) = !closed && !suspended && !publicPage && committed && !loadError &&
        !atIdentityProvider && idpOrigin == null && WebViewNetwork.ready(networkOwner) && grant() &&
        scope == FileScope(server.id, server.epoch, profileName, server.url, doc.get()) &&
        mount.classify(web.url.orEmpty(), neighbours) == LinkKind.OWN
    fun openExternal(url: String) {
        if (!canShowUi() || !committed || publicPage || atIdentityProvider || idpOrigin != null) return
        val target = mount.externalBrowserUrl(url, neighbours)
        if (target == null || !openBrowserLink(web.context as Activity, target))
            host.notice("未将此链接交给外部应用。", "This link was not sent to another app.")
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
                    atIdentityProvider || idpOrigin != null ||
                    !committed || loadError ||
                    suspended || !presented ||
                    !WebViewNetwork.ready(networkOwner)
            )
                null
            else FileScope(server.id, server.epoch, profileName, server.url, doc.get(), publicPage)

    private fun isIdp(url: String): Boolean {
        val uri = MountPolicy.secureUri(url) ?: return false
        return idpOrigin != null &&
            idpOrigin == "https://${uri.host.lowercase()}:${MountPolicy.port(uri)}"
    }

    private fun allowed(url: String, top: Boolean): Boolean {
        if (closed || suspended || workerGate.grants.isEmpty() || !grant() || !WebViewNetwork.ready(networkOwner)) return false
        if (publicPage && !presented) return false
        if (url == "about:blank") return waitingForTarget && top
        // A ticket can only be redeemed by the dedicated native client, never by a worker,
        // POST, browser retry, hidden tab or frame. The first navigation is handled below.
        if (FileRules.ticketPath(server.url, url) || top && FileRules.share(server.url, url) != null) return false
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
                !canShowUi() || !committed || neighbours.any { it.sameOrigin(uri) } ||
                mount.classify(url, neighbours) != LinkKind.EXTERNAL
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

    fun ownsPublicDownload(url: String) = fileScope != null && idpOrigin == null && canShowUi() &&
        mount.classify(url, neighbours) in setOf(LinkKind.OWN, LinkKind.PUBLIC) &&
            FileRules.downloadKind(server.url, url) in setOf(DownloadKind.Share, DownloadKind.PublicFile)

    private data class PopupOrigin(val parent: SitePane, val epoch: Long, val at: Long)
    private var opener: PopupOrigin? = null

    fun armPopup(parent: SitePane) {
        require(waitingForTarget && parent.canShowUi() && parent.committed && parent.fileScope != null &&
            parent.profileName == profileName && parent.server.id == server.id && parent.server.epoch == server.epoch)
        parent.fileGesture.clear()
        opener = PopupOrigin(parent, parent.doc.get(), android.os.SystemClock.elapsedRealtime())
    }

    // NF can reserve about:blank during the user click and replace it only after its async
    // ticket arrives. The longer allowance applies solely to that verified one-shot target.
    private fun popupLive(source: PopupOrigin, ticket: Boolean) = !source.parent.closed && source.parent.doc.get() == source.epoch &&
        source.parent.grant() && android.os.SystemClock.elapsedRealtime() - source.at in 0L..(if (ticket) 60_000L else 3_000L)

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
        (web as SiteWebView).userAction = {
            if (canShowUi() && fileScope != null) fileGesture.record(doc.get(), android.os.SystemClock.elapsedRealtime())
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
                    if (!request.isForMainFrame || url == "about:blank") return !allowed(url, request.isForMainFrame)
                    val popup = opener
                    opener = null // Android reports the gesture to onCreateWindow, not always to its first request.
                    val kind = mount.classify(url, neighbours)
                    val ticket = !publicPage && kind == LinkKind.OWN && FileRules.ticket(server.url, url) != null
                    val shareFile = kind == LinkKind.OWN && FileRules.share(server.url, url) != null
                    if (popup != null && !popupLive(popup, ticket)) {
                        noticeBlocked()
                        web.post { if (!closed && waitingForTarget) host.close(this@SitePane) }
                        return true
                    }
                    val userGet = !atIdentityProvider && idpOrigin == null && canShowUi() &&
                        web.hasWindowFocus() && !request.isRedirect && request.method == "GET" &&
                        (popup != null || if (ticket) consumeFileGesture(exactTicket = true) else request.hasGesture())
                    val download = userGet && (ticket || shareFile || FileRules.target(server.url, url) != null && (kind == LinkKind.PUBLIC ||
                        kind == LinkKind.OWN && url.substringAfterLast('.').lowercase() in setOf("md", "zip", "bin", "csv")))
                    // Renderer redirects, in-page anchors, identity callbacks, subresources and
                    // downloads retain their own handling. A gesture on another NF must use its profile.
                    val mounts = (host as? MainActivity)?.servers?.values?.map { it.url }.orEmpty()
                    val destination = if (userGet && !download) MountPolicy.registeredMount(url, mounts) else null
                    val newSite = destination != null && MountPolicy.siteLink(destination, url, mounts) &&
                        (destination != server.url || popup == null && committed &&
                            web.url?.substringBefore('#') != url.substringBefore('#'))
                    if (!download && !newSite && allowed(url, true)) return false
                    if (!userGet || publicPage && !download ||
                        (!download && !newSite && kind != LinkKind.PUBLIC && kind != LinkKind.EXTERNAL)) {
                        if (popup != null) web.post { if (!closed && waitingForTarget) host.close(this@SitePane) }
                        noticeBlocked()
                        return true
                    }
                    fun handOff(owner: SitePane) {
                        val scope = owner.fileScope ?: return
                        if (!owner.canShowUi() || owner.mount.classify(owner.web.url.orEmpty(), owner.neighbours) !=
                            if (owner.publicPage) LinkKind.PUBLIC else LinkKind.OWN) return
                        // Decide before the first request, not from an ambiguous DownloadListener.
                        if (ticket) (owner.web.context as MainActivity).files.saveTicket(owner.web, scope, url)
                        else if (download) host.downloadPublicMarkdown(owner, url)
                        else if (newSite) host.siteLink(owner, url)
                        else if (kind == LinkKind.PUBLIC) host.share(owner, url)
                        else if (MountPolicy.networkUri(url) != null) host.external(owner, url)
                        else owner.noticeBlocked()
                    }
                    if (popup == null) handOff(this@SitePane) else web.post {
                        // The empty popup must not be retained as a back destination or receive
                        // private grants. Return to the original pane, then revalidate its epoch.
                        if (!canShowUi() || !waitingForTarget) return@post
                        host.close(this@SitePane)
                        if (popupLive(popup, ticket)) handOff(popup.parent)
                    }
                    return true
                }

                override fun shouldInterceptRequest(
                    v: WebView,
                    request: WebResourceRequest,
                ): WebResourceResponse? =
                    if (allowed(request.url.toString(), request.isForMainFrame)) null else denied()

                override fun onPageStarted(v: WebView, url: String, favicon: Bitmap?) {
                    if (closed) return
                    documentBridge?.reset()
                    doc.set(next.incrementAndGet())
                    fileGesture.clear()
                    committed = false
                    loading = true; loadError = false; loadProgress = 0
                    if (!allowed(url, true)) {
                        v.stopLoading()
                        host.close(this@SitePane)
                        noticeBlocked()
                        return
                    }
                    if (url != "about:blank") {
                        opener = null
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
                    if (presented) documentBridge?.activate()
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
                    view === web && canShowUi() && web.hasWindowFocus() && fileScope != null &&
                        gesture && host.popup(this@SitePane, msg)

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
                    if (v === web && canShowUi() && web.hasWindowFocus() && fileScope != null && idpOrigin == null)
                        return host.choose(this@SitePane, params, reply)
                    reply.onReceiveValue(null); return true
                }

                // Diagnostics must not collect remote page strings, request URLs or credentials.
                override fun onConsoleMessage(message: ConsoleMessage): Boolean = true
            }
        web.setDownloadListener { url, _, _, _, _ -> if (canShowUi()) host.download(url) }
        installDocumentBridge()
    }

    private fun installDocumentBridge() {
        val activity = web.context as? MainActivity ?: return
        val bridge = WebDocumentBridge(
            web = web,
            mount = server.url,
            scope = { fileScope },
            gesture = { exact -> consumeFileGesture(exactTicket = exact) },
            download = { scope, url -> activity.files.saveDownload(web, scope, url, ownerProven = true) },
            blob = { scope, name, type, size, stream, finished ->
                activity.files.saveBlob(web, scope, name, type, size, stream, finished)
            },
            authorizeSession = { scope, decided ->
                val current = activity.servers[scope.serverId]
                if (!canShowUi() || current == null || !sameAccountScope(server, current) ||
                    scope.publicPage || scope.profileName != current.profile) {
                    decided(false)
                } else activity.core.request(cmd("account.get", "serverId" to scope.serverId)) { reply ->
                    val bound = activity.servers[scope.serverId]
                    val account = NativeAccount.parse(reply.optJSONObject("data").takeIf { reply.opt("ok") == true }, bound ?: return@request decided(false))
                    if (!canShowUi() || fileScope != scope || !sameAccountScope(server, activity.servers[scope.serverId]) ||
                        account?.canImportWebSession != true) {
                        decided(false)
                    } else if (account.webSessionAuthorized || WebSessionConsent.allowed(activity, scope.serverId, scope.authEpoch, scope.profileName)) {
                        decided(true)
                    } else {
                        var settled = false
                        fun settle(yes: Boolean) {
                            if (settled) return
                            settled = true
                            decided(yes && canShowUi() && fileScope == scope &&
                                WebSessionConsent.grant(activity, scope.serverId, scope.authEpoch, scope.profileName))
                        }
                        activity.ui.dialog(activity.ui.dialogBuilder()
                            .setTitle(activity.t("允许原生功能复用网页登录？", "Allow native features to reuse this website sign-in?"))
                            .setMessage(activity.t(
                                "只会把当前服务器此分区的会话交给原生独立核验。每次会话都会重新核验；不会把会话发给网页或其他服务器。",
                                "Only this server and profile's current session is submitted for independent native verification. Every candidate is checked again; it is not shared with the page or another server."))
                            .setNegativeButton(android.R.string.cancel) { _, _ -> settle(false) }
                            .setPositiveButton(activity.t("允许", "Allow")) { _, _ -> settle(true) }
                            .setOnCancelListener { settle(false) }
                            .setOnDismissListener { settle(false) })
                    }
                }
            },
            session = { scope, token, candidateDigest, admission, lease, completed ->
                if (!canShowUi() || fileScope != scope || !lease.get()) {
                    token.fill(0); candidateDigest.fill(0); admission.cancel(); completed(false)
                } else activity.core.webviewSession(scope.serverId, scope.authEpoch, scope.profileName, scope.mountUrl,
                    token, consent = true, maySubmit = { lease.get() }, admission = admission) { rc ->
                        candidateDigest.fill(0)
                        completed(rc == 0)
                    }
            },
            sessionSaved = { scope, candidateDigest, lease, completed ->
                if (!canShowUi() || fileScope != scope || !lease.get()) {
                    candidateDigest.fill(0); completed(false)
                } else activity.core.copySession(scope.serverId, scope.authEpoch, true) { verifiedToken ->
                    if (verifiedToken == null || !lease.get()) {
                        verifiedToken?.fill(0); candidateDigest.fill(0); completed(false)
                    } else {
                        val actual = java.security.MessageDigest.getInstance("SHA-256").digest(verifiedToken)
                        val sameCandidate = java.security.MessageDigest.isEqual(actual, candidateDigest)
                        actual.fill(0); candidateDigest.fill(0)
                        if (!sameCandidate || !lease.get()) {
                            verifiedToken.fill(0); completed(false)
                        } else {
                            val copy = verifiedToken.copyOf()
                            activity.storage.execute {
                                val saved = try { activity.secrets.saveSession(scope.serverId, scope.authEpoch, copy, lease::get) }
                                    finally { copy.fill(0) }
                                activity.runOnUiThread {
                                    completed(saved && lease.get() && canShowUi() && fileScope == scope)
                                }
                            }
                        }
                    }
                }
            },
            sessionPublished = { scope, lease, completed ->
                if (!canShowUi() || fileScope != scope || !lease.get()) completed(false)
                else activity.reload(renderAfter = false, failed = { completed(false) }) {
                    if (lease.get() && canShowUi() && fileScope == scope &&
                        sameAccountScope(server, activity.servers[scope.serverId])) {
                        activity.verified.add(scope.serverId to scope.authEpoch)
                        activity.scopes(); activity.serviceActions()
                        completed(true)
                    } else completed(false)
                }
            },
            retirePublished = { scope, digest, retired ->
                val nativeDigest = digest.copyOf()
                val vaultDigest = digest.copyOf()
                digest.fill(0)
                activity.core.retireWebSession(scope.serverId, scope.authEpoch, nativeDigest) {
                    activity.storage.execute {
                        val removed = try { activity.secrets.forgetSessionIfMatches(scope.serverId, scope.authEpoch, vaultDigest) }
                            finally { vaultDigest.fill(0) }
                        activity.runOnUiThread { retired(if (removed) 0 else -1) }
                    }
                }
            },
            unavailable = { if (canShowUi()) host.notice("此 Blob 无法安全保存，或超过 64 MiB。", "This Blob cannot be saved safely or exceeds 64 MiB.") },
        )
        if (bridge.install()) documentBridge = bridge
    }

    fun retryWebSessionSync() {
        if (!publicPage && canShowUi() && fileScope != null) documentBridge?.activate(retry = true)
    }

    fun setRenderingEnabled(enabled: Boolean) {
        if (closed || renderEnabled == enabled) return
        renderEnabled = enabled
        updateEnginePause()
    }

    private fun updateEnginePause() {
        // If the installed provider cannot mute, fail closed to per-view pause instead of
        // allowing a hidden tab to play. Never pause another tab's JS with pauseTimers().
        val pause = suspended || !renderEnabled || (!presented && !silentPreload)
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
        documentBridge?.reset(); documentBridge = null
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
                                    !FileRules.ticketPath(server.url, request.url.toString()) &&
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
                    check(WebViewCompat.isAudioMuted(view))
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
