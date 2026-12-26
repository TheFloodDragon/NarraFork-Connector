package dev.narrafork.connector

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.AccessibilityServiceInfo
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
import android.provider.Settings
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.Button
import java.io.File
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import org.json.JSONObject

/** Real manager, silent rendering, browser PID and task stack. No Gecko or native JS bridge. */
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
    private data class TabPair(
        val active: Event,
        val fixtures: List<EmbeddedFixture.Stage>,
        val root: EmbeddedFixture.Stage,
        val first: EmbeddedFixture.Stage,
        val second: EmbeddedFixture.Stage,
        val firstMemory: String,
        val secondMemory: String,
        val firstLoadingProgress: Boolean,
        val firstLoadedProgress: Boolean,
        val secondLoadingProgress: Boolean,
        val secondLoadedProgress: Boolean,
        val start: Long,
        val shown: Long,
        val silentCheckAt: Long,
        val preShowQuietMs: Long,
        val firstLoaded: Long,
        val secondLoaded: Long,
        val firstReturned: Long,
        val secondReturned: Long,
        val launcherReturn: JSONObject,
        val returnedAgain: Long,
    )
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            events += Event(intent.getStringExtra("phase").orEmpty(), intent.getStringExtra("profile").orEmpty(),
                intent.getStringExtra("nonce").orEmpty(), intent.getIntExtra("pid", -1),
                intent.getBooleanExtra("prefsReady", false) && intent.getBooleanExtra("guardReady", false))
        }
    }

    private fun clickOpenSite(site: Server): Long {
        var clicked = 0L
        waitFor("selected_server_open_button_not_visible", 12_000) {
            main {
                val current = manager.servers[site.id]
                if (!manager.canPresentWeb || current?.selected != true || !webBinding(site, current)) return@main false
                val button = manager.window.decorView.findViewWithTag<Button>(site.id) ?: return@main false
                val title = manager.t("打开网页", "Open site")
                val description = button.contentDescription?.toString().orEmpty()
                if (button.text.toString() != title || description != "$title, ${site.name}" ||
                    !button.isShown || !button.isEnabled || !button.isClickable || !button.isLaidOut) return@main false
                button.requestRectangleOnScreen(Rect(0, 0, button.width, button.height), true)
                val visible = Rect()
                if (!button.getLocalVisibleRect(visible) || !visible.contains(button.width / 2, button.height / 2)) return@main false
                clicked = System.nanoTime()
                check(button.performClick()) { "selected_server_open_button_did_not_handle_click" }
                true
            }
        }
        return clicked
    }

    private fun positive(site: Server, name: String, relay: EmbeddedProxyFixture?): JSONObject {
        val preload = relay != null
        val automatic = name == "preload_socks"
        val deferred = name == "pending_open_home"
        val probe = EmbeddedFixture.Wire(holdDocument = preload || deferred, trustedReturn = true)
        val marker = if (site.id == a.id) "wire-a" else "wire-b"
        val stage = origin.begin(java.net.URI(site.url).path, writeMarker = marker, wire = probe)
        val firstGate = probe.gates.getValue("hidden"); val secondGate = probe.gates.getValue("shown")
        val documentsBefore = relay?.documentRequests?.get() ?: 0
        val windowsBefore = browserWindows.get()
        fun noEarlyWindow() = browserWindows.get() == windowsBefore && !browserInTasks()
        val notificationsEnabled = nm.areNotificationsEnabled()
        check(noWebTask())
        events.clear()
        val start = System.nanoTime()
        var openSiteClick = 0L
        if (name == "home_resume") {
            openSiteClick = clickOpenSite(site)
        } else if (automatic) {
            // Automatic preload requires an existing web sign-in binding, not a previously loaded document.
            request(cmd("open", "serverId" to site.id, "authEpoch" to site.epoch))
            setGlobalPolicy(JSONObject().put("preloadWebPage", true), enablePreload = true)
        } else main { if (preload) manager.preload(site) else manager.open(site) }

        var homeAt = 0L; var homeQuiet = 0L; var returnAt = 0L; var visibleAt = 0L
        var earlyBrowserWindows = 0
        if (deferred) {
            // Don't wait for IPC/Gecko: an unstarted document must wait for the manager's return.
            homeAt = home()
            homeQuiet = observe(1_500) {
                check(atHome() && noEarlyWindow() && noWebTask() && stage.requests.get() == 0 &&
                    events.none { it.phase == "ready" }) { "pending_open_navigated_behind_home" }
            }
            earlyBrowserWindows = browserWindows.get() - windowsBefore
            returnAt = System.nanoTime()
            ctx.startActivity(managerIntent())
        }
        val expectedFirstWindow: () -> Boolean = if (preload) ({ managerVisible() && noEarlyWindow() }) else ::browserVisible
        waitFor("first_document_not_started_in_expected_window") {
            check(noWebTask()) { "off_started_rendering_service" }
            expectedFirstWindow() && stage.firstDocumentAt.get() > 0
        }
        if (deferred) visibleAt = System.nanoTime()
        val active = ready(site)
        val documentRelease = if (preload || deferred) System.nanoTime().also { probe.document.countDown() } else 0L
        waitFor("first_challenge_not_in_flight") {
            check(expectedFirstWindow() && noWebTask())
            firstGate.requestedAt.get() > 0
        }
        firstGate.release()
        val first = readReport(stage, "hidden") { expectedFirstWindow() && noWebTask() }
        val fresh = name == "home_resume" || automatic
        for (key in listOf("cookie", "local", "indexed")) {
            val prior = first.getJSONObject("prior")
            check(prior.has(key) && (if (fresh) prior.isNull(key) else prior.getString(key) == marker) &&
                first.getJSONObject("saved").getString(key) == marker) { "preload_profile_storage_mismatch" }
        }
        waitFor("next_challenge_not_in_flight") {
            check(expectedFirstWindow() && noWebTask())
            secondGate.requestedAt.get() > 0
        }
        val hiddenPid = livePid(active)
        if (!deferred) {
            homeAt = home()
            homeQuiet = observe(1_500) {
                check(atHome() && noWebTask() && ownerLive(active) && stage.count("document") == 1 &&
                    stage.count("report") == 1 && (!preload || noEarlyWindow())) { "home_lost_or_presented_the_page" }
            }
            earlyBrowserWindows = browserWindows.get() - windowsBefore
            returnAt = System.nanoTime()
            if (preload) {
                bringManager(); main { manager.open(site) }
            } else {
                // Same intent as a launcher icon tap. No CLEAR_TOP / CLEAR_TASK or test-only attach.
                ctx.startActivity(managerIntent())
            }
            waitFor("return_did_not_present_browser") { browserVisible() }
            visibleAt = System.nanoTime()
        }
        val shownPid = livePid(active)
        val (firstTap, second) = confirmShown(stage) { browserVisible() && noWebTask() }
        check(!first.getBoolean("trustedTap") && second.getBoolean("trustedTap") && second.getString("visibility") == "visible" &&
            first.getString("memory") == second.getString("memory") &&
            stage.count("document") == 1 && stage.count("challenge") == 2 && stage.count("report") == 2 &&
            stage.count("blocked") == 0 && hiddenPid == shownPid) { "not_same_document_or_mount" }
        val proxied = relay?.counts(stage.sequence)
        val docs = (relay?.documentRequests?.get() ?: 0) - documentsBefore
        if (relay != null) check(docs == 1 && proxied!!.challenges.get() == 2 && proxied.reports.get() == 2 &&
            proxied.scripts.get() == 1 && relay.fault.get() == null) { "preload_bypassed_proxy" }
        check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK))
        waitFor("back_did_not_park_document") { managerVisible() && ownerLive(active) && !browserInTasks() }
        main { BrowserEdition.stopTask(ctx, active.token) }
        stopped(active)
        if (automatic) setGlobalPolicy(JSONObject().put("preloadWebPage", false))
        return JSONObject().put("start", start).put("openSiteClick", openSiteClick).put("home", homeAt).put("documentRelease", documentRelease)
            .put("documentAt", stage.firstDocumentAt.get()).put("firstRequest", firstGate.requestedAt.get())
            .put("firstRelease", firstGate.releasedAt.get()).put("firstReport", firstGate.reportedAt.get()).put("return", returnAt)
            .put("shown", visibleAt).put("secondRelease", secondGate.releasedAt.get()).put("secondReport", secondGate.reportedAt.get())
            .put("tap", firstTap).put("trustedTap", second.getBoolean("trustedTap"))
            .put("firstNonce", first.getString("memory")).put("secondNonce", second.getString("memory"))
            .put("prior", first.getJSONObject("prior")).put("saved", first.getJSONObject("saved"))
            .put("firstChallenge", firstGate.challenge).put("firstProof", firstGate.proof.get())
            .put("secondChallenge", secondGate.challenge).put("secondProof", secondGate.proof.get())
            .put("hiddenPid", hiddenPid).put("shownPid", shownPid).put("documents", stage.count("document"))
            .put("blocked", stage.count("blocked")).put("blockedAttempts", first.getInt("blockedAttempts"))
            .put("earlyBrowserWindows", earlyBrowserWindows).put("relayDocuments", docs)
            .put("relayChallenges", proxied?.challenges?.get() ?: 0).put("relayReports", proxied?.reports?.get() ?: 0)
            .put("homeQuietMs", homeQuiet).put("firstWindow", if (preload) "manager" else "browser")
            .put("preloadTrigger", if (automatic) "automatic" else if (preload) "manual" else "none")
            .put("notificationsEnabled", notificationsEnabled).put("noWebTask", true)
            .put("fixtureEvidence", fixtureEvidence(hiddenPid, listOf(stage)))
    }

    private fun revoked(name: String, site: Server): JSONObject {
        val pending = name == "pending_cancel"
        val preloadBeforeOpen = pending || name == "background_close"
        val probe = EmbeddedFixture.Wire(holdDocument = pending)
        val stage = origin.begin(java.net.URI(site.url).path, wire = probe)
        val hidden = probe.gates.getValue("hidden"); val late = probe.gates.getValue("shown")
        events.clear()
        val windowsBefore = browserWindows.get()
        check(noWebTask())
        // Even with CURRENT, warming (including an in-flight document) cannot grant rendering in Home.
        main { if (preloadBeforeOpen) manager.preload(site) else manager.open(site) }
        val active = ready(site)
        val preShowQuiet = if (preloadBeforeOpen) {
            waitFor("preload_has_no_document_to_promote") { stage.firstDocumentAt.get() > 0 }
            observeUnpresented(windowsBefore)
        } else 0L
        if (preloadBeforeOpen) main { manager.open(site) }
        waitFor("browser_not_open_for_revoke") { browserVisible() }
        val visibleAt = System.nanoTime()
        val silentCheckAt = if (preloadBeforeOpen) checkSilentRendering() else 0L
        if (!pending) waitFor("missing_prior_request") { hidden.requestedAt.get() > 0 }
        fun firstReport(expectedWindow: () -> Boolean) {
            hidden.release(); readReport(stage, "hidden", expectedWindow)
            waitFor("missing_request_to_revoke") { late.requestedAt.get() > 0 }
        }
        if (!preloadBeforeOpen) firstReport { browserVisible() && noWebTask() }
        val home = home()
        if (name == "background_close") firstReport { atHome() && noWebTask() }
        val permissionLoss = if (name == "background_close") {
            loseAndRestoreNotificationPermission(active, stage)
        } else null
        check(atHome() && stage.count("document") == 1 && ownerLive(active) &&
            noWebTask())
        val beforeReports = stage.count("report")
        val beforeRequests = stage.requests.get()
        val stopAt = System.nanoTime()
        val clearResult = ArrayBlockingQueue<Boolean>(1)
        when (name) {
            "background_close", "pending_cancel" -> main { BrowserEdition.stopTask(ctx, active.token) }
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
        if (name != "process_loss") awaitClosing(active)
        else waitFor("test_kill_not_observed") { !File("/proc/${active.pid}").exists() }
        val revokedAt = System.nanoTime()
        val lateRelease = if (pending) System.nanoTime().also { probe.document.countDown() }
            else { late.release(); late.releasedAt.get() }
        stopped(active, killed = name == "process_loss")
        val gone = System.nanoTime()
        if (name == "process_loss") {
            // A delayed manager cleanup must be idempotent, even after the exact process died.
            main { BrowserEdition.stopTask(ctx, active.token) }
            check(processes().isEmpty() && noWebTask()) { "cleanup_restarted_dead_browser" }
        }
        if (name == "background_clear") check(clearResult.poll(60, TimeUnit.SECONDS) == true &&
            !File(ctx.noBackupFilesDir, "embedded-profiles/${site.profile}").exists() &&
            File(ctx.noBackupFilesDir, "embedded-profiles/${b.profile}").isDirectory) { "clear_not_targeted" }
        fun noTraffic() = stage.requests.get() == beforeRequests && stage.count("report") == beforeReports &&
            late.reportedAt.get() == 0L && stage.reports.isEmpty() && EmbeddedBrowserHost.isIdle(ctx) && noWebTask() &&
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
            .put("shown", visibleAt).put("silentCheckAt", silentCheckAt).put("preShowQuietMs", preShowQuiet)
            .put("noWebTask", noWebTask()).put("permissionLoss", permissionLoss ?: JSONObject.NULL)
            .put("fixtureEvidence", fixtureEvidence(active.pid, listOf(stage)))
    }

    /** Two same-origin NF mounts, two live Gecko owners. Neither a process ID nor a
     * tab count alone proves the document and the server's storage stayed intact. */
    private fun twoLiveServers() {
        request(cmd("connect", "serverId" to b.id))
        val refreshed = ArrayBlockingQueue<Boolean>(1)
        main { manager.reload { refreshed.offer(true) } }
        check(refreshed.poll(30, TimeUnit.SECONDS) == true)
        b = main { manager.servers.getValue(b.id) }
        val (first, second) = origin.beginServerPair()
        events.clear()
        fun open(site: Server, stage: EmbeddedFixture.Stage, marker: String): Pair<Event, String> {
            main { manager.open(site) }
            val live = ready(site)
            val gates = requireNotNull(stage.wire).gates
            waitFor("paired_server_not_loaded") { browserVisible() && gates.getValue("hidden").requestedAt.get() > 0 }
            gates.getValue("hidden").release()
            val report = readReport(stage, "hidden", ::browserVisible)
            for (key in listOf("cookie", "local", "indexed")) {
                check(report.getJSONObject("prior").getString(key) == marker)
                check(report.getJSONObject("saved").getString(key) == marker)
            }
            waitFor("paired_server_not_ready_for_switch") { gates.getValue("shown").requestedAt.get() > 0 }
            check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK))
            waitFor("paired_server_not_retained") { managerVisible() && ownerLive(live) && !browserInTasks() }
            return live to report.getString("memory")
        }
        fun resume(site: Server, stage: EmbeddedFixture.Stage, live: Event, memory: String) {
            val chip = main { site.name + ", " + manager.t("当前 · 已打开", "Current · Opened") }
            val plain = main { site.name + ", " + manager.t("已打开", "Opened") }
            waitFor("paired_tab_chip_not_found") {
                main {
                    val matches = ArrayList<View>()
                    manager.window.decorView.findViewsWithText(matches, site.name, View.FIND_VIEWS_WITH_CONTENT_DESCRIPTION)
                    matches.singleOrNull { it.contentDescription?.toString() in setOf(chip, plain) }?.performClick() == true
                }
            }
            waitFor("paired_tab_not_resumed") { browserVisible() && ownerLive(live) }
            val shown = confirmShown(stage, ::browserVisible).second
            check(shown.getString("memory") == memory && stage.count("document") == 1 && stage.count("blocked") == 0)
            check(automation.performGlobalAction(AccessibilityService.GLOBAL_ACTION_BACK))
            waitFor("paired_tab_manager_return_failed") { managerVisible() && ownerLive(live) }
        }
        val (left, leftMemory) = open(a, first, "wire-a")
        val (right, rightMemory) = open(b, second, "wire-b")
        check(left.pid != right.pid && leftMemory != rightMemory && ownerLive(left) && ownerLive(right))
        resume(a, first, left, leftMemory)
        check(ownerLive(right))
        clickText(main { manager.t("管理 ", "Manage ") + a.name })
        clickText(main { manager.t("断开连接", "Disconnect") })
        waitFor("a_disconnect_damaged_b") {
            check(ownerLive(right))
            processes().none { it.pid == left.pid } && main { manager.servers[a.id]?.selected == false }
        }
        resume(b, second, right, rightMemory)
        main { BrowserEdition.stopTask(ctx, right.token) }
        stopped(right)
        selected = b
        select(a)
    }

    private fun multiTabClose(site: Server): JSONObject {
        val pair = openTabPair(site)
        // Only an explicit close may remove a root tab.
        val rootsBefore = pair.root.count("document")
        clickResource("embedded_new_tab")
        waitFor("third_tab_root_missing") { pair.root.count("document") == rootsBefore + 1 && browserVisible() }
        waitForTabProgress(3, loading = false)
        closeOverviewTab(3)
        waitFor("explicit_close_left_wrong_tabs") {
            overviewOpen() && ownerLive(pair.active) && overviewRows().size == 2
        }
        check(overviewRows().size == 2 && pair.first.count("document") == 1 && pair.second.count("document") == 1)
        selectOverviewTab(1)
        val beforeCloseA = pair.first.requests.get()
        val beforeCloseB = pair.second.requests.get()
        closeOverviewTab(2)
        ensureOverviewOpen()
        waitFor("close_b_left_wrong_tab_set") {
            overviewRows().size == 1 && isTab(overviewRows().single(), 1)
        }
        selectOverviewTab(1)
        check(ownerLive(pair.active) && noWebTask() && processes().count { it.pid == pair.active.pid } == 1) {
            "close_b_closed_shared_owner_or_posted_notification"
        }
        val nonFinalReceipt = listOf("embedded-engine-shutdown.json", "embedded-engine-shutdown.json.bak", "embedded-engine-shutdown.json.new")
            .any { File(ctx.noBackupFilesDir, it).exists() }
        val nonFinalShutdown = events.any { it.phase == "shutdown" && it.pid == pair.active.pid && it.token == pair.active.token }
        check(!nonFinalReceipt && !nonFinalShutdown) { "non_final_tab_close_wrote_shutdown_evidence" }

        val bSettled = awaitQuietRequests(pair.second, quietMs = 1200, timeoutMs = 8000)
        val aAfterClose = pair.first.requests.get()
        val closeAt = System.nanoTime()
        waitFor("remaining_tab_stopped_requesting", 8_000) { pair.first.requests.get() > aAfterClose }
        val quiet = observe(2500) {
            check(pair.second.requests.get() == bSettled && pair.first.requests.get() > aAfterClose &&
                ownerLive(pair.active) && noWebTask()) { "closing_b_stopped_a_or_left_b_traffic" }
        }
        val finalClose = System.nanoTime().also { closeOverviewTab(1) }
        stopped(pair.active)
        val gone = System.nanoTime()
        val finalRequestsA = awaitQuietRequests(pair.first, quietMs = 1200, timeoutMs = 8000)
        val finalRequestsB = awaitQuietRequests(pair.second, quietMs = 1200, timeoutMs = 8000)
        val shutdownQuiet = observe(1500) {
            check(pair.first.requests.get() == finalRequestsA && pair.second.requests.get() == finalRequestsB) {
                "tab_request_after_final_close"
            }
        }
        val finalReceipt = EmbeddedBrowserHost.readShutdownReceipt(ctx)?.let {
            it.status == "shutdown" && it.pid == pair.active.pid && it.profile == pair.active.profile && it.nonce == pair.active.token
        } == true
        val finalShutdown = events.any { it.phase == "shutdown" && it.pid == pair.active.pid && it.profile == pair.active.profile && it.token == pair.active.token }
        check(finalReceipt) { "final_tab_close_missing_shutdown_receipt" }
        bringManager()
        return JSONObject().put("start", pair.start).put("firstLoaded", pair.firstLoaded).put("secondLoaded", pair.secondLoaded)
            .put("firstReturned", pair.firstReturned).put("secondReturned", pair.secondReturned).put("returnedAgain", pair.returnedAgain)
            .put("launcherReturn", pair.launcherReturn)
            .put("shown", pair.shown).put("silentCheckAt", pair.silentCheckAt).put("noWebTask", noWebTask()).put("preShowQuietMs", pair.preShowQuietMs)
            .put("closeB", closeAt).put("finalClose", finalClose).put("gone", gone).put("quietMs", quiet)
            .put("shutdownQuietMs", shutdownQuiet)
            .put("ownerPid", pair.active.pid).put("exit", "shutdown").put("nonFinalReceipt", nonFinalReceipt)
            .put("nonFinalShutdown", nonFinalShutdown).put("finalReceipt", finalReceipt).put("finalShutdown", finalShutdown)
            .put("firstMemory", pair.firstMemory).put("secondMemory", pair.secondMemory)
            .put("firstLoadingProgress", pair.firstLoadingProgress).put("firstLoadedProgress", pair.firstLoadedProgress)
            .put("secondLoadingProgress", pair.secondLoadingProgress).put("secondLoadedProgress", pair.secondLoadedProgress)
            .put("firstDocuments", pair.first.count("document")).put("secondDocuments", pair.second.count("document"))
            .put("firstPulses", pair.first.count("pulse")).put("secondPulses", pair.second.count("pulse"))
            .put("firstRequestsBeforeClose", beforeCloseA).put("firstRequestsAfterClose", finalRequestsA)
            .put("secondRequestsBeforeClose", beforeCloseB).put("secondRequestsAfterQuiet", bSettled)
            .put("fixtureEvidence", fixtureEvidence(pair.active.pid, pair.fixtures))
    }

    private fun multiTabRevoke(site: Server): JSONObject {
        val pair = openTabPair(site)
        val home = home()
        check(noWebTask())
        val deniedAt = System.nanoTime()
        val beforeDeniedA = pair.first.requests.get()
        val beforeDeniedB = pair.second.requests.get()
        val bindingInfo = ctx.packageManager.getServiceInfo(ComponentName(ctx, EmbeddedPageBindingService::class.java), 0)
        check(!bindingInfo.exported && bindingInfo.processName.endsWith(":embeddedbrowser0") && bindingInfo.permission == permission) {
            "service_export_boundary_missing"
        }
        // UiAutomation.executeShellCommand on API 28 returns stdout only. Match the two
        // new system_server records rather than accepting a generic error from either command.
        fun denials() = shellOutput("logcat -b system -b main -d -v threadtime -s ActivityManager:W BroadcastQueue:W")
            .lineSequence().filter { "Permission Denial:" in it && ctx.packageName in it }
        val before = denials().toSet()
        shell("am startservice -n ${ctx.packageName}/dev.narrafork.connector.EmbeddedPageBindingService")
        shell("am broadcast -a ${ctx.packageName}.embedded.CLOSE -n " +
            "${ctx.packageName}/dev.narrafork.connector.EmbeddedBrowserControlReceiver --es profile ${pair.active.profile} " +
            "--es nonce ${pair.active.token}")
        val denied = newComponentDenials(before, denials(), ctx.packageName, Process.myUid())
        check(denied) { "missing_component_denials" }
        waitFor("service_permission_denial_disrupted_tabs", 10_000) {
            atHome() && ownerLive(pair.active) && noWebTask() &&
                pair.first.requests.get() > beforeDeniedA && pair.second.requests.get() > beforeDeniedB
        }
        val afterDeniedA = pair.first.requests.get()
        val afterDeniedB = pair.second.requests.get()
        val beforeStopA = pair.first.requests.get()
        val beforeStopB = pair.second.requests.get()
        val stop = System.nanoTime()
        main { BrowserEdition.stopTask(ctx, pair.active.token) }
        waitFor("multi_tab_revoke_not_acknowledged") {
            events.any { it.phase == "closing" && it.pid == pair.active.pid && it.profile == pair.active.profile && it.token == pair.active.token }
        }
        val revoked = System.nanoTime()
        stopped(pair.active)
        val gone = System.nanoTime()
        val afterStopA = pair.first.requests.get()
        val afterStopB = pair.second.requests.get()
        val quiet = observe(2500) {
            check(pair.first.requests.get() == afterStopA && pair.second.requests.get() == afterStopB &&
                EmbeddedBrowserHost.isIdle(ctx) && notification() == null) { "multi_tab_traffic_after_revoke" }
        }
        bringManager()
        val returnQuiet = observe(2500) {
            check(pair.first.requests.get() == afterStopA && pair.second.requests.get() == afterStopB && !browserVisible()) {
                "multi_tab_revived_after_return"
            }
        }
        val receipt = EmbeddedBrowserHost.readShutdownReceipt(ctx)?.let {
            it.status == "shutdown" && it.pid == pair.active.pid && it.profile == pair.active.profile && it.nonce == pair.active.token
        } == true
        val shutdown = events.any { it.phase == "shutdown" && it.pid == pair.active.pid && it.profile == pair.active.profile && it.token == pair.active.token }
        check(receipt) { "multi_tab_revoke_missing_shutdown_receipt" }
        return JSONObject().put("start", pair.start).put("firstLoaded", pair.firstLoaded).put("secondLoaded", pair.secondLoaded)
            .put("firstReturned", pair.firstReturned).put("secondReturned", pair.secondReturned).put("returnedAgain", pair.returnedAgain)
            .put("launcherReturn", pair.launcherReturn)
            .put("shown", pair.shown).put("silentCheckAt", pair.silentCheckAt).put("noWebTask", noWebTask()).put("preShowQuietMs", pair.preShowQuietMs)
            .put("home", home).put("permissionAttempt", deniedAt).put("servicePermissionDenied", denied)
            .put("stop", stop).put("revoked", revoked).put("gone", gone).put("quietMs", quiet).put("returnQuietMs", returnQuiet)
            .put("ownerPid", pair.active.pid).put("exit", "shutdown").put("shutdownReceipt", receipt).put("shutdownEvent", shutdown)
            .put("firstMemory", pair.firstMemory).put("secondMemory", pair.secondMemory)
            .put("firstLoadingProgress", pair.firstLoadingProgress).put("firstLoadedProgress", pair.firstLoadedProgress)
            .put("secondLoadingProgress", pair.secondLoadingProgress).put("secondLoadedProgress", pair.secondLoadedProgress)
            .put("firstDocuments", pair.first.count("document")).put("secondDocuments", pair.second.count("document"))
            .put("firstPulses", pair.first.count("pulse")).put("secondPulses", pair.second.count("pulse"))
            .put("firstRequestsBeforeStop", beforeStopA).put("secondRequestsBeforeStop", beforeStopB)
            .put("firstRequestsAfterStop", afterStopA).put("secondRequestsAfterStop", afterStopB)
            .put("denialTrafficFirstBefore", beforeDeniedA).put("denialTrafficSecondBefore", beforeDeniedB)
            .put("denialTrafficFirstAfter", afterDeniedA).put("denialTrafficSecondAfter", afterDeniedB)
            .put("fixtureEvidence", fixtureEvidence(pair.active.pid, pair.fixtures))
    }

    private fun openTabPair(site: Server): TabPair {
        val fixtures = origin.beginTabWorkspace("/nf-a/", "/nf-a/tab-a/", "/nf-a/tab-b/")
        val root = fixtures[0]; val first = fixtures[1]; val second = fixtures[2]
        events.clear()
        val start = System.nanoTime()
        val windowsBefore = browserWindows.get()
        main { manager.preload(site) }
        val active = ready(site)
        waitFor("tab_workspace_preload_missing") { root.count("document") == 1 }
        val preShowQuiet = observeUnpresented(windowsBefore)
        main { manager.open(site) }
        waitFor("tab_workspace_root_missing") { browserVisible() }
        val visibleAt = System.nanoTime()
        val silentCheckAt = checkSilentRendering()
        tapIndexLink(root, first, 1, 0.25f)
        val firstWire = requireNotNull(first.wire)
        val firstGate = firstWire.gates.getValue("hidden")
        val firstLoadingProgress = waitForTabProgress(1, loading = true)
        selectOverviewTab(1)
        val firstLoaded = first.firstDocumentAt.get()
        firstWire.document.countDown()
        waitFor("first_gecko_tab_challenge_missing") { firstGate.requestedAt.get() > 0 }
        firstGate.release()
        val firstReport = readReport(first, "hidden", ::browserVisible)
        val firstMemory = firstReport.getString("memory")
        val firstShownGate = firstWire.gates.getValue("shown")
        waitFor("first_tab_return_challenge_missing") { firstShownGate.requestedAt.get() > 0 }
        val firstLoadedProgress = waitForTabProgress(1, loading = false)
        selectOverviewTab(1)

        val rootDocumentsBeforeNewTab = root.count("document")
        clickResource("embedded_new_tab")
        waitFor("new_tab_did_not_open_same_server_root") {
            browserVisible() && root.count("document") == rootDocumentsBeforeNewTab + 1
        }
        tapIndexLink(root, second, 2, 0.75f)
        val secondWire = requireNotNull(second.wire)
        val secondGate = secondWire.gates.getValue("hidden")
        val secondLoadingProgress = waitForTabProgress(2, loading = true)
        selectOverviewTab(2)
        val secondLoaded = second.firstDocumentAt.get()
        secondWire.document.countDown()
        waitFor("second_gecko_tab_challenge_missing") { secondGate.requestedAt.get() > 0 }
        secondGate.release()
        val secondReport = readReport(second, "hidden", ::browserVisible)
        val secondMemory = secondReport.getString("memory")
        val secondShownGate = secondWire.gates.getValue("shown")
        waitFor("second_tab_return_challenge_missing") { secondShownGate.requestedAt.get() > 0 }
        val secondLoadedProgress = waitForTabProgress(2, loading = false)
        selectOverviewTab(2)

        selectOverviewTab(1)
        val firstReturned = System.nanoTime()
        val firstReturnReport = confirmShown(first, ::browserVisible).second
        selectOverviewTab(2)
        val secondReturned = System.nanoTime()
        val launcherReturn = resumeSecondTabFromLauncher(active, fixtures)
        selectOverviewTab(1)
        val returnedAgain = System.nanoTime()
        waitFor("both_live_tabs_did_not_keep_requesting") { first.count("pulse") > 0 && second.count("pulse") > 0 }

        check(firstMemory != secondMemory && firstReturnReport.getString("memory") == firstMemory &&
            launcherReturn.getString("memory") == secondMemory && !firstReport.getBoolean("trustedTap") &&
            !secondReport.getBoolean("trustedTap") && firstReturnReport.getBoolean("trustedTap") &&
            firstReturnReport.getString("visibility") == "visible" && root.count("document") == 2 &&
            first.count("document") == 1 && second.count("document") == 1 &&
            first.count("script") == 1 && second.count("script") == 1 &&
            first.count("subresource") == 1 && second.count("subresource") == 1 &&
            first.count("challenge") == 2 && second.count("challenge") == 2 &&
            first.count("report") == 2 && second.count("report") == 2 &&
            first.count("blocked") == 0 && second.count("blocked") == 0 && ownerLive(active)) {
            "tab_switch_reloaded_or_crossed_profile_mount"
        }
        return TabPair(active, fixtures, root, first, second, firstMemory, secondMemory, firstLoadingProgress,
            firstLoadedProgress, secondLoadingProgress, secondLoadedProgress, start, visibleAt, silentCheckAt, preShowQuiet,
            firstLoaded, secondLoaded, firstReturned, secondReturned, launcherReturn, returnedAgain)
    }

    // API 28's component dump includes both system_server's ActivityRecord and the browser
    // process's Local Activity identity. A relaunch can replace the latter in the same record.
    // Never send either identity or any dump text to the instrumentation output.
    private data class BrowserWindow(val task: Int, val pid: Int, val record: String, val instance: String)

    private fun browserWindow(stopped: Boolean): BrowserWindow {
        val component = ComponentName(ctx, EmbeddedBrowserActivity::class.java)
        val dump = shellOutput("dumpsys activity ${component.flattenToString()}")
        fun uniqueLine(prefix: String) = dump.lineSequence().map { it.trim() }.singleOrNull { it.startsWith(prefix) }
            ?: error("missing_or_duplicate_browser_activity")
        val task = requireNotNull(Regex("""TASK \S+ id=(\d+) userId=\d+""").matchEntire(uniqueLine("TASK ")))
        val activity = requireNotNull(Regex("""ACTIVITY (\S+) ([0-9a-f]+) pid=(\d+)""").matchEntire(uniqueLine("ACTIVITY ")))
        val local = requireNotNull(Regex("""Local Activity ([0-9a-f]+) State:""").matchEntire(uniqueLine("Local Activity ")))
        check(activity.groupValues[1] == component.flattenToShortString() &&
            uniqueLine("mResumed=") == "mResumed=${!stopped} mStopped=$stopped mFinished=false") { "wrong_browser_activity_state" }
        return BrowserWindow(task.groupValues[1].toInt(), activity.groupValues[3].toInt(),
            activity.groupValues[2], local.groupValues[1])
    }

    private fun selectedPairTab(nodes: List<AccessibilityNodeInfo>): Int? {
        if (nodes.size != 2 || nodes.none { isTab(it, 1) } || nodes.none { isTab(it, 2) }) return null
        val selected = nodes.singleOrNull { it.isSelected } ?: return null
        return if (isTab(selected, 2)) 2 else 1
    }

    private fun resumeSecondTabFromLauncher(active: Event, fixtures: List<EmbeddedFixture.Stage>): JSONObject {
        val (root, first, second) = fixtures
        val gate = requireNotNull(second.wire).gates.getValue("shown")
        fun originalPages() = ownerLive(active) && noWebTask() && root.count("document") == 2 &&
            first.count("document") == 1 && second.count("document") == 1
        fun selectedTab() = if (browserVisible() && !overviewOpen()) selectedPairTab(visibleNodes("embedded_tab_select")) else null
        fun awaitSecondTab(): Int {
            var selected: Int? = null
            waitFor("second_tab_not_foreground", 12_000) {
                check(originalPages()) { "launcher_changed_documents_or_owner" }
                selected = selectedTab()
                selected != null
            }
            return requireNotNull(selected).also { check(it == 2) { "wrong_tab_foreground" } }
        }

        val tabBefore = awaitSecondTab()
        val before = browserWindow(stopped = false)
        check(before.pid == livePid(active) && before.task == main { manager.taskId } && before.task > 0)
        // Resume the existing task as Recents does, with no new launcher intent.
        @Suppress("DEPRECATION")
        val task = am.appTasks.single { it.taskInfo?.id == before.task }
        val recentsHome = home()
        observe(1_000) { check(atHome() && originalPages() && gate.releasedAt.get() == 0L) }
        task.moveToFront()
        awaitSecondTab()
        check(browserWindow(stopped = false) == before) { "recent_task_replaced_browser" }
        val recentsShown = System.nanoTime()
        val home = home()
        val quiet = observe(1_500) {
            check(atHome() && originalPages() && gate.releasedAt.get() == 0L && second.count("report") == 1) {
                "launcher_did_not_keep_pending_second_tab"
            }
        }
        val background = browserWindow(stopped = true)
        val stoppedAt = System.nanoTime()
        check(atHome() && background == before) { "home_replaced_browser_activity" }
        val intent = managerIntent().addFlags(Intent.FLAG_ACTIVITY_RESET_TASK_IF_NEEDED)
        val returnAt = System.nanoTime()
        ctx.startActivity(intent)
        val tabAfter = awaitSecondTab()
        val after = browserWindow(stopped = false)
        val shown = System.nanoTime()
        check(after == before) { "launcher_replaced_browser_activity" }

        // No tab click, presentation call or overview until the original page answers a real touch.
        val (tap, report) = confirmShown(second) { selectedTab() == 2 && originalPages() }
        check(report.getString("visibility") == "visible" && report.getString("bindingId") == second.bindingId &&
            browserWindow(stopped = false) == before) { "launcher_changed_browser_during_touch" }
        ensureOverviewOpen()
        val overviewTab = selectedPairTab(overviewRows())
        check(overviewTab == 2) { "launcher_changed_overview_selection" }
        return JSONObject().put("request", gate.requestedAt.get()).put("recentsHome", recentsHome).put("recentsShown", recentsShown)
            .put("home", home).put("homeQuietMs", quiet)
            .put("stopped", stoppedAt).put("return", returnAt).put("flags", intent.flags).put("shown", shown)
            .put("release", gate.releasedAt.get()).put("tap", tap).put("report", gate.reportedAt.get())
            .put("sameActivity", before.instance == after.instance).put("sameRecord", before.record == after.record)
            .put("taskBefore", before.task).put("taskAtHome", background.task).put("taskAfter", after.task)
            .put("pidBefore", before.pid).put("pidAtHome", background.pid).put("pidAfter", after.pid)
            .put("selectedBefore", tabBefore).put("selectedAfter", tabAfter).put("overviewSelected", overviewTab)
            .put("trustedTap", report.getBoolean("trustedTap")).put("visibility", report.getString("visibility"))
            .put("memory", report.getString("memory")).put("bindingId", report.getString("bindingId"))
            .put("rootDocuments", root.count("document")).put("firstDocuments", first.count("document"))
            .put("secondDocuments", second.count("document"))
    }

    private fun fixtureEvidence(pid: Int, stages: List<EmbeddedFixture.Stage>, role: String = "browser"): JSONObject {
        val entries = org.json.JSONArray()
        var requestTotal = 0
        var hitTotal = 0
        stages.forEach { stage ->
            val proof = stage.wireEvidence()
            requestTotal += proof.getInt("requests")
            hitTotal += proof.getInt("hits")
            entries.put(proof)
        }
        return JSONObject().put("pid", pid).put("pidRole", role)
            .put("requestTotal", requestTotal).put("hitTotal", hitTotal).put("stages", entries)
    }

    private fun resourceName(name: String): String {
        val id = ctx.resources.getIdentifier(name, "id", ctx.packageName)
        check(id != 0) { "missing_accessibility_resource_$name" }
        return ctx.resources.getResourceName(id)
    }

    private fun visibleNodes(name: String): List<AccessibilityNodeInfo> {
        val root = automation.rootInActiveWindow ?: return emptyList()
        return root.findAccessibilityNodeInfosByViewId(resourceName(name)).orEmpty().filter { it.isVisibleToUser }
    }

    private fun clickResource(name: String, index: Int = 0) {
        val nodes = visibleNodes(name)
        check(index in nodes.indices) { "missing_accessibility_control_${name}_$index" }
        clickNode(nodes[index])
    }

    private fun clickText(text: String) {
        var node: AccessibilityNodeInfo? = null
        waitFor("missing_accessible_text_$text", 12_000) {
            node = automation.rootInActiveWindow?.findAccessibilityNodeInfosByText(text).orEmpty().firstOrNull {
                it.isVisibleToUser && (it.text?.toString() == text || it.contentDescription?.toString() == text)
            }
            node != null
        }
        clickNode(requireNotNull(node))
    }

    private fun clickNode(node: AccessibilityNodeInfo) {
        var target: AccessibilityNodeInfo? = node
        while (target != null && !target.isClickable) target = target.parent
        check(target?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true) { "accessibility_click_failed" }
    }

    private fun isTab(node: AccessibilityNodeInfo, number: Int): Boolean {
        val title = node.contentDescription?.toString()?.substringBefore(',')
        return title == "Tab $number" || title == "标签 $number"
    }

    private fun overviewRows(): List<AccessibilityNodeInfo> = visibleNodes("embedded_overview_item")
    private fun overviewOpen() = visibleNodes("embedded_overview_panel").isNotEmpty()

    private fun ensureOverviewOpen() {
        if (!overviewOpen()) clickResource("embedded_overview")
        waitFor("tabs_overview_not_visible") { overviewOpen() && visibleNodes("embedded_overview_list").isNotEmpty() }
    }

    private fun rowForTab(label: Int): AccessibilityNodeInfo {
        val matches = overviewRows().filter { isTab(it, label) }
        check(matches.size == 1) { "overview_tab_row_not_unique_$label" }
        return matches.single()
    }

    private fun waitForTabProgress(label: Int, loading: Boolean): Boolean {
        ensureOverviewOpen()
        waitFor("overview_progress_missing_$label") {
            val status = rowForTab(label).contentDescription?.toString().orEmpty()
            if (loading) (status.contains("Loading") || status.contains("加载中")) && Regex("\\d+%").containsMatchIn(status)
            else status.contains("Loaded") || status.contains("已加载")
        }
        return true
    }

    private fun selectOverviewTab(label: Int) {
        ensureOverviewOpen()
        clickNode(rowForTab(label))
        waitFor("overview_tab_not_selected") { !overviewOpen() && browserVisible() }
    }

    private fun closeOverviewTab(label: Int) {
        ensureOverviewOpen()
        val closeId = resourceName("embedded_overview_close")
        val row = rowForTab(label)
        fun closeIn(node: AccessibilityNodeInfo): AccessibilityNodeInfo? {
            if (node.viewIdResourceName == closeId) return node
            return (0 until node.childCount).firstNotNullOfOrNull { index -> node.getChild(index)?.let(::closeIn) }
        }
        val close = requireNotNull(closeIn(row)) { "overview_close_control_missing_$label" }
        clickNode(close)
    }

    private fun awaitQuietRequests(stage: EmbeddedFixture.Stage, quietMs: Long, timeoutMs: Long): Int {
        var count = stage.requests.get()
        var unchangedSince = SystemClock.elapsedRealtime()
        waitFor("fixture_request_stream_not_quiet", timeoutMs) {
            val now = stage.requests.get()
            if (now != count) { count = now; unchangedSince = SystemClock.elapsedRealtime() }
            SystemClock.elapsedRealtime() - unchangedSince >= quietMs
        }
        return count
    }

    private fun ownerLive(active: Event) = processes().any { it.pid == active.pid } && File("/proc/${active.pid}").exists() &&
        !EmbeddedBrowserHost.isIdle(ctx) && events.none { it.phase == "closing" && it.token == active.token }

    private fun observeUnpresented(windowsBefore: Int): Long = observe(750) {
        check(managerVisible() && noWebTask() && browserWindows.get() == windowsBefore && !browserInTasks()) {
            "preload_started_rendering_service_or_opened_window"
        }
    }

    private fun setNotificationAccess(enabled: Boolean) {
        if (nm.areNotificationsEnabled() == enabled) return
        // This runner uses the owned API 28 AVD, where the actual Settings switch is the app-wide permission.
        val intent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, ctx.packageName)
            .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        val settings = requireNotNull(intent.resolveActivity(ctx.packageManager)).packageName
        ctx.startActivity(intent)
        var toggle: AccessibilityNodeInfo? = null
        waitFor("notification_settings_switch_missing", 12_000) {
            toggle = automation.rootInActiveWindow?.takeIf { it.packageName?.toString() == settings }
                ?.findAccessibilityNodeInfosByViewId("$settings:id/switch_widget").orEmpty()
                .singleOrNull { it.isVisibleToUser && it.isCheckable && it.isEnabled && it.isChecked != enabled }
            toggle != null
        }
        clickNode(requireNotNull(toggle))
        waitFor("notification_settings_not_applied", 12_000) { nm.areNotificationsEnabled() == enabled }
    }

    private fun withoutNotifications(run: () -> JSONObject): JSONObject {
        val originallyEnabled = nm.areNotificationsEnabled()
        val result = try {
            setNotificationAccess(false)
            bringManager()
            run()
        } finally {
            setNotificationAccess(originallyEnabled)
        }
        bringManager()
        return result
    }

    private fun loseAndRestoreNotificationPermission(active: Event, stage: EmbeddedFixture.Stage): JSONObject {
        check(atHome() && noWebTask() && nm.areNotificationsEnabled())
        try {
            setNotificationAccess(false)
            waitFor("permission_loss_left_rendering_service", 12_000) {
                check(ownerLive(active) && stage.count("document") == 1) { "permission_loss_revoked_page" }
                noWebTask()
            }
            val lost = System.nanoTime()
            home()
            val deniedQuiet = observe(1_500) {
                check(atHome() && ownerLive(active) && noWebTask() && stage.count("document") == 1)
            }
            setNotificationAccess(true)
            val enabled = System.nanoTime()
            home()
            val unpresentedQuiet = observe(1_500) {
                check(atHome() && ownerLive(active) && noWebTask() && stage.count("document") == 1)
            }
            val returnAt = System.nanoTime()
            ctx.startActivity(managerIntent())
            waitFor("permission_restore_did_not_reattach_page") { browserVisible() }
            val shown = System.nanoTime()
            val silentCheckAt = checkSilentRendering()
            val pid = livePid(active)
            check(ownerLive(active) && stage.count("document") == 1)
            val home = home()
            check(noWebTask())
            return JSONObject().put("lost", lost).put("enabled", enabled).put("return", returnAt).put("shown", shown)
                .put("silentCheckAt", silentCheckAt).put("home", home).put("deniedQuietMs", deniedQuiet)
                .put("unpresentedQuietMs", unpresentedQuiet).put("pid", pid).put("documents", stage.count("document"))
        } finally {
            setNotificationAccess(true)
        }
    }

    private fun shellOutput(command: String): String =
        ParcelFileDescriptor.AutoCloseInputStream(automation.executeShellCommand(command)).use {
            String(it.readBytes(), Charsets.UTF_8)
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
        fun quiet() = stage.requests.get() == 0 && events.none { it.phase == "ready" } && noWebTask()
        val quietMs = observe(12_000) { check(quiet() && atHome()) { "cancelled_start_ran" } }
        check(EmbeddedBrowserHost.isIdle(ctx)) { "cancelled_binding_survived" }
        bringManager()
        val returnQuiet = observe(2500) { check(quiet() && !browserInTasks()) { "late_callback_resurrected_preload" } }
        return JSONObject().put("start", start).put("home", home).put("requests", stage.requests.get())
            .put("registered", registered).put("ready", events.count { it.phase == "ready" }).put("quietMs", quietMs).put("returnQuietMs", returnQuiet)
            .put("fixtureEvidence", fixtureEvidence(Process.myPid(), listOf(stage), "instrumentation"))
            .put("noWebTask", true).put("disconnect", disconnectPreload(site))
    }

    private fun disconnectPreload(site: Server): JSONObject {
        val probe = EmbeddedFixture.Wire()
        val stage = origin.begin(java.net.URI(site.url).path, wire = probe)
        val challenge = probe.gates.getValue("hidden")
        events.clear()
        val windowsBefore = browserWindows.get()
        main { manager.preload(site) }
        val active = ready(site)
        waitFor("disconnect_preload_had_no_pending_challenge") { challenge.requestedAt.get() > 0 }
        val preShowQuiet = observeUnpresented(windowsBefore)
        val requests = stage.requests.get()
        clickText(main { manager.t("管理 ", "Manage ") + site.name })
        val stop = System.nanoTime()
        clickText(main { manager.t("断开连接", "Disconnect") })
        awaitClosing(active)
        challenge.release()
        stopped(active)
        val gone = System.nanoTime()
        waitFor("disconnected_server_still_selected") { main { manager.servers[site.id]?.selected == false } }
        val quiet = observe(2_500) {
            check(managerVisible() && !browserInTasks() && noWebTask() && EmbeddedBrowserHost.isIdle(ctx) &&
                stage.requests.get() == requests && stage.count("report") == 0) { "disconnected_preload_ran_again" }
        }
        return JSONObject().put("priorRequest", challenge.requestedAt.get()).put("stop", stop).put("lateRelease", challenge.releasedAt.get())
            .put("gone", gone).put("preShowQuietMs", preShowQuiet).put("quietMs", quiet).put("pid", active.pid)
            .put("documents", stage.count("document")).put("lateReports", stage.count("report"))
            .put("lateRequests", stage.requests.get() - requests)
    }

    private fun outage(site: Server, relay: EmbeddedProxyFixture): JSONObject {
        val stage = origin.begin(java.net.URI(site.url).path, wire = EmbeddedFixture.Wire())
        events.clear(); relay.unavailable.set(true)
        val before = relay.unavailableAttempts.get()
        val windowsBefore = browserWindows.get()
        try {
            main { manager.preload(site) }
            val active = ready(site)
            waitFor("proxy_received_no_preload") {
                check(managerVisible() && noWebTask() && stage.requests.get() == 0)
                relay.unavailableAttempts.get() > before
            }
            val proxyAttempt = System.nanoTime()
            val preShowQuiet = observeUnpresented(windowsBefore)
            val home = home()
            val quietMs = observe(15_000) {
                check(atHome() && ownerLive(active) && noWebTask() && browserWindows.get() == windowsBefore &&
                    !browserInTasks() && stage.requests.get() == 0 && relay.fault.get() == null) { "preload_outage_leaked_to_origin" }
            }
            bringManager(); main { manager.cancelPreload(site) }
            stopped(active)
            check(stage.requests.get() == 0) { "preload_outage_leaked_on_manager_return" }
            return JSONObject().put("home", home).put("pid", active.pid).put("denials", relay.unavailableAttempts.get() - before)
                .put("originRequests", stage.requests.get()).put("quietMs", quietMs)
                .put("preShowQuietMs", preShowQuiet).put("proxyAttempt", proxyAttempt).put("noWebTask", true)
                .put("fixtureEvidence", fixtureEvidence(active.pid, listOf(stage)))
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
    private fun awaitClosing(active: Event) = waitFor("wire_owner_did_not_accept_revoke") {
        events.any { it.phase == "closing" && it.pid == active.pid && it.profile == active.profile && it.token == active.token }
    }
    private fun stopped(active: Event, killed: Boolean = false) {
        waitFor("runtime_or_foreground_service_survived") {
            processes().none { it.pid == active.pid } && !File("/proc/${active.pid}").exists() && noWebTask() &&
                EmbeddedBrowserHost.isIdle(ctx)
        }
        if (!killed) waitFor("no_shutdown_for_wire_pid", 5000) {
            events.any { it.phase == "shutdown" && it.pid == active.pid && it.profile == active.profile && it.token == active.token } ||
                EmbeddedBrowserHost.readShutdownReceipt(ctx)?.let { it.status == "shutdown" && it.pid == active.pid &&
                    it.profile == active.profile && it.nonce == active.token } == true
        }
        check(events.none { it.phase == "shutdown-timeout" && it.pid == active.pid }) { "forced_wire_shutdown" }
    }
    private fun processes() = am.runningAppProcesses.orEmpty().filter { process ->
        process.uid == Process.myUid() && (0 until EmbeddedBrowserSlots.COUNT).any { slot ->
            process.processName == EmbeddedBrowserSlots.processName(ctx, slot)
        }
    }
    private fun livePid(event: Event) = processes().single { it.pid == event.pid }.pid
    private fun notification() = nm.activeNotifications.filter {
        it.packageName == ctx.packageName && it.notification.flags and Notification.FLAG_FOREGROUND_SERVICE != 0
    }.also { check(it.size <= 1) { "duplicate_foreground_notification" } }.singleOrNull()
    @Suppress("DEPRECATION")
    private fun noWebTask() = notification() == null && am.getRunningServices(50).none {
        it.foreground && it.service.packageName == ctx.packageName
    }
    private fun checkSilentRendering(): Long {
        check(browserVisible() && noWebTask()) { "unexpected_foreground_service_or_notification" }
        return System.nanoTime()
    }
    // A real touch counts only after the selected document has received its own challenge.
    private fun confirmShown(stage: EmbeddedFixture.Stage, expectedWindow: () -> Boolean): Pair<Long, JSONObject> {
        val gate = requireNotNull(stage.wire).gates.getValue("shown")
        check(expectedWindow())
        check(stage.count("document") == 1)
        gate.release()
        var firstTap = 0L
        var nextTap = 0L
        waitFor("restored_document_did_not_accept_real_touch", 15_000) {
            check(expectedWindow())
            check(stage.count("document") == 1)
            val now = SystemClock.uptimeMillis()
            if (gate.reportedAt.get() == 0L && now >= nextTap) {
                if (firstTap == 0L) firstTap = System.nanoTime()
                tapDocument()
                nextTap = now + 500
            }
            gate.reportedAt.get() > 0L
        }
        val report = readReport(stage, "shown", expectedWindow)
        check(firstTap > 0L && gate.reportedAt.get() > firstTap && report.getBoolean("trustedTap"))
        return firstTap to report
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
    private fun globalPolicy() = request(cmd("policy.get", "scope" to "global")).getJSONObject("data")
    private fun setGlobalPolicy(patch: JSONObject, enablePreload: Boolean = false) {
        val result = request(cmd("policy.set", "scope" to "global", "expectedRevision" to globalPolicy().getLong("revision"),
            "patch" to patch)).getJSONObject("data").getJSONObject("settings")
        for (key in patch.keys()) check(result.getJSONObject(key).get("value") == patch.get(key))
        main { manager.policyChanged(enablePreload) }
    }
    private fun setBackground(mode: WebBackgroundMode) {
        setGlobalPolicy(JSONObject().put("backgroundWebRendering", mode.name.lowercase()))
        waitFor("manager_did_not_apply_web_background_mode") { main { manager.webBackgroundMode == mode } }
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
        // This suite exercises the accessible native fallback controls without depending
        // on a particular system WebView. The shared entry has its own API 28 smoke step.
        main { manager.useNativeHome() }
    }
    private fun managerIntent() = Intent.makeMainActivity(ComponentName(ctx, MainActivity::class.java))
        .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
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
    private fun managerVisible() = automation.rootInActiveWindow?.packageName?.toString() == ctx.packageName &&
        main { manager.canRequestWeb && manager.hasWindowFocus() }
    private fun browserClass(name: CharSequence?) = (0 until EmbeddedBrowserSlots.COUNT).any {
        name?.toString() == EmbeddedBrowserSlots.activity(it).name
    }
    private fun browserInTasks() = am.appTasks.any { browserClass(it.taskInfo?.topActivity?.className) }
    private fun browserVisible() = automation.rootInActiveWindow?.packageName?.toString() == ctx.packageName &&
        browserInTasks() && main { !manager.hasWindowFocus() }
    // Gecko's virtual page contents need not be searchable through UiAutomation on API 28.
    // Each link fills one half of the viewport. Require the matching origin request before advancing.
    private fun tapIndexLink(index: EmbeddedFixture.Stage, stage: EmbeddedFixture.Stage, number: Int, xFraction: Float) {
        // Wait for the foreground page to paint. A second tap can restart a deliberately held load.
        waitFor("tab_index_not_painted", 15_000) {
            browserVisible() && !overviewOpen() && index.count("painted") == number
        }
        // A preloaded index can finish painting before the Android window transition ends.
        // Wait for the native controls and a quiet UI before the single navigation tap.
        waitFor("tab_window_not_visible", 12_000) {
            browserVisible() && !overviewOpen() && visibleNodes("embedded_new_tab").singleOrNull()?.isEnabled == true
        }
        automation.waitForIdle(500, 10_000)
        check(browserVisible() && !overviewOpen() && stage.count("document") == 0)
        tapDocument(xFraction)
        waitFor("tab_link_did_not_navigate", 15_000) {
            check(browserVisible() && !overviewOpen())
            stage.firstDocumentAt.get() > 0L
        }
        check(stage.count("document") == 1 && stage.boundRequests.get() > 0)
        // A user-selected NF document must be a new tab, not an in-place navigation.
        // Explicitly retire only the index, then check the renumbered document's progress.
        ensureOverviewOpen()
        waitFor("index_was_replaced_not_retained") { overviewRows().size == number + 1 }
        closeOverviewTab(number)
        waitFor("index_close_removed_document") { overviewRows().size == number }
    }

    private fun tapDocument(xFraction: Float = 0.5f) {
        val root = requireNotNull(automation.rootInActiveWindow); check(root.packageName == ctx.packageName)
        val area = Rect().also(root::getBoundsInScreen); check(!area.isEmpty)
        // Both fixtures fill the viewport below the native chrome.
        val x = area.left + area.width() * xFraction; val y = area.top + area.height() * 0.70f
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
        val originalFlags = automation.serviceInfo.flags
        val viewFlags = originalFlags or AccessibilityServiceInfo.FLAG_REPORT_VIEW_IDS or
            AccessibilityServiceInfo.FLAG_INCLUDE_NOT_IMPORTANT_VIEWS
        ctx.registerReceiver(receiver, IntentFilter(ctx.packageName + ".embedded.STATE"), permission, Handler(Looper.getMainLooper()))
        automation.setOnAccessibilityEventListener { event ->
            if (event.eventType == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED && event.packageName == ctx.packageName &&
                browserClass(event.className)) browserWindows.incrementAndGet()
        }
        fun scenario(name: String, run: () -> JSONObject) = execute(name) {
            val mode = main { manager.webBackgroundMode }
            run().put("lifecycleVersion", 2).put("backgroundMode", mode.name.lowercase())
        }
        try {
            automation.serviceInfo = automation.serviceInfo.apply { flags = viewFlags }
            newManager()
            val defaults = globalPolicy().getJSONObject("settings")
            check(defaults.getJSONObject("backgroundWebRendering").getString("value") == "off" &&
                !defaults.getJSONObject("preloadWebPage").getBoolean("value") && main { manager.webBackgroundMode == WebBackgroundMode.OFF })
            a = add("Wire A", "/nf-a/"); b = add("Wire B", "/nf-b/")
            select(a)
            scenario("home_resume") {
                check(nm.areNotificationsEnabled()) { "fresh_emulator_notifications_disabled" }
                positive(a, "home_resume", null)
            }
            scenario("pending_open_home") { withoutNotifications { positive(a, "pending_open_home", null) } }
            for (mode in listOf("http", "socks5")) {
                EmbeddedProxyFixture(mode, origin.port).use { relay ->
                    val prefix = if (mode == "http") "preload_http" else "preload_socks"
                    configure(relay.config)
                    val site = select(if (mode == "http") a else b)
                    scenario(prefix) {
                        if (mode == "http") withoutNotifications { positive(site, prefix, relay) } else positive(site, prefix, relay)
                    }
                    scenario("${prefix}_outage") { outage(site, relay) }
                }
            }
            configure(HostProxy.input("direct")); select(a)
            setBackground(WebBackgroundMode.ALL)
            twoLiveServers()
            scenario("multi_tab_close") { multiTabClose(a) }
            scenario("multi_tab_revoke") { multiTabRevoke(a) }
            for (name in listOf("background_close", "lock_revoke", "process_loss", "pending_cancel", "background_clear")) {
                val mode = if (name == "background_close" || name == "pending_cancel") WebBackgroundMode.CURRENT else WebBackgroundMode.OFF
                if (main { manager.webBackgroundMode } != mode) setBackground(mode)
                scenario(name) { revoked(name, a) }
            }
            scenario("pending_manager_cancel") { immediateCancellation(a) }
        } finally {
            try {
                if (!power.isInteractive || keyguard.isKeyguardLocked) unlock()
                if (::manager.isInitialized) main { if (!manager.isDestroyed) manager.finishAndRemoveTask() }
                EmbeddedBrowserHost.requestClose(ctx)
            } finally {
                automation.setOnAccessibilityEventListener(null)
                ctx.unregisterReceiver(receiver)
                automation.serviceInfo = automation.serviceInfo.apply { flags = originalFlags }
            }
        }
    }
}
