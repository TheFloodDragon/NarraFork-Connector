package dev.narrafork.connector

import android.annotation.SuppressLint
import android.app.Dialog
import android.graphics.Bitmap
import android.net.Uri
import android.os.Message
import android.util.JsonReader
import android.util.JsonToken
import android.view.ViewGroup
import android.webkit.RenderProcessGoneDetail
import android.webkit.WebChromeClient
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebSettings
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.LinearLayout
import androidx.webkit.WebMessageCompat
import androidx.webkit.WebViewAssetLoader
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.ByteArrayInputStream
import java.io.StringReader
import org.json.JSONObject

private const val MANAGER_ORIGIN = "https://appassets.androidplatform.net"
private const val MANAGER_URL = "https://appassets.androidplatform.net/assets/ui/index.html"
private const val MANAGER_BRIDGE = "NFMobileTransport"
private const val MAX_MESSAGE_BYTES = 16 * 1024
private const val MAX_REPLY_CHARS = 131072
private val scripts = setOf("mobile-host.js", "model.js", "shortcuts.js", "desktop-tabs.js", "downloads.js",
    "policy.js", "network.js", "reader.js", "panes.js", "hosted.js", "workbench.js")
private val styles = setOf("workbench.css", "desktop-tabs.css", "settings.css", "shortcuts.css", "downloads.css")
private val icon = Regex("icons/[a-z0-9_-]+\\.svg")

/** Unlike JSONObject(String), JsonReader in strict mode rejects non-JSON syntax and trailing data.
 * Only the outer envelope and one flat object of string fields can become a command. */
internal object MobileManagerContract {
    private val messageId = Regex("[1-9][0-9]{0,15}")
    private val envelopeKeys = setOf("id", "command", "request")
    data class Message(val id: String, val request: JSONObject)

    fun parse(raw: String): Message? {
        if (raw.length > MAX_MESSAGE_BYTES) return null
        return try {
            if (CoreUtf8.encode(raw).size > MAX_MESSAGE_BYTES) return null
            JsonReader(StringReader(raw)).use { reader ->
                reader.isLenient = false
                val envelope = JSONObject()
                reader.beginObject()
                while (reader.hasNext()) {
                    val key = reader.nextName()
                    if (key !in envelopeKeys || envelope.has(key)) return null
                    if (key == "request") {
                        val request = JSONObject()
                        reader.beginObject()
                        while (reader.hasNext()) {
                            val field = reader.nextName()
                            if (request.length() >= 16 || request.has(field)) return null
                            // Preserve a non-string as an invalid field, never coerce it or forward it.
                            if (reader.peek() == JsonToken.STRING) request.put(field, reader.nextString())
                            else { reader.skipValue(); request.put(field, JSONObject.NULL) }
                        }
                        reader.endObject()
                        envelope.put(key, request)
                    } else {
                        if (reader.peek() != JsonToken.STRING) return null
                        envelope.put(key, reader.nextString())
                    }
                }
                reader.endObject()
                if (reader.peek() != JsonToken.END_DOCUMENT || envelope.opt("command") != "connector") return null
                val id = envelope.opt("id") as? String ?: return null
                if (!messageId.matches(id)) return null
                Message(id, envelope.optJSONObject("request") ?: return null)
            }
        } catch (_: Exception) { null }
    }

    // Only list and the two form submissions need a server DTO. The private partition
    // handle, host extensions and any future credential fields never enter JavaScript.
    fun project(op: String, reply: JSONObject): JSONObject {
        if (reply.opt("ok") != true) {
            val error = (reply.opt("error") as? String)?.takeIf { it.matches(Regex("[A-Za-z][A-Za-z0-9_]{0,63}")) }
            return JSONObject().put("ok", false).put("error", error ?: "hostUnavailable")
        }
        fun server(row: JSONObject): JSONObject {
            val hidden = row.optString("loginState") in setOf("locked", "cleanup", "mismatch")
            val result = JSONObject()
            for (key in listOf("id", "name", "url", "warnHttp", "selected", "cleanup", "authEpoch", "userId",
                    "loginMode", "loginState", "verifiedAt")) {
                if (row.has(key)) result.put(key, if (hidden && (key == "userId" || key == "verifiedAt")) JSONObject.NULL else row.get(key))
            }
            return result
        }
        return try {
            val data: Any = when (op) {
                "list" -> {
                    val rows = reply.getJSONArray("data")
                    org.json.JSONArray().apply { for (i in 0 until rows.length()) put(server(rows.getJSONObject(i))) }
                }
                "add", "rename" -> server(reply.getJSONObject("data"))
                "connect", "disconnect", "logout", "remove" -> JSONObject.NULL
                else -> reply.get("data")
            }
            JSONObject().put("ok", true).put("data", data)
        } catch (_: org.json.JSONException) {
            JSONObject().put("ok", false).put("error", "invalidCoreReply")
        }
    }

    fun validate(request: JSONObject): String? {
        val op = request.opt("op") as? String ?: return "invalidRequest"
        val fields = request.keys().asSequence().toSet() - "op"
        val id = request.opt("serverId") as? String
        val valid = when (op) {
            "edition", "list", "panes", "paneGeometry", "focusManager", "downloads.list", "downloads.clear" -> fields.isEmpty()
            "focusPane", "closePane" -> fields == setOf("paneId") && opaqueId.matches(request.opt("paneId") as? String ?: "")
            "downloads.cancel" -> fields == setOf("id") && opaqueId.matches(request.opt("id") as? String ?: "")
            "network.inspect" -> fields == setOf("url")
            "add" -> fields == setOf("url") || fields == setOf("url", "name")
            "rename" -> fields == setOf("serverId", "name")
            "connect", "disconnect", "logout", "remove" -> fields == setOf("serverId")
            "open" -> {
                if (request.has("slot") || (request.has("mode") && request.opt("mode") != "tab")) return "operationNotAllowed"
                fields == setOf("serverId") || fields == setOf("serverId", "mode")
            }
            "policy.get" -> when (request.opt("scope")) {
                "global" -> fields == setOf("scope")
                "server" -> fields == setOf("scope", "serverId")
                else -> false
            }
            "mobile.navigate" -> when (request.opt("page")) {
                "home" -> fields == setOf("page")
                "settings" -> fields == setOf("page") || fields == setOf("page", "serverId")
                "auth", "inbox", "reader", "management" -> fields == setOf("page", "serverId")
                else -> return "operationNotAllowed"
            }
            else -> return "operationNotAllowed"
        }
        if (!valid || fields.any { request.opt(it) !is String }) return "invalidRequest"
        if (id != null && !opaqueId.matches(id)) return "invalidId"
        val url = request.opt("url") as? String
        if (url != null && (url.length > 2048 || url.any { it.isWhitespace() || it == '\\' || it in "%@?#" } ||
            MountPolicy.parse(url) == null || !Regex("[a-zA-Z0-9._~/-]*").matches(java.net.URI(url).rawPath)))
            return "invalidMount"
        val name = request.opt("name") as? String
        if (name != null && (name.isBlank() || name.length > 192 || name.codePointCount(0, name.length) > 96 ||
            name.any { it.isISOControl() || it.code in 0x202a..0x202e || it.code in 0x2066..0x2069 })) return "invalidName"
        return null
    }
}

/** A fresh, local-only system WebView, never a SitePane or a Gecko site session. */
internal class LocalManager(private val activity: MainActivity) {
    private var disabled = false
    private var pendingDownloads = false
    private var loaded = false
    private var handlingBack = false
    private var confirmation: Dialog? = null
    private var web: WebView? = null
    private var leaving = false
    private val inFlight = mutableSetOf<String>()
    val active get() = activity.canRequestWeb && activity.screen == "home" && web?.isAttachedToWindow == true && web?.url == MANAGER_URL
    val mounted get() = web != null

    fun attach(shell: LinearLayout): Boolean {
        if (disabled || !activity.canRequestWeb) return false
        return try {
            if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER)) return false
            showManager(shell)
            true
        } catch (_: RuntimeException) { close(); disabled = true; false }
        catch (_: LinkageError) { close(); disabled = true; false }
    }

    fun retry() {
        disabled = false
        activity.useManager()
        if (!mounted && activity.ready) {
            val ui = activity.ui
            ui.dialog(ui.dialogBuilder().setTitle(activity.t("本机管理工作台不可用", "Local manager unavailable"))
                .setMessage(activity.t("请更新系统 WebView，或继续使用原生首页。", "Update Android System WebView or use the native manager."))
                .setPositiveButton(android.R.string.ok, null))
        }
    }

    fun back() {
        val view = web ?: return
        if (handlingBack || leaving) return
        handlingBack = true
        view.evaluateJavascript("typeof window.NFMobileBack === 'function' && window.NFMobileBack()") { result ->
            handlingBack = false
            if (web === view && active && !leaving && result != "true") activity.moveTaskToBack(true)
        }
    }

    fun refreshTabs() {
        if (active && !leaving && loaded) web?.evaluateJavascript("window.dispatchEvent(new Event('connector:tabs-changed'))", null)
    }

    fun refreshServers() {
        if (active && !leaving && loaded) web?.evaluateJavascript("window.dispatchEvent(new Event('connector:servers-changed'))", null)
    }

    fun downloads() {
        pendingDownloads = true
        val view = web ?: return
        if (loaded && active && !leaving) {
            pendingDownloads = false
            view.evaluateJavascript("window.dispatchEvent(new Event('connector:open-downloads'))", null)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    private fun showManager(shell: LinearLayout) {
        val loader = WebViewAssetLoader.Builder()
            .addPathHandler("/assets/", WebViewAssetLoader.AssetsPathHandler(activity)).build()
        val page = WebView(activity)
        web = page
        leaving = false
        page.isSaveEnabled = false
        page.importantForAutofill = WebView.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        page.settings.apply {
            javaScriptEnabled = true
            allowFileAccess = false
            allowContentAccess = false
            @Suppress("DEPRECATION") setAllowFileAccessFromFileURLs(false)
            @Suppress("DEPRECATION") setAllowUniversalAccessFromFileURLs(false)
            blockNetworkLoads = true
            setGeolocationEnabled(false)
            javaScriptCanOpenWindowsAutomatically = false
            // Prevent window.open from replacing the top document; never create a child.
            setSupportMultipleWindows(true)
            mixedContentMode = WebSettings.MIXED_CONTENT_NEVER_ALLOW
        }
        page.webViewClient = object : WebViewClient() {
            private var started = false
            // Only our single loadUrl below may start a navigation, even on this same origin.
            override fun shouldOverrideUrlLoading(view: WebView, request: WebResourceRequest) = true
            @Suppress("DEPRECATION")
            override fun shouldOverrideUrlLoading(view: WebView, url: String) = true

            override fun shouldInterceptRequest(view: WebView, request: WebResourceRequest): WebResourceResponse {
                if (request.method != "GET" || (request.isForMainFrame && request.url.toString() != MANAGER_URL)) return blocked()
                return asset(loader, request.url)
            }

            override fun onPageStarted(view: WebView, url: String?, favicon: Bitmap?) {
                if (web !== view) return
                if (started || url != MANAGER_URL) { unavailable(); return }
                started = true
            }

            override fun onPageFinished(view: WebView, url: String?) {
                if (web !== view) return
                if (url != MANAGER_URL || view.url != MANAGER_URL) { unavailable(); return }
                // A provider can support listeners but still lack JavaScript features needed by the UI.
                view.evaluateJavascript("typeof window.__nfMobileReply === 'function' && !!window.NFMobileHost && " +
                    "!!window.NFModel && typeof Object.hasOwn === 'function'") { usable ->
                    if (web === view && usable != "true") unavailable()
                }
            }

            override fun onReceivedError(view: WebView, request: WebResourceRequest, error: WebResourceError) {
                if (web === view && request.isForMainFrame) unavailable()
            }

            override fun onRenderProcessGone(view: WebView, detail: RenderProcessGoneDetail): Boolean {
                if (web === view) unavailable()
                return true
            }
        }
        page.webChromeClient = object : WebChromeClient() {
            override fun onCreateWindow(view: WebView, isDialog: Boolean, isUserGesture: Boolean, resultMsg: Message) = false
        }
        page.setDownloadListener { _, _, _, _, _ -> /* No downloads from a management document. */ }
        // An old provider may expose the transport but never boot the bundled workbench.
        val startupTimeout = Runnable { if (web === page && !leaving) unavailable() }
        page.postDelayed(startupTimeout, 10_000)
        WebViewCompat.addWebMessageListener(page, MANAGER_BRIDGE, setOf(MANAGER_ORIGIN)) {
                view, message, sourceOrigin, isMainFrame, _ ->
            if (web !== view || !isMainFrame || sourceOrigin.toString() != MANAGER_ORIGIN || view.url != MANAGER_URL ||
                !active || leaving || message.type != WebMessageCompat.TYPE_STRING) return@addWebMessageListener
            val raw = message.data ?: return@addWebMessageListener
            val envelope = MobileManagerContract.parse(raw) ?: return@addWebMessageListener
            val id = envelope.id
            if (id in inFlight) return@addWebMessageListener
            if (confirmation != null || inFlight.size >= 64) {
                send(view, id, failure("hostBusy")); return@addWebMessageListener
            }
            inFlight += id
            activity.managerRequest(envelope.request, handoff = { action ->
                // Keep the manager mounted until the authorized native page takes over. In
                // particular a denied or still-pending open must not leave the Activity blank.
                leaving = true
                val transition = Runnable {
                    if (web === view && active && leaving) {
                        leaving = false
                        action()
                    }
                }
                view.postDelayed(transition, 500)
                inFlight.remove(id)
                send(view, id, JSONObject().put("ok", true).put("data", JSONObject.NULL)) {
                    view.removeCallbacks(transition)
                    transition.run()
                }
            }) { reply ->
                if (web === view && inFlight.remove(id)) {
                    val op = envelope.request.optString("op")
                    if (op == "list") view.removeCallbacks(startupTimeout)
                    send(view, id, MobileManagerContract.project(op, reply)) {
                        if (op == "list" && !loaded) {
                            loaded = true
                            if (pendingDownloads) downloads()
                        }
                    }
                }
            }
        }

        shell.addView(page, LinearLayout.LayoutParams(-1, 0, 1f))
        page.loadUrl(MANAGER_URL)
    }

    private fun asset(loader: WebViewAssetLoader, uri: Uri): WebResourceResponse {
        val path = uri.toString().removePrefix("$MANAGER_ORIGIN/assets/ui/")
        val mime = when {
            uri.toString() == MANAGER_URL -> "text/html"
            path in scripts -> "text/javascript"
            path in styles -> "text/css"
            icon.matches(path) -> "image/svg+xml"
            else -> return blocked()
        }
        val response = loader.shouldInterceptRequest(uri) ?: return blocked()
        if (response.data == null) return blocked()
        response.mimeType = mime
        response.responseHeaders = mapOf("X-Content-Type-Options" to "nosniff", "Cache-Control" to "no-store",
            "Content-Security-Policy" to "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; " +
                "connect-src 'none'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'")
        return response
    }

    private fun blocked() = WebResourceResponse("text/plain", "utf-8", 403, "Blocked", emptyMap(), ByteArrayInputStream(ByteArray(0)))

    private fun failure(code: String) = JSONObject().put("ok", false).put("error", code)

    private fun send(view: WebView, id: String, reply: JSONObject, after: (() -> Unit)? = null) {
        if (web !== view || !active || view.url != MANAGER_URL) return
        val envelope = JSONObject().put("id", id).put("reply", reply)
        val raw = envelope.toString().takeIf { it.length <= MAX_REPLY_CHARS }
            ?: envelope.put("reply", failure("responseTooLarge")).toString()
        val quoted = JSONObject.quote(raw).replace("\u2028", "\\u2028").replace("\u2029", "\\u2029")
        view.evaluateJavascript("window.__nfMobileReply($quoted)") { if (web === view && active) after?.invoke() }
    }

    fun trackConfirmation(prompt: Dialog, dismissed: () -> Unit) {
        confirmation = prompt
        val timeout = Runnable { if (confirmation === prompt) prompt.dismiss() }
        val view = web
        view?.postDelayed(timeout, 28000)
        prompt.setOnDismissListener {
            view?.removeCallbacks(timeout)
            if (confirmation === prompt) { confirmation = null; dismissed() }
        }
    }

    private fun unavailable() {
        val downloads = pendingDownloads
        disabled = true
        close()
        activity.runOnUiThread { activity.useNativeHome(downloads) }
    }

    fun close() {
        val page = web
        web = null
        leaving = false
        loaded = false; handlingBack = false; pendingDownloads = false
        inFlight.clear()
        confirmation?.dismiss(); confirmation = null
        if (page != null) {
            (page.parent as? ViewGroup)?.removeView(page)
            runCatching { WebViewCompat.removeWebMessageListener(page, MANAGER_BRIDGE) }
            runCatching { page.destroy() }
        }
    }
}
