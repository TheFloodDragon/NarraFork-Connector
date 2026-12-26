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

/** Manager-only entry points. This object never creates a Gecko runtime or opens nativeCore. */
internal object EmbeddedBrowserHost {
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    // Only a digest, never an Activity or a launch snapshot. Duplicate manager callbacks are benign.
    private var lastStage: String? = null

    /** Called after the manager has received the private page binding's acknowledgement. */
    @Synchronized
    fun stage(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy, token: String): Boolean {
        if (!opaqueId.matches(token) || !EmbeddedPageBinding.holdsGrant(token) || EmbeddedProfiles.inBrowserProcess(activity)) return false
        return try {
            val ui = (activity as? MainActivity)?.ui
            val launch = EmbeddedLaunch.create(server, servers, proxy, ui?.theme, ui?.language, token)
            val digest = launch.digest()
            if (!EmbeddedProfiles.reserveTask(activity, launch, digest, lastStage == digest)) return true
            try {
                val request = Intent(activity, EmbeddedBrowserControlReceiver::class.java)
                    .setAction(activity.packageName + ".embedded.STAGE")
                    .putExtra(EmbeddedLaunch.TOKEN, token).putExtra(EmbeddedLaunch.EXTRA, launch.encode())
                EmbeddedProxySource.attach(activity, request, launch.proxy)
                EmbeddedCredentialSource.attach(activity, request, launch, managed = true)
                activity.sendBroadcast(request, activity.packageName + ".permission.ENGINE_CONTROL")
            } catch (error: Exception) {
                EmbeddedProfiles.cancelPending(activity, server.profile, token)
                throw error
            }
            lastStage = digest
            true
        } catch (_: Exception) { false }
    }

    /** User-initiated display only. No URL, snapshot, reservation or navigation is replayed here. */
    fun present(activity: Activity, token: String): Boolean {
        if (!opaqueId.matches(token) || activity.isFinishing || activity.isDestroyed || !activity.hasWindowFocus() ||
            !EmbeddedPageBinding.holdsGrant(token) || EmbeddedProfiles.inBrowserProcess(activity)) return false
        return try {
            if (!EmbeddedProfiles.presentable(activity, token)) return false
            activity.startActivity(Intent(activity, EmbeddedBrowserActivity::class.java)
                .setAction(activity.packageName + ".embedded.PRESENT").putExtra(EmbeddedLaunch.TOKEN, token)
                .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_REORDER_TO_FRONT))
            true
        } catch (_: Exception) { false }
    }

    fun stopTask(context: Context, token: String) {
        if (!opaqueId.matches(token) || EmbeddedProfiles.inBrowserProcess(context)) return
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
        val intent = Intent(context, EmbeddedBrowserActivity::class.java)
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
        val target = runCatching { EmbeddedProfiles.closeTarget(app, profile) }.getOrElse {
            main.post { done(false) }
            return
        }
        if (target != null) sendClose(app, target)
        worker.execute {
            val result = try {
                var deleted = false
                while (SystemClock.elapsedRealtime() < deadline) {
                    // null means busy; a deletion error or incomplete deletion is not retried as busy.
                    val attempt = EmbeddedProfiles.clear(app, profile, target?.nonce)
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
            // Even an application-wide close addresses only the generation present at this call.
            val target = EmbeddedProfiles.closeTarget(context, profile) ?: return
            sendClose(context, target)
        }
    }

    private fun sendClose(context: Context, target: EmbeddedCloseRequest) {
        runCatching {
            val cancelled = EmbeddedProfiles.cancelPending(context, target.profile, target.nonce)
            if (cancelled && EmbeddedProfiles.browserGone(context)) return
            val request = Intent(context, EmbeddedBrowserControlReceiver::class.java)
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
internal data class EmbeddedCloseRequest(val profile: String, val nonce: String) {
    init { require(opaqueId.matches(profile) && opaqueId.matches(nonce)) }

    fun matches(profile: String, nonce: String) = this.profile == profile && this.nonce == nonce

    fun matches(record: JSONObject?) = record != null &&
        record.opt("profile") == profile && record.opt("nonce") == nonce

    companion object {
        fun fromRecord(record: JSONObject): EmbeddedCloseRequest = EmbeddedCloseRequest(
            record.get("profile") as? String ?: throw IllegalArgumentException(),
            record.get("nonce") as? String ?: throw IllegalArgumentException(),
        )
    }
}

/** Only a non-exported, signature-permission receiver in :embeddedbrowser may use this. */
class EmbeddedBrowserControlReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        if (!EmbeddedProfiles.inBrowserProcess(context)) return
        val app = context.applicationContext
        when (intent.action) {
            context.packageName + ".embedded.STAGE" -> {
                val launch = runCatching { EmbeddedLaunch.fromStage(context, intent) }.getOrNull() ?: return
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
                    EmbeddedLaunch.envelope(context, intent, EmbeddedBrowserControlReceiver::class.java,
                        "CLOSE", setOf("profile", "nonce"))
                    EmbeddedCloseRequest(requireNotNull(intent.getStringExtra("profile")),
                        requireNotNull(intent.getStringExtra("nonce")))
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

internal data class EmbeddedLaunch(
    val server: Server,
    val mounts: List<String>,
    val proxy: HostProxy,
    val nonce: String,
    val theme: String,
    val language: String,
) {
    fun encode(): String = JSONObject()
        .put("version", 1)
        .put("server", JSONObject().put("id", server.id).put("name", server.name)
            .put("url", server.url).put("profile", server.profile).put("epoch", server.epoch).put("warnHttp", server.warnHttp))
        .put("mounts", JSONArray(mounts)).put("proxy", proxy.json())
        .put("nonce", nonce).put("theme", theme).put("language", language).toString()

    // Bind the entire approved snapshot without persisting URLs or proxy settings in the reservation.
    fun digest(): String = android.util.Base64.encodeToString(
        MessageDigest.getInstance("SHA-256").digest(encode().toByteArray(Charsets.UTF_8)), android.util.Base64.NO_WRAP,
    )

    companion object {
        const val EXTRA = "dev.narrafork.connector.embedded.LAUNCH"
        const val TOKEN = "token"
        private val languages = Regex("(?:system|[a-zA-Z]{2,8}(?:-[a-zA-Z0-9]{1,8})*)")

        fun create(
            server: Server, servers: List<Server>, proxy: HostProxy, theme: String?, language: String?,
            nonce: String = UUID.randomUUID().toString().replace("-", ""),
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
            val launch = EmbeddedLaunch(
                server.copy(user = null), servers.map { it.url }, HostProxy.parse(proxy.json()),
                nonce, theme ?: "system", language ?: "system",
            )
            // One decoder defines the trust boundary for both local creation and incoming intents.
            return decode(launch.encode())
        }

        fun decode(value: String): EmbeddedLaunch {
            require(value.length in 1..131072)
            val root = JSONObject(value)
            exactKeys(root, setOf("version", "server", "mounts", "proxy", "nonce", "theme", "language"))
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
            require(opaqueId.matches(nonce) && theme in setOf("system", "light", "dark"))
            require(language.length <= 64 && languages.matches(language))
            return EmbeddedLaunch(
                Server(id, name, url, profile, true, epoch.toLong(), null, null, warnHttp = showHttpWarning(url, row)), mounts,
                HostProxy.parse(root.getJSONObject("proxy")), nonce, theme, language,
            )
        }

        internal fun envelope(context: Context, intent: Intent, component: Class<*>, action: String, keys: Set<String>) {
            require(intent.component == ComponentName(context, component) && intent.action == context.packageName + ".embedded." + action)
            require(intent.`package` == null || intent.`package` == context.packageName)
            require(intent.data == null && intent.type == null && intent.clipData == null && intent.selector == null)
            require(intent.categories.isNullOrEmpty() && intent.extras?.keySet() == keys)
        }

        fun fromIntent(context: Context, intent: Intent): EmbeddedLaunch {
            val launch = decode(requireNotNull(intent.getStringExtra(EXTRA)))
            envelope(context, intent, EmbeddedBrowserActivity::class.java, "OPEN", launch.extraKeys(intent))
            return launch
        }

        fun fromStage(context: Context, intent: Intent): EmbeddedLaunch {
            val launch = decode(requireNotNull(intent.getStringExtra(EXTRA)))
            envelope(context, intent, EmbeddedBrowserControlReceiver::class.java, "STAGE", launch.extraKeys(intent) + TOKEN)
            val token = requireNotNull(intent.getStringExtra(TOKEN))
            require(opaqueId.matches(token))
            return launch.also { require(it.nonce == token) }
        }

        private fun EmbeddedLaunch.extraKeys(intent: Intent): Set<String> {
            val keys = if (proxy.hasCredentials) setOf(EXTRA, EmbeddedProxySource.EXTRA) else setOf(EXTRA)
            if (!intent.hasExtra(EmbeddedCredentialSource.EXTRA)) return keys
            require(intent.extras?.getBinder(EmbeddedCredentialSource.EXTRA) != null)
            return keys + EmbeddedCredentialSource.EXTRA
        }

        fun presentation(context: Context, intent: Intent): String? = runCatching {
            envelope(context, intent, EmbeddedBrowserActivity::class.java, "PRESENT", setOf(TOKEN))
            requireNotNull(intent.getStringExtra(TOKEN)).also { require(opaqueId.matches(it)) }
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
    private var localLease: EmbeddedProfileLease? = null
    private fun state(context: Context) = File(context.noBackupFilesDir, "embedded-engine-state.json")
    private fun shutdownReceipt(context: Context) = File(context.noBackupFilesDir, "embedded-engine-shutdown.json")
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

    fun inBrowserProcess(context: Context): Boolean {
        val name = if (Build.VERSION.SDK_INT >= 28) Application.getProcessName() else {
            (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
                .runningAppProcesses?.firstOrNull { it.pid == Process.myPid() }?.processName
        }
        return name == context.packageName + ":embeddedbrowser"
    }

    /** Missing process visibility is not evidence that the browser is gone. */
    fun browserGone(context: Context): Boolean {
        val processes = (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
            .runningAppProcesses ?: return false
        return processes.none {
            it.uid == Process.myUid() && it.processName == context.packageName + ":embeddedbrowser"
        }
    }

    @Synchronized
    fun tryLease(context: Context): EmbeddedProfileLease? {
        // Do not open/close a second descriptor for the lock inode while this JVM owns it.
        // This also serializes the manager UI against its asynchronous cleanup worker.
        if (localLease != null) return null
        val file = RandomAccessFile(File(context.noBackupFilesDir, "embedded-engine.lock"), "rw")
        try {
            val lock = try { file.channel.tryLock() } catch (_: OverlappingFileLockException) { null }
            if (lock != null) return EmbeddedProfileLease(file, lock) {
                synchronized(this) { localLease = null }
            }.also { localLease = it }
            file.close()
            return null
        } catch (error: Exception) {
            file.close()
            throw error
        }
    }

    private fun readState(context: Context): JSONObject? {
        val file = state(context)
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
    private fun readPublishedState(context: Context): JSONObject? {
        val file = state(context)
        for (candidate in listOf(file, File(file.path + ".bak"))) {
            val record = runCatching { candidate.inputStream().use(::readRecord) }.getOrNull()
            if (record != null) return record
        }
        return null
    }

    private fun pending(context: Context): Boolean = pending(readState(context))

    private fun pending(record: JSONObject?): Boolean {
        if (record == null || record.getBoolean("claimed") || record.optBoolean("cancelled")) return false
        val age = SystemClock.elapsedRealtime() - record.getLong("issuedAt")
        return age in 0..RESERVATION_MILLIS
    }

    fun closeTarget(context: Context, profile: String?): EmbeddedCloseRequest? {
        require(profile == null || opaqueId.matches(profile))
        val lease = tryLease(context)
        val record = if (lease != null) lease.use { readState(context) } else readPublishedState(context)
        val target = record?.let(EmbeddedCloseRequest::fromRecord) ?: return null
        return target.takeIf { profile == null || target.profile == profile }
    }

    fun reserve(context: Context, launch: EmbeddedLaunch) {
        val lease = tryLease(context) ?: throw IllegalStateException("Browser is busy")
        lease.use {
            check(browserGone(context) && !pending(context))
            atomicWrite(state(context), JSONObject().put("nonce", launch.nonce)
                .put("profile", launch.server.profile).put("issuedAt", SystemClock.elapsedRealtime())
                .put("launchDigest", launch.digest()).put("claimed", false).toString())
        }
    }

    /** A matching live service already occupies the browser PID; the OS lease, not an absent PID,
     * excludes real runtime owners here. False means this exact request was already sent. */
    fun reserveTask(context: Context, launch: EmbeddedLaunch, digest: String, alreadySent: Boolean): Boolean {
        val lease = tryLease(context) ?: run {
            val record = readPublishedState(context)
            check(alreadySent && record != null && matches(record, launch) && record.opt("taskDigest") == digest &&
                !record.optBoolean("cancelled") && (record.optBoolean("claimed") || pending(record))) { "Browser is busy" }
            return false // The previous send for this exact snapshot needs no second navigation.
        }
        return lease.use {
            val record = readState(context)
            val servicePid = (context.getSystemService(Context.ACTIVITY_SERVICE) as ActivityManager)
                .runningAppProcesses?.singleOrNull { it.uid == Process.myUid() &&
                    it.processName == context.packageName + ":embeddedbrowser" }?.pid
            if (pending(record)) {
                checkNotNull(record)
                if (matches(record, launch)) {
                    check(record.opt("taskDigest") == digest)
                    check(!record.has("servicePid") || servicePid == null || record.getInt("servicePid") == servicePid)
                    return@use !alreadySent
                }
                // Only positive evidence of a new PID can supersede an unexpired managed reservation.
                // No process visibility, or an ordinary OPEN waiting to claim, fails closed.
                check(record.has("taskDigest") && record.has("servicePid") && servicePid != null &&
                    record.getInt("servicePid") != servicePid) { "Browser is busy" }
            }
            check(record?.opt("nonce") != launch.nonce) // Never revive a cancelled, claimed or expired token.
            val next = JSONObject().put("nonce", launch.nonce).put("profile", launch.server.profile)
                .put("issuedAt", SystemClock.elapsedRealtime()).put("claimed", false).put("taskDigest", digest)
            if (servicePid != null) next.put("servicePid", servicePid)
            atomicWrite(state(context), next.toString())
            true
        }
    }

    private fun matches(record: JSONObject, launch: EmbeddedLaunch): Boolean =
        record.opt("nonce") == launch.nonce && record.opt("profile") == launch.server.profile

    /** Called with an acknowledged, live page Binder in the manager. A claimed record with a
     * free OS lease is a dead runtime; only an unexpired STAGE or a lock-owning owner may be shown. */
    fun presentable(context: Context, token: String): Boolean {
        fun live(record: JSONObject?, held: Boolean): Boolean = record != null && record.has("taskDigest") &&
            record.opt("nonce") == token && !record.optBoolean("cancelled") &&
            (pending(record) || (held && record.optBoolean("claimed")))
        val free = tryLease(context) ?: return live(readPublishedState(context), true)
        return free.use { live(readState(context), false) }
    }

    /** An OPEN restored by Android is not itself authorization to create an owner. */
    fun isReserved(context: Context, launch: EmbeddedLaunch): Boolean = runCatching {
        val lease = tryLease(context) ?: return false
        lease.use {
            val record = readState(context)
            record != null && !record.has("taskDigest") && pending(record) && matches(record, launch) &&
                record.opt("launchDigest") == launch.digest()
        }
    }.getOrDefault(false)

    /** Both claim paths run under the caller's global lease, retained through PID death on success. */
    fun claim(context: Context, launch: EmbeddedLaunch) {
        val record = requireNotNull(readState(context))
        check(!record.has("taskDigest") && pending(record) && matches(record, launch) &&
            record.opt("launchDigest") == launch.digest())
        publishClaim(context, record)
    }

    fun claimTask(context: Context, launch: EmbeddedLaunch) {
        check(inBrowserProcess(context) && EmbeddedPageBinding.isLive(launch.nonce))
        val record = requireNotNull(readState(context))
        check(pending(record) && matches(record, launch) && record.opt("taskDigest") == launch.digest())
        check(!record.has("servicePid") || record.getInt("servicePid") == Process.myPid())
        publishClaim(context, record)
    }

    private fun publishClaim(context: Context, record: JSONObject) {
        AtomicFile(shutdownReceipt(context)).delete()
        record.put("claimed", true).put("pid", Process.myPid())
        atomicWrite(state(context), record.toString())
    }

    /** Only the real GeckoRuntime.Delegate.onShutdown callback calls this writer. */
    fun recordShutdown(context: Context, launch: EmbeddedLaunch) {
        check(inBrowserProcess(context) && EmbeddedBrowserProcess.lease != null)
        val record = requireNotNull(readState(context))
        check(record.opt("profile") == launch.server.profile && record.opt("nonce") == launch.nonce)
        check(record.opt("pid") == Process.myPid() && record.getBoolean("claimed"))
        atomicWrite(shutdownReceipt(context), JSONObject().put("version", 1)
            .put("profile", launch.server.profile).put("nonce", launch.nonce)
            .put("pid", Process.myPid()).put("status", "shutdown").toString())
    }

    fun readShutdownReceipt(context: Context): EmbeddedShutdownReceipt? {
        if (inBrowserProcess(context)) return null
        val lease = tryLease(context) ?: return null
        return lease.use {
            if (!browserGone(context) || pending(context)) return@use null
            val file = shutdownReceipt(context)
            if (!file.exists() && !File(file.path + ".bak").exists()) return@use null
            val receipt = AtomicFile(file).openRead().use { EmbeddedShutdownReceipt.parse(readRecord(it)) }
            val state = readState(context)
            if (state != null && (state.opt("profile") != receipt.profile ||
                    state.opt("nonce") != receipt.nonce || state.opt("pid") != receipt.pid)) return@use null
            receipt
        }
    }

    fun cancel(context: Context, nonce: String) {
        val lease = tryLease(context) ?: return
        lease.use {
            if (readState(context)?.optString("nonce") == nonce) AtomicFile(state(context)).delete()
        }
    }

    fun cancelPending(context: Context, profile: String? = null, nonce: String? = null): Boolean {
        require(profile == null || opaqueId.matches(profile))
        require(nonce == null || opaqueId.matches(nonce))
        val lease = tryLease(context) ?: return false
        return lease.use {
            val record = readState(context)
            if (record != null && !record.getBoolean("claimed") &&
                (profile == null || record.opt("profile") == profile) &&
                (nonce == null || record.opt("nonce") == nonce)
            ) {
                // Keep a tombstone so an already-dispatched Activity cannot claim this launch.
                atomicWrite(state(context), record.put("cancelled", true).toString())
            }
            true
        }
    }

    /** Deliver a CLOSE to the exact unclaimed generation, even when STAGE has not arrived. */
    fun retireUnowned(context: Context, target: EmbeddedCloseRequest): Boolean {
        if (EmbeddedBrowserProcess.owner != null || EmbeddedBrowserProcess.claimed) return true
        val lease = tryLease(context) ?: return false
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
        val lease = tryLease(context) ?: return false
        return lease.use { browserGone(context) && !pending(context) }
    }

    /** null = an owner/reservation is still live; Boolean = the actual deletion result. */
    fun clear(context: Context, id: String, expectedNonce: String?): Boolean? {
        if (!opaqueId.matches(id) || inBrowserProcess(context)) return false
        val lease = tryLease(context) ?: return null
        return lease.use {
            val record = readState(context)
            // A cleanup queued for an older launch must never erase a new launch's data.
            if (record?.opt("profile") == id && record.opt("nonce") != expectedNonce) return@use false
            if (!browserGone(context) || pending(record)) return@use null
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
            if (readState(context)?.optString("profile") == id) AtomicFile(state(context)).delete()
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
