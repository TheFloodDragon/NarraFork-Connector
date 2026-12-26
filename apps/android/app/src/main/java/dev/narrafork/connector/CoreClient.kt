package dev.narrafork.connector

import android.content.Context
import android.os.Handler
import android.os.Looper
import org.json.JSONObject
import java.io.Closeable
import java.io.File
import java.nio.ByteBuffer
import java.nio.CharBuffer
import java.nio.charset.CharacterCodingException
import java.nio.charset.CodingErrorAction
import java.util.concurrent.ArrayBlockingQueue
import java.util.concurrent.Executor
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.SynchronousQueue
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit

// Resolved by name in the two shared libraries; never bound to a WebView.
internal object CoreBindings {
    external fun initVerifier(application: Context): Boolean
    external fun open(directory: ByteArray, proxyKey: ByteArray? = null): Long
    external fun request(handle: Long, json: ByteArray): ByteArray
    external fun nativeRequest(handle: Long, json: ByteArray): ByteArray
    external fun close(handle: Long)
    external fun authenticate(h: Long, id: ByteArray, epoch: Long, user: ByteArray, pass: ByteArray, consent: Boolean): Int
    external fun mfa(h: Long, id: ByteArray, epoch: Long, method: Int, code: ByteArray, consent: Boolean): Int
    external fun restore(h: Long, id: ByteArray, epoch: Long, token: ByteArray, consent: Boolean): Int
    external fun webviewSession(h: Long, id: ByteArray, epoch: Long, profile: ByteArray, mount: ByteArray,
                               token: ByteArray, consent: Boolean): Int
    external fun startupRestore(h: Long, id: ByteArray, epoch: Long, attempt: Long, token: ByteArray): Int
    external fun startupAuthenticate(h: Long, id: ByteArray, epoch: Long, attempt: Long,
                                     user: ByteArray, pass: ByteArray): Int
    external fun credentialsSaved(h: Long, id: ByteArray, epoch: Long, hasUsername: Boolean,
                                 hasPassword: Boolean, consent: Boolean): Int
    external fun cancelAuth(h: Long, id: ByteArray, epoch: Long): Int
    external fun retireWebSession(h: Long, id: ByteArray, epoch: Long, digest: ByteArray): Int
    external fun authFence(h: Long, id: ByteArray, epoch: Long): Long
    external fun authenticateGuarded(h: Long, id: ByteArray, epoch: Long, fence: Long, user: ByteArray,
                                     pass: ByteArray, consent: Boolean): Int
    external fun restoreGuarded(h: Long, id: ByteArray, epoch: Long, fence: Long, token: ByteArray, consent: Boolean): Int
    external fun webviewSessionGuarded(h: Long, id: ByteArray, epoch: Long, fence: Long, profile: ByteArray,
                                      mount: ByteArray, token: ByteArray, consent: Boolean): Int
    external fun cacheKey(h: Long, id: ByteArray, epoch: Long, key: ByteArray, consent: Boolean): Int
    external fun copySession(h: Long, id: ByteArray, epoch: Long, consent: Boolean): ByteArray?
    external fun copyProxyCredentials(h: Long): ByteArray?
    external fun receiveAttachment(h: Long, id: ByteArray, epoch: Long, profile: ByteArray, target: ByteArray,
                                   ticket: Boolean, fd: Int, live: java.util.concurrent.atomic.AtomicBoolean): ByteArray?
}

internal object CoreUtf8 {
    fun encode(value: String): ByteArray {
        val bytes = Charsets.UTF_8.newEncoder().onMalformedInput(CodingErrorAction.REPORT)
            .onUnmappableCharacter(CodingErrorAction.REPORT).encode(CharBuffer.wrap(value))
        return ByteArray(bytes.remaining()).also { bytes.get(it) }
    }

    fun decode(bytes: ByteArray): String = Charsets.UTF_8.newDecoder()
        .onMalformedInput(CodingErrorAction.REPORT).onUnmappableCharacter(CodingErrorAction.REPORT)
        .decode(ByteBuffer.wrap(bytes)).toString()
}

// Close invalidates callbacks already waiting on the main queue. Callbacks may close reentrantly.
internal class CoreQueue(private val serial: Executor, private val main: Executor, private val io: Executor = serial) {
    private val gate = Any()
    @Volatile private var closed = false
    private class Ticket(val server: String, val paneHandle: Long?) { @Volatile var cancelled = false }
    private val tickets = mutableSetOf<Ticket>() // gate; includes results waiting on the main looper
    private var leases = 0 // serial executor only
    private var releaseWhenIdle: (() -> Unit)? = null

    fun revoke(server: String? = null, paneHandle: Long? = null) = synchronized(gate) {
        tickets.filter { (server == null || server == it.server) && (paneHandle == null || paneHandle == it.paneHandle) }
            .forEach { it.cancelled = true }
    }

    private fun <T> deliver(result: T, callback: (T) -> Unit, discard: (T) -> Unit, ticket: Ticket? = null,
                            onCancelled: () -> Unit = {}) {
        try {
            main.execute {
                try {
                    synchronized(gate) {
                        if (ticket != null) tickets.remove(ticket)
                        if (!closed) {
                            if (ticket?.cancelled == true) onCancelled() else callback(result)
                        }
                    }
                } finally { discard(result) }
            }
        } catch (_: RejectedExecutionException) {
            if (ticket != null) synchronized(gate) { tickets.remove(ticket) }
            discard(result)
        }
    }

    fun <T> submit(work: () -> T, callback: (T) -> Unit, discardInput: () -> Unit = {},
                   discardResult: (T) -> Unit = {}, skipIfClosed: Boolean = true, scope: String? = null,
                   invalidate: () -> Unit = {}, onCancelled: () -> Unit = {}) {
        synchronized(gate) {
            if (closed) { discardInput(); return }
            invalidate() // Same admission gate as leases: nobody can enter between revoke and enqueue.
            val ticket = scope?.let { Ticket(it, null).also(tickets::add) }
            serial.execute {
                if ((skipIfClosed && closed) || ticket?.cancelled == true) {
                    discardInput()
                    if (ticket != null) deliver(Unit, {}, {}, ticket, onCancelled)
                    return@execute
                }
                val result = try { work() } finally { discardInput() }
                deliver(result, callback, discardResult, ticket, onCancelled)
            }
        }
    }

    // Take a handle on the ordered control executor; never hold its queue or the gate across IO.
    fun <T> lease(server: String, paneHandle: Long?, acquire: () -> Long, work: (Long) -> T,
                  failure: (Throwable) -> T, callback: (T) -> Unit, discardInput: () -> Unit = {},
                  onCancelled: () -> Unit = {}) {
        synchronized(gate) {
            if (closed) { discardInput(); return }
            val ticket = Ticket(server, paneHandle); tickets.add(ticket)
            serial.execute control@{
                fun cancelled() = synchronized(gate) {
                    if (ticket.cancelled) { tickets.remove(ticket); true } else false
                }
                fun cancelledResult() = deliver(Unit, {}, {}, ticket, onCancelled)
                fun reject(e: Throwable) { discardInput(); deliver(failure(e), callback, {}, ticket, onCancelled) }
                if (cancelled()) { discardInput(); cancelledResult(); return@control }
                val handle = try { acquire() }
                    catch (e: LinkageError) { reject(e); return@control }
                    catch (e: Exception) { reject(e); return@control }
                leases++
                try {
                    io.execute remote@{
                        try {
                            val result = try {
                                if (cancelled()) { cancelledResult(); return@remote }
                                work(handle)
                            } catch (e: LinkageError) { failure(e) } catch (e: Exception) { failure(e) }
                              finally { discardInput() }
                            deliver(result, callback, {}, ticket, onCancelled)
                        } finally { serial.execute(::endLease) }
                    }
                } catch (e: RejectedExecutionException) { endLease(); reject(e) }
            }
        }
    }

    private fun endLease() {
        check(leases > 0)
        if (--leases == 0) { val release = releaseWhenIdle; releaseWhenIdle = null; release?.invoke() }
    }

    fun close(cancelInRust: () -> Unit = {}, release: () -> Unit) = synchronized(gate) {
        if (!closed) {
            closed = true; tickets.forEach { it.cancelled = true }
            serial.execute {
                try { cancelInRust() }
                finally { if (leases == 0) release() else releaseWhenIdle = release }
            }
        }
    }
}

/** Native screens only. Responses run on the main thread; close cancels undelivered callbacks. */
internal class CoreClient(context: Context) : Closeable {
    private val app = context.applicationContext
    private val queue = CoreQueue(worker, main, io)
    @Volatile private var handle = 0L // Writes are serialized by the core worker.
    @Volatile private var closing = false
    private val restoring = mutableMapOf<Triple<String, Long, Long>, MutableList<(Int) -> Unit>>() // main Looper
    private var inForeground = false

    private companion object {
        val worker: Executor = Executors.newSingleThreadExecutor { r -> Thread(r, "connector-core").apply { isDaemon = true } }
        // No queue of passwords waiting behind slow networks. Saturation is an explicit failure.
        val io: Executor = ThreadPoolExecutor(0, 4, 30L, TimeUnit.SECONDS, SynchronousQueue(),
            { r -> Thread(r, "connector-io").apply { isDaemon = true } }, ThreadPoolExecutor.AbortPolicy())
        // Pure revocation must not wait behind the network operation it is retiring.
        // This queue is bounded and carries only scope identifiers and optional digests.
        val revocations: Executor = ThreadPoolExecutor(2, 2, 30L, TimeUnit.SECONDS, ArrayBlockingQueue(64),
            { r -> Thread(r, "connector-revoke").apply { isDaemon = true } }, ThreadPoolExecutor.AbortPolicy())
        val handler = Handler(Looper.getMainLooper())
        val main = Executor { r -> if (!handler.post(r)) throw RejectedExecutionException() }
        var loaded = false
        @Volatile var tlsInitialized = false
        const val FAILED = -1
    }

    private fun opened(): Long {
        if (handle != 0L) return handle
        if (!loaded) {
            System.loadLibrary("connector_app")
            System.loadLibrary("nf_connector_jni")
            loaded = true
        }
        // A verifier error cannot substitute a different trust store or erase offline data.
        if (!tlsInitialized) tlsInitialized = CoreBindings.initVerifier(app)
        val dir = File(app.noBackupFilesDir, "connector")
        check(dir.isDirectory || dir.mkdirs() || dir.isDirectory)
        val key = PlatformSecrets(app).proxySettingsKey()
        try {
            return CoreBindings.open(CoreUtf8.encode(dir.absolutePath), key).also { check(it != 0L); handle = it }
        } finally {
            key?.fill(0)
        }
    }

    private fun failure(code: String) = JSONObject().put("ok", false).put("error", code)

    // A trusted native adapter may copy the immutable startup credentials from a Binder thread.
    // The Rust handle lookup keeps any concurrent close from invalidating an admitted copy.
    internal fun copyActiveProxyCredentials(): ByteArray? {
        val active = handle
        if (active == 0L) return null
        return try { CoreBindings.copyProxyCredentials(active) }
        catch (_: Exception) { null }
        catch (_: LinkageError) { null }
    }

    fun request(json: JSONObject, callback: (JSONObject) -> Unit) = jsonCall(json, false, callback)
    fun nativeRequest(json: JSONObject, maySubmit: (() -> Boolean)? = null, callback: (JSONObject) -> Unit = {}) =
        jsonCall(json, true, callback, maySubmit)

    private fun jsonCall(json: JSONObject, trusted: Boolean, callback: (JSONObject) -> Unit, maySubmit: (() -> Boolean)? = null) {
        // Snapshot the mutable object before giving control back to the caller.
        val snapshot = json.toString()
        val op = json.optString("op"); val id = json.optString("serverId")
        fun revokeAffected() { when {
            trusted && op == "device.update" -> {
                val next = json.optBoolean("foreground", inForeground)
                // Do not revoke an authorized restoration on every background clock/battery tick.
                if (json.optBoolean("locked") || !json.optBoolean("online", true) || inForeground && !next ||
                    !next && !json.optBoolean("eligible", true)) queue.revoke()
                inForeground = next
            }
            trusted && (op == "device.revoke" || op == "device.scope" && !json.optBoolean("selected", true)) -> queue.revoke(id)
            !trusted && op in setOf("disconnect", "logout", "remove") -> queue.revoke(id)
            !trusted && op == "reader.release" -> wireInteger(json.opt("paneHandle"))?.let { queue.revoke(id, it) }
        } }
        fun invoke(h: Long): JSONObject {
            if (maySubmit != null && !maySubmit()) return failure("decisionCancelled")
            val bytes = CoreUtf8.encode(snapshot)
            try {
                val result = if (trusted) CoreBindings.nativeRequest(h, bytes) else CoreBindings.request(h, bytes)
                return JSONObject(CoreUtf8.decode(result))
            } finally {
                bytes.fill(0)
            }
        }
        fun error(e: Throwable) = failure(when (e) {
            is LinkageError -> "coreLibraryUnavailable"
            is CharacterCodingException -> "invalidUtf8"
            is org.json.JSONException -> "invalidCoreResponse"
            is RejectedExecutionException -> "coreBusy"
            else -> "coreUnavailable"
        })
if (trusted && op in setOf("service.notice", "service.decision", "service.decide")) {
    // Network decisions cannot block ordered lock, selection or credential revocation.
    queue.lease(id, null, ::opened, ::invoke, ::error, callback,
        onCancelled = { callback(failure("noticeCancelled")) })
} else if (!trusted && (op == "reader.view" || op == "reader.page")) {
    queue.lease(id, wireInteger(json.opt("paneHandle")), ::opened, ::invoke, ::error, callback,
        onCancelled = { callback(failure("readerCancelled")) })
} else {
            queue.submit({ try { invoke(opened()) } catch (e: LinkageError) { error(e) }
                catch (e: Exception) { error(e) } }, callback, skipIfClosed = !trusted && op != "reader.release",
                invalidate = ::revokeAffected)
        }
    }

    // Take ownership immediately. Clear originals and all worker copies, including on cancellation.
    private fun credentials(id: String, epoch: Long, consent: Boolean, vararg input: ByteArray, remote: Boolean = true,
                            callback: (Int) -> Unit, cancelled: () -> Unit = {},
                            work: (Long, ByteArray, Array<ByteArray>) -> Int) {
        val owned = Array(input.size) { ByteArray(0) }
        try { for (i in input.indices) owned[i] = input[i].copyOf() }
        catch (e: Throwable) { owned.forEach { it.fill(0) }; throw e }
        finally { input.forEach { it.fill(0) } }
        val wipe = { owned.forEach { it.fill(0) } }
        if (!consent || epoch !in 1L..9007199254740991L) {
            wipe(); queue.submit({ if (consent) FAILED else -4 }, callback); return
        }
        val invoke = { h: Long -> work(h, CoreUtf8.encode(id), owned) }
        if (remote) queue.lease(id, null, ::opened, invoke, { if (it is RejectedExecutionException) -6 else -3 }, callback, wipe, cancelled)
        else queue.submit({ try { invoke(opened()) } catch (_: LinkageError) { -3 } catch (_: Exception) { -3 } },
            callback, discardInput = wipe, scope = id, onCancelled = cancelled)
    }

    /** A local, non-secret generation capture. Never open a replacement core or read this on an IO worker. */
    fun authFence(id: String, epoch: Long): Long {
        val active = handle
        if (closing || active == 0L || epoch !in 1L..9007199254740991L || !opaqueId.matches(id)) return 0L
        val server = CoreUtf8.encode(id)
        return try {
            CoreBindings.authFence(active, server, epoch).takeIf {
                active == handle && it in 1L..9007199254740991L
            } ?: 0L
        } catch (_: Exception) { 0L } catch (_: LinkageError) { 0L }
        finally { server.fill(0) }
    }

    fun authenticate(id: String, epoch: Long, user: ByteArray, password: ByteArray, consent: Boolean,
                     expectedFence: Long = authFence(id, epoch), callback: (Int) -> Unit) =
        credentials(id, epoch, consent, user, password, callback = callback, cancelled = { callback(FAILED) }) { h, s, v ->
            if (!tlsInitialized || expectedFence !in 1L..9007199254740991L) FAILED
            else CoreBindings.authenticateGuarded(h, s, epoch, expectedFence, v[0], v[1], consent)
        }

    fun mfa(id: String, epoch: Long, method: Int, code: ByteArray, consent: Boolean,
            callback: (Int) -> Unit) = credentials(id, epoch, consent, code, callback = callback) { h, s, v ->
        if (method !in 0..255 || !tlsInitialized) FAILED else CoreBindings.mfa(h, s, epoch, method, v[0], consent)
    }

    fun restore(id: String, epoch: Long, token: ByteArray, consent: Boolean,
                expectedFence: Long = authFence(id, epoch), callback: (Int) -> Unit) {
        if (!consent) { token.fill(0); callback(-4); return }
        if (expectedFence !in 1L..9007199254740991L) { token.fill(0); callback(-2); return }
        // Coalesce only the same admitted generation. Cancellation must not attach a newer
        // operation to a stale restore even when serverId/authEpoch have not changed.
        val key = Triple(id, epoch, expectedFence)
        restoring[key]?.let { token.fill(0); it += callback; return }
        val listeners = mutableListOf(callback)
        restoring[key] = listeners
        fun finish(rc: Int) {
            if (restoring[key] !== listeners) return
            restoring.remove(key)
            listeners.forEach { it(rc) }
        }
        credentials(id, epoch, true, token, callback = ::finish, cancelled = { finish(FAILED) }) { h, s, v ->
            if (!tlsInitialized || CoreBindings.authFence(h, s, epoch) != expectedFence) -2 else {
                // A reader or a notification visit may have finished revalidation while the
                // vault was open. Never replace a freshly established, same-binding feed.
                val query = cmd("service.status", "serverId" to id)
                val state = JSONObject(CoreUtf8.decode(CoreBindings.request(h, CoreUtf8.encode(query.toString()))))
                val data = state.optJSONObject("data")
                when {
                    state.opt("ok") != true || data == null || wireInteger(data.opt("authEpoch")) != epoch -> FAILED
                    data.opt("verified") == true -> 0
                    data.opt("verified") == false -> CoreBindings.restoreGuarded(h, s, epoch, expectedFence, v[0], true)
                    else -> FAILED
                }
            }
        }
    }

    /** A new webpage candidate always has its own /me verification. Never use restore's
     * coalescing or already-verified shortcut for a candidate from another document. */
    fun webviewSession(id: String, epoch: Long, profile: String, mount: String, token: ByteArray,
                       consent: Boolean, maySubmit: (() -> Boolean)? = null,
                       expectedFence: Long = authFence(id, epoch), admission: CandidateAdmission? = null,
                       callback: (Int) -> Unit) =
        credentials(id, epoch, consent, CoreUtf8.encode(profile), CoreUtf8.encode(mount), token,
            callback = callback, cancelled = { callback(FAILED) }) { h, s, v ->
            if (!tlsInitialized || expectedFence !in 1L..9007199254740991L || maySubmit?.invoke() == false ||
                admission?.begin() == false) -2
            else CoreBindings.webviewSessionGuarded(h, s, epoch, expectedFence, v[0], v[1], v[2], consent)
        }

    fun startupRestore(id: String, epoch: Long, attempt: Long, token: ByteArray, callback: (Int) -> Unit) =
        credentials(id, epoch, true, token, callback = callback, cancelled = { callback(FAILED) }) { h, s, v ->
            if (attempt !in 1L..9007199254740991L || !tlsInitialized) FAILED
            else CoreBindings.startupRestore(h, s, epoch, attempt, v[0])
        }

    fun startupAuthenticate(id: String, epoch: Long, attempt: Long, username: ByteArray, password: ByteArray,
                            callback: (Int) -> Unit) =
        credentials(id, epoch, true, username, password, callback = callback, cancelled = { callback(FAILED) }) { h, s, v ->
            if (attempt !in 1L..9007199254740991L || !tlsInitialized) FAILED
            else CoreBindings.startupAuthenticate(h, s, epoch, attempt, v[0], v[1])
        }

    fun credentialsSaved(id: String, epoch: Long, hasUsername: Boolean, hasPassword: Boolean,
                         consent: Boolean, callback: (Int) -> Unit = {}) =
        credentials(id, epoch, consent, remote = false, callback = callback,
            cancelled = { callback(FAILED) }) { h, s, _ ->
            CoreBindings.credentialsSaved(h, s, epoch, hasUsername, hasPassword, consent)
        }

    /** Revoke host leases immediately, then shrink Rust authority off the blocked IO queue. */
    fun cancelAuth(id: String, epoch: Long, callback: (Int) -> Unit = {}) {
        queue.revoke(id)
        nativeRevocation(id, epoch, null, callback)
    }

    /** Takes ownership of a verified session digest. A nonmatching proof is a true no-op:
     * do not revoke unrelated queued work before the core performs its atomic comparison. */
    fun retireWebSession(id: String, epoch: Long, digest: ByteArray, callback: (Int) -> Unit = {}) =
        nativeRevocation(id, epoch, digest, callback)

    private fun nativeRevocation(id: String, epoch: Long, digest: ByteArray?, callback: (Int) -> Unit) {
        val active = handle
        val owned = try { digest?.copyOf() } finally { digest?.fill(0) }
        fun report(code: Int) {
            try { main.execute { if (!closing && active != 0L && handle == active) callback(code) } }
            catch (_: RejectedExecutionException) { }
        }
        if (active == 0L || epoch !in 1L..9007199254740991L || !opaqueId.matches(id) ||
            (owned != null && owned.size != 32)) {
            owned?.fill(0); report(FAILED); return
        }
        val server = CoreUtf8.encode(id)
        try {
            revocations.execute {
                val code = try {
                    if (handle != active) -2 else if (owned == null) CoreBindings.cancelAuth(active, server, epoch)
                    else CoreBindings.retireWebSession(active, server, epoch, owned)
                } catch (_: Exception) { FAILED } catch (_: LinkageError) { FAILED }
                finally { server.fill(0); owned?.fill(0) }
                report(code)
            }
        } catch (_: RejectedExecutionException) {
            server.fill(0); owned?.fill(0); report(-6)
        }
    }

    fun cacheKey(id: String, epoch: Long, key: ByteArray, consent: Boolean,
                 callback: (Int) -> Unit) = credentials(id, epoch, consent, key, remote = false, callback = callback,
        cancelled = { callback(FAILED) }) { h, s, v ->
        CoreBindings.cacheKey(h, s, epoch, v[0], consent)
    }

    /** HostFiles worker only: use the existing engine's immutable route and an unlinked output
     * descriptor. A closed handle is not reopened. Rust checks the binding and pins the engine
     * while reading; navigation or shutdown flips live, never exposing the handle to a document. */
    internal fun saveAttachment(scope: FileScope, target: String, ticket: Boolean, fd: Int,
                                live: java.util.concurrent.atomic.AtomicBoolean): String {
        val current = handle
        check(current != 0L && live.get() && tlsInitialized)
        val bytes = CoreUtf8.encode(target)
        return try {
            val name = requireNotNull(CoreBindings.receiveAttachment(current, CoreUtf8.encode(scope.serverId),
                scope.authEpoch, CoreUtf8.encode(scope.profileName), bytes, ticket, fd, live))
            check(current == handle && live.get())
            CoreUtf8.decode(name)
        } finally { bytes.fill(0) }
    }

    /** Token is valid only during the callback; recipients must wipe any retained copy. */
    fun copySession(id: String, epoch: Long, consent: Boolean, callback: (ByteArray?) -> Unit) {
        queue.submit({
            try { if (!consent || epoch <= 0) null else CoreBindings.copySession(opened(), CoreUtf8.encode(id), epoch, consent) }
            catch (_: LinkageError) { null } catch (_: Exception) { null }
        }, callback, discardResult = { it?.fill(0) }, scope = id)
    }

    override fun close() {
        closing = true
        queue.close(cancelInRust = {
            if (handle != 0L) {
                val stop = JSONObject().put("op", "device.update").put("foreground", false).put("eligible", false)
                CoreBindings.nativeRequest(handle, CoreUtf8.encode(stop.toString()))
            }
        }) {
            val h = handle; handle = 0
            if (h != 0L) CoreBindings.close(h)
        }
    }
}
