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
import java.util.UUID
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject

/** Manager-only entry points. This object never creates a Gecko runtime or opens nativeCore. */
internal object EmbeddedBrowserHost {
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())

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
        EmbeddedProfiles.reserve(context, launch)
        return Intent(context, EmbeddedBrowserActivity::class.java)
            .setAction(context.packageName + ".embedded.OPEN")
            .putExtra(EmbeddedLaunch.EXTRA, launch.encode())
            .addFlags(Intent.FLAG_ACTIVITY_EXCLUDE_FROM_RECENTS or Intent.FLAG_ACTIVITY_NO_HISTORY)
            .apply { if (context !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK) }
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
        if (
            intent.action != context.packageName + ".embedded.CLOSE" ||
                intent.component != ComponentName(context, EmbeddedBrowserControlReceiver::class.java) ||
                intent.data != null || intent.clipData != null || intent.selector != null ||
                !intent.categories.isNullOrEmpty() || !EmbeddedProfiles.inBrowserProcess(context)
        ) return
        val target = runCatching {
            require(intent.extras?.keySet() == setOf("profile", "nonce"))
            EmbeddedCloseRequest(requireNotNull(intent.getStringExtra("profile")),
                requireNotNull(intent.getStringExtra("nonce")))
        }.getOrNull() ?: return
        dispatch(context.applicationContext, target, SystemClock.elapsedRealtime() + 2000)
    }

    private fun dispatch(context: Context, target: EmbeddedCloseRequest, deadline: Long) {
        val active = EmbeddedBrowserProcess.activity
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
    var activity: EmbeddedBrowserActivity? = null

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
            .put("url", server.url).put("profile", server.profile).put("epoch", server.epoch))
        .put("mounts", JSONArray(mounts)).put("proxy", proxy.json())
        .put("nonce", nonce).put("theme", theme).put("language", language).toString()

    companion object {
        const val EXTRA = "dev.narrafork.connector.embedded.LAUNCH"
        private val languages = Regex("(?:system|[a-zA-Z]{2,8}(?:-[a-zA-Z0-9]{1,8})*)")

        fun create(
            server: Server, servers: List<Server>, proxy: HostProxy, theme: String?, language: String?,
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
                UUID.randomUUID().toString().replace("-", ""), theme ?: "system", language ?: "system",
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
            exactKeys(row, setOf("id", "name", "url", "profile", "epoch"))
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
                Server(id, name, url, profile, true, epoch.toLong(), null, null), mounts,
                HostProxy.parse(root.getJSONObject("proxy")), nonce, theme, language,
            )
        }

        fun fromIntent(context: Context, intent: Intent): EmbeddedLaunch {
            require(intent.component == ComponentName(context, EmbeddedBrowserActivity::class.java))
            require(intent.action == context.packageName + ".embedded.OPEN")
            require(intent.data == null && intent.clipData == null && intent.selector == null)
            require(intent.categories.isNullOrEmpty())
            require(intent.extras?.keySet() == setOf(EXTRA))
            return decode(requireNotNull(intent.getStringExtra(EXTRA)))
        }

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
                .put("claimed", false).toString())
        }
    }

    /** Called only while a runtime lease is held; that lease will never be closed in this PID. */
    fun claim(context: Context, launch: EmbeddedLaunch) {
        val record = requireNotNull(readState(context))
        check(pending(context) && record.getString("nonce") == launch.nonce)
        check(record.getString("profile") == launch.server.profile)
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

    /** Handles a receiver-created process without an Activity. A stale message can neither
     * cancel a newer reservation nor terminate the process that is about to claim it. */
    fun retireUnowned(context: Context, target: EmbeddedCloseRequest): Boolean {
        if (EmbeddedBrowserProcess.activity != null || EmbeddedBrowserProcess.claimed) return true
        val lease = tryLease(context) ?: return false
        var retained = false
        try {
            val record = readState(context)
            if (pending(record) && !target.matches(record)) return true
            if (target.matches(record) && record?.getBoolean("claimed") == false) {
                atomicWrite(state(context), record.put("cancelled", true).toString())
            }
            // With no live reservation, this is an empty process started by an old broadcast.
            // Retain the global lock through exit, preventing a reserve-to-exit race.
            EmbeddedBrowserProcess.claimed = true
            EmbeddedBrowserProcess.lease = lease
            retained = true
            Handler(Looper.getMainLooper()).post { EmbeddedBrowserProcess.exit(context) }
            return true
        } finally {
            if (!retained) lease.close()
        }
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
