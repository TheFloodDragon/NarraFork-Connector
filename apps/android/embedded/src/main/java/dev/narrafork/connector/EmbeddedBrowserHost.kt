package dev.narrafork.connector

import android.app.Activity
import android.app.ActivityManager
import android.app.Application
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.Process
import android.os.SystemClock
import android.util.AtomicFile
import java.io.Closeable
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.io.RandomAccessFile
import java.nio.channels.FileLock
import java.nio.channels.OverlappingFileLockException
import java.nio.file.FileVisitResult
import java.nio.file.Files
import java.nio.file.LinkOption
import java.nio.file.Path
import java.nio.file.SimpleFileVisitor
import java.nio.file.attribute.BasicFileAttributes
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

/** Fixed Android components provide independently killable Gecko owner slots. */
internal object EmbeddedBrowserSlots {
    const val COUNT = 2
    fun processName(context: Context, slot: Int): String {
        require(slot in 0 until COUNT)
        return context.packageName + ":embeddedbrowser" + slot
    }
    fun current(context: Context): Int? {
        val name = if (Build.VERSION.SDK_INT >= 28) Application.getProcessName() else {
            (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
                .runningAppProcesses?.firstOrNull { it.pid == Process.myPid() }?.processName
        } ?: return null
        return (0 until COUNT).firstOrNull { processName(context, it) == name }
    }
    fun activity(slot: Int): Class<out EmbeddedBrowserActivity> = when (slot) {
        0 -> EmbeddedBrowserActivity::class.java
        1 -> EmbeddedBrowserActivity1::class.java
        else -> throw IllegalArgumentException("Unknown browser slot")
    }
    fun receiver(slot: Int): Class<out EmbeddedBrowserControlReceiver> = when (slot) {
        0 -> EmbeddedBrowserControlReceiver::class.java
        1 -> EmbeddedBrowserControlReceiver1::class.java
        else -> throw IllegalArgumentException("Unknown browser slot")
    }
    fun bindingService(slot: Int): Class<out EmbeddedPageBindingService> = when (slot) {
        0 -> EmbeddedPageBindingService::class.java
        1 -> EmbeddedPageBindingService1::class.java
        else -> throw IllegalArgumentException("Unknown browser slot")
    }
}

/** Manager-only entry points. This object never creates a Gecko runtime or opens nativeCore. */
internal object EmbeddedBrowserHost {
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    // Only a digest, never an Activity or a launch snapshot. Duplicate manager callbacks are benign.
    private val lastStage = mutableMapOf<String, String>()

    /** Called after the manager has received the private page binding's acknowledgement. */
    @Synchronized
    fun stage(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy, token: String,
              target: String? = null, restoreTabs: List<String> = emptyList(), selected: String? = null): Boolean {
        if (!opaqueId.matches(token) || !EmbeddedPageBinding.holdsGrant(token) || EmbeddedProfiles.inBrowserProcess(activity)) return false
        return try {
            val ui = (activity as? MainActivity)?.ui
            val launch = EmbeddedLaunch.create(server, servers, proxy, ui?.theme, ui?.language, token,
                target, restoreTabs, selected)
            val digest = launch.digest()
            if (!EmbeddedProfiles.reserveTask(activity, launch, digest, lastStage[token] == digest)) return true
            val slot = EmbeddedProfiles.slotFor(activity, server.profile, token) ?: return false
            try {
                val request = Intent(activity, EmbeddedBrowserSlots.receiver(slot))
                    .setAction(activity.packageName + ".embedded.STAGE")
                    .putExtra(EmbeddedLaunch.TOKEN, token).putExtra(EmbeddedLaunch.EXTRA, launch.encode())
                EmbeddedProxySource.attach(activity, request, launch.proxy)
                EmbeddedCredentialSource.attach(activity, request, launch, managed = true)
                activity.sendBroadcast(request, activity.packageName + ".permission.ENGINE_CONTROL")
            } catch (error: Exception) {
                EmbeddedProfiles.cancelPending(activity, server.profile, token)
                throw error
            }
            lastStage[token] = digest
            true
        } catch (_: Exception) { false }
    }

    /** User-initiated display of an existing, exact owner; target is validated again in that process. */
    fun present(activity: Activity, token: String, newTab: Boolean = false, target: String? = null,
                tabId: String? = null): Boolean {
        if (!opaqueId.matches(token) || activity.isFinishing || activity.isDestroyed || !activity.hasWindowFocus() ||
            !EmbeddedPageBinding.holdsGrant(token) || EmbeddedProfiles.inBrowserProcess(activity)) return false
        return try {
            if (!EmbeddedProfiles.presentable(activity, token)) return false
            val slot = EmbeddedProfiles.slotFor(activity, nonce = token) ?: return false
            val request = Intent(activity, EmbeddedBrowserSlots.activity(slot))
                .setAction(activity.packageName + ".embedded.PRESENT").putExtra(EmbeddedLaunch.TOKEN, token)
                .putExtra(EmbeddedLaunch.NEW_TAB, newTab).apply {
                    if (target != null) putExtra(EmbeddedLaunch.TARGET, target)
                    if (tabId != null) putExtra(EmbeddedLaunch.TAB_ID, tabId)
                }.addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT)
            activity.startActivity(request)
            true
        } catch (_: Exception) { false }
    }

    fun stopTask(context: Context, token: String) {
        if (!opaqueId.matches(token) || EmbeddedProfiles.inBrowserProcess(context)) return
        lastStage.remove(token)
        val app = context.applicationContext
        // Managed pages already have a generation-specific Binder. A manifest CLOSE broadcast
        // here could start a fresh browser process from the previous one's death callback.
        // Invalidate an unclaimed STAGE first. A claimed owner holds the profile lock until
        // exit and is closed by END or by the service's onUnbind for this exact binding.
        runCatching { EmbeddedProfiles.cancelPending(app, nonce = token) }
        EmbeddedPageBinding.end(app, token)
    }

    fun open(context: Activity, server: Server, servers: List<Server>, proxy: HostProxy): Boolean {
        var launch: Intent? = null
        return try {
            launch = intent(context, server, servers, proxy)
            context.startActivity(launch)
            true
        } catch (_: Exception) {
            launch?.getStringExtra(EmbeddedLaunch.EXTRA)?.let { value ->
                runCatching { EmbeddedProfiles.cancel(context, EmbeddedLaunch.decode(value).nonce) }
            }
            false
        }
    }

    /** The instrumentation uses the identical reservation and validation path as the manager. */
    internal fun intent(
        context: Context,
        server: Server,
        servers: List<Server>,
        proxy: HostProxy,
    ): Intent {
        require(!EmbeddedProfiles.inBrowserProcess(context))
        val ui = (context as? MainActivity)?.ui
        val launch = EmbeddedLaunch.create(server, servers, proxy, ui?.theme, ui?.language)
        val slot = EmbeddedProfiles.reserve(context, launch)
        val intent = Intent(context, EmbeddedBrowserSlots.activity(slot))
            .setAction(context.packageName + ".embedded.OPEN")
            .putExtra(EmbeddedLaunch.EXTRA, launch.encode())
            .apply { if (context !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
        EmbeddedProxySource.attach(context, intent, launch.proxy)
        EmbeddedCredentialSource.attach(context, intent, launch, managed = false)
        EmbeddedProfiles.reserve(context, launch)
        return intent
    }

    fun clear(context: Context, profile: String, done: (Boolean) -> Unit) {
        if (!opaqueId.matches(profile)) {
            main.post { done(false) }
            return
        }
        val app = context.applicationContext
        val deadline = SystemClock.elapsedRealtime() + 15000
        val targets = runCatching { EmbeddedProfiles.closeTargets(app, profile) }.getOrElse {
            main.post { done(false) }
            return
        }
        targets.forEach { sendClose(app, it) }
        worker.execute {
            val result = try {
                var deleted = false
                while (SystemClock.elapsedRealtime() < deadline) {
                    // null means busy; a deletion error or incomplete deletion is not retried as busy.
                    val attempt = EmbeddedProfiles.clear(app, profile, targets.singleOrNull()?.nonce)
                    if (attempt != null) {
                        deleted = attempt
                        break
                    }
                    val remaining = deadline - SystemClock.elapsedRealtime()
                    if (remaining > 0) Thread.sleep(minOf(50, remaining))
                }
                deleted
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
                false
            } catch (_: Exception) {
                false
            }
            main.post { done(result) }
        }
    }

    fun requestClose(context: Context, profile: String? = null) {
        if (profile != null && !opaqueId.matches(profile)) return
        runCatching {
            // Each close targets only generations present at this call, never a future owner.
            EmbeddedProfiles.closeTargets(context, profile).forEach { sendClose(context, it) }
        }
    }

    private fun sendClose(context: Context, target: EmbeddedCloseRequest) {
        runCatching {
            val cancelled = EmbeddedProfiles.cancelPending(context, target.profile, target.nonce)
            if (cancelled && EmbeddedProfiles.browserGone(context, target.slot)) return
            val request = Intent(context, EmbeddedBrowserSlots.receiver(target.slot))
                .setAction(context.packageName + ".embedded.CLOSE")
                .putExtra("profile", target.profile).putExtra("nonce", target.nonce)
            context.sendBroadcast(request, context.packageName + ".permission.ENGINE_CONTROL")
        }
    }

    fun isIdle(context: Context): Boolean =
        runCatching { EmbeddedProfiles.idle(context) }.getOrDefault(false)

    /** Readable only after the browser process is gone and its global lease is free. */
    fun readShutdownReceipt(context: Context): EmbeddedShutdownReceipt? =
        runCatching { EmbeddedProfiles.readShutdownReceipt(context) }.getOrNull()
}

internal data class EmbeddedShutdownReceipt(
    val profile: String,
    val nonce: String,
    val pid: Int,
    val status: String,
) {
    init {
        require(opaqueId.matches(profile) && opaqueId.matches(nonce) && pid > 0 && status == "shutdown")
    }

    companion object {
        fun parse(record: JSONObject): EmbeddedShutdownReceipt {
            EmbeddedLaunch.exactKeys(record, setOf("version", "profile", "nonce", "pid", "status"))
            require(record.get("version") == 1)
            return EmbeddedShutdownReceipt(
                record.get("profile") as? String ?: throw IllegalArgumentException(),
                record.get("nonce") as? String ?: throw IllegalArgumentException(),
                record.get("pid") as? Int ?: throw IllegalArgumentException(),
                record.get("status") as? String ?: throw IllegalArgumentException(),
            )
        }
    }
}

/** A close request is tied to one launch, never a future instance of the same profile. */
internal data class EmbeddedCloseRequest(val profile: String, val nonce: String, val slot: Int = 0) {
    init { require(opaqueId.matches(profile) && opaqueId.matches(nonce) && slot in 0 until EmbeddedBrowserSlots.COUNT) }

    fun matches(profile: String, nonce: String) = this.profile == profile && this.nonce == nonce

    fun matches(record: JSONObject?) = record != null &&
        record.opt("profile") == profile && record.opt("nonce") == nonce

    companion object {
        fun fromRecord(record: JSONObject, slot: Int): EmbeddedCloseRequest = EmbeddedCloseRequest(
            record.get("profile") as? String ?: throw IllegalArgumentException(),
            record.get("nonce") as? String ?: throw IllegalArgumentException(), slot,
        )
    }
}

/** Only a non-exported, signature-permission receiver in :embeddedbrowser may use this. */
open class EmbeddedBrowserControlReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (!EmbeddedProfiles.inBrowserProcess(context)) return
        val app = context.applicationContext
        when (intent.action) {
            context.packageName + ".embedded.STAGE" -> {
                val launch = runCatching { EmbeddedLaunch.fromStage(context, intent, javaClass) }.getOrNull() ?: return
                if (!EmbeddedPageBinding.isLive(launch.nonce)) {
                    EmbeddedProfiles.retireIdle(app, launch.nonce)
                    return
                }
                val source = intent.extras?.getBinder(EmbeddedProxySource.EXTRA)
                val credentials = intent.extras?.getBinder(EmbeddedCredentialSource.EXTRA)
                if (!EmbeddedPageOwner.stage(app, launch, source, credentials) && EmbeddedBrowserProcess.owner?.token != launch.nonce) {
                    EmbeddedPageBinding.end(app, launch.nonce)
                }
            }
            context.packageName + ".embedded.CLOSE" -> {
                val target = runCatching {
                    EmbeddedLaunch.envelope(context, intent, javaClass,
                        "CLOSE", setOf("profile", "nonce"))
                    EmbeddedCloseRequest(requireNotNull(intent.getStringExtra("profile")),
                        requireNotNull(intent.getStringExtra("nonce")), EmbeddedProfiles.processSlot(context))
                }.getOrNull() ?: return
                dispatch(app, target, SystemClock.elapsedRealtime() + 2000)
            }
        }
    }

    private fun dispatch(context: Context, target: EmbeddedCloseRequest, deadline: Long) {
        val active = EmbeddedBrowserProcess.owner
        if (active != null) {
            active.closeBrowser(target)
            return
        }
        val handled = runCatching { EmbeddedProfiles.retireUnowned(context, target) }.getOrDefault(true)
        if (!handled && SystemClock.elapsedRealtime() < deadline) {
            Handler(Looper.getMainLooper()).postDelayed({ dispatch(context, target, deadline) }, 40)
        }
    }
}

class EmbeddedBrowserControlReceiver1 : EmbeddedBrowserControlReceiver()

/** This reference deliberately owns the lock until the OS closes the process's file descriptors. */
internal object EmbeddedBrowserProcess {
    var claimed = false
    var lease: EmbeddedProfileLease? = null
    var owner: EmbeddedPageOwner? = null

    fun exit(context: Context) {
        if (!EmbeddedProfiles.inBrowserProcess(context)) return
        Process.killProcess(Process.myPid())
    }
}

internal data class EmbeddedPresentation(val token: String, val newTab: Boolean, val target: String?, val tabId: String?)

internal data class EmbeddedLaunch(
    val server: Server,
    val mounts: List<String>,
    val proxy: HostProxy,
    val nonce: String,
    val theme: String,
    val language: String,
    val target: String? = null,
    val restoreTabs: List<String> = emptyList(),
    val selectedTab: String? = null,
) {
    fun encode(): String = JSONObject()
        .put("version", 1)
        .put("server", JSONObject().put("id", server.id).put("name", server.name)
            .put("url", server.url).put("profile", server.profile).put("epoch", server.epoch).put("warnHttp", server.warnHttp))
        .put("mounts", JSONArray(mounts)).put("proxy", proxy.json())
        .put("nonce", nonce).put("theme", theme).put("language", language).put("restoreTabs", JSONArray(restoreTabs))
        .apply { if (target != null) put("target", target); if (selectedTab != null) put("selectedTab", selectedTab) }.toString()

    // Bind the entire approved snapshot without persisting URLs or proxy settings in the reservation.
    fun digest(): String = android.util.Base64.encodeToString(
        MessageDigest.getInstance("SHA-256").digest(encode().toByteArray(Charsets.UTF_8)), android.util.Base64.NO_WRAP,
    )

    companion object {
        const val EXTRA = "dev.narrafork.connector.embedded.LAUNCH"
        const val TOKEN = "token"
        const val NEW_TAB = "newTab"
        const val TARGET = "target"
        const val TAB_ID = "tabId"
        private val languages = Regex("(?:system|[a-zA-Z]{2,8}(?:-[a-zA-Z0-9]{1,8})*)")

        fun create(
            server: Server, servers: List<Server>, proxy: HostProxy, theme: String?, language: String?,
            nonce: String = UUID.randomUUID().toString().replace("-", ""), target: String? = null,
            restoreTabs: List<String> = emptyList(), selectedTab: String? = null,
        ): EmbeddedLaunch {
            require(servers.size in 1..256 && servers.map { it.id }.distinct().size == servers.size)
            require(server.selected && server.cleanup == null)
            val current = servers.single { it.id == server.id }
            require(current == server)
            require(servers.map { it.profile }.distinct().size == servers.size)
            servers.forEach {
                require(opaqueId.matches(it.id) && opaqueId.matches(it.profile) && it.epoch >= 0)
                require(it.url.length <= 8192 && MountPolicy.parse(it.url) != null)
            }
            val mounts = servers.map { it.url }
            require(restoreTabs.size <= PageRegistry.MAX_LIVE_TABS && restoreTabs.distinct().size == restoreTabs.size &&
                restoreTabs.all { opaqueId.matches(it) })
            require(selectedTab == null || selectedTab in restoreTabs)
            if (target != null) {
                require(target.length in 1..8192)
                val registered = MountPolicy.registeredMount(target, mounts) ?: throw IllegalArgumentException("Unregistered browser target")
                require(registered == server.url && MountPolicy.siteLink(registered, target, mounts))
            }
            val launch = EmbeddedLaunch(
                server.copy(user = null), mounts, HostProxy.parse(proxy.json()),
                nonce, theme ?: "system", language ?: "system", target, restoreTabs, selectedTab,
            )
            // One decoder defines the trust boundary for both local creation and incoming intents.
            return decode(launch.encode())
        }

        fun decode(value: String): EmbeddedLaunch {
            require(value.length in 1..131072)
            val root = JSONObject(value)
            val launchKeys = setOf("version", "server", "mounts", "proxy", "nonce", "theme", "language")
            val optionalKeys = buildSet {
                if (root.has("target")) add("target")
                if (root.has("restoreTabs")) add("restoreTabs")
                if (root.has("selectedTab")) add("selectedTab")
            }
            exactKeys(root, launchKeys + optionalKeys)
            require(root.get("version") == 1)
            val row = root.getJSONObject("server")
            val fields = setOf("id", "name", "url", "profile", "epoch")
            exactKeys(row, if (row.has("warnHttp")) fields + "warnHttp" else fields)
            val id = strictString(row, "id")
            val profile = strictString(row, "profile")
            val name = strictString(row, "name")
            val url = strictString(row, "url")
            val epoch = row.get("epoch")
            require(epoch is Int || epoch is Long)
            require((epoch as Number).toLong() >= 0 && opaqueId.matches(id) && opaqueId.matches(profile))
            require(name.length in 1..256 && name.none { it.isISOControl() })
            require(MountPolicy.parse(url) != null)
            val mountsJson = root.getJSONArray("mounts")
            require(mountsJson.length() in 1..256)
            val mounts = (0 until mountsJson.length()).map {
                val mount = mountsJson.get(it) as? String ?: throw IllegalArgumentException()
                require(MountPolicy.parse(mount) != null)
                mount
            }
            require(url in mounts)
            val nonce = strictString(root, "nonce")
            val theme = strictString(root, "theme")
            val language = strictString(root, "language")
            val target = if (root.has("target")) strictString(root, "target") else null
            require(opaqueId.matches(nonce) && theme in setOf("system", "light", "dark"))
            require(language.length <= 64 && languages.matches(language))
            val restoreTabs = if (root.has("restoreTabs")) {
                val ids = root.getJSONArray("restoreTabs")
                require(ids.length() <= PageRegistry.MAX_LIVE_TABS)
                (0 until ids.length()).map { ids.get(it) as? String ?: throw IllegalArgumentException() }
            } else emptyList()
            val selectedTab = if (root.has("selectedTab")) strictString(root, "selectedTab") else null
            require(restoreTabs.distinct().size == restoreTabs.size && restoreTabs.all { opaqueId.matches(it) })
            require(selectedTab == null || selectedTab in restoreTabs)
            if (target != null) {
                require(target.length in 1..8192)
                val registered = MountPolicy.registeredMount(target, mounts) ?: throw IllegalArgumentException("Unregistered browser target")
                require(registered == url && MountPolicy.siteLink(registered, target, mounts))
            }
            return EmbeddedLaunch(
                Server(id, name, url, profile, true, epoch.toLong(), null, null, warnHttp = showHttpWarning(url, row)), mounts,
                HostProxy.parse(root.getJSONObject("proxy")), nonce, theme, language, target, restoreTabs, selectedTab,
            )
        }

        internal fun envelope(context: Context, intent: Intent, component: Class<*>, action: String, keys: Set<String>) {
            require(intent.component == ComponentName(context, component) && intent.action == context.packageName + ".embedded." + action)
            require(intent.`package` == null || intent.`package` == context.packageName)
            require(intent.data == null && intent.type == null && intent.clipData == null && intent.selector == null)
            require(intent.categories.isNullOrEmpty() && intent.extras?.keySet() == keys)
        }

        fun fromIntent(context: Context, intent: Intent, component: Class<*>): EmbeddedLaunch {
            val launch = decode(requireNotNull(intent.getStringExtra(EXTRA)))
            envelope(context, intent, component, "OPEN", launch.extraKeys(intent))
            require(EmbeddedProfiles.slotFor(context, launch.server.profile, launch.nonce) == EmbeddedProfiles.processSlot(context))
            return launch
        }

        fun fromStage(context: Context, intent: Intent, component: Class<*>): EmbeddedLaunch {
            val launch = decode(requireNotNull(intent.getStringExtra(EXTRA)))
            envelope(context, intent, component, "STAGE", launch.extraKeys(intent) + TOKEN)
            val token = requireNotNull(intent.getStringExtra(TOKEN))
            require(opaqueId.matches(token) && launch.nonce == token)
            require(EmbeddedProfiles.slotFor(context, launch.server.profile, token) == EmbeddedProfiles.processSlot(context))
            return launch
        }

        private fun EmbeddedLaunch.extraKeys(intent: Intent): Set<String> {
            val keys = if (proxy.hasCredentials) setOf(EXTRA, EmbeddedProxySource.EXTRA) else setOf(EXTRA)
            if (!intent.hasExtra(EmbeddedCredentialSource.EXTRA)) return keys
            require(intent.extras?.getBinder(EmbeddedCredentialSource.EXTRA) != null)
            return keys + EmbeddedCredentialSource.EXTRA
        }

        fun presentation(context: Context, intent: Intent, component: Class<*>): EmbeddedPresentation? = runCatching {
            val keys = intent.extras?.keySet() ?: emptySet()
            val allowed = setOf(setOf(TOKEN), setOf(TOKEN, NEW_TAB), setOf(TOKEN, NEW_TAB, TARGET),
                setOf(TOKEN, NEW_TAB, TAB_ID), setOf(TOKEN, NEW_TAB, TARGET, TAB_ID))
            require(keys in allowed)
            envelope(context, intent, component, "PRESENT", keys)
            val token = requireNotNull(intent.getStringExtra(TOKEN)).also { require(opaqueId.matches(it)) }
            val newTab = if (keys.contains(NEW_TAB)) intent.extras?.get(NEW_TAB) as? Boolean ?: throw IllegalArgumentException() else false
            val target = if (keys.contains(TARGET)) intent.extras?.get(TARGET) as? String ?: throw IllegalArgumentException() else null
            val tabId = if (keys.contains(TAB_ID)) intent.extras?.get(TAB_ID) as? String ?: throw IllegalArgumentException() else null
            require(target == null || target.length in 1..8192)
            require(tabId == null || opaqueId.matches(tabId))
            EmbeddedPresentation(token, newTab, target, tabId)
        }.getOrNull()

        internal fun exactKeys(json: JSONObject, expected: Set<String>) =
            require(json.keys().asSequence().toSet() == expected)

        private fun strictString(json: JSONObject, key: String) =
            json.get(key) as? String ?: throw IllegalArgumentException()
    }
}

internal class EmbeddedProfileLease(
    private val file: RandomAccessFile,
    private val lock: FileLock,
    private val released: () -> Unit,
) : Closeable {
    override fun close() {
        try {
            try { lock.release() } finally { file.close() }
        } finally { released() }
    }
}

/** Every access to profile/config/cache ownership is serialized by this one stable lock inode. */
internal object EmbeddedProfiles {
    private const val RESERVATION_MILLIS = 30000L
    private val localLeases = mutableMapOf<Int, EmbeddedProfileLease>()
    internal fun processSlot(context: Context) = EmbeddedBrowserSlots.current(context) ?: 0
    private fun state(context: Context, slot: Int = processSlot(context)) = File(context.noBackupFilesDir,
        if (slot == 0) "embedded-engine-state.json" else "embedded-engine-state-$slot.json")
    private fun shutdownReceipt(context: Context, slot: Int = processSlot(context)) = File(context.noBackupFilesDir,
        if (slot == 0) "embedded-engine-shutdown.json" else "embedded-engine-shutdown-$slot.json")
    fun profile(context: Context, id: String): File {
        require(opaqueId.matches(id))
        return File(File(context.noBackupFilesDir, "embedded-profiles"), id)
    }
    fun config(context: Context, id: String): File {
        require(opaqueId.matches(id))
        return File(File(context.noBackupFilesDir, "embedded-config"), "$id.yaml")
    }
    private fun cache(context: Context, id: String): File {
        require(opaqueId.matches(id))
        return File(context.cacheDir, id)
    }

    fun inBrowserProcess(context: Context): Boolean = EmbeddedBrowserSlots.current(context) != null

    /** Missing process visibility is not evidence that a particular browser slot is gone. */
    fun browserGone(context: Context, slot: Int): Boolean {
        val processes = (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
            .runningAppProcesses ?: return false
        val name = EmbeddedBrowserSlots.processName(context, slot)
        return processes.none { it.uid == Process.myUid() && it.processName == name }
    }
    fun browserGone(context: Context): Boolean = (0 until EmbeddedBrowserSlots.COUNT).all { browserGone(context, it) }

    @Synchronized
    fun tryLease(context: Context, slot: Int = processSlot(context)): EmbeddedProfileLease? {
        require(slot in 0 until EmbeddedBrowserSlots.COUNT)
        // Do not open/close a second descriptor for the same lock inode while this JVM owns it.
        if (localLeases.containsKey(slot)) return null
        val lockName = if (slot == 0) "embedded-engine.lock" else "embedded-engine-$slot.lock"
        val file = RandomAccessFile(File(context.noBackupFilesDir, lockName), "rw")
        try {
            val lock = try { file.channel.tryLock() } catch (_: OverlappingFileLockException) { null }
            if (lock != null) return EmbeddedProfileLease(file, lock) {
                synchronized(this) { localLeases.remove(slot) }
            }.also { localLeases[slot] = it }
            file.close()
            return null
        } catch (error: Exception) {
            file.close()
            throw error
        }
    }

    private fun readState(context: Context, slot: Int = processSlot(context)): JSONObject? {
        val file = state(context, slot)
        if (!file.exists() && !File(file.path + ".bak").exists()) return null
        return AtomicFile(file).openRead().use(::readRecord)
    }

    private fun readRecord(input: InputStream): JSONObject {
        val bytes = ByteArray(2049)
        var count = 0
        while (count < bytes.size) {
            val read = input.read(bytes, count, bytes.size - count)
            if (read == -1) break
            count += read
        }
        require(count in 1..2048)
        return JSONObject(String(bytes, 0, count, Charsets.UTF_8))
    }

    /** A runtime owns the lock for its lifetime; reading its published identity must not repair
     * AtomicFile backups or otherwise mutate files behind that lock. */
    private fun readPublishedState(context: Context, slot: Int = processSlot(context)): JSONObject? {
        val file = state(context, slot)
        for (candidate in listOf(file, File(file.path + ".bak"))) {
            val record = runCatching { candidate.inputStream().use(::readRecord) }.getOrNull()
            if (record != null) return record
        }
        return null
    }

    private fun pending(context: Context, slot: Int = processSlot(context)): Boolean = pending(readState(context, slot))

    private fun pending(record: JSONObject?): Boolean {
        if (record == null || record.getBoolean("claimed") || record.optBoolean("cancelled")) return false
        val age = SystemClock.elapsedRealtime() - record.getLong("issuedAt")
        return age in 0..RESERVATION_MILLIS
    }

    private fun record(context: Context, slot: Int): JSONObject? {
        val lease = tryLease(context, slot)
        return if (lease != null) lease.use { readState(context, slot) } else readPublishedState(context, slot)
    }

    fun slotFor(context: Context, profile: String? = null, nonce: String? = null): Int? {
        require(profile == null || opaqueId.matches(profile))
        require(nonce == null || opaqueId.matches(nonce))
        return (0 until EmbeddedBrowserSlots.COUNT).firstOrNull { slot ->
            val row = record(context, slot)
            row != null && (profile == null || row.opt("profile") == profile) &&
                (nonce == null || row.opt("nonce") == nonce)
        }
    }

    /** Reserve a manager-side slot before binding its exact page service. */
    @Synchronized
    fun assignSlot(context: Context, profile: String, nonce: String): Int? {
        if (!opaqueId.matches(profile) || !opaqueId.matches(nonce) || inBrowserProcess(context)) return null
        val snapshot = (0 until EmbeddedBrowserSlots.COUNT).associateWith { readPublishedState(context, it) }

        // Resolve every existing token/profile mapping before considering any free lower-numbered slot.
        for (slot in 0 until EmbeddedBrowserSlots.COUNT) {
            val row = snapshot[slot] ?: continue
            if (row.opt("nonce") == nonce) {
                return slot.takeIf { row.opt("profile") == profile && !row.optBoolean("cancelled") &&
                    (pending(row) || row.optBoolean("claimed")) }
            }
        }
        val assigned = (0 until EmbeddedBrowserSlots.COUNT).firstOrNull { snapshot[it]?.opt("profile") == profile }
        if (assigned != null) {
            val lease = tryLease(context, assigned) ?: return null
            return lease.use {
                val row = readState(context, assigned)
                if (!browserGone(context, assigned) || pending(row)) return null
                val next = JSONObject().put("profile", profile).put("nonce", nonce)
                    .put("issuedAt", SystemClock.elapsedRealtime()).put("claimed", false).put("assignmentOnly", true)
                atomicWrite(state(context, assigned), next.toString())
                assigned
            }
        }
        for (slot in 0 until EmbeddedBrowserSlots.COUNT) {
            val lease = tryLease(context, slot) ?: continue
            val available = lease.use {
                val row = readState(context, slot)
                if (!browserGone(context, slot) || pending(row)) false
                else {
                    atomicWrite(state(context, slot), JSONObject().put("profile", profile).put("nonce", nonce)
                        .put("issuedAt", SystemClock.elapsedRealtime()).put("claimed", false)
                        .put("assignmentOnly", true).toString())
                    true
                }
            }
            if (available) return slot
        }
        return null
    }

    fun hasAvailableSlot(context: Context): Boolean {
        if (inBrowserProcess(context)) return false
        return (0 until EmbeddedBrowserSlots.COUNT).any { slot ->
            val lease = tryLease(context, slot) ?: return@any false
            lease.use { browserGone(context, slot) && !pending(readState(context, slot)) }
        }
    }

    fun closeTargets(context: Context, profile: String?): List<EmbeddedCloseRequest> {
        require(profile == null || opaqueId.matches(profile))
        return (0 until EmbeddedBrowserSlots.COUNT).mapNotNull { slot ->
            val row = record(context, slot) ?: return@mapNotNull null
            if ((profile != null && row.opt("profile") != profile) ||
                (!pending(row) && browserGone(context, slot))) return@mapNotNull null
            runCatching { EmbeddedCloseRequest.fromRecord(row, slot) }.getOrNull()
        }
    }

    fun closeTarget(context: Context, profile: String?): EmbeddedCloseRequest? = closeTargets(context, profile).firstOrNull()

    fun reserve(context: Context, launch: EmbeddedLaunch): Int {
        val slot = assignSlot(context, launch.server.profile, launch.nonce)
            ?: throw IllegalStateException("Browser slots are busy")
        val lease = tryLease(context, slot) ?: throw IllegalStateException("Browser slot is busy")
        lease.use {
            val row = readState(context, slot)
            check(browserGone(context, slot) && (row?.optBoolean("assignmentOnly") == true || !pending(row)))
            atomicWrite(state(context, slot), JSONObject().put("nonce", launch.nonce)
                .put("profile", launch.server.profile).put("issuedAt", SystemClock.elapsedRealtime())
                .put("launchDigest", launch.digest()).put("claimed", false).toString())
        }
        return slot
    }

    /** A matching live service occupies one exact slot. False means this exact request was already sent. */
    fun reserveTask(context: Context, launch: EmbeddedLaunch, digest: String, alreadySent: Boolean): Boolean {
        val slot = assignSlot(context, launch.server.profile, launch.nonce)
            ?: throw IllegalStateException("Browser slots are busy")
        val lease = tryLease(context, slot) ?: run {
            val row = readPublishedState(context, slot)
            check(alreadySent && row != null && matches(row, launch) && row.opt("taskDigest") == digest &&
                !row.optBoolean("cancelled") && (row.optBoolean("claimed") || pending(row))) { "Browser slot is busy" }
            return false
        }
        return lease.use {
            val row = readState(context, slot)
            val servicePid = (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
                .runningAppProcesses?.singleOrNull { it.uid == Process.myUid() &&
                    it.processName == EmbeddedBrowserSlots.processName(context, slot) }?.pid
            if (pending(row)) {
                checkNotNull(row)
                if (matches(row, launch)) {
                    if (row.optBoolean("assignmentOnly") && !row.has("taskDigest")) {
                        val next = JSONObject().put("nonce", launch.nonce).put("profile", launch.server.profile)
                            .put("issuedAt", SystemClock.elapsedRealtime()).put("claimed", false).put("taskDigest", digest)
                        if (servicePid != null) next.put("servicePid", servicePid)
                        atomicWrite(state(context, slot), next.toString())
                        return@use true
                    }
                    check(row.opt("taskDigest") == digest)
                    check(!row.has("servicePid") || servicePid == null || row.getInt("servicePid") == servicePid)
                    return@use !alreadySent
                }
                check(row.has("taskDigest") && row.has("servicePid") && servicePid != null &&
                    row.getInt("servicePid") != servicePid) { "Browser slot is busy" }
            }
            check(browserGone(context, slot) && row?.opt("nonce") != launch.nonce)
            val next = JSONObject().put("nonce", launch.nonce).put("profile", launch.server.profile)
                .put("issuedAt", SystemClock.elapsedRealtime()).put("claimed", false).put("taskDigest", digest)
            if (servicePid != null) next.put("servicePid", servicePid)
            atomicWrite(state(context, slot), next.toString())
            true
        }
    }

    private fun matches(record: JSONObject, launch: EmbeddedLaunch): Boolean =
        record.opt("nonce") == launch.nonce && record.opt("profile") == launch.server.profile

    /** A matching live service already occupies this exact slot; its lock excludes other owners. */
    fun presentable(context: Context, token: String): Boolean {
        for (slot in 0 until EmbeddedBrowserSlots.COUNT) {
            fun live(row: JSONObject?, held: Boolean): Boolean = row != null && row.has("taskDigest") &&
                row.opt("nonce") == token && !row.optBoolean("cancelled") &&
                (pending(row) || (held && row.optBoolean("claimed")))
            val lease = tryLease(context, slot)
            if (lease == null) {
                if (live(readPublishedState(context, slot), true)) return true
            } else if (lease.use { live(readState(context, slot), false) }) return true
        }
        return false
    }

    /** An OPEN restored by Android is not itself authorization to create an owner. */
    fun isReserved(context: Context, launch: EmbeddedLaunch): Boolean = runCatching {
        val slot = processSlot(context)
        val lease = tryLease(context, slot) ?: return false
        lease.use {
            val row = readState(context, slot)
            row != null && !row.has("taskDigest") && pending(row) && matches(row, launch) &&
                row.opt("launchDigest") == launch.digest()
        }
    }.getOrDefault(false)

    /** Both claim paths run under their slot lease, retained through PID death on success. */
    fun claim(context: Context, launch: EmbeddedLaunch) {
        val slot = processSlot(context)
        val row = requireNotNull(readState(context, slot))
        check(!row.has("taskDigest") && pending(row) && matches(row, launch) &&
            row.opt("launchDigest") == launch.digest())
        publishClaim(context, row, slot)
    }

    fun claimTask(context: Context, launch: EmbeddedLaunch) {
        check(inBrowserProcess(context) && EmbeddedPageBinding.isLive(launch.nonce))
        val slot = processSlot(context)
        val row = requireNotNull(readState(context, slot))
        check(pending(row) && matches(row, launch) && row.opt("taskDigest") == launch.digest())
        check(!row.has("servicePid") || row.getInt("servicePid") == Process.myPid())
        publishClaim(context, row, slot)
    }

    private fun publishClaim(context: Context, row: JSONObject, slot: Int) {
        AtomicFile(shutdownReceipt(context, slot)).delete()
        row.put("claimed", true).put("pid", Process.myPid())
        atomicWrite(state(context, slot), row.toString())
    }

    /** Only the real GeckoRuntime.Delegate.onShutdown callback calls this writer. */
    fun recordShutdown(context: Context, launch: EmbeddedLaunch) {
        check(inBrowserProcess(context) && EmbeddedBrowserProcess.lease != null)
        val slot = processSlot(context)
        val row = requireNotNull(readState(context, slot))
        check(row.opt("profile") == launch.server.profile && row.opt("nonce") == launch.nonce)
        check(row.opt("pid") == Process.myPid() && row.getBoolean("claimed"))
        atomicWrite(shutdownReceipt(context, slot), JSONObject().put("version", 1)
            .put("profile", launch.server.profile).put("nonce", launch.nonce)
            .put("pid", Process.myPid()).put("status", "shutdown").toString())
    }

    fun readShutdownReceipt(context: Context): EmbeddedShutdownReceipt? {
        if (inBrowserProcess(context)) return null
        return (0 until EmbeddedBrowserSlots.COUNT).mapNotNull { slot ->
            val lease = tryLease(context, slot) ?: return@mapNotNull null
            lease.use {
                if (!browserGone(context, slot) || pending(context, slot)) return@use null
                val file = shutdownReceipt(context, slot)
                if (!file.exists() && !File(file.path + ".bak").exists()) return@use null
                val receipt = runCatching { AtomicFile(file).openRead().use { EmbeddedShutdownReceipt.parse(readRecord(it)) } }.getOrNull()
                    ?: return@use null
                val row = readState(context, slot)
                if (row != null && (row.opt("profile") != receipt.profile || row.opt("nonce") != receipt.nonce ||
                        row.opt("pid") != receipt.pid)) null else file.lastModified() to receipt
            }
        }.maxByOrNull { it.first }?.second
    }

    fun cancel(context: Context, nonce: String) {
        if (!opaqueId.matches(nonce)) return
        val slot = slotFor(context, nonce = nonce) ?: return
        val lease = tryLease(context, slot) ?: return
        lease.use { if (readState(context, slot)?.optString("nonce") == nonce) AtomicFile(state(context, slot)).delete() }
    }

    fun cancelPending(context: Context, profile: String? = null, nonce: String? = null): Boolean {
        require(profile == null || opaqueId.matches(profile))
        require(nonce == null || opaqueId.matches(nonce))
        var ok = true
        for (slot in 0 until EmbeddedBrowserSlots.COUNT) {
            val lease = tryLease(context, slot)
            if (lease == null) {
                val published = readPublishedState(context, slot)
                if (published != null && !published.optBoolean("claimed") &&
                    (profile == null || published.opt("profile") == profile) && (nonce == null || published.opt("nonce") == nonce)) ok = false
                continue
            }
            lease.use {
                val row = readState(context, slot)
                if (row != null && !row.optBoolean("claimed") &&
                    (profile == null || row.opt("profile") == profile) && (nonce == null || row.opt("nonce") == nonce)) {
                    atomicWrite(state(context, slot), row.put("cancelled", true).toString())
                }
            }
        }
        return ok
    }

    /** Deliver a CLOSE to the exact unclaimed generation, even when STAGE has not arrived. */
    fun retireUnowned(context: Context, target: EmbeddedCloseRequest): Boolean {
        if (processSlot(context) != target.slot) return true
        if (EmbeddedBrowserProcess.owner != null || EmbeddedBrowserProcess.claimed) return true
        val lease = tryLease(context, target.slot) ?: return false
        val stopService = lease.use {
            val record = readState(context)
            if (record == null || !target.matches(record) || record.getBoolean("claimed")) return@use false
            if (!record.optBoolean("cancelled")) atomicWrite(state(context), record.put("cancelled", true).toString())
            record.has("taskDigest") && EmbeddedPageBinding.isLive(target.nonce)
        }
        if (stopService) EmbeddedPageBinding.end(context, target.nonce)
        retireIdle(context)
        return true
    }

    /** An unclaimed process may still host a new service or be waiting for an OPEN. Give any queued
     * lifecycle callbacks their turn, then decide under the global lease and keep it through exit. */
    fun retireIdle(context: Context, stoppedToken: String? = null) {
        if (!inBrowserProcess(context) || (stoppedToken != null && !opaqueId.matches(stoppedToken))) return
        val app = context.applicationContext
        val main = Handler(Looper.getMainLooper())
        fun attempt(lockDelay: Long) {
            if (EmbeddedBrowserProcess.owner != null || EmbeddedBrowserProcess.claimed) return
            val retry = runCatching {
                val lease = tryLease(app) ?: return@runCatching lockDelay
                var retained = false
                try {
                    val record = readState(app)
                    if (stoppedToken != null && record?.opt("nonce") == stoppedToken && record.has("taskDigest") &&
                        !record.getBoolean("claimed") && !record.optBoolean("cancelled") && !EmbeddedPageBinding.isLive(stoppedToken)) {
                        atomicWrite(state(app), record.put("cancelled", true).toString())
                    }
                    if (EmbeddedPageBinding.hasHandoffs()) return@runCatching null
                    if (pending(record)) return@runCatching (requireNotNull(record).getLong("issuedAt") +
                        RESERVATION_MILLIS + 1 - SystemClock.elapsedRealtime()).coerceAtLeast(1L)
                    EmbeddedBrowserProcess.lease = lease
                    EmbeddedBrowserProcess.claimed = true
                    retained = true
                    EmbeddedBrowserProcess.exit(app)
                    null
                } finally { if (!retained) lease.close() }
            }.getOrNull()
            if (retry != null) main.postDelayed({ attempt((lockDelay * 2).coerceAtMost(500L)) }, retry)
        }
        main.post { attempt(40L) }
    }

    fun idle(context: Context): Boolean {
        if (inBrowserProcess(context)) return false
        return (0 until EmbeddedBrowserSlots.COUNT).all { slot ->
            val lease = tryLease(context, slot) ?: return@all false
            lease.use { browserGone(context, slot) && !pending(readState(context, slot)) }
        }
    }

    /** null = this profile's owner/reservation is still live; Boolean = deletion result. */
    fun clear(context: Context, id: String, expectedNonce: String?): Boolean? {
        if (!opaqueId.matches(id) || inBrowserProcess(context)) return false
        val existing = slotFor(context, profile = id)
        if (existing == null && (0 until EmbeddedBrowserSlots.COUNT).any { candidate ->
                val row = record(context, candidate)
                row?.opt("profile") == id && (pending(row) || !browserGone(context, candidate))
            }) return null
        val slot = existing ?: (0 until EmbeddedBrowserSlots.COUNT).firstOrNull { candidate ->
            val lease = tryLease(context, candidate) ?: return@firstOrNull false
            lease.use { browserGone(context, candidate) && !pending(readState(context, candidate)) }
        } ?: return null
        val lease = tryLease(context, slot) ?: return null
        return lease.use {
            val row = readState(context, slot)
            if (row?.opt("profile") == id && expectedNonce != null && row.opt("nonce") != expectedNonce) return@use false
            if (!browserGone(context, slot) || pending(row)) return@use null
            val profile = profile(context, id)
            val config = config(context, id)
            val cache = cache(context, id)
            // walkFileTree does not follow links. No path is derived from a URL or display name.
            require(profile.parentFile.canonicalFile == File(context.noBackupFilesDir.canonicalFile, "embedded-profiles"))
            require(config.parentFile.canonicalFile == File(context.noBackupFilesDir.canonicalFile, "embedded-config"))
            require(cache.parentFile.canonicalFile == context.cacheDir.canonicalFile)
            deleteTree(profile)
            deleteTree(cache)
            listOf(config, File(config.path + ".bak"), File(config.path + ".new")).forEach(::deleteTree)
            if (readState(context, slot)?.optString("profile") == id) AtomicFile(state(context, slot)).delete()
            !Files.exists(profile.toPath(), LinkOption.NOFOLLOW_LINKS) &&
                !Files.exists(cache.toPath(), LinkOption.NOFOLLOW_LINKS) &&
                !Files.exists(config.toPath(), LinkOption.NOFOLLOW_LINKS) &&
                !File(config.path + ".bak").exists() && !File(config.path + ".new").exists()
        }
    }

    private fun deleteTree(file: File) {
        if (!Files.exists(file.toPath(), LinkOption.NOFOLLOW_LINKS)) return
        Files.walkFileTree(file.toPath(), object : SimpleFileVisitor<Path>() {
            override fun visitFile(path: Path, attrs: BasicFileAttributes): FileVisitResult {
                Files.delete(path)
                return FileVisitResult.CONTINUE
            }
            override fun postVisitDirectory(path: Path, error: IOException?): FileVisitResult {
                if (error != null) throw error
                Files.delete(path)
                return FileVisitResult.CONTINUE
            }
        })
    }

    fun atomicWrite(file: File, value: String) {
        require(file.parentFile?.let { it.isDirectory || it.mkdirs() } == true)
        val atomic = AtomicFile(file)
        val stream = atomic.startWrite()
        try {
            stream.write(value.toByteArray(Charsets.UTF_8))
            stream.fd.sync()
            atomic.finishWrite(stream)
        } catch (error: Exception) {
            atomic.failWrite(stream)
            throw error
        }
    }
}
