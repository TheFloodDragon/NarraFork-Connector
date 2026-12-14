package dev.narrafork.connector

import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import java.util.UUID

/** A page grant binds the partition and account, not the mutable display name or native /me. */
internal fun webBinding(expected: Server, current: Server?): Boolean =
    current != null && sameBinding(expected, current) && expected.url == current.url && expected.user == current.user

/** Process-local and never rearmed by an Activity recreation, deep link, unlock or later focus. */
internal class WebStartupGate {
    private var created = false
    private var armed = false
    fun onCreate(launcher: Boolean, savedState: Boolean, retained: Boolean) {
        armed = !created && launcher && !savedState && !retained
        created = true
    }
    fun cancel() { armed = false }
    fun take(visibleAndChecked: Boolean): Boolean {
        if (!armed || !visibleAndChecked) return false
        cancel(); return true
    }
}

/** A pending open can navigate behind Home. Claiming its window is a separate, one-shot operation. */
internal class WebWindowRequest(present: Boolean) {
    var pending = present; private set
    var requested = present; private set
    var presented = false; private set
    private var stopped = false
    fun request() { if (!stopped) { requested = true; pending = true } }
    fun claim(canPresent: Boolean): Boolean {
        if (stopped || !pending || !canPresent) return false
        pending = false
        return true
    }
    fun shown() { if (!stopped) presented = true }
    fun cancel() { stopped = true; pending = false; presented = false }
}

internal enum class WebBackgroundMode {
    OFF, CURRENT, ALL;

    fun keeps(opened: Boolean, current: Boolean): Boolean = opened && when (this) {
        OFF -> false
        CURRENT -> current
        ALL -> true
    }

    companion object {
        fun parse(raw: Any?): WebBackgroundMode = when (raw) {
            "current" -> CURRENT
            "all" -> ALL
            else -> OFF
        }
    }
}

internal fun shouldRunWebDocument(foregroundReady: Boolean, visible: Boolean, warming: Boolean,
                                 keptByMode: Boolean, liveLease: Boolean, pickerShield: Boolean): Boolean =
    !pickerShield && (foregroundReady && (visible || warming || keptByMode) || keptByMode && liveLease)

internal enum class PageTabState { OPENED, PRELOAD, LOADING, ERROR }

internal data class PageTab(
    val id: String,
    val serverId: String,
    var serverName: String,
    var state: PageTabState,
    var progress: Int = 0,
)

/** UI Looper registry: reservations include pending opens and preloads before any async request starts. */
internal class PageRegistry {
    private val entries = linkedMapOf<String, PageTab>()
    val size get() = entries.size
    val tabs get() = entries.values.toList()

    fun reserve(serverId: String, serverName: String, state: PageTabState): PageTab? {
        if (entries.size >= MAX_LIVE_TABS) return null
        val id = UUID.randomUUID().toString().replace("-", "")
        return PageTab(id, serverId, serverName, state).also { entries[id] = it }
    }

    fun get(id: String) = entries[id]
    fun update(id: String, state: PageTabState, progress: Int = 0): Boolean {
        val entry = entries[id] ?: return false
        entry.state = state
        entry.progress = progress.coerceIn(0, 100)
        return true
    }

    /** A delayed close for one tab cannot remove a different tab, even for the same server. */
    fun close(id: String): PageTab? = entries.remove(id)

    companion object {
        const val MAX_LIVE_TABS = 8
        const val MAX_VISIBLE_MOBILE = 1
        const val MAX_VISIBLE_TABLET = 2
    }
}

/** UI-thread operation table. An Activity's visibility grants presentation, never task identity. */
internal class WebPageTasks(private val a: MainActivity) {
    private enum class Lease { REQUESTED, ACTIVE, PASSIVE }
    private enum class Phase { REGISTERED, RESERVING, STAGING, NAVIGATED }
    private class Work(val tab: PageTab, val server: Server, val mounts: Map<String, String>, val existingOnly: Boolean,
                       present: Boolean, var beside: Boolean, val automatic: Boolean) {
        val window = WebWindowRequest(present)
        val wantsWindow get() = window.pending
        val presented get() = window.presented
        val token = UUID.randomUUID().toString().replace("-", "")
        var lease = Lease.PASSIVE
        var phase = Phase.REGISTERED
        var stageSent = false
        var waitForEngineUntil = 0L
        var retryEngineQueued = false
        var proxy: HostProxy? = null
        val panes = linkedSetOf<SitePane>() // root and any independently guarded child windows
        var unobserve: () -> Unit = {}
        val completions = mutableListOf<() -> Unit>()
        fun complete() { val copy = completions.toList(); completions.clear(); copy.forEach { it() } }
    }

    private val main = Handler(Looper.getMainLooper())
    private val work = linkedMapOf<String, Work>()
    private val registry = PageRegistry()
    private val messages = mutableMapOf<String, String>()
    private var lastBundledWindow: String? = null
    private var renderingLease: String? = null
    private var renderingAttempted = false
    private fun mounts() = a.servers.mapValues { it.value.url }
    private fun live(w: Work) = work[w.token] === w
    private fun matches(w: Work) = webBinding(w.server, a.servers[w.server.id]) && w.mounts == mounts() &&
        (w.proxy == null || w.proxy == a.networkState?.activeProxy)
    private fun entitled(w: Work) = w.lease != Lease.ACTIVE || BrowserEdition.holdsPageGrant(w.token)
    private fun waiting(id: String) = work.values.lastOrNull {
        it.server.id == id && !it.presented && (!it.automatic || it.phase == Phase.NAVIGATED)
    }
    fun hasPage(id: String) = registry.tabs.any { it.serverId == id }
    fun wasOpened(id: String) = work.values.any { it.tab.id == id && it.window.requested }
    fun canStartAutomaticPreload() = (if (BrowserEdition.bundled) !any else SitePane.preloadSilentlySupported()) &&
        registry.size < PageRegistry.MAX_LIVE_TABS && work.values.none { it.automatic && it.phase != Phase.NAVIGATED }
    val any get() = registry.size > 0
    fun tabs() = registry.tabs.filterNot { tab ->
        work.values.any { it.tab === tab && it.automatic && !it.window.requested && it.phase != Phase.NAVIGATED }
    }
    fun tab(id: String) = registry.get(id)
    fun tabId(pane: SitePane) = work.values.firstOrNull { pane in it.panes }?.tab?.id
    fun tabPane(id: String) = work.values.firstOrNull { it.tab.id == id }?.panes?.firstOrNull()
    // Only an actually displayed, still-bound document can replace a renderer lost behind Home.
    fun retainedPane(preferred: String?): SitePane? {
        val candidates = work.values.filter { it.presented && matches(it) && entitled(it) }
        return candidates.asReversed().sortedByDescending { it.tab.id == preferred }
            .firstNotNullOfOrNull { w -> w.panes.firstOrNull { !it.closed && it.canKeepInBackground } }
    }
    val hasBundledWindow get() = lastBundledWindow?.let(work::get)?.presented == true
    fun hasPreload(id: String) = waiting(id) != null
    fun status(id: String): String? {
        val w = waiting(id) ?: return messages[id]
        return if (w.phase == Phase.NAVIGATED) a.t("已开始预加载", "Preload started")
        else a.t("正在准备网页…", "Preparing site…")
    }

    fun enterRenderingVisit() { renderingAttempted = renderingLease != null }

    fun updateRendering(mode: WebBackgroundMode, foregroundReady: Boolean, mayAcquire: Boolean,
                        visible: Set<SitePane>, pickerShield: Boolean) {
        if (BrowserEdition.bundled) {
            work.values.toList().forEach { BrowserEdition.updatePage(it.token, mode, foregroundReady) }
            return
        }
        val transport = a.webTransportUsable() && a.webNetworkReady
        val eligible = if (!transport || mode == WebBackgroundMode.OFF) emptySet() else work.values.filter { w ->
            mode.keeps(w.presented, w.tab.id == a.selectedTabId) && matches(w) &&
                w.panes.any { !it.closed && it.canKeepInBackground }
        }.toSet()
        if (eligible.isEmpty()) {
            releaseRenderingLease()
            renderingAttempted = false
        } else if (mayAcquire && !pickerShield && !renderingAttempted) {
            acquireRenderingLease()
        }
        val liveLease = renderingLease?.let { WebTaskService.holdsGrant(it) && WebTaskService.isLive(it) } == true
        for (w in work.values.toList()) for (pane in w.panes.toList()) {
            pane.setRenderingEnabled(shouldRunWebDocument(foregroundReady, pane in visible, !w.window.requested,
                w in eligible && pane.canKeepInBackground, liveLease, pickerShield))
        }
    }

    private fun acquireRenderingLease() {
        // One independent process lease. It never grants a server binding or owns any WebView.
        val token = UUID.randomUUID().toString().replace("-", "")
        renderingAttempted = true
        renderingLease = token
        fun revoke(userClose: Boolean) {
            if (renderingLease != token) return // Ignore released/replaced grants and late callbacks.
            renderingLease = null
            if (userClose) a.closeFromWebTaskNotification() else a.refreshWebRendering()
        }
        WebTaskService.beginForRendering(a, token,
            onReady = { if (renderingLease == token) a.refreshWebRendering() },
            onStopped = { revoke(false) }, onDenied = { revoke(false) }, onUserClose = { revoke(true) })
    }

    private fun releaseRenderingLease() {
        val token = renderingLease ?: return
        renderingLease = null
        WebTaskService.end(a, token)
    }

    fun start(server: Server, present: Boolean, beside: Boolean = false, existingOnly: Boolean = false,
              newTab: Boolean = false, automatic: Boolean = false, done: () -> Unit = {}) {
        if (automatic && (!existingOnly || present || !canStartAutomaticPreload() || hasPage(server.id))) { done(); return }
        if (!a.canRequestWeb || !webBinding(server, a.servers[server.id]) || !a.webTransportUsable()) {
            if (!automatic) a.notice("当前不能加载网页。请检查连接后重试。", "Cannot load this site. Check the connection and retry.")
            done(); return
        }
        if (!present && !BrowserEdition.bundled && !SitePane.preloadSilentlySupported()) {
            if (!automatic) a.notice("当前 WebView 无法静音预加载，请直接打开原页。",
                "This WebView cannot preload silently. Open the original page instead.")
            done(); return
        }
        if (!automatic) a.skipAutomaticPreload(server.id)
        val forceNew = newTab && !BrowserEdition.bundled
        val same = if (forceNew) null else work.values.firstOrNull {
            it.tab.id == a.selectedTabId && it.server.id == server.id && matches(it)
        } ?: if (forceNew) null else work.values.lastOrNull {
            it.server.id == server.id && matches(it)
        }
        if (same != null && present && same.automatic && same.phase < Phase.STAGING) {
            // A quiet authorization read cannot make an explicit first-open fail.
            stop(same)
        } else if (same != null) {
            if (present) { same.window.request(); same.beside = beside; same.completions += done }
            else done()
            pump(same); return
        }
        if (!forceNew) registry.tabs.filter {
            it.serverId == server.id && it.state == PageTabState.ERROR && work.values.none { w -> w.tab.id == it.id }
        }.forEach { registry.close(it.id) }
        // Gecko owns one runtime; the ordinary WebView registry reserves each open/preload up front.
        val evicted = if (present && (BrowserEdition.bundled && any || registry.size >= PageRegistry.MAX_LIVE_TABS))
            work.values.firstOrNull { it.automatic && !it.window.requested } else null
        evicted?.let { stop(it) }
        if (BrowserEdition.bundled && any) {
            a.notice("请先关闭或取消现有网页任务。", "Close or cancel the existing site task first.")
            done(); return
        }
        val tab = registry.reserve(server.id, server.name, if (present) PageTabState.OPENED else PageTabState.PRELOAD)
        if (tab == null) {
            a.notice("最多可保留 ${PageRegistry.MAX_LIVE_TABS} 个网页标签。请先关闭一个标签再继续。",
                "You can keep up to ${PageRegistry.MAX_LIVE_TABS} site tabs. Close a tab before opening another.")
            done(); return
        }
        val w = Work(tab, server, mounts(), existingOnly, present, beside, automatic)
        w.proxy = a.networkState?.activeProxy
        if (BrowserEdition.bundled && evicted != null) w.waitForEngineUntil = SystemClock.elapsedRealtime() + 12_000
        w.completions += done
        work[w.token] = w
        messages.remove(server.id)
        pump(w)
        a.webStateChanged()
    }

    private fun requestPageBinding(w: Work) {
        if (w.waitForEngineUntil != 0L && !BrowserEdition.pageEngineIdle(a)) {
            if (SystemClock.elapsedRealtime() >= w.waitForEngineUntil) failLoad(w)
            else if (!w.retryEngineQueued) {
                w.retryEngineQueued = true
                main.postDelayed({ w.retryEngineQueued = false; pump(w) }, 120)
            }
            return
        }
        // Authorize the site first; ineligible automatic candidates should not launch Gecko.
        w.lease = Lease.REQUESTED
        try {
            w.unobserve = BrowserEdition.observeTask(a, w.token) { navigated ->
                if (live(w)) {
                    if (!navigated) stop(w)
                    else if (w.phase == Phase.STAGING) {
                        w.phase = Phase.NAVIGATED; pump(w); a.webStateChanged()
                    }
                }
            }
            BrowserEdition.beginPage(a, w.token, a.webBackgroundMode, a.ordinaryWebForeground,
                onReady = { if (live(w) && w.lease == Lease.REQUESTED) { w.lease = Lease.ACTIVE; pump(w) } },
                onEnded = { if (live(w)) stop(w) },
                onDenied = { if (live(w)) failLoad(w) })
        } catch (_: RuntimeException) { fail(w, a.t("无法启动网页任务。", "Could not start the site task.")) }
        a.webStateChanged()
    }

    fun advance() { work.values.toList().forEach(::pump) }
    // Some launchers explicitly return to Main, instead of restoring the existing Gecko Activity.
    // Only its last presented grant is eligible; Back or a notification consumes this candidate.
    fun managerReturned(fromLauncher: Boolean) {
        val w = lastBundledWindow?.let(work::get)
        lastBundledWindow = null
        if (fromLauncher && w != null && w.presented && entitled(w) && matches(w)) w.window.request()
    }
    private fun pump(w: Work) {
        if (!live(w)) return
        if (!matches(w) || !entitled(w) || !a.webTransportUsable()) { stop(w); return }
        if (!BrowserEdition.bundled && !a.canRequestWeb) return
        if (w.lease == Lease.REQUESTED || a.files.isPicking) return
        if (w.automatic && !w.window.requested && !a.canPresentWeb) return
        if (a.checkingWebNetwork) return
        if (!a.webNetworkReady) {
            if (a.proxyError != null) fail(w, a.networkErrorText())
            return
        }
        if (!a.ordinaryWebForeground) return
        when (w.phase) {
            Phase.REGISTERED -> {
                if (!BrowserEdition.available()) {
                    fail(w, a.t("独立网页分区不可用。请更新系统 WebView。",
                        "Isolated site storage is unavailable. Update Android System WebView.")); return
                }
                w.proxy = a.networkState?.activeProxy ?: return
                w.phase = Phase.RESERVING
                val request = if (w.existingOnly) cmd("openExistingWeb", "serverId" to w.server.id, "authEpoch" to w.server.epoch)
                    else cmd("open", "serverId" to w.server.id, "authEpoch" to w.server.epoch)
                a.core.request(request) { response ->
                    if (!live(w)) return@request
                    if (!response.optBoolean("ok")) {
                        val msg = if (w.existingOnly) a.t("未自动预加载：请先手动打开网页登录。",
                            "Startup preload skipped. Open the website manually to choose website sign-in first.")
                        else a.t("网页未打开。若已使用原生账号，请先退出再改用网页登录。",
                            "Site did not open. Sign out of a native account before switching to website sign-in.")
                        fail(w, msg); return@request
                    }
                    val current = runCatching { Server.parse(response.getJSONObject("data")) }.getOrNull()
                    if (!webBinding(w.server, current) || !matches(w) || !a.webTransportUsable()) {
                        stop(w); return@request
                    }
                    a.webReserved(w.server)
                    w.phase = Phase.STAGING
                    pump(w)
                }
            }
            Phase.STAGING -> if (!w.stageSent) stage(w)
            Phase.NAVIGATED -> if (w.window.claim(a.canPresentWeb)) present(w)
            Phase.RESERVING -> Unit
        }
    }

    private fun stage(w: Work) {
        if (BrowserEdition.bundled && w.lease == Lease.PASSIVE) {
            requestPageBinding(w)
            return
        }
        val route = w.proxy ?: return stop(w)
        if (w.stageSent) return
        w.stageSent = true
        try {
            if (BrowserEdition.bundled) {
                if (!BrowserEdition.stage(a, w.server, a.servers.values.toList(), route, w.token)) failLoad(w)
            } else {
                val p = a.createTaskPane(w.server, w.token, silentPreload = !w.window.requested)
                w.panes += p
                registry.update(w.tab.id, PageTabState.LOADING)
                p.load(w.server.url) // The only navigation; promotion just attaches this view.
                w.phase = Phase.NAVIGATED
                pump(w); a.webStateChanged()
            }
        } catch (_: Exception) { failLoad(w) } catch (_: LinkageError) { failLoad(w) }
    }

    private fun present(w: Work) {
        if (!a.canPresentWeb || !matches(w) || !entitled(w) || !a.webNetworkReady || !a.webTransportUsable()) { stop(w); return }
        val shown = try { if (BrowserEdition.bundled) BrowserEdition.present(a, w.token)
            else w.panes.firstOrNull()?.let { a.presentTaskPane(it, w.beside) } == true
        } catch (_: RuntimeException) { false }
        if (!shown) { failLoad(w); return }
        w.window.shown()
        a.refreshWebRendering()
        if (BrowserEdition.bundled) lastBundledWindow = w.token
        w.complete()
    }

    fun activate(id: String, beside: Boolean = false) {
        val tab = registry.get(id) ?: return
        a.skipAutomaticPreload(tab.serverId)
        val w = work.values.firstOrNull { it.tab.id == id }
        if (w == null) {
            a.servers[tab.serverId]?.let { start(it, present = true, beside = beside) }
            return
        }
        if (!matches(w) || !entitled(w)) { stop(w); return }
        w.beside = beside
        w.window.request()
        pump(w)
    }

    fun closeTab(id: String): Boolean {
        registry.get(id)?.let { a.skipAutomaticPreload(it.serverId) }
        val w = work.values.firstOrNull { it.tab.id == id }
        if (w != null) stop(w)
        else if (registry.close(id) == null) return false
        a.webStateChanged()
        return true
    }

    fun paneChanged(pane: SitePane, ownerToken: String) {
        val w = work[ownerToken]?.takeIf { live(it) && pane in it.panes } ?: return
        val state = when {
            pane.loadError -> PageTabState.ERROR
            !w.window.requested && !w.presented -> PageTabState.PRELOAD
            pane.loading -> PageTabState.LOADING
            else -> PageTabState.OPENED
        }
        if (registry.update(w.tab.id, state, pane.loadProgress)) a.refreshTabChrome(w.tab.id)
    }

    fun adopt(parent: SitePane, child: SitePane) {
        work.values.firstOrNull { parent in it.panes }?.panes?.add(child)
    }
    fun forget(p: SitePane) {
        val w = work.values.firstOrNull { p in it.panes } ?: return
        w.panes.remove(p)
        if (w.panes.isEmpty()) stop(w)
    }
    fun contains(p: SitePane) = work.values.any { p in it.panes }
    fun failUnpresented(p: SitePane): Boolean {
        val pending = work.values.firstOrNull { !it.presented && p in it.panes } ?: return false
        failLoad(pending)
        return true
    }
    fun allPanes() = work.values.flatMap { it.panes }.distinct()
    fun reconcile() {
        work.values.filterNot { matches(it) && entitled(it) }.toList().forEach { stop(it) }
        registry.tabs.toList().forEach { tab ->
            val server = a.servers[tab.serverId]
            if (server == null || !server.selected || server.cleanup != null) registry.close(tab.id)
            else tab.serverName = server.name
        }
        a.refreshTabChrome()
    }
    fun hide() {
        if (BrowserEdition.bundled) return // The binder and engine survive ordinary Activity hiding.
        work.values.filter { it.automatic && !it.window.requested && it.panes.firstOrNull()?.committed != true }
            .forEach { stop(it) }
    }
    fun cancelAutomaticPreloads() = work.values.filter { it.automatic && !it.window.requested }.forEach { stop(it) }
    fun cancelPreload(id: String) { waiting(id)?.let { stop(it) }; messages.remove(id); a.webStateChanged() }
    fun cancelPendingWindows() { work.values.filter { it.wantsWindow && !it.presented }.toList().forEach { stop(it) } }
    fun revoke(id: String) {
        work.values.filter { it.server.id == id }.toList().forEach { stop(it) }
        registry.tabs.filter { it.serverId == id }.forEach { registry.close(it.id) }
        messages.remove(id)
    }
    fun revokeAll() {
        renderingAttempted = true
        releaseRenderingLease()
        work.values.toList().forEach { stop(it) }
        registry.tabs.forEach { registry.close(it.id) }
        messages.clear()
    }
    private fun failLoad(w: Work) = fail(w, a.t("未能加载独立网页。请检查连接或等待上一页关闭后重试。",
        "Could not load the isolated site. Check the connection or wait for the previous site to close, then retry."))
    private fun fail(w: Work, message: String) {
        if (!live(w)) return
        if (w.automatic && !w.window.requested) { stop(w); return }
        messages[w.server.id] = message
        registry.update(w.tab.id, PageTabState.ERROR)
        if (w.wantsWindow || a.screen == "home") a.tell(message)
        stop(w, keepTab = !BrowserEdition.bundled)
    }
    private fun stop(w: Work, keepTab: Boolean = false) {
        if (work.remove(w.token) !== w) return
        w.window.cancel()
        if (!w.automatic || w.window.requested) a.cancelLayoutContinuation()
        if (lastBundledWindow == w.token) lastBundledWindow = null
        w.unobserve()
        if (BrowserEdition.bundled) BrowserEdition.stopTask(a, w.token)
        w.panes.toList().forEach(a::destroyTaskPane)
        w.panes.clear()
        if (!keepTab) registry.close(w.tab.id)
        w.complete()
        a.webStateChanged()
    }
}
