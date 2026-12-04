package dev.narrafork.connector

import android.annotation.SuppressLint
import android.app.Activity
import android.graphics.Bitmap
import android.net.Uri
import android.net.http.SslError
import android.os.Message
import android.view.ViewGroup
import android.webkit.*
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import java.util.UUID
import java.util.concurrent.atomic.AtomicLong

/** Each document is unprivileged, including child windows. No JavaScript/native bridge. */
internal class SitePane
private constructor(
    val server: Server,
    val profileName: String,
    val publicPage: Boolean,
    val web: WebView,
    private val mount: MountPolicy,
    private val neighbours: List<MountPolicy>,
    private val host: Events,
    private val networkOwner: Long,
) {
    interface Events {
        fun notice(zh: String, en: String)

        fun popup(parent: SitePane, result: Message): Boolean

        fun share(parent: SitePane, url: String)

        fun external(parent: SitePane, url: String)

        fun close(pane: SitePane)

        fun changed(pane: SitePane)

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

    @Volatile private var suspended = false
    @Volatile private var idpOrigin: String? = null
    private var waitingForTarget = true
    var committed = false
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
                    suspended ||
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
        if (closed || suspended || !WebViewNetwork.ready(networkOwner)) return false
        if (url == "about:blank") return waitingForTarget && top
        return when (mount.classify(url, neighbours)) {
            LinkKind.OWN -> !publicPage || !top
            LinkKind.PUBLIC -> publicPage
            LinkKind.EXTERNAL -> !publicPage && isIdp(url)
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
            !suspended &&
            mount.classify(url, neighbours) == LinkKind.OWN

    fun verifiedBack(): Boolean {
        val h = web.copyBackForwardList()
        val index = h.currentIndex - 1
        if (index < 0 || !allowed(h.getItemAtIndex(index).url, true)) return false
        web.goBack()
        return true
    }

    private fun noticeBlocked() =
        host.notice("已阻止离开此服务器或未经确认的跳转。", "Navigation outside this server was blocked.")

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
                    if (allowed(url, request.isForMainFrame)) return false
                    if (
                        !closed &&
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

                override fun onReceivedSslError(
                    v: WebView,
                    handler: SslErrorHandler,
                    error: SslError,
                ) {
                    handler.cancel()
                    if (!closed)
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
                        host.close(this@SitePane)
                        host.notice(
                            "网页进程已停止。可从服务器列表重新打开。",
                            "The web renderer stopped. Reopen the server from Connections.",
                        )
                    }
                    return true
                }
            }
        web.webChromeClient =
            object : WebChromeClient() {
                override fun onCreateWindow(
                    view: WebView,
                    dialog: Boolean,
                    gesture: Boolean,
                    msg: Message,
                ): Boolean =
                    !closed &&
                        !suspended &&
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
                    if (!closed)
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
                ) = host.choose(this@SitePane, params, reply)

                // Diagnostics must not collect remote page strings, request URLs or credentials.
                override fun onConsoleMessage(message: ConsoleMessage): Boolean = true
            }
        web.setDownloadListener { url, _, _, _, _ -> if (!closed) host.download(url) }
    }

    fun pickerPause(pause: Boolean) {
        if (closed) return
        suspended = pause
        if (pause) web.stopLoading()
        web.settings.blockNetworkLoads = pause
        WebViewCompat.getProfile(web)
            .serviceWorkerController
            .serviceWorkerWebSettings
            .blockNetworkLoads = pause
        if (pause) web.onPause() else web.onResume()
    }

    fun destroy() {
        if (closed) return
        closed = true
        committed = false
        doc.set(next.incrementAndGet())
        val count = (live[profileName] ?: 1) - 1
        if (count <= 0) {
            live.remove(profileName)
            runCatching {
                val p = WebViewCompat.getProfile(web)
                p.serviceWorkerController.serviceWorkerWebSettings.blockNetworkLoads = true
            }
        } else live[profileName] = count
        (web.parent as? ViewGroup)?.removeView(web)
        runCatching {
            web.stopLoading()
            web.onPause()
            web.settings.blockNetworkLoads = true
        }
        web.removeAllViews()
        web.destroy()
        if (publicPage) deleteTemporary(profileName)
    }

    companion object {
        private val next = AtomicLong(0)
        private val live = HashMap<String, Int>() // UI thread only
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

        fun new(
            activity: Activity,
            server: Server,
            others: List<Server>,
            host: Events,
            networkOwner: Long,
            publicPage: Boolean = false,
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
                others.filter { it.id != server.id }.mapNotNull { MountPolicy.parse(it.url) }
            val name =
                if (publicPage) "nf_share_" + UUID.randomUUID().toString().replace("-", "")
                else server.profile
            val view = WebView(activity)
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
                    blockNetworkLoads = false
                }
                sw.setServiceWorkerClient(
                    object : ServiceWorkerClient() {
                        override fun shouldInterceptRequest(
                            request: WebResourceRequest
                        ): WebResourceResponse? {
                            val kind = mount.classify(request.url.toString(), neighbours)
                            return if (
                                WebViewNetwork.ready(networkOwner) &&
                                    (kind == LinkKind.OWN ||
                                        (publicPage && kind == LinkKind.PUBLIC))
                            )
                                null
                            else denied()
                        }
                    }
                )
                p.cookieManager.setAcceptThirdPartyCookies(view, false)
                val pane =
                    SitePane(server, name, publicPage, view, mount, neighbours, host, networkOwner)
                pane.install()
                live[name] = (live[name] ?: 0) + 1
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
