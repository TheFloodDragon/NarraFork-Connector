package dev.narrafork.probe

import android.annotation.SuppressLint
import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.webkit.RenderProcessGoneDetail
import android.webkit.ServiceWorkerClient
import android.webkit.WebResourceRequest
import android.webkit.WebResourceResponse
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.FrameLayout
import androidx.webkit.ProfileStore
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import java.io.ByteArrayInputStream
import kotlin.coroutines.suspendCoroutine

internal const val ORIGIN = "https://appassets.androidplatform.net"
internal val STORES = listOf("localStorage", "cookie", "indexedDB", "cacheStorage", "serviceWorker")
internal val PROFILES = listOf("m0_nf_a", "m0_nf_b", "m0_shared_control")
internal fun feature(name: String) = WebViewFeature.isFeatureSupported(name)
internal class ProbeStop(val code: String) : Exception(code)
internal data class Pane(val id: String, val mount: String, val profile: String, val view: WebView) {
    val url = "$ORIGIN/nf-$mount/page.html"
}

// Only these two documents and the per-run worker URLs exist; nothing falls through to a network client.
private class Fixture(context: Context, val run: String) {
    private val page = context.assets.open("probe/page.html").use { it.readBytes() }
    private val worker = context.assets.open("probe/worker.js").use { it.readBytes() }
    val step = context.assets.open("probe/step.js").bufferedReader().use { it.readText() }
    private val workerUrls = listOf("a", "b").map { "$ORIGIN/fixture/worker.js?marker=m0-$it-$run" }

    fun response(request: WebResourceRequest, pageUrl: String?): WebResourceResponse {
        val url = request.url.toString()
        val bytes = when {
            request.method != "GET" -> null
            request.isForMainFrame && url == pageUrl -> page
            url in workerUrls -> worker
            else -> null
        }
        val headers = mapOf("Cache-Control" to "no-store", "X-Content-Type-Options" to "nosniff")
        return WebResourceResponse(if (bytes === worker) "application/javascript" else "text/html", "UTF-8",
            if (bytes != null) 200 else 404, if (bytes != null) "OK" else "Not Found", headers,
            ByteArrayInputStream(bytes ?: ByteArray(0)))
    }
}

internal class ProbeEngine(private val context: Context, private val frame: FrameLayout, run: String,
                          private val onFatal: (String) -> Unit) {
    private val fixture = Fixture(context, run)
    private val handler = Handler(Looper.getMainLooper())
    private val live = mutableMapOf<WebView, Pane>()
    private var stopped = false
    private var retiring: ((Pane, Boolean) -> Unit)? = null
    private val swClients = mutableSetOf<String>()
    val supportsServiceWorkers = feature(WebViewFeature.SERVICE_WORKER_BASIC_USAGE)

    private suspend fun <T> bounded(operation: String, action: ((Result<T>) -> Unit) -> Unit): T = suspendCoroutine { c ->
        var done = false
        val timeout = Runnable { if (!done && !stopped) { done = true; c.resumeWith(Result.failure(ProbeStop("timeout-$operation"))) } }
        handler.postDelayed(timeout, 20000)
        val complete: (Result<T>) -> Unit = { result ->
            if (!done && !stopped) { done = true; handler.removeCallbacks(timeout); c.resumeWith(result) }
        }
        try { action(complete) } catch (e: Exception) { complete(Result.failure(e)) }
    }

    @SuppressLint("SetJavaScriptEnabled")
    suspend fun open(id: String, mount: String, profileName: String): Pane {
        check(mount in listOf("a", "b") && profileName in PROFILES && live.values.none { it.id == id })
        val view = WebView(context)
        val pane = Pane(id, mount, profileName, view)
        live[view] = pane
        // setProfile must precede settings, getProfile, script evaluation and navigation.
        WebViewCompat.setProfile(view, profileName)
        val profile = WebViewCompat.getProfile(view)
        if (profile.name != profileName) throw ProbeStop("profile-bind-mismatch")
        if (supportsServiceWorkers && swClients.add(profileName)) {
            val worker = profile.serviceWorkerController
            worker.serviceWorkerWebSettings.apply { allowFileAccess = false; allowContentAccess = false }
            worker.setServiceWorkerClient(object : ServiceWorkerClient() {
                override fun shouldInterceptRequest(request: WebResourceRequest) = fixture.response(request, null)
            })
        }
        view.settings.apply {
            javaScriptEnabled = true; domStorageEnabled = true; allowFileAccess = false; allowContentAccess = false
            setSupportMultipleWindows(false); javaScriptCanOpenWindowsAutomatically = false
        }
        frame.addView(view, FrameLayout.LayoutParams(1, 1))
        bounded<Unit>("load-$id") { done ->
            view.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(v: WebView, r: WebResourceRequest) = true
                override fun shouldInterceptRequest(v: WebView, r: WebResourceRequest) = fixture.response(r, pane.url)
                override fun onPageFinished(v: WebView, url: String) {
                    if (live[v] === pane && url == pane.url && v.url == pane.url) done(Result.success(Unit))
                }
                override fun onRenderProcessGone(v: WebView, detail: RenderProcessGoneDetail): Boolean {
                    val lost = live.remove(v) ?: return true
                    frame.removeView(v); v.destroy()
                    val retire = retiring
                    if (retire != null) retire(lost, detail.didCrash()) else if (!stopped) onFatal("unexpected-renderer-exit")
                    return true
                }
            }
            view.loadUrl(pane.url)
        }
        return pane
    }

    suspend fun measure(pane: Pane, op: String): JSONObject {
        if (live[pane.view] !== pane || pane.view.url != pane.url || WebViewCompat.getProfile(pane.view).name != pane.profile)
            throw ProbeStop("wrong-partition-or-document")
        require(op in setOf("read", "write-a", "write-b"))
        val args = listOf(op, fixture.run, pane.mount).joinToString(",") { JSONObject.quote(it) }
        val result = bounded<JSONObject>("measure-${pane.id}") { done ->
            fun poll() {
                if (stopped || live[pane.view] !== pane) return
                pane.view.evaluateJavascript("window.__nfResult || null") { raw ->
                    if (!stopped && live[pane.view] === pane) {
                        if (raw == "null" || raw == null) handler.postDelayed({ poll() }, 80)
                        else try { done(Result.success(JSONObject(raw))) } catch (_: Exception) { done(Result.failure(ProbeStop("invalid-fixture-result"))) }
                    }
                }
            }
            pane.view.evaluateJavascript("(${fixture.step})($args)") { value ->
                if (value == "\"started\"") poll() else done(Result.failure(ProbeStop("fixture-document-rejected")))
            }
        }
        val allowed = setOf("A", "B", "empty", "unexpected", "unavailable", "error", "timeout")
        if (STORES.any { result.optString(it) !in allowed }) throw ProbeStop("invalid-observation")
        if (!supportsServiceWorkers) result.put("serviceWorker", "unavailable")
        if (op != "read") WebViewCompat.getProfile(pane.view).cookieManager.flush()
        return result
    }

    val liveCount: Int get() = live.size
    fun closeAll() = live.values.toList().map { pane ->
        live.remove(pane.view); frame.removeView(pane.view); pane.view.destroy(); pane.id
    }
    fun stop() { stopped = true; retiring = null; handler.removeCallbacksAndMessages(null); closeAll() }

    // Observe onRenderProcessGone on every remaining view, not merely terminate() returning true.
    suspend fun terminateRenderers(): JSONObject {
        if (!feature(WebViewFeature.GET_WEB_VIEW_RENDERER) || !feature(WebViewFeature.WEB_VIEW_RENDERER_TERMINATE))
            throw ProbeStop("renderer-termination-unavailable")
        val pending = live.values.map { it.id }.toMutableSet()
        val views = pending.sorted()
        val handles = live.keys.map { WebViewCompat.getWebViewRenderProcess(it) ?: throw ProbeStop("no-separate-renderer") }.distinct()
        if (handles.isEmpty()) throw ProbeStop("no-live-renderer")
        val callbacks = JSONObject()
        var accepted = 0
        try {
            bounded<Unit>("renderer-exit") { done ->
                retiring = { lost, crash ->
                    if (pending.remove(lost.id)) callbacks.put(lost.id, JSONObject().put("didCrash", crash))
                    if (pending.isEmpty()) done(Result.success(Unit))
                }
                accepted = handles.count { it.terminate() }
                if (accepted == 0) done(Result.failure(ProbeStop("renderer-termination-rejected")))
            }
        } finally { retiring = null }
        return JSONObject().put("views", org.json.JSONArray(views)).put("handles", handles.size)
            .put("accepted", accepted).put("gone", callbacks)
    }
}
