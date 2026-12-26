package dev.narrafork.connector

import android.app.Activity
import android.app.ActivityManager
import android.app.Instrumentation
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import java.io.File
import java.nio.file.Files
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.TimeUnit
import org.json.JSONObject

/**
 * Real installed-app tests on API 28. The test/manager process serves synthetic documents while each
 * Gecko runtime lives in an independently started embeddedbrowser slot process. No GeckoSession, evaluateJS,
 * injected script, or native page bridge is present in this test APK. Every required case is fatal
 * on failure; the final marker is emitted only after all cases and cleanup have passed.
 */
class EmbeddedSmokeInstrumentation : Instrumentation() {
    private var arguments = Bundle()
    private var currentStep = "runner.start"
    private var passed = 0
    private var failed: Failure? = null
    private var handle = 0L
    private var directory: File? = null
    private var fixture: EmbeddedFixture? = null
    private val proxies = mutableListOf<EmbeddedProxyFixture>()
    private val profiles = linkedSetOf<String>()
    private val pids = linkedSetOf<Int>()
    private val completed = linkedSetOf<String>()
    private val wireResults = linkedMapOf<String, JSONObject>()
    private val events = ArrayBlockingQueue<EngineState>(128)
    private var receiverRegistered = false
    private var browserPid: Int? = null
    private var currentLaunch: EmbeddedLaunch? = null
    @Volatile private var allowedPreferenceNames: Set<String> = emptySet()
    private val startupStates = ArrayList<EngineState>()
    private var selectedId: String? = null
    private var javascriptFailure: String? = null
    private var blockedObservations = 0
    private var liveBlockedObservations = 0
    private var restrictedDomainObservations = 0
    private var loadErrors = 0
    private var shutdownBroadcasts = 0
    private var shutdownReceipts = 0
    @Volatile private var receiverOverflow = false
    private val receiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action != targetContext.packageName + ".embedded.STATE") return
            val state = runCatching {
                val phase = intent.getStringExtra("phase").orEmpty()
                val reason = intent.getStringExtra("reason")
                val keys = intent.getStringArrayListExtra("prefKeys").orEmpty()
                val safeKeys = if (keys.size <= 96) keys.filter { key ->
                    key.length in 1..120 && key in allowedPreferenceNames &&
                        key.matches(Regex("[A-Za-z0-9_.-]+"))
                }.distinct().sorted() else emptyList()
                EngineState(intent.getStringExtra("profile").orEmpty(), intent.getIntExtra("pid", -1),
                    phase.takeIf { it in ENGINE_PHASES } ?: "unknown",
                    intent.getBooleanExtra("prefsReady", false), intent.getBooleanExtra("guardReady", false),
                    intent.getBooleanExtra("guardEnabled", false),
                    if (reason == null) "none" else reason.takeIf { it in ENGINE_REASONS } ?: "unknown",
                    safeKeys)
            }.getOrNull() ?: return
            if (!events.offer(state)) receiverOverflow = true
        }
    }

    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        this.arguments = arguments?.let(::Bundle) ?: Bundle()
        start()
    }

    override fun onStart() {
        super.onStart()
        try { exercise() } catch (error: Throwable) { failure(error) }
        finally {
            cleanup("cleanup.browser_shutdown") { closeBrowser() }
            cleanup("cleanup.test_profiles") {
                profiles.forEach { clearProfile(it, requireExisting = false) }
            }
            cleanup("cleanup.core") { closeCore() }
            cleanup("cleanup.sockets") {
                proxies.forEach { it.close() }
                fixture?.close()
            }
            cleanup("cleanup.receiver") {
                if (receiverRegistered) { targetContext.unregisterReceiver(receiver); receiverRegistered = false }
            }
            cleanup("cleanup.private_core_directory") {
                directory?.let {
                    requireSmoke(it.canonicalFile.parentFile == targetContext.cacheDir.canonicalFile &&
                        it.name.startsWith(TEMP_PREFIX), "unsafe_temporary_directory")
                    requireSmoke(it.deleteRecursively() && !it.exists(), "temporary_cleanup_failed")
                }
            }
        }
        val problem = failed
        val result = Bundle().apply {
            putInt("nf_passed_steps", passed)
            putInt("nf_api", Build.VERSION.SDK_INT)
            putInt("nf_cold_processes", pids.size)
            putInt("nf_shutdown_broadcasts", shutdownBroadcasts)
            putInt("nf_shutdown_receipts", shutdownReceipts)
            putInt("nf_http_absolute_requests", proxies.filter { it.mode == "http" }.sumOf { it.absoluteRequests.get() })
            putInt("nf_socks_connections", proxies.filter { it.mode == "socks5" }.sumOf { it.connections.get() })
            putInt("nf_socks_domain_connections", proxies.filter { it.mode == "socks5" }.sumOf { it.socksDomains.get() })
            proxies.forEach { proxy ->
                proxy.diagnosticCounts().forEach { (key, count) -> putInt("nf_proxy_${proxy.mode}_$key", count) }
            }
            putInt("nf_proxy_failure_observations", blockedObservations)
            putInt("nf_proxy_live_failure_observations", liveBlockedObservations)
            putInt("nf_restricted_domain_observations", restrictedDomainObservations)
            putInt("nf_restricted_domain_proxy_requests", proxies.sumOf { it.restrictedRequests.get() })
            putInt("nf_proxy_load_errors", loadErrors)
            putInt("nf_proxy_observation_ms", FAILURE_OBSERVATION_MS.toInt())
            REQUIRED.forEach { putString("nf_case_$it", if (it in completed) "passed" else "not_passed") }
            wireResults.forEach { (name, evidence) -> putString("nf_wire_$name", evidence.toString()) }
            putString("nf_scope", "synthetic_loopback_documents_no_remote_accounts")
            putString("nf_tls_proxy", "not_tested_http_and_ws_only")
            if (problem == null) putString("stream", "\nNF_EMBEDDED_SMOKE_OK steps=$passed cases=${completed.size}\n")
            else {
                putString("nf_failed_step", problem.step)
                putString("nf_failure", failureCode(problem.error))
                putString("nf_javascript_error", problem.javascriptCode ?: "none")
                problem.states.lastOrNull()?.let {
                    putString("nf_engine_phase", it.phase)
                    putString("nf_engine_reason", it.reason)
                    putBoolean("nf_engine_guard_enabled", it.guardEnabled)
                    putString("nf_engine_pref_keys", it.prefKeys.joinToString(","))
                }
                problem.fixtureCounts.forEach { (key, count) -> putInt("nf_fixture_$key", count) }
                putString("stream", failureText(problem))
            }
        }
        finish(if (problem == null) Activity.RESULT_OK else Activity.RESULT_CANCELED, result)
    }

    private fun exercise() {
        step("environment.api28_fresh_target") {
            requireSmoke(Looper.myLooper() != Looper.getMainLooper(), "runner_on_main_thread")
            requireSmoke(Build.VERSION.SDK_INT == 28, "expected_api_28")
            requireSmoke(targetContext.packageName == "dev.narrafork.connector.debug", "wrong_target_package")
            requireSmoke(Build.SUPPORTED_ABIS.contains(arguments.getString("expectedAbi") ?: "x86_64"), "wrong_abi")
            for (name in listOf("connector", "embedded-profiles")) {
                val existing = File(targetContext.noBackupFilesDir, name)
                requireSmoke(!existing.exists() || existing.list()?.isEmpty() == true, "fresh_target_data_required")
            }
            requireSmoke(EmbeddedBrowserHost.isIdle(targetContext), "browser_not_initially_idle")
            managerHasNoRuntime()
            val filter = IntentFilter(targetContext.packageName + ".embedded.STATE")
            val permission = targetContext.packageName + ".permission.ENGINE_CONTROL"
            targetContext.registerReceiver(receiver, filter, permission, Handler(Looper.getMainLooper()))
            receiverRegistered = true
        }
        val server = step("fixture.start_in_manager") {
            EmbeddedFixture(context.assets.open("embedded-smoke.js").bufferedReader().use { it.readText() })
                .also { fixture = it }
        }
        step("core.real_jni_and_fresh_store") {
            System.loadLibrary("connector_app")
            System.loadLibrary("nf_connector_jni")
            requireSmoke(CoreBindings.initVerifier(targetContext.applicationContext), "verifier_init_failed")
            directory = Files.createTempDirectory(targetContext.cacheDir.toPath(), TEMP_PREFIX).toFile()
            openCore()
            requireSmoke(request("list").getJSONArray("data").length() == 0, "core_not_empty")
            requireSmoke(activeProxy() == HostProxy.input("direct"), "default_not_direct")
        }
        val a = add("Fixture A", server.origin + "/nf-a/")
        val b = add("Fixture B", server.origin + "/nf-b/")
        add("Nested neighbour", server.origin + "/nf-a/neighbour/")
        val domain = add("Proxy-resolved domain", "http://nf-embedded.invalid:${server.port}/nf-domain/")
        step("core.profile_ids_persist") {
            requireSmoke(a.profile != b.profile && profiles.all { it.matches(Regex("[0-9a-f]{32}")) }, "invalid_core_profiles")
            val before = rows().associate { it.id to it.profile }
            closeCore(); openCore()
            requireSmoke(rows().associate { it.id to it.profile } == before, "profile_ids_changed_after_reopen")
        }
        val direct = activeProxy()
        val http = EmbeddedProxyFixture("http", server.port).also { proxies.add(it) }
        val socks = EmbeddedProxyFixture("socks5", server.port).also { proxies.add(it) }

        runStorage("storage.a_write", a, "/nf-a/", null, "marker-a", "cache-a", "cache-a", 1,
            direct, boundaries = true)
        completed.addAll(listOf("render", "direct", "mount_filter"))
        step("network.direct_did_not_use_either_proxy") {
            requireSmoke(http.connections.get() == 0 && socks.connections.get() == 0, "direct_used_proxy")
        }
        runStorage("storage.a_cold_reopen", a, "/nf-a/", "marker-a", null, "cache-must-not-replace-a", "cache-a", 0, direct)
        runStorage("storage.b_initially_empty", b, "/nf-b/", null, "marker-b", "cache-b", "cache-b", 1, direct)
        runStorage("storage.a_after_b", a, "/nf-a/", "marker-a", null, "cache-must-not-replace-a", "cache-a", 0, direct)
        completed.addAll(listOf("storage_isolation", "cold_restart"))
        // Same URL, different real core profiles: an origin/path cache cannot masquerade as isolation.
        runStorage("cache.b_same_url_different_profile", b, "/nf-a/", "marker-b", null, "cache-b-shared", "cache-b-shared", 1,
            direct, overrideUrl = a.url)
        runStorage("cache.a_not_overwritten_by_b", a, "/nf-a/", "marker-a", null, "cache-must-not-replace-a", "cache-a", 0, direct)
        completed.add("http_cache_isolation")
        step("storage.clear_only_a") {
            requireSmoke(profileDirectory(b.profile).isDirectory, "b_profile_missing_before_clear")
            clearProfile(a.profile, requireExisting = true)
            requireSmoke(profileDirectory(b.profile).isDirectory, "clear_a_removed_b")
        }
        runStorage("storage.a_empty_after_clear", a, "/nf-a/", null, null, "cache-after-clear", "cache-after-clear", 1, direct)
        runStorage("storage.b_same_url_survives_clear_a", b, "/nf-a/", "marker-b", null, "cache-must-not-replace-b", "cache-b-shared", 0,
            direct, overrideUrl = a.url)
        lifecycleControls(a, b, direct)
        runStorage("storage.b_original_mount_survives_clear_a", b, "/nf-b/", "marker-b", null, "cache-must-not-replace-b", "cache-b", 0, direct)
        completed.add("targeted_clear")

        val httpConfig = step("network.http_save_close_reopen") { persistProxy(http.config) }
        runProxy("network.http_actual_document_fetch_ws", a, httpConfig, http)
        completed.add("http_proxy")
        step("network.http_stop_real_listener") { http.close() }
        runProxyFailure("network.http_stopped_no_direct_fallback", a, httpConfig)
        completed.add("http_fail_closed")
        val restoredDirect = step("network.direct_restore_after_http") { persistProxy(direct) }
        runNetwork("network.direct_after_http_failure", a, restoredDirect)

        val socksConfig = step("network.socks_save_close_reopen") { persistProxy(socks.config) }
        runProxy("network.socks_actual_document_fetch_ws", a, socksConfig, socks)
        completed.add("socks_proxy")
        val domainsBefore = socks.socksDomains.get()
        runProxy("network.socks_resolves_invalid_domain", domain, socksConfig, socks)
        step("network.socks_remote_dns_observed") {
            requireSmoke(socks.socksDomains.get() > domainsBefore, "socks_domain_not_sent_to_proxy")
        }
        completed.add("socks_dns")
        step("network.socks_stop_real_listener") { socks.close() }
        runProxyFailure("network.socks_stopped_no_direct_fallback", a, socksConfig)
        completed.add("socks_fail_closed")
        val finalDirect = step("network.direct_restore_after_socks") { persistProxy(direct) }
        runNetwork("network.direct_after_socks_failure", a, finalDirect)
        completed.add("direct_recovery")
        step("network.restricted_domains_blocked_for_both_proxies") {
            requireSmoke(restrictedDomainObservations == 2 && proxies.all { it.restrictedRequests.get() == 0 },
                "restricted_domain_filter_bypassed")
            completed.add("restricted_domains")
        }
        // The manager-owned suite listens to nonce-bound events itself. Keep the original 19 cold
        // processes and their real shutdown receipts independent of the intentional process-death test.
        targetContext.unregisterReceiver(receiver); receiverRegistered = false
        EmbeddedWireLifecycle(this, server, { profiles.add(it) }).run { name, run ->
            val evidence = step("wire.$name", run)
            check(name in WIRE_CASES && wireResults.put(name, evidence) == null)
            completed.add(name)
        }
        step("evidence.all_required_cases_ran") {
            requireSmoke(completed.containsAll(REQUIRED), "required_case_missing")
            requireSmoke(pids.size >= 19, "insufficient_cold_processes")
            requireSmoke(shutdownBroadcasts + shutdownReceipts == pids.size, "cold_process_shutdown_evidence_missing")
            managerHasNoRuntime()
            healthyFixture()
        }
    }

    private fun lifecycleControls(a: Server, b: Server, proxy: HostProxy) {
        val oldLaunch = step("lifecycle.open_a_before_targeted_controls") {
            val stage = requireNotNull(fixture).begin("/nf-a/", storage = true, writeMarker = "marker-active")
            launch(a, proxy)
            val page = report(stage)
            validatePage(stage, page)
            validateStorage(page.getJSONObject("storage").getJSONObject("before"), null)
            validateStorage(page.getJSONObject("storage").getJSONObject("after"), "marker-active")
            requireNotNull(currentLaunch)
        }
        step("lifecycle.clear_b_does_not_close_active_a") {
            requireSmoke(profileDirectory(b.profile).isDirectory, "b_missing_before_live_clear_attempt")
            val callback = ArrayBlockingQueue<Boolean>(1)
            onMain { EmbeddedBrowserHost.clear(targetContext, b.profile) { callback.offer(it) } }
            var result: Boolean? = null
            await(25_000, "other_profile_clear_callback_timeout") {
                requireSmoke(browserProcesses().any { it.pid == browserPid } &&
                    !EmbeddedBrowserHost.isIdle(targetContext), "clear_b_closed_active_a")
                result = callback.poll()
                result != null
            }
            requireSmoke(result == true && !profileDirectory(b.profile).exists(), "inactive_b_profile_not_cleared")
            requireSmoke(profileDirectory(a.profile).isDirectory, "clear_b_deleted_active_a")
        }
        completed.add("clear_other_live")
        step("lifecycle.close_old_a_generation") { closeBrowser() }
        // B was just cleared while A retained its runtime. Verify the empty profile and
        // seed it again so clearing A below still has to preserve B's persistent login.
        runStorage("lifecycle.b_empty_after_clear", b, "/nf-b/", null, "marker-b", "cache-b", "cache-b", 1, proxy)
        step("lifecycle.old_nonce_cannot_close_new_a_generation") {
            val stage = requireNotNull(fixture).begin("/nf-a/", storage = true)
            launch(a, proxy)
            val next = requireNotNull(currentLaunch)
            requireSmoke(next.nonce != oldLaunch.nonce, "launch_nonce_reused")
            val page = report(stage)
            validatePage(stage, page)
            validateStorage(page.getJSONObject("storage").getJSONObject("before"), "marker-active")
            validateStorage(page.getJSONObject("storage").getJSONObject("after"), "marker-active")
            val slot = requireNotNull(EmbeddedProfiles.slotFor(targetContext, next.server.profile, next.nonce))
            val stale = Intent(targetContext, EmbeddedBrowserSlots.receiver(slot))
                .setAction(targetContext.packageName + ".embedded.CLOSE")
                .putExtra("profile", oldLaunch.server.profile).putExtra("nonce", oldLaunch.nonce)
            onMain { targetContext.sendBroadcast(stale, targetContext.packageName + ".permission.ENGINE_CONTROL") }
            observe(5_000) {
                requireSmoke(browserProcesses().any { it.pid == browserPid } &&
                    !EmbeddedBrowserHost.isIdle(targetContext), "old_nonce_closed_new_browser")
                healthyFixture()
            }
        }
        completed.add("stale_close")
        step("lifecycle.clear_active_a_waits_for_graceful_exit") {
            val callback = ArrayBlockingQueue<Boolean>(1)
            onMain { EmbeddedBrowserHost.clear(targetContext, a.profile) { callback.offer(it) } }
            requireSmoke(callback.poll(60, TimeUnit.SECONDS) == true, "active_profile_clear_failed")
            requireSmoke(EmbeddedBrowserHost.isIdle(targetContext) && browserProcesses().isEmpty(),
                "active_clear_callback_preceded_process_exit")
            requireSmoke(!profileDirectory(a.profile).exists() &&
                !File(targetContext.cacheDir, "${a.profile}/cache2").exists(), "active_clear_left_profile_or_cache")
            closeBrowser() // Consumes the actual shutdown receipt and checks the old PID is gone.
            requireSmoke(profileDirectory(b.profile).isDirectory, "active_clear_a_removed_b")
        }
        runStorage("lifecycle.a_empty_after_active_clear", a, "/nf-a/", null, null,
            "cache-after-active-clear", "cache-after-active-clear", 1, proxy)
        completed.add("active_clear")
    }

    private fun runStorage(name: String, record: Server, mount: String, expectedBefore: String?, write: String?,
        servedCache: String, expectedCache: String, cacheHits: Int, proxy: HostProxy,
        boundaries: Boolean = false, overrideUrl: String? = null) {
        step(name) {
            val stage = requireNotNull(fixture).begin(mount, true, write, servedCache, boundaries)
            launch(record, proxy, overrideUrl)
            val report = report(stage)
            validatePage(stage, report)
            val storage = report.getJSONObject("storage")
            validateStorage(storage.getJSONObject("before"), expectedBefore)
            validateStorage(storage.getJSONObject("after"), write ?: expectedBefore)
            val cache = report.getJSONObject("cache")
            requireSmoke(cache.getString("first") == expectedCache && cache.getString("second") == expectedCache &&
                cache.getInt("firstStatus") == 200 && cache.getInt("secondStatus") == 200, "http_cache_value_mismatch")
            requireSmoke(stage.count("cache") == cacheHits, "http_cache_network_count_mismatch")
            if (boundaries) {
                requireSmoke(report.getInt("attacks") == 10, "mount_attack_not_executed")
                requireSmoke(stage.count("redirect") == 4, "allowed_redirect_source_not_reached")
                observe(1_500) { requireSmoke(stage.count("blocked") == 0, "cross_mount_request_reached_origin") }
            }
            closeBrowser()
            requireSmoke(profileDirectory(record.profile).isDirectory, "persistent_profile_directory_missing")
        }
    }

    private fun runNetwork(name: String, record: Server, proxy: HostProxy): EmbeddedFixture.Stage = step(name) {
        val stage = requireNotNull(fixture).begin(java.net.URI(record.url).path)
        launch(record, proxy)
        validatePage(stage, report(stage))
        closeBrowser()
        stage
    }

    private fun runProxy(name: String, record: Server, proxy: HostProxy, relay: EmbeddedProxyFixture) {
        val documentsBefore = relay.documentRequests.get()
        val absoluteBefore = relay.absoluteDocuments.get()
        val liveFailure = java.net.URI(record.url).host == "127.0.0.1"
        val stage = step(name) {
            val stage = requireNotNull(fixture).begin(java.net.URI(record.url).path,
                proxyFailureProbe = liveFailure, restrictedDomainProbe = liveFailure)
            launch(record, proxy)
            val page = report(stage)
            validatePage(stage, page)
            if (liveFailure) {
                requireSmoke(page.getInt("restrictedAttacks") == 4, "restricted_domain_requests_not_executed")
                requireSmoke(stage.count("blocked") == 0 && relay.restrictedRequests.get() == 0,
                    "restricted_domain_request_reached_proxy_or_origin")
                restrictedDomainObservations++
            }
            stage
        }
        step("$name.proxy_wire_evidence") {
            val counts = relay.counts(stage.sequence)
            requireSmoke(relay.documentRequests.get() > documentsBefore, "main_document_bypassed_proxy")
            requireSmoke(counts.scripts.get() >= 1 && counts.fetches.get() >= 1 && counts.websockets.get() >= 1 &&
                counts.reports.get() >= 1, "resource_fetch_ws_or_report_bypassed_proxy")
            if (proxy.mode == "http") {
                requireSmoke(relay.absoluteDocuments.get() > absoluteBefore && counts.absolute.get() >= 3,
                    "http_absolute_form_not_observed")
            } else {
                requireSmoke(relay.socksAddresses.get() + relay.socksDomains.get() > 0, "socks_handshake_not_observed")
            }
            healthyFixture()
        }
        if (liveFailure) step("$name.live_requests_fail_closed") { runLiveProxyFailure(stage, relay) }
        step("$name.close") { closeBrowser() }
    }

    private fun runLiveProxyFailure(stage: EmbeddedFixture.Stage, relay: EmbeddedProxyFixture) {
        val armed = stage.reports.poll(10, TimeUnit.SECONDS) ?: throw SmokeFailure("live_proxy_probe_not_armed")
        requireSmoke(armed.optString("phase") == "proxy-failure-armed" && armed.optInt("delayMs") == 5000,
            "invalid_live_proxy_probe")
        val before = stage.total()
        requireSmoke(stage.armedAtNanos.get() > 0, "live_proxy_arm_timestamp_missing")
        relay.close()
        requireSmoke(System.nanoTime() - stage.armedAtNanos.get() < TimeUnit.SECONDS.toNanos(3),
            "proxy_stop_missed_page_probe_deadline")
        observe(FAILURE_OBSERVATION_MS) {
            requireSmoke(stage.total() == before && stage.reports.isEmpty(), "live_request_fell_back_to_direct")
            requireSmoke(browserProcesses().any { it.pid == browserPid }, "browser_died_during_live_proxy_failure")
            healthyFixture()
        }
        relay.restart()
        val outcome = stage.reports.poll(20, TimeUnit.SECONDS) ?: throw SmokeFailure("live_proxy_failure_result_missing")
        requireSmoke(outcome.optString("phase") == "proxy-failure-result" && outcome.optInt("attempts") == 3,
            "live_proxy_failure_requests_not_executed")
        for (name in listOf("fetch", "script", "websocket")) {
            requireSmoke(outcome.optString(name) == "error", "live_proxy_failure_not_observed_by_page")
        }
        requireSmoke(stage.count("live-fault") == 0, "live_fault_target_was_reached")
        requireSmoke(stage.count("blocked") == 0 && relay.restrictedRequests.get() == 0,
            "delayed_restricted_domain_request_reached_proxy_or_origin")
        liveBlockedObservations++
    }

    private fun runProxyFailure(name: String, record: Server, proxy: HostProxy) {
        step(name) {
            val stage = requireNotNull(fixture).begin(java.net.URI(record.url).path)
            val state = launch(record, proxy)
            var error = false
            // Previous rounds proved this exact origin and proxy path. A new runtime must now fail
            // without touching the still-live origin; a crash/absent ready signal is never success.
            observe(FAILURE_OBSERVATION_MS) {
                while (true) {
                    val event = events.poll() ?: break
                    if (event.pid == state.pid && event.profile == record.profile && event.phase == "load-error") error = true
                }
                requireSmoke(stage.total() == 0 && stage.reports.isEmpty(), "dead_proxy_fell_back_to_direct")
                requireSmoke(browserProcesses().any { it.pid == state.pid }, "browser_died_during_failure_observation")
                healthyFixture()
            }
            if (error) loadErrors++
            blockedObservations++
            closeBrowser()
        }
    }

    private fun launch(record: Server, proxy: HostProxy, overrideUrl: String? = null): EngineState {
        await(60_000, "previous_runtime_not_idle") { EmbeddedBrowserHost.isIdle(targetContext) }
        requireSmoke(browserProcesses().isEmpty(), "old_browser_process_alive")
        selectedId?.takeIf { it != record.id }?.let { request("disconnect", JSONObject().put("serverId", it)) }
        request("connect", JSONObject().put("serverId", record.id))
        val selected = Server.parse(request("open", JSONObject().put("serverId", record.id)).getJSONObject("data"))
        selectedId = selected.id
        requireSmoke(selected.profile == record.profile && selected.selected && selected.cleanup == null, "core_open_binding_mismatch")
        val actual = if (overrideUrl == null) selected else selected.copy(url = overrideUrl)
        val all = rows().map { if (it.id == actual.id) actual else it }
        requireSmoke(all.single { it.id == actual.id } == actual, "snapshot_current_server_mismatch")
        events.clear()
        startupStates.clear()
        javascriptFailure = null
        onMain {
            val intent = EmbeddedBrowserHost.intent(targetContext, actual, all, proxy)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            currentLaunch = EmbeddedLaunch.decode(requireNotNull(intent.getStringExtra(EmbeddedLaunch.EXTRA)))
            val expected = EmbeddedGeckoPreferences.expected(requireNotNull(currentLaunch))
            requireSmoke(expected["telemetry.fog.init_on_shutdown"] == false, "shutdown_telemetry_not_disabled")
            allowedPreferenceNames = expected.keys.toSet()
            targetContext.startActivity(intent)
        }
        val deadline = SystemClock.elapsedRealtime() + 60_000
        while (SystemClock.elapsedRealtime() < deadline) {
            val state = events.poll(250, TimeUnit.MILLISECONDS) ?: continue
            if (state.profile != actual.profile || state.pid <= 0 || state.pid in pids) continue
            requireSmoke(state.pid != Process.myPid(), "browser_runtime_in_manager")
            browserPid = state.pid
            if (startupStates.size == 16) startupStates.removeAt(0)
            startupStates.add(state)
            if (state.phase == "ready") {
                requireSmoke(state.prefsReady && state.guardReady, "ready_without_config_readback_and_guard")
                requireSmoke(browserProcesses().any { it.pid == state.pid }, "ready_process_not_alive")
                requireSmoke(!EmbeddedBrowserHost.isIdle(targetContext), "runtime_lock_not_held")
                requireSmoke(pids.add(state.pid), "browser_pid_reused")
                managerHasNoRuntime()
                return state
            }
            requireSmoke(state.phase !in setOf("failed", "shutdown", "closing", "load-error", "shutdown-timeout"),
                "runtime_failed_before_ready")
        }
        throw SmokeFailure("config_readback_guard_ready_timeout")
    }

    private fun closeBrowser() {
        val previous = browserPid
        val closingLaunch = currentLaunch
        var gracefulShutdown = false
        var durableShutdown = false
        fun drainShutdownEvents() {
            while (true) {
                val event = events.poll() ?: break
                if (event.pid != previous) continue
                if (startupStates.size == 16) startupStates.removeAt(0)
                startupStates.add(event)
                requireSmoke(event.phase != "shutdown-timeout", "gecko_shutdown_forced_after_timeout")
                if (event.phase == "shutdown") {
                    requireSmoke(event.profile == closingLaunch?.server?.profile, "shutdown_broadcast_profile_mismatch")
                    gracefulShutdown = true
                }
            }
        }
        if (!EmbeddedBrowserHost.isIdle(targetContext)) {
            onMain { EmbeddedBrowserHost.requestClose(targetContext) }
            await(60_000, "runtime_shutdown_or_lock_release_timeout") {
                drainShutdownEvents()
                EmbeddedBrowserHost.isIdle(targetContext) && browserProcesses().isEmpty()
            }
        }
        if (previous in pids) {
            await(5_000, "gecko_graceful_shutdown_not_observed") {
                drainShutdownEvents()
                if (!gracefulShutdown) {
                    // Only the production onShutdown callback writes this atomic receipt. The host
                    // exposes it only after process death and while it can acquire the OS lock.
                    val receipt = EmbeddedBrowserHost.readShutdownReceipt(targetContext)
                    if (receipt != null) {
                        requireSmoke(closingLaunch != null && receipt.profile == closingLaunch.server.profile &&
                            receipt.nonce == closingLaunch.nonce && receipt.pid == previous && receipt.status == "shutdown",
                            "shutdown_receipt_binding_mismatch")
                        durableShutdown = true
                    }
                }
                gracefulShutdown || durableShutdown
            }
        }
        requireSmoke(EmbeddedBrowserHost.isIdle(targetContext) && browserProcesses().isEmpty(), "browser_process_survived_close")
        if (previous != null) requireSmoke(!File("/proc/$previous").exists(), "old_browser_pid_still_exists")
        if (previous in pids) {
            if (gracefulShutdown) shutdownBroadcasts++ else if (durableShutdown) shutdownReceipts++
        }
        browserPid = null
    }

    private fun clearProfile(profile: String, requireExisting: Boolean) {
        requireSmoke(profile in profiles && profile.matches(Regex("[0-9a-f]{32}")), "unexpected_profile_for_cleanup")
        requireSmoke(EmbeddedBrowserHost.isIdle(targetContext), "clear_while_runtime_live")
        val directory = profileDirectory(profile)
        if (requireExisting) requireSmoke(directory.isDirectory, "profile_missing_before_targeted_clear")
        val result = ArrayBlockingQueue<Boolean>(1)
        onMain { EmbeddedBrowserHost.clear(targetContext, profile) { result.offer(it) } }
        requireSmoke(result.poll(60, TimeUnit.SECONDS) == true, "clear_callback_failed_or_timed_out")
        requireSmoke(!directory.exists(), "cleared_profile_directory_still_exists")
        requireSmoke(!File(targetContext.cacheDir, "$profile/cache2").exists(), "cleared_profile_cache_still_exists")
        await(60_000, "clear_runtime_not_idle") { EmbeddedBrowserHost.isIdle(targetContext) }
    }

    private fun report(stage: EmbeddedFixture.Stage): JSONObject {
        val value = stage.reports.poll(35, TimeUnit.SECONDS) ?: throw SmokeFailure("document_javascript_report_timeout")
        requireSmoke(value.optInt("stage", -1) == stage.sequence, "stale_document_report")
        if (value.optString("phase") == "javascript-error") {
            javascriptFailure = value.optString("code").takeIf { it in JAVASCRIPT_ERRORS } ?: "unknown"
        }
        requireSmoke(value.optString("phase") == "complete", "document_javascript_failed")
        return value
    }

    private fun validatePage(stage: EmbeddedFixture.Stage, report: JSONObject) {
        requireSmoke(report.getString("title") == "NF embedded fixture rendered" &&
            report.getString("dom") == "JavaScript and DOM executed", "title_or_dom_not_rendered")
        requireSmoke(report.getDouble("width") > 0 && report.getDouble("height") > 0 &&
            report.getString("visibility") == "visible", "document_not_visible")
        requireSmoke(report.getString("subresource") == "subresource-ok", "subresource_script_not_executed")
        requireSmoke(report.getInt("fetchStatus") == 200 && report.getString("fetchBody") == "fetch-ok", "fetch_failed")
        requireSmoke(report.getString("websocket") == "websocket-ok", "websocket_failed")
        for (counter in listOf("document", "script", "subresource", "fetch", "socket", "socket-message", "report")) {
            requireSmoke(stage.count(counter) >= 1, "required_origin_request_missing")
        }
        healthyFixture()
    }

    private fun validateStorage(value: JSONObject, expected: String?) {
        for (key in listOf("cookie", "local", "indexed")) {
            requireSmoke(value.has(key), "storage_result_missing")
            if (expected == null) requireSmoke(value.isNull(key), "new_or_cleared_profile_not_empty")
            else requireSmoke(value.getString(key) == expected, "profile_marker_leaked_or_lost")
        }
    }

    private fun persistProxy(proxy: HostProxy): HostProxy {
        requireSmoke(EmbeddedBrowserHost.isIdle(targetContext), "proxy_change_with_live_runtime")
        val saved = request("network.set", JSONObject().put("proxy", proxy.json())).getJSONObject("data")
        requireSmoke(HostProxy.parse(saved.getJSONObject("proxy")) == proxy, "proxy_save_mismatch")
        val beforeProfiles = rows().associate { it.id to it.profile }
        closeCore(); openCore()
        requireSmoke(rows().associate { it.id to it.profile } == beforeProfiles, "network_reopen_changed_profiles")
        val state = HostNetworkState.parse(request("network.get").getJSONObject("data"))
        requireSmoke(state.proxy == proxy && state.activeProxy == proxy && !state.restartRequired, "proxy_did_not_persist")
        return state.activeProxy
    }

    private fun activeProxy(): HostProxy = HostNetworkState.parse(request("network.get").getJSONObject("data")).activeProxy
    private fun add(name: String, url: String): Server = step("core.add_fixture_server") {
        Server.parse(request("add", JSONObject().put("name", name).put("url", url)).getJSONObject("data"))
            .also { requireSmoke(profiles.add(it.profile), "core_profile_reused") }
    }
    private fun rows(): List<Server> {
        val values = request("list").getJSONArray("data")
        return (0 until values.length()).map { Server.parse(values.getJSONObject(it)) }
    }
    private fun openCore() {
        requireSmoke(handle == 0L, "core_already_open")
        handle = CoreBindings.open(requireNotNull(directory).absolutePath.toByteArray(Charsets.UTF_8))
        requireSmoke(handle != 0L, "real_core_open_failed")
    }
    private fun closeCore() { if (handle != 0L) { CoreBindings.close(handle); handle = 0L } }
    private fun request(op: String, fields: JSONObject = JSONObject()): JSONObject {
        requireSmoke(handle != 0L, "request_without_core")
        val response = CoreBindings.request(handle, fields.put("op", op).toString().toByteArray(Charsets.UTF_8))
        val result = JSONObject(String(response, Charsets.UTF_8))
        requireSmoke(result.opt("ok") == true && result.has("data"), "real_core_request_failed")
        return result
    }
    private fun profileDirectory(profile: String): File = File(targetContext.noBackupFilesDir, "embedded-profiles/$profile")
    private fun browserProcesses(): List<ActivityManager.RunningAppProcessInfo> {
        val manager = targetContext.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager
        return manager.runningAppProcesses.orEmpty().filter {
            it.uid == Process.myUid() && it.processName in (0 until EmbeddedBrowserSlots.COUNT).map { slot ->
                EmbeddedBrowserSlots.processName(targetContext, slot)
            }
        }
    }
    private fun managerHasNoRuntime() {
        val loaded = File("/proc/self/maps").useLines { lines -> lines.any { it.contains("libxul.so") || it.contains("libmozglue.so") } }
        requireSmoke(!loaded, "gecko_runtime_loaded_in_test_manager")
    }
    private fun healthyFixture() {
        requireSmoke(fixture?.fault?.get() == null && proxies.all { it.fault.get() == null }, "fixture_or_proxy_worker_failed")
        requireSmoke(!receiverOverflow, "runtime_event_queue_overflow")
    }
    private fun observe(milliseconds: Long, check: () -> Unit) {
        val end = SystemClock.elapsedRealtime() + milliseconds
        do { check(); SystemClock.sleep(100) } while (SystemClock.elapsedRealtime() < end)
        check()
    }
    private fun await(milliseconds: Long, code: String, condition: () -> Boolean) {
        val end = SystemClock.elapsedRealtime() + milliseconds
        do { if (condition()) return; SystemClock.sleep(100) } while (SystemClock.elapsedRealtime() < end)
        throw SmokeFailure(code)
    }
    private fun <T> onMain(action: () -> T): T {
        var result: Result<T>? = null
        runOnMainSync { result = runCatching(action) }
        return result!!.getOrThrow()
    }
    private fun <T> step(name: String, action: () -> T): T {
        currentStep = name
        sendStatus(1, status(name, "RUN"))
        val value = action()
        passed++
        sendStatus(0, status(name, "PASS"))
        return value
    }
    private fun cleanup(name: String, action: () -> Unit) {
        try { step(name, action) } catch (error: Throwable) { failure(error) }
    }
    private fun failure(error: Throwable) {
        val states = (startupStates + events.toList().filter { it.pid == browserPid }).takeLast(16)
        val value = Failure(currentStep, error, states, fixture?.diagnosticCounts().orEmpty(),
            javascriptFailure, proxies.associate { it.mode to it.diagnosticCounts() })
        if (failed == null) failed = value
        sendStatus(-2, status(currentStep, "FAIL").apply { putString("stream", failureText(value)) })
    }
    private fun status(name: String, outcome: String): Bundle = Bundle().apply {
        putString("class", this@EmbeddedSmokeInstrumentation.javaClass.name); putString("test", name); putString("nf_result", outcome)
        putString("stream", "\nNF_EMBEDDED_SMOKE_$outcome $name\n")
    }
    private fun failureCode(error: Throwable): String = if (error is SmokeFailure) error.message ?: "assertion_failed" else "unexpected_exception"
    private fun failureText(value: Failure): String = buildString {
        append("\nNF_EMBEDDED_SMOKE_FAILED step=${value.step} code=${failureCode(value.error)} exception=${value.error.javaClass.name}\n")
        value.states.forEach { state ->
            append("  engine phase=${state.phase} reason=${state.reason} prefsReady=${state.prefsReady}" +
                " guardEnabled=${state.guardEnabled} guardReady=${state.guardReady}" +
                " prefKeys=${state.prefKeys.joinToString(",")}\n")
        }
        append("  javascript code=${value.javascriptCode ?: "none"}\n")
        append("  fixture " + value.fixtureCounts.entries.joinToString(" ") { "${it.key}=${it.value}" } + "\n")
        value.proxyCounts.forEach { (mode, counts) ->
            append("  proxy $mode " + counts.entries.joinToString(" ") { "${it.key}=${it.value}" } + "\n")
        }
        value.error.stackTrace.take(16).forEach { append("  at $it\n") }
    }
    private fun requireSmoke(value: Boolean, code: String) { if (!value) throw SmokeFailure(code) }
    private class SmokeFailure(code: String) : AssertionError(code)
    private data class Failure(val step: String, val error: Throwable, val states: List<EngineState>,
        val fixtureCounts: Map<String, Int>, val javascriptCode: String?, val proxyCounts: Map<String, Map<String, Int>>)
    private data class EngineState(val profile: String, val pid: Int, val phase: String, val prefsReady: Boolean,
        val guardReady: Boolean, val guardEnabled: Boolean, val reason: String, val prefKeys: List<String>)
    private companion object {
        const val TEMP_PREFIX = "nf-embedded-smoke-"
        const val FAILURE_OBSERVATION_MS = 15_000L
        val ENGINE_PHASES = setOf("starting", "prefs-ready", "guard-restarting", "guard-enabled", "guard-ready",
            "ready", "loaded", "load-stopped", "load-error", "failed", "closing", "shutdown", "shutdown-timeout")
        val ENGINE_REASONS = EmbeddedFailure.entries.map { it.code }.toSet()
        val JAVASCRIPT_ERRORS = setOf("indexeddb_open", "indexeddb_blocked", "indexeddb_transaction", "indexeddb_abort",
            "indexeddb_open_timeout", "websocket_error", "websocket_timeout", "report_rejected", "javascript_failed")
        val WIRE_CASES = listOf("home_resume", "pending_open_home", "preload_http", "preload_socks",
            "preload_http_outage", "preload_socks_outage", "background_close", "background_clear", "lock_revoke",
            "process_loss", "pending_cancel", "multi_tab_close", "multi_tab_revoke", "pending_manager_cancel")
        val REQUIRED = listOf("render", "direct", "mount_filter", "storage_isolation", "cold_restart", "http_cache_isolation",
            "targeted_clear", "clear_other_live", "stale_close", "active_clear", "http_proxy", "http_fail_closed",
            "socks_proxy", "socks_dns", "socks_fail_closed", "direct_recovery", "restricted_domains") + WIRE_CASES
    }
}
