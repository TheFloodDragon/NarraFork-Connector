package dev.narrafork.connector

import android.app.ActivityManager
import android.app.KeyguardManager
import android.app.job.JobInfo
import android.app.job.JobParameters
import android.app.job.JobScheduler
import android.app.job.JobService
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.os.UserManager
import org.json.JSONObject
import java.lang.ref.WeakReference
import java.util.Calendar

/** Eligibility describes an actual running process/window, not an installed scheduler, a
 * notification permission or a policy switch. The core applies power, cost and domain policy. */
internal fun syncEligible(context: Context, foreground: Boolean, window: Boolean, locked: Boolean, online: Boolean): Boolean {
    if (locked || !online) return false
    if (foreground) return true
    return runCatching {
        val power = context.getSystemService(PowerManager::class.java)
        val network = context.getSystemService(ConnectivityManager::class.java)
        val restricted = Build.VERSION.SDK_INT >= 28 && context.getSystemService(ActivityManager::class.java).isBackgroundRestricted
        val dataSaver = network.isActiveNetworkMetered &&
            network.restrictBackgroundStatus == ConnectivityManager.RESTRICT_BACKGROUND_STATUS_ENABLED
        !restricted && !dataSaver && (window || !power.isDeviceIdleMode)
    }.getOrDefault(false)
}

internal fun syncFacts(context: Context, foreground: Boolean, locked: Boolean, online: Boolean,
                       eligible: Boolean, notifications: HostNotifications): JSONObject {
    val cal = Calendar.getInstance()
    return cmd("device.update", "foreground" to foreground, "locked" to locked, "eligible" to eligible,
        "online" to online, "metered" to context.getSystemService(ConnectivityManager::class.java).isActiveNetworkMetered,
        "powerSaving" to context.getSystemService(PowerManager::class.java).isPowerSaveMode,
        "charging" to context.getSystemService(BatteryManager::class.java).isCharging,
        "notificationPermission" to notifications.allowed(),
        "minuteOfDay" to (cal.get(Calendar.HOUR_OF_DAY) * 60 + cal.get(Calendar.MINUTE)))
}

internal fun JSONObject.enabled(key: String) = optJSONObject(key)?.opt("value") == true
internal fun syncConfigured(settings: JSONObject) = settings.enabled("background") && !settings.enabled("pauseAll") &&
    listOf("status", "messages", "chat", "review").any { settings.enabled(it) }

/** A single native feed per exact server binding. The Rust worker owns actual polling and budgets;
 * the host restores an existing session once, mounts an allowed cache and drains OS actions. */
internal class NativeSync(context: Context, private val core: CoreClient, private val available: () -> Boolean) {
    private val app = context.applicationContext
    private val secrets = PlatformSecrets(app)
    private val notices = HostNotifications(app)
    private val main = Handler(Looper.getMainLooper())
    private var selected = emptyList<Server>()
    @Volatile private var revision = 0L
    private var configured = emptyMap<String, JSONObject>()
    private val attempts = mutableMapOf<Pair<String, Long>, Long>()
    private val busy = mutableSetOf<Server>()
    val hasWork get() = configured.values.any(::syncConfigured)

    fun stop() {
        revision++
        selected = emptyList(); configured = emptyMap(); attempts.clear(); busy.clear()
    }

    fun configure(servers: Collection<Server>, force: Boolean = false, done: () -> Unit) {
        val targets = servers.filter { it.selected && it.cleanup == null && it.user != null && it.epoch > 0 }
        if (!force && selected == targets && configured.size == targets.size) { done(); return }
        val pass = ++revision
        val previous = configured
        selected.filter { old -> targets.none { webBinding(old, it) } }.forEach { old ->
            noticeIo.execute { notices.withdraw(old) }
        }
        selected = targets
        configured = emptyMap()
        busy.clear()
        val settings = mutableMapOf<String, JSONObject>()
        var remaining = targets.size
        if (remaining == 0) { done(); return }
        for (server in targets) {
            core.request(cmd("policy.get", "scope" to "server", "serverId" to server.id)) { reply ->
                if (revision != pass) return@request
                val data = reply.optJSONObject("data")
                if (reply.opt("ok") == true && data?.opt("serverId") == server.id) {
                    data.optJSONObject("settings")?.let { effective ->
                        settings[server.id] = effective
                        val prior = previous[server.id]
                        if (prior != null && (syncConfigured(prior) && !syncConfigured(effective) ||
                                prior.enabled("allowApprove") && !effective.enabled("allowApprove"))) {
                            noticeIo.execute { notices.withdraw(server) }
                        }
                    }
                }
                if (--remaining == 0) { configured = settings; done() }
            }
        }
    }

    fun resume() { attempts.clear() }

    fun tick(foreground: Boolean, uiOwned: String? = null) {
        if (!available()) return
        val pass = revision
        for (server in selected) {
            val policy = configured[server.id] ?: continue
            if (!foreground && !syncConfigured(policy) || !busy.add(server)) continue
            fun active() = pass == revision && available()
            fun finish() { if (pass == revision) busy.remove(server) }
            fun collect() {
                if (!active()) { finish(); return }
                core.nativeRequest(cmd("service.actions", "serverId" to server.id, "authEpoch" to server.epoch)) { result ->
                    finish()
                    val data = result.optJSONObject("data") ?: return@nativeRequest
                    if (result.opt("ok") == true && active()) noticeIo.execute {
                        if (pass == revision) notices.deliver(server, data)
                    }
                }
            }
            core.request(cmd("service.status", "serverId" to server.id)) status@{ result ->
                val state = result.optJSONObject("data")
                if (!active() || result.opt("ok") != true || state == null ||
                    wireInteger(state.opt("authEpoch")) != server.epoch) { finish(); return@status }
                if (state.opt("verified") == true) { collect(); return@status }
                val key = server.id to server.epoch
                val now = SystemClock.elapsedRealtime()
                if (state.opt("verified") != false || server.id == uiOwned || (attempts[key] ?: 0L) > now ||
                    policy.enabled("pauseAll") || !(syncConfigured(policy) || foreground &&
                        (policy.enabled("autoFollowActive") || policy.enabled("autoFollowUnread")))) {
                    finish(); return@status
                }
                attempts[key] = now + 300_000L
                restore(server, ::active) { success ->
                    if (!success || !active()) { finish(); return@restore }
                    attempts.remove(key)
                    if (policy.enabled("cacheMessages") && (foreground || policy.enabled("messages"))) {
                        noticeIo.execute {
                            val bytes = secrets.cacheKey(server.id, server.epoch)
                            if (!main.post {
                                if (bytes == null || !active()) { bytes?.fill(0); collect() }
                                else core.cacheKey(server.id, server.epoch, bytes, true) { collect() }
                            }) bytes?.fill(0)
                        }
                    } else collect()
                }
            }
        }
    }

    /** Explicit notification visits may revalidate even when automatic work is disabled. */
    fun verify(server: Server, active: () -> Boolean, done: (Boolean) -> Unit) {
        core.request(cmd("service.status", "serverId" to server.id)) { reply ->
            val state = reply.optJSONObject("data")
            if (!active() || reply.opt("ok") != true || state == null || wireInteger(state.opt("authEpoch")) != server.epoch) {
                done(false)
            } else when (state.opt("verified")) {
                true -> done(true)
                false -> restore(server, active, done)
                else -> done(false)
            }
        }
    }

    private fun restore(server: Server, active: () -> Boolean, done: (Boolean) -> Unit) {
        // Capture before the vault task: cancellation while it is queued must not acquire a new fence.
        val expectedFence = core.authFence(server.id, server.epoch)
        if (expectedFence == 0L || !active()) { done(false); return }
        noticeIo.execute {
            val token = secrets.loadSession(server.id, server.epoch)
            // CoreClient takes and wipes the token immediately. Do not capture it in a second
            // JSON callback: owner destruction is allowed to discard those callbacks.
            if (!main.post {
                if (token == null || !active()) { token?.fill(0); done(false) }
                else core.restore(server.id, server.epoch, token, true, expectedFence = expectedFence) { done(it == 0 && active()) }
            }) token?.fill(0)
        }
    }
}

/** Bounded, network-constrained window. Never creates an Activity or browser. If the UI already
 * owns the core, lend it this window rather than opening a second registry or racing its feed. */
class NativeSyncJob : JobService() {
    private val main = Handler(Looper.getMainLooper())
    private var parameters: JobParameters? = null
    private var core: CoreClient? = null
    private var sync: NativeSync? = null
    private var watching = false
    private val notices by lazy { HostNotifications(this) }
    private val changes = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF || intent.action == Intent.ACTION_USER_BACKGROUND) {
                notices.revokeChoices(); finishWindow()
            } else if (core != null) pulse()
        }
    }
    private val poll = Runnable { pulse() }

    private fun locked() = getSystemService(UserManager::class.java)?.isUserUnlocked != true ||
        getSystemService(PowerManager::class.java)?.isInteractive != true ||
        getSystemService(KeyguardManager::class.java)?.let { it.isDeviceLocked || it.isKeyguardLocked } != false

    private fun online() = getSystemService(ConnectivityManager::class.java).let {
        it.getNetworkCapabilities(it.activeNetwork)?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true
    }

    private fun available() = parameters != null && syncEligible(this, false, true, locked(), online())

    override fun onStartJob(params: JobParameters): Boolean {
        if (parameters != null || params.jobId != JOB_ID || !syncEligible(this, false, true, locked(), online())) return false
        parameters = params
        active = this
        main.postDelayed({ finishWindow() }, 50_000L)
        val host = manager?.get()
        if (host != null) {
            host.syncWindowChanged()
            return true
        }
        val filter = IntentFilter(Intent.ACTION_SCREEN_OFF).apply {
            addAction(Intent.ACTION_USER_BACKGROUND); addAction(PowerManager.ACTION_POWER_SAVE_MODE_CHANGED)
            addAction(Intent.ACTION_POWER_CONNECTED); addAction(Intent.ACTION_POWER_DISCONNECTED)
        }
        watching = runCatching {
            if (Build.VERSION.SDK_INT >= 33) registerReceiver(changes, filter, RECEIVER_NOT_EXPORTED)
            else @Suppress("DEPRECATION") registerReceiver(changes, filter)
        }.isSuccess
        if (!watching) { finishWindow(stopped = true); return false }
        notices.ensureChannel()
        val client = CoreClient(this).also { core = it }
        val worker = NativeSync(this, client, ::available).also { sync = it }
        client.nativeRequest(syncFacts(this, false, locked(), online(), available(), notices)) facts@{ reply ->
            if (parameters !== params) return@facts
            if (!available() || reply.opt("ok") != true) { finishWindow(); return@facts }
            client.request(cmd("list")) list@{ records ->
                if (parameters !== params) return@list
                // list.selected is live state. Rust restores it only if restoreSelected is enabled.
                val servers = runCatching {
                    check(records.opt("ok") == true)
                    val rows = records.getJSONArray("data")
                    (0 until rows.length()).map { Server.parse(rows.getJSONObject(it)) }
                        .filter { it.selected && it.cleanup == null && it.user != null }
                }.getOrElse { emptyList() }
                if (!available() || servers.isEmpty()) { finishWindow(); return@list }
                for (s in servers) client.nativeRequest(cmd("device.scope", "serverId" to s.id,
                    "selected" to true, "visiblePanes" to 0))
                worker.configure(servers) {
                    if (!worker.hasWork) finishWindow() else pulse()
                }
            }
        }
        return true
    }

    private fun pulse() {
        val client = core ?: return
        main.removeCallbacks(poll)
        if (!available()) { finishWindow(); return }
        client.nativeRequest(syncFacts(this, false, locked(), online(), available(), notices)) {
            if (core !== client) return@nativeRequest
            if (it.opt("ok") != true || !available()) { finishWindow(); return@nativeRequest }
            sync?.tick(false)
            main.postDelayed(poll, 5_000L) // allow the async service feed to reconcile before releasing its window
        }
    }

    override fun onStopJob(params: JobParameters): Boolean {
        if (params.jobId == parameters?.jobId) finishWindow(stopped = true)
        return false // periodic windows are scheduled by the OS; never replay a decision
    }

    private fun finishWindow(stopped: Boolean = false) {
        val params = parameters ?: return
        parameters = null
        main.removeCallbacksAndMessages(null)
        if (watching) { unregisterReceiver(changes); watching = false }
        if (active === this) active = null
        sync?.stop(); sync = null
        if (core != null) notices.revokeChoices() // job-owned credentials have expired; view only
        core?.close(); core = null
        manager?.get()?.syncWindowChanged()
        if (!stopped) jobFinished(params, false)
    }

    override fun onDestroy() { finishWindow(stopped = true); super.onDestroy() }

    companion object {
        const val JOB_ID = 0x4e4653
        private var manager: WeakReference<MainActivity>? = null
        private var active: NativeSyncJob? = null
        internal val inWindow get() = active != null

        internal fun attach(host: MainActivity): CoreClient {
            // A notification may launch the UI from a cold job. Keep the same in-memory feed
            // (including its one-shot claims), and invalidate all callbacks of the old owner.
            val job = active
            val shared = job?.core
            if (shared != null) {
                job.sync?.stop(); job.sync = null; job.core = null
                job.finishWindow()
            }
            manager = WeakReference(host)
            return shared ?: CoreClient(host)
        }

        internal fun detach(host: MainActivity) {
            if (manager?.get() === host) { manager = null; active?.finishWindow() }
        }

        fun schedule(context: Context, enabled: Boolean): Boolean = runCatching {
            val scheduler = requireNotNull(context.getSystemService(JobScheduler::class.java))
            val pending = scheduler.getPendingJob(JOB_ID)
            if (!enabled) {
                if (pending != null) scheduler.cancel(JOB_ID)
                true
            } else if (pending != null) true else {
                val info = JobInfo.Builder(JOB_ID, ComponentName(context, NativeSyncJob::class.java))
                    .setPersisted(true).setRequiredNetworkType(JobInfo.NETWORK_TYPE_ANY)
                    .setPeriodic(15 * 60 * 1_000L).build()
                scheduler.schedule(info) == JobScheduler.RESULT_SUCCESS
            }
        }.getOrDefault(false)
    }
}
