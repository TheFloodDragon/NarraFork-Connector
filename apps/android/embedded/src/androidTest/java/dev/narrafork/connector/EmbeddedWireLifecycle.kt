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
import android.view.accessibility.AccessibilityNodeInfo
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
        val firstLoaded: Long,
        val secondLoaded: Long,
        val firstReturned: Long,
        val secondReturned: Long,
        val returnedAgain: Long,
    )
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
            it.taskInfo?.topActivity?.className == EmbeddedBrowserActivity::class.java.name }))) { "preload_presented_or_reloaded" }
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
            .put("fixtureEvidence", fixtureEvidence(hiddenPid, listOf(stage)))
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
            .put("fixtureEvidence", fixtureEvidence(active.pid, listOf(stage)))
    }

    private fun multiTabClose(site: Server): JSONObject {
        val pair = openTabPair(site)
        val beforeCloseA = pair.first.requests.get()
        val beforeCloseB = pair.second.requests.get()
        closeOverviewTab("Tab 2")
        ensureOverviewOpen()
        waitFor("close_b_left_wrong_tab_set") {
            overviewRows().size == 1 && containsText(overviewRows().single(), "Tab 1")
        }
        selectOverviewTab("Tab 1")
        check(ownerLive(pair.active) && processes().count { it.pid == pair.active.pid } == 1) { "close_b_closed_shared_owner" }
        val nonFinalReceipt = listOf("embedded-engine-shutdown.json", "embedded-engine-shutdown.json.bak", "embedded-engine-shutdown.json.new")
            .any { File(ctx.noBackupFilesDir, it).exists() }
        val nonFinalShutdown = events.any { it.phase == "shutdown" && it.pid == pair.active.pid && it.token == pair.active.token }
        check(!nonFinalReceipt && !nonFinalShutdown) { "non_final_tab_close_wrote_shutdown_evidence" }

        val bSettled = awaitQuietRequests(pair.second, quietMs = 1200, timeoutMs = 8000)
        val aAfterClose = pair.first.requests.get()
        val closeAt = System.nanoTime()
        val quiet = observe(2500) {
            check(pair.second.requests.get() == bSettled && pair.first.requests.get() > aAfterClose && ownerLive(pair.active)) {
                "closing_b_stopped_a_or_left_b_traffic"
            }
        }
        val finalClose = System.nanoTime().also { closeOverviewTab("Tab 1") }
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
        val beforeDeniedA = pair.first.requests.get()
        val beforeDeniedB = pair.second.requests.get()
        val serviceInfo = ctx.packageManager.getServiceInfo(ComponentName(ctx, WebTaskService::class.java), 0)
        check(!serviceInfo.exported && serviceInfo.processName.endsWith(":embeddedbrowser")) { "service_export_boundary_missing" }
        val serviceDenial = shellOutput("am start-foreground-service -n ${ctx.packageName}/dev.narrafork.connector.WebTaskService")
        val controlDenial = shellOutput("am broadcast -a ${ctx.packageName}.embedded.CLOSE -n " +
            "${ctx.packageName}/dev.narrafork.connector.EmbeddedBrowserControlReceiver --es profile ${pair.active.profile} " +
            "--es nonce ${pair.active.token}")
        val denialText = (serviceDenial + " " + controlDenial).lowercase()
        val denied = listOf("permission denial", "permission denied", "not exported", "securityexception")
            .any(denialText::contains) || (!serviceInfo.exported && serviceDenial.lowercase().contains("error:"))
        check(denied) { "external_service_start_was_not_denied" }
        waitFor("service_permission_denial_disrupted_tabs", 10_000) {
            ownerLive(pair.active) && pair.first.requests.get() > beforeDeniedA && pair.second.requests.get() > beforeDeniedB
        }
        val afterDeniedA = pair.first.requests.get()
        val afterDeniedB = pair.second.requests.get()
        val deniedAt = System.nanoTime()
        val home = home()
        val beforeStopA = pair.first.requests.get()
        val beforeStopB = pair.second.requests.get()
        val stop = System.nanoTime()
        stopFromNotification()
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
        main { manager.open(site) }
        val active = ready(site)
        waitFor("tab_workspace_root_missing") { browserVisible() && root.count("document") >= 1 }
        clickText("Tab A")
        val firstWire = requireNotNull(first.wire)
        val firstGate = firstWire.gates.getValue("hidden")
        waitFor("first_gecko_tab_document_missing") { first.count("document") == 1 }
        val firstLoadingProgress = waitForTabProgress("Tab 1", loading = true)
        selectOverviewTab("Tab 1")
        val firstLoaded = first.firstDocumentAt.get()
        firstWire.document.countDown()
        waitFor("first_gecko_tab_challenge_missing") { firstGate.requestedAt.get() > 0 }
        firstGate.release()
        val firstReport = readReport(first, "hidden", ::browserVisible)
        val firstMemory = firstReport.getString("memory")
        val firstShownGate = firstWire.gates.getValue("shown")
        waitFor("first_tab_return_challenge_missing") { firstShownGate.requestedAt.get() > 0 }
        val firstLoadedProgress = waitForTabProgress("Tab 1", loading = false)
        selectOverviewTab("Tab 1")

        val rootDocumentsBeforeNewTab = root.count("document")
        clickResource("embedded_new_tab")
        waitFor("new_tab_did_not_open_same_server_root") {
            browserVisible() && root.count("document") == rootDocumentsBeforeNewTab + 1
        }
        clickText("Tab B")
        val secondWire = requireNotNull(second.wire)
        val secondGate = secondWire.gates.getValue("hidden")
        waitFor("second_gecko_tab_document_missing") { second.count("document") == 1 }
        val secondLoadingProgress = waitForTabProgress("Tab 2", loading = true)
        selectOverviewTab("Tab 2")
        val secondLoaded = second.firstDocumentAt.get()
        secondWire.document.countDown()
        waitFor("second_gecko_tab_challenge_missing") { secondGate.requestedAt.get() > 0 }
        secondGate.release()
        val secondReport = readReport(second, "hidden", ::browserVisible)
        val secondMemory = secondReport.getString("memory")
        val secondShownGate = secondWire.gates.getValue("shown")
        waitFor("second_tab_return_challenge_missing") { secondShownGate.requestedAt.get() > 0 }
        val secondLoadedProgress = waitForTabProgress("Tab 2", loading = false)
        selectOverviewTab("Tab 2")

        selectOverviewTab("Tab 1")
        val firstReturned = System.nanoTime()
        tapDocument()
        val firstReturnReport = readReport(first, "shown", ::browserVisible)
        selectOverviewTab("Tab 2")
        val secondReturned = System.nanoTime()
        tapDocument()
        val secondReturnReport = readReport(second, "shown", ::browserVisible)
        selectOverviewTab("Tab 1")
        val returnedAgain = System.nanoTime()
        waitFor("both_live_tabs_did_not_keep_requesting") { first.count("pulse") > 0 && second.count("pulse") > 0 }

        check(firstMemory != secondMemory && firstReturnReport.getString("memory") == firstMemory &&
            secondReturnReport.getString("memory") == secondMemory && !firstReport.getBoolean("trustedTap") &&
            !secondReport.getBoolean("trustedTap") && firstReturnReport.getBoolean("trustedTap") &&
            secondReturnReport.getBoolean("trustedTap") && firstReturnReport.getString("visibility") == "visible" &&
            secondReturnReport.getString("visibility") == "visible" && root.count("document") == 2 &&
            first.count("document") == 1 && second.count("document") == 1 &&
            first.count("script") == 1 && second.count("script") == 1 &&
            first.count("subresource") == 1 && second.count("subresource") == 1 &&
            first.count("challenge") == 2 && second.count("challenge") == 2 &&
            first.count("report") == 2 && second.count("report") == 2 &&
            first.count("blocked") == 0 && second.count("blocked") == 0 && ownerLive(active)) {
            "tab_switch_reloaded_or_crossed_profile_mount"
        }
        return TabPair(active, fixtures, root, first, second, firstMemory, secondMemory, firstLoadingProgress,
            firstLoadedProgress, secondLoadingProgress, secondLoadedProgress, start, firstLoaded, secondLoaded,
            firstReturned, secondReturned, returnedAgain)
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
        val id = ctx.resources.getIdentifier(name, "id", "dev.narrafork.connector")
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
        val root = requireNotNull(automation.rootInActiveWindow)
        val node = root.findAccessibilityNodeInfosByText(text).orEmpty().firstOrNull {
            it.isVisibleToUser && (it.text?.toString() == text || it.contentDescription?.toString() == text)
        } ?: error("missing_accessible_text_$text")
        clickNode(node)
    }

    private fun clickNode(node: AccessibilityNodeInfo) {
        var target: AccessibilityNodeInfo? = node
        while (target != null && !target.isClickable) target = target.parent
        check(target?.performAction(AccessibilityNodeInfo.ACTION_CLICK) == true) { "accessibility_click_failed" }
    }

    private fun containsText(node: AccessibilityNodeInfo, text: String): Boolean {
        if (node.text?.toString()?.contains(text) == true || node.contentDescription?.toString()?.contains(text) == true) return true
        return (0 until node.childCount).any { index -> node.getChild(index)?.let { containsText(it, text) } == true }
    }

    private fun overviewRows(): List<AccessibilityNodeInfo> = visibleNodes("embedded_overview_item")
    private fun overviewOpen() = visibleNodes("embedded_overview_panel").isNotEmpty()

    private fun ensureOverviewOpen() {
        if (!overviewOpen()) clickResource("embedded_overview")
        waitFor("tabs_overview_not_visible") { overviewOpen() && visibleNodes("embedded_overview_list").isNotEmpty() }
    }

    private fun rowForTab(label: String): AccessibilityNodeInfo {
        val matches = overviewRows().filter { containsText(it, label) }
        check(matches.size == 1) { "overview_tab_row_not_unique_$label" }
        return matches.single()
    }

    private fun waitForTabProgress(label: String, loading: Boolean): Boolean {
        ensureOverviewOpen()
        waitFor("overview_progress_missing_$label") {
            val status = rowForTab(label).contentDescription?.toString().orEmpty()
            if (loading) (status.contains("Loading") || status.contains("加载中")) && Regex("\\d+%").containsMatchIn(status)
            else status.contains("Loaded") || status.contains("已加载")
        }
        return true
    }

    private fun selectOverviewTab(label: String) {
        ensureOverviewOpen()
        clickNode(rowForTab(label))
        waitFor("overview_tab_not_selected") { !overviewOpen() && browserVisible() }
    }

    private fun closeOverviewTab(label: String) {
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
        !EmbeddedBrowserHost.isIdle(ctx) && notification() != null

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
        fun quiet() = stage.requests.get() == 0 && events.none { it.phase == "ready" }
        // A provisional foreground notice is permitted during handshake but is not a page grant.
        val quietMs = observe(12_000) { check(quiet() && atHome()) { "cancelled_start_ran" } }
        check(notification() == null && EmbeddedBrowserHost.isIdle(ctx)) { "cancelled_service_did_not_exit" }
        bringManager()
        val returnQuiet = observe(2500) { check(quiet() && !browserVisible()) { "late_callback_resurrected_preload" } }
        return JSONObject().put("start", start).put("home", home).put("requests", stage.requests.get())
            .put("registered", registered).put("ready", events.count { it.phase == "ready" }).put("quietMs", quietMs).put("returnQuietMs", returnQuiet)
            .put("fixtureEvidence", fixtureEvidence(Process.myPid(), listOf(stage), "instrumentation"))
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
        am.appTasks.any { it.taskInfo?.topActivity?.className == EmbeddedBrowserActivity::class.java.name } && main { !manager.hasWindowFocus() }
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
            execute("multi_tab_close") { multiTabClose(a) }
            execute("multi_tab_revoke") { multiTabRevoke(a) }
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
