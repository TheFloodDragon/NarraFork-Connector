package dev.narrafork.connector

import android.accessibilityservice.AccessibilityService
import android.app.ActivityManager
import android.app.Instrumentation
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationManager
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.os.Process
import android.os.SystemClock
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.accessibility.AccessibilityEvent
import java.io.File
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.json.JSONObject

/** Real manager, notification, browser PID and task stack. No Gecko or native JS bridge. */
internal class EmbeddedWireLifecycle(private val runner: Instrumentation, private val origin: EmbeddedFixture,
    private val trackProfile: (String) -> Unit) {
    private val ctx = runner.targetContext
    private val automation = runner.uiAutomation
    private val am = ctx.getSystemService(ActivityManager::class.java)
    private val nm = ctx.getSystemService(NotificationManager::class.java)
    private val power = ctx.getSystemService(PowerManager::class.java)
    private val keyguard = ctx.getSystemService(KeyguardManager::class.java)
    private val launcher = requireNotNull(ctx.packageManager.resolveActivity(
        Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_HOME), PackageManager.MATCH_DEFAULT_ONLY)).activityInfo.packageName
    private lateinit var manager: MainActivity
    private lateinit var a: Server
    private lateinit var b: Server
    private var selected: Server? = null
    private val events = CopyOnWriteArrayList<Event>()
    private val pids = mutableSetOf<Int>()
    private val browserWindows = AtomicInteger()
    private val permission = ctx.packageName + ".permission.ENGINE_CONTROL"
    private data class Event(val phase: String, val profile: String, val token: String, val pid: Int, val verified: Boolean)
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            events += Event(intent.getStringExtra("phase").orEmpty(), intent.getStringExtra("profile").orEmpty(),
                intent.getStringExtra("nonce").orEmpty(), intent.getIntExtra("pid", -1),
                intent.getBooleanExtra("prefsReady", false) && intent.getBooleanExtra("guardReady", false))
        }
    }

    private fun positive(site: Server, name: String, relay: EmbeddedProxyFixture?): JSONObject {
        val preload = name.startsWith("preload_")
        val pending = name != "home_resume"
        val probe = EmbeddedFixture.Wire(holdDocument = pending, trustedReturn = true)
        val marker = if (site.id == a.id) "wire-a" else "wire-b"
        val stage = origin.begin(java.net.URI(site.url).path, writeMarker = marker, wire = probe)
        val hidden = probe.gates.getValue("hidden"); val shown = probe.gates.getValue("shown")
        val documentsBefore = relay?.documentRequests?.get() ?: 0
        val windowsBefore = browserWindows.get()
        events.clear()
        val start = System.nanoTime()
        main { if (preload) manager.preload(site) else manager.open(site) }
        // In pending cases HOME is the very next action; don't wait for startup IPC or a document.
        if (!pending) {
            waitFor("browser_not_presented") { browserVisible() }
            waitFor("first_challenge_not_in_flight") { hidden.requestedAt.get() > 0 }
        }
        val home = home()
        val documentRelease = if (pending) System.nanoTime().also { probe.document.countDown() } else 0L
        val active = ready(site)
        waitFor("hidden_page_did_not_request_challenge") { hidden.requestedAt.get() > 0 }
        check(atHome() && stage.reports.isEmpty() && hidden.reportedAt.get() == 0L) { "early_hidden_report_or_foreground" }
        hidden.release()
        val first = readReport(stage, "hidden", ::atHome)
        val fresh = name == "home_resume" || name == "preload_socks"
        for (key in listOf("cookie", "local", "indexed")) {
            val prior = first.getJSONObject("prior")
            check(prior.has(key) && (if (fresh) prior.isNull(key) else prior.getString(key) == marker) &&
                first.getJSONObject("saved").getString(key) == marker) { "preload_profile_storage_mismatch" }
        }
        waitFor("next_challenge_not_in_flight") { shown.requestedAt.get() > 0 }
        val hiddenPid = livePid(active)
        val hiddenWindowCount = browserWindows.get() - windowsBefore
        check(atHome() && stage.count("document") == 1 && (!preload || (hiddenWindowCount == 0 && am.appTasks.none {
            it.taskInfo.topActivity?.className == EmbeddedBrowserActivity::class.java.name }))) { "preload_presented_or_reloaded" }
        val returnAt = System.nanoTime()
        if (preload) {
            bringManager(); main { manager.open(site) }
        } else {
            // Same intent as a launcher icon tap. No CLEAR_TOP / CLEAR_TASK or test-only attach.
            ctx.startActivity(managerIntent())
        }
        waitFor("return_did_not_present_browser") { browserVisible() }
        val visibleAt = System.nanoTime()
        val shownPid = livePid(active)
        shown.release()
        val firstTap = System.nanoTime()
        var nextTap = 0L
        waitFor("restored_document_did_not_accept_real_touch", 15_000) {
            check(browserVisible() && stage.count("document") == 1)
            val now = SystemClock.uptimeMillis()
            if (shown.reportedAt.get() == 0L && now >= nextTap) { tapDocument(); nextTap = now + 500 }
            shown.reportedAt.get() > 0L
        }
        val second = readReport(stage, "shown", ::browserVisible)
        check(!first.getBoolean("trustedTap") && second.getBoolean("trustedTap") && second.getString("visibility") == "visible" &&
            first.getString("memory") == second.getString("memory") &&
            stage.count("document") == 1 && stage.count("challenge") == 2 && stage.count("report") == 2 &&
            stage.count("blocked") == 0 && hiddenPid == shownPid) { "not_same_document_or_mount" }
        val proxied = relay?.counts(stage.sequence)
        val docs = (relay?.documentRequests?.get() ?: 0) - documentsBefore
        if (relay != null) check(docs == 1 && proxied!!.challenges.get() == 2 && proxied.reports.get() == 2 &&
            proxied.scripts.get() == 1 && relay.fault.get() == null) { "preload_bypassed_proxy" }
        if (name == "home_resume") check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK))
        else stopFromNotification()
        stopped(active); bringManager()
        return JSONObject().put("start", start).put("home", home).put("documentRelease", documentRelease)
            .put("documentAt", stage.firstDocumentAt.get()).put("firstRequest", hidden.requestedAt.get())
            .put("firstRelease", hidden.releasedAt.get()).put("firstReport", hidden.reportedAt.get()).put("return", returnAt)
            .put("shown", visibleAt).put("secondRelease", shown.releasedAt.get()).put("secondReport", shown.reportedAt.get())
            .put("tap", firstTap).put("trustedTap", second.getBoolean("trustedTap"))
            .put("firstNonce", first.getString("memory")).put("secondNonce", second.getString("memory"))
            .put("prior", first.getJSONObject("prior")).put("saved", first.getJSONObject("saved"))
            .put("firstChallenge", hidden.challenge).put("firstProof", hidden.proof.get())
            .put("secondChallenge", shown.challenge).put("secondProof", shown.proof.get())
            .put("hiddenPid", hiddenPid).put("shownPid", shownPid).put("documents", stage.count("document"))
            .put("blocked", stage.count("blocked")).put("blockedAttempts", first.getInt("blockedAttempts"))
            .put("earlyBrowserWindows", hiddenWindowCount).put("relayDocuments", docs)
            .put("relayChallenges", proxied?.challenges?.get() ?: 0).put("relayReports", proxied?.reports?.get() ?: 0)
    }

    private fun revoked(name: String, site: Server): JSONObject {
        val pending = name == "pending_cancel"
        val probe = EmbeddedFixture.Wire(holdDocument = pending)
        val stage = origin.begin(java.net.URI(site.url).path, wire = probe)
        val hidden = probe.gates.getValue("hidden"); val late = probe.gates.getValue("shown")
        events.clear()
        main { if (pending) manager.preload(site) else manager.open(site) }
        if (!pending) waitFor("browser_not_open_for_revoke") { browserVisible() && hidden.requestedAt.get() > 0 }
        val home = home()
        val active = ready(site)
        waitFor("missing_prior_request") { if (pending) stage.firstDocumentAt.get() > 0 else hidden.requestedAt.get() > 0 }
        if (!pending) {
            check(atHome()); hidden.release(); readReport(stage, "hidden", ::atHome)
            waitFor("missing_request_to_revoke") { late.requestedAt.get() > 0 }
        }
        check(atHome() && stage.count("document") == 1 && livePid(active) == active.pid)
        val beforeReports = stage.count("report")
        val beforeRequests = stage.requests.get()
        val stopAt = System.nanoTime()
        val clearResult = ArrayBlockingQueue<Boolean>(1)
        when (name) {
            "background_close", "pending_cancel" -> stopFromNotification()
            "background_clear" -> main { BrowserEdition.clear(ctx, site.profile) { clearResult.offer(it) } }
            "lock_revoke" -> {
                shell("input keyevent KEYCODE_SLEEP")
                waitFor("device_did_not_lock") { !power.isInteractive && keyguard.isKeyguardLocked }
            }
            "process_loss" -> Process.killProcess(livePid(active)) // Verified process of our own UID, never manager/system.
            else -> error("unknown_revoke_case")
        }
        // Release as soon as the real owner acknowledges revocation. Do not wait for a dead PID to
        // make a broken but still-live document look quiet during asynchronous Gecko shutdown.
        if (name != "process_loss") waitFor("wire_owner_did_not_accept_revoke") {
            events.any { it.phase == "closing" && it.pid == active.pid && it.profile == active.profile && it.token == active.token }
        } else waitFor("test_kill_not_observed") { !File("/proc/${active.pid}").exists() }
        val revokedAt = System.nanoTime()
        if (pending) probe.document.countDown() else late.release()
        val lateRelease = if (pending) System.nanoTime() else late.releasedAt.get()
        stopped(active, killed = name == "process_loss")
        val gone = System.nanoTime()
        if (name == "background_clear") check(clearResult.poll(60, TimeUnit.SECONDS) == true &&
            !File(ctx.noBackupFilesDir, "embedded-profiles/${site.profile}").exists() &&
            File(ctx.noBackupFilesDir, "embedded-profiles/${b.profile}").isDirectory) { "clear_not_targeted" }
        fun noTraffic() = stage.requests.get() == beforeRequests && stage.count("report") == beforeReports &&
            late.reportedAt.get() == 0L && stage.reports.isEmpty() && EmbeddedBrowserHost.isIdle(ctx) && notification() == null &&
            events.none { it.phase == "ready" && it.pid != active.pid }
        val quiet = observe(2500) { check(noTraffic()) { "traffic_after_revoke" } }
        if (name == "lock_revoke") unlock()
        bringManager()
        if (pending) check(!main { BrowserEdition.present(manager, active.token) }) { "stale_present_accepted" }
        val returnQuiet = observe(2500) { check(noTraffic() && !browserVisible()) { "task_revived_on_return" } }
        return JSONObject().put("home", home).put("priorRequest", if (pending) stage.firstDocumentAt.get() else late.requestedAt.get())
            .put("firstReport", hidden.reportedAt.get()).put("stop", stopAt).put("revoked", revokedAt).put("gone", gone).put("lateRelease", lateRelease)
            .put("pid", active.pid).put("documents", stage.count("document")).put("priorReports", beforeReports)
            .put("lateReports", stage.count("report") - beforeReports).put("lateRequests", stage.requests.get() - beforeRequests)
            .put("quietMs", quiet).put("returnQuietMs", returnQuiet).put("exit", if (name == "process_loss") "killed" else "shutdown")
    }

    private fun immediateCancellation(site: Server): JSONObject {
        val stage = origin.begin(java.net.URI(site.url).path, wire = EmbeddedFixture.Wire())
        events.clear()
        val start = System.nanoTime()
        val registered = main {
            // Extra precondition, not the verdict: prove the manager registered real work before cancellation.
            fun hasOpenPreloadAction(): Boolean {
                val views = ArrayList<View>()
                manager.window.decorView.findViewsWithText(views, manager.t("打开预加载网页", "Open preloaded site"), View.FIND_VIEWS_WITH_TEXT)
                return views.isNotEmpty()
            }
            check(!hasOpenPreloadAction()); manager.preload(site)
            val acknowledged = hasOpenPreloadAction()
            manager.cancelPreload(site) // Same looper turn, before async core/start callbacks.
            check(acknowledged && !hasOpenPreloadAction()) { "cancellation_never_had_pending_task" }
            acknowledged
        }
        val home = home()
        fun quiet() = stage.requests.get() == 0 && events.none { it.phase == "ready" }
        // A provisional foreground notice is permitted during handshake but is not a page grant.
        val quietMs = observe(12_000) { check(quiet() && atHome()) { "cancelled_start_ran" } }
        check(notification() == null && EmbeddedBrowserHost.isIdle(ctx)) { "cancelled_service_did_not_exit" }
        bringManager()
        val returnQuiet = observe(2500) { check(quiet() && !browserVisible()) { "late_callback_resurrected_preload" } }
        return JSONObject().put("start", start).put("home", home).put("requests", stage.requests.get())
            .put("registered", registered).put("ready", events.count { it.phase == "ready" }).put("quietMs", quietMs).put("returnQuietMs", returnQuiet)
    }

    private fun outage(site: Server, relay: EmbeddedProxyFixture): JSONObject {
        val stage = origin.begin(java.net.URI(site.url).path, wire = EmbeddedFixture.Wire())
        events.clear(); relay.unavailable.set(true)
        val before = relay.unavailableAttempts.get()
        try {
            main { manager.preload(site) }
            val home = home(); val active = ready(site)
            waitFor("proxy_received_no_preload") { relay.unavailableAttempts.get() > before }
            val quietMs = observe(15_000) {
                check(atHome() && stage.requests.get() == 0 && relay.fault.get() == null) { "preload_outage_leaked_to_origin" }
            }
            notification()?.let { stopFromNotification() }; stopped(active); bringManager()
            return JSONObject().put("home", home).put("pid", active.pid).put("denials", relay.unavailableAttempts.get() - before)
                .put("originRequests", stage.requests.get()).put("quietMs", quietMs)
        } finally { relay.unavailable.set(false) }
    }

    private fun ready(site: Server): Event {
        var found: Event? = null
        waitFor("no_authenticated_ready") {
            found = events.firstOrNull { it.phase == "ready" && it.profile == site.profile && it.verified && it.pid !in pids }
            found != null
        }
        return requireNotNull(found).also {
            check(it.token.matches(Regex("[0-9a-f]{32}")) && it.pid > 0 && it.pid != Process.myPid() && pids.add(it.pid))
        }
    }
    private fun stopped(active: Event, killed: Boolean = false) {
        waitFor("runtime_or_foreground_service_survived") {
            processes().none { it.pid == active.pid } && !File("/proc/${active.pid}").exists() && notification() == null &&
                EmbeddedBrowserHost.isIdle(ctx)
        }
        if (!killed) waitFor("no_shutdown_for_wire_pid", 5000) {
            events.any { it.phase == "shutdown" && it.pid == active.pid && it.profile == active.profile && it.token == active.token } ||
                EmbeddedBrowserHost.readShutdownReceipt(ctx)?.let { it.status == "shutdown" && it.pid == active.pid &&
                    it.profile == active.profile && it.nonce == active.token } == true
        }
        check(events.none { it.phase == "shutdown-timeout" && it.pid == active.pid }) { "forced_wire_shutdown" }
    }
    private fun processes() = am.runningAppProcesses.orEmpty().filter { it.uid == Process.myUid() && it.processName == ctx.packageName + ":embeddedbrowser" }
    private fun livePid(event: Event) = processes().single { it.pid == event.pid }.pid
    private fun notification() = nm.activeNotifications.filter {
        it.packageName == ctx.packageName && it.notification.flags and Notification.FLAG_FOREGROUND_SERVICE != 0
    }.also { check(it.size <= 1) { "duplicate_foreground_notification" } }.singleOrNull()
    private fun stopFromNotification() {
        val action = requireNotNull(notification()).notification.actions.single()
        check(action.actionIntent.creatorPackage == ctx.packageName)
        action.actionIntent.send()
    }
    private fun readReport(stage: EmbeddedFixture.Stage, phase: String, expectedWindow: () -> Boolean): JSONObject {
        var value: JSONObject? = null
        waitFor("wire_report_timeout_$phase", 45_000) {
            check(expectedWindow()) { "wrong_foreground_during_${phase}_challenge" }
            value = stage.reports.poll(); value != null
        }
        val report = requireNotNull(value)
        check(report.getInt("stage") == stage.sequence && report.getString("phase") == phase &&
            stage.wire!!.gates.getValue(phase).reportedAt.get() > 0 && stage.count("blocked") == 0) { "invalid_wire_report_$phase" }
        return report
    }
    private fun select(site: Server): Server {
        selected?.takeIf { it.id != site.id }?.let { request(cmd("disconnect", "serverId" to it.id)) }
        request(cmd("connect", "serverId" to site.id)); selected = site
        val done = ArrayBlockingQueue<Boolean>(1)
        main { manager.reload { done.offer(true) } }
        check(done.poll(30, TimeUnit.SECONDS) == true && main { manager.servers[site.id]?.selected == true })
        val current = main { manager.servers.getValue(site.id) }
        if (site.id == a.id) a = current else b = current
        return current
    }
    private fun add(name: String, mount: String) = Server.parse(request(cmd("add", "name" to name, "url" to origin.origin + mount)).getJSONObject("data"))
        .also { trackProfile(it.profile) }
    private fun request(cmd: JSONObject): JSONObject {
        val done = ArrayBlockingQueue<JSONObject>(1)
        main { manager.core.request(cmd) { done.offer(it) } }
        return requireNotNull(done.poll(30, TimeUnit.SECONDS)).also { check(it.optBoolean("ok")) { "wire_core_operation_failed" } }
    }
    private fun configure(proxy: HostProxy) {
        request(cmd("network.set", "proxy" to proxy.json()))
        main { manager.finishAndRemoveTask() }; waitFor("manager_not_closed") { main { manager.isDestroyed } }
        newManager()
        waitFor("real_proxy_not_active") { main { manager.networkState?.activeProxy == proxy && manager.webNetworkReady } }
    }
    private fun newManager() {
        manager = runner.startActivitySync(managerIntent()) as MainActivity
        waitFor("manager_not_ready") { main { manager.canRequestWeb && manager.hasWindowFocus() && manager.webNetworkReady } }
    }
    private fun managerIntent() = Intent.makeMainActivity(ComponentName(ctx, MainActivity::class.java))
    private fun bringManager() {
        ctx.startActivity(managerIntent())
        waitFor("manager_not_foreground") { main { manager.canRequestWeb && manager.hasWindowFocus() } }
    }
    private fun atHome() = automation.rootInActiveWindow?.packageName?.toString() == launcher && main { !manager.ready && !manager.hasWindowFocus() }
    private fun home(): Long {
        check(launcher !in setOf(ctx.packageName, "android", "com.android.systemui") &&
            automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_HOME)) { "physical_home_failed" }
        waitFor("launcher_never_became_foreground") { atHome() }
        return System.nanoTime()
    }
    private fun browserVisible() = automation.rootInActiveWindow?.packageName?.toString() == ctx.packageName &&
        am.appTasks.any { it.taskInfo.topActivity?.className == EmbeddedBrowserActivity::class.java.name } && main { !manager.hasWindowFocus() }
    private fun tapDocument() {
        val root = requireNotNull(automation.rootInActiveWindow); check(root.packageName == ctx.packageName)
        val area = Rect().also(root::getBoundsInScreen); check(!area.isEmpty)
        // The fixture's own button fills its viewport. Tap below native chrome and above system navigation.
        val x = area.exactCenterX(); val y = area.top + area.height() * 0.70f
        val down = SystemClock.uptimeMillis()
        for (action in listOf(MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP)) {
            val event = MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x, y, 0)
            try { event.source = InputDevice.SOURCE_TOUCHSCREEN; check(automation.injectInputEvent(event, true)) }
            finally { event.recycle() }
        }
    }
    private fun shell(command: String) {
        ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand(command)).use { it.readBytes() }
    }
    private fun unlock() {
        shell("input keyevent KEYCODE_WAKEUP"); shell("wm dismiss-keyguard")
        waitFor("device_remained_locked") { power.isInteractive && !keyguard.isKeyguardLocked }
    }
    private fun waitFor(reason: String, timeout: Long = 60_000, condition: () -> Boolean) {
        val end = SystemClock.elapsedRealtime() + timeout
        do { check(origin.fault.get() == null) { "origin_worker_failure" }; if (condition()) return; SystemClock.sleep(75) }
        while (SystemClock.elapsedRealtime() < end)
        error(reason)
    }
    private fun observe(ms: Long, assertion: () -> Unit): Long {
        val start = SystemClock.elapsedRealtime()
        do { assertion(); SystemClock.sleep(75) } while (SystemClock.elapsedRealtime() - start < ms)
        assertion(); return SystemClock.elapsedRealtime() - start
    }
    private fun <T> main(action: () -> T): T {
        var result: Result<T>? = null
        runner.runOnMainSync { result = runCatching(action) }
        return result!!.getOrThrow()
    }

    fun run(execute: (String, () -> JSONObject) -> Unit) {
        ctx.registerReceiver(receiver, IntentFilter(ctx.packageName + ".embedded.STATE"), permission, Handler(Looper.getMainLooper()))
        automation.setOnAccessibilityEventListener { event ->
            if (event.eventType == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED && event.packageName == ctx.packageName &&
                event.className == EmbeddedBrowserActivity::class.java.name) browserWindows.incrementAndGet()
        }
        try {
            newManager()
            a = add("Wire A", "/nf-a/"); b = add("Wire B", "/nf-b/")
            select(a)
            execute("home_resume") { positive(a, "home_resume", null) }
            execute("pending_open_home") { positive(a, "pending_open_home", null) }
            for (mode in listOf("http", "socks5")) {
                EmbeddedProxyFixture(mode, origin.port).use { relay ->
                    val prefix = if (mode == "http") "preload_http" else "preload_socks"
                    configure(relay.config)
                    val site = select(if (mode == "http") a else b)
                    execute(prefix) { positive(site, prefix, relay) }
                    execute("${prefix}_outage") { outage(site, relay) }
                }
            }
            configure(HostProxy.input("direct")); select(a)
            for (name in listOf("background_close", "lock_revoke", "process_loss", "pending_cancel", "background_clear")) {
                execute(name) { revoked(name, a) }
            }
            execute("pending_manager_cancel") { immediateCancellation(a) }
        } finally {
            try {
                if (!power.isInteractive || keyguard.isKeyguardLocked) unlock()
                if (::manager.isInitialized) main { if (!manager.isDestroyed) manager.finishAndRemoveTask() }
                EmbeddedBrowserHost.requestClose(ctx)
            } finally {
                automation.setOnAccessibilityEventListener(null)
                ctx.unregisterReceiver(receiver)
            }
        }
    }
}
