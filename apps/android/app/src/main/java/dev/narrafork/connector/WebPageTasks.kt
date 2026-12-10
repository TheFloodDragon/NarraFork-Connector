package dev.narrafork.connector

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
    var presented = false; private set
    private var stopped = false
    fun request() { if (!stopped) pending = true }
    fun claim(canPresent: Boolean): Boolean {
        if (stopped || !pending || !canPresent) return false
        pending = false
        return true
    }
    fun shown() { if (!stopped) presented = true }
    fun cancel() { stopped = true; pending = false; presented = false }
}

/** UI-thread operation table. An Activity's visibility grants presentation, never task identity. */
internal class WebPageTasks(private val a: MainActivity) {
    private enum class Lease { REQUESTED, ACTIVE, FOREGROUND_ONLY }
    private enum class Phase { REGISTERED, RESERVING, STAGING, NAVIGATED }
    private class Work(val server: Server, val mounts: Map<String, String>, val existingOnly: Boolean,
                       present: Boolean, var beside: Boolean) {
        val window = WebWindowRequest(present)
        val wantsWindow get() = window.pending
        val presented get() = window.presented
        val token = UUID.randomUUID().toString().replace("-", "")
        var lease = Lease.REQUESTED
        var phase = Phase.REGISTERED
        var stageSent = false
        var proxy: HostProxy? = null
        val panes = linkedSetOf<SitePane>() // root and any independently guarded child windows
        var unobserve: () -> Unit = {}
        val completions = mutableListOf<() -> Unit>()
        fun complete() { val copy = completions.toList(); completions.clear(); copy.forEach { it() } }
    }

    private val work = linkedMapOf<String, Work>()
    private val messages = mutableMapOf<String, String>()
    private var lastBundledWindow: String? = null
    private fun mounts() = a.servers.mapValues { it.value.url }
    private fun live(w: Work) = work[w.token] === w
    private fun matches(w: Work) = webBinding(w.server, a.servers[w.server.id]) && w.mounts == mounts() &&
        (w.proxy == null || w.proxy == a.networkState?.activeProxy)
    private fun entitled(w: Work) = w.lease != Lease.ACTIVE || WebTaskService.holdsGrant(w.token) &&
        (BrowserEdition.bundled || WebTaskService.isLive(w.token))
    private fun waiting(id: String) = work.values.firstOrNull { it.server.id == id && !it.presented }
    val any get() = work.isNotEmpty()
    fun hasPreload(id: String) = waiting(id) != null
    fun status(id: String): String? {
        val w = waiting(id) ?: return messages[id]
        return if (w.phase == Phase.NAVIGATED) a.t("已开始预加载", "Preload started")
        else a.t("正在准备网页…", "Preparing site…")
    }

    fun start(server: Server, present: Boolean, beside: Boolean = false, existingOnly: Boolean = false,
              done: () -> Unit = {}) {
        if (!a.canRequestWeb || !webBinding(server, a.servers[server.id]) || !a.webTransportUsable()) {
            a.notice("当前不能加载网页。请检查连接后重试。", "Cannot load this site. Check the connection and retry.")
            done(); return
        }
        val same = waiting(server.id) ?: if (BrowserEdition.bundled && present)
            work.values.firstOrNull { it.server.id == server.id } else null
        if (same != null && matches(same)) {
            if (present) { same.window.request(); same.beside = beside; same.completions += done }
            else done()
            pump(same); return
        }
        // A preload never silently evicts another page. Keep only one hidden site (one Gecko runtime).
        if (BrowserEdition.bundled && any || !present && work.values.any { !it.presented }) {
            a.notice("请先关闭或取消现有网页任务。", "Close or cancel the existing site task first.")
            done(); return
        }
        if (present && !beside) work.values.filter { it.wantsWindow && !it.presented }.toList().forEach { stop(it) }
        val w = Work(server, mounts(), existingOnly, present, beside)
        w.proxy = a.networkState?.activeProxy
        w.completions += done
        work[w.token] = w
        messages.remove(server.id)
        try {
            w.unobserve = BrowserEdition.observeTask(a, w.token) { navigated ->
                if (live(w)) {
                    if (!navigated) stop(w)
                    else if (w.phase == Phase.STAGING) {
                        w.phase = Phase.NAVIGATED; pump(w); a.webStateChanged()
                    }
                }
            }
            WebTaskService.begin(a, w.token,
                onReady = { if (live(w) && w.lease == Lease.REQUESTED) { w.lease = Lease.ACTIVE; pump(w) } },
                onStopped = { if (live(w)) stop(w, release = false) },
                onDenied = {
                    if (live(w)) {
                        if (w.wantsWindow && a.canRequestWeb) {
                            w.lease = Lease.FOREGROUND_ONLY
                            a.notice("后台网页任务不可用；离开应用后此页将关闭。",
                                "Background site loading is unavailable. This page will close when you leave.")
                            pump(w)
                        } else fail(w, a.t("无法启动后台网页任务。请检查网页任务通知权限后重试。",
                            "Background loading could not start. Check site-task notification permissions and retry."))
                    }
                })
        } catch (_: RuntimeException) { fail(w, a.t("无法启动网页任务。", "Could not start the site task.")) }
        a.webStateChanged()
    }

    fun advance() { work.values.toList().forEach(::pump) }
    // Some launchers explicitly return to Main, instead of restoring the existing Gecko Activity.
    // Only its last presented grant is eligible; Back or a notification consumes this candidate.
    fun managerReturned(fromLauncher: Boolean) {
        val w = lastBundledWindow?.let(work::get)
        lastBundledWindow = null
        if (fromLauncher && w != null && w.presented && w.lease == Lease.ACTIVE && matches(w)) w.window.request()
    }
    private fun pump(w: Work) {
        if (!live(w)) return
        if (!matches(w) || !entitled(w) || !a.webTransportUsable()) { stop(w); return }
        if (w.lease == Lease.REQUESTED || a.files.isPicking) return
        if (w.lease == Lease.FOREGROUND_ONLY && !a.canRequestWeb) { stop(w); return }
        if (a.checkingWebNetwork) return
        if (!a.webNetworkReady) {
            if (a.proxyError != null) fail(w, a.networkErrorText())
            return
        }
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
        val route = w.proxy ?: return stop(w)
        if (BrowserEdition.bundled && w.lease == Lease.FOREGROUND_ONLY && !a.canPresentWeb) return
        if (w.stageSent) return
        w.stageSent = true
        try {
            if (BrowserEdition.bundled) {
                if (w.lease == Lease.FOREGROUND_ONLY) {
                    if (!a.canRequestWeb || !BrowserEdition.open(a, w.server, a.servers.values.toList(), route)) {
                        failLoad(w); return
                    }
                    // Legacy window-only Gecko owns its foreground lifetime; no service or resumable warm task.
                    stop(w); return
                }
                if (!BrowserEdition.stage(a, w.server, a.servers.values.toList(), route, w.token)) failLoad(w)
            } else {
                val activeToken = w.token.takeIf { w.lease == Lease.ACTIVE }
                val p = a.createTaskPane(w.server, activeToken)
                w.panes += p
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
        if (BrowserEdition.bundled) lastBundledWindow = w.token
        w.complete()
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
    fun failedHidden(p: SitePane) { work.values.firstOrNull { !it.presented && p in it.panes }?.let(::failLoad) }
    fun allPanes() = work.values.flatMap { it.panes }.distinct()
    fun reconcile() { work.values.filterNot { matches(it) && entitled(it) }.toList().forEach { stop(it) } }
    fun hide(picker: Boolean) {
        work.values.filter { it.lease == Lease.FOREGROUND_ONLY && !(picker && it.presented) }
            .toList().forEach { stop(it) }
    }
    fun cancelPreload(id: String) { waiting(id)?.let { stop(it) }; messages.remove(id); a.webStateChanged() }
    fun cancelPendingWindows() { work.values.filter { it.wantsWindow && !it.presented }.toList().forEach { stop(it) } }
    fun revoke(id: String) { work.values.filter { it.server.id == id }.toList().forEach { stop(it) }; messages.remove(id) }
    fun revokeAll() { work.values.toList().forEach { stop(it) }; messages.clear() }
    private fun failLoad(w: Work) = fail(w, a.t("未能加载独立网页。请检查连接或等待上一页关闭后重试。",
        "Could not load the isolated site. Check the connection or wait for the previous site to close, then retry."))
    private fun fail(w: Work, message: String) {
        if (!live(w)) return
        messages[w.server.id] = message
        if (w.wantsWindow || a.screen == "home") a.tell(message)
        stop(w)
    }
    private fun stop(w: Work, release: Boolean = true) {
        if (work.remove(w.token) !== w) return
        w.window.cancel()
        a.cancelLayoutContinuation()
        if (lastBundledWindow == w.token) lastBundledWindow = null
        w.unobserve()
        if (w.stageSent && BrowserEdition.bundled && w.lease != Lease.FOREGROUND_ONLY) BrowserEdition.stopTask(a, w.token)
        w.panes.toList().forEach(a::destroyTaskPane)
        w.panes.clear()
        if (release) WebTaskService.end(a, w.token)
        w.complete()
        a.webStateChanged()
    }
}
