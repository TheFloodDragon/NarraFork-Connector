package dev.narrafork.connector

import android.content.Context
import android.content.Intent
import android.os.Binder
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Parcel
import android.os.Process
import android.os.SystemClock
import java.lang.ref.WeakReference
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

/** Separate from proxy credentials: a manager-owned factory for short-lived, one-use candidate
 * sinks. Only the manager's existing CoreClient sees a token, as bytes, never a JSON operation. */
internal object EmbeddedCredentialSource {
    const val EXTRA = "dev.narrafork.connector.embedded.CREDENTIAL_SOURCE"
    const val CONSENT_REQUIRED = 1
    const val DISABLED = 2
    private const val DESCRIPTOR = "dev.narrafork.connector.embedded.Credential.v1"
    private const val OPEN = IBinder.FIRST_CALL_TRANSACTION
    private const val SUBMIT = OPEN + 1
    private const val CANCEL = OPEN + 2
    private const val CHECK = OPEN + 3
    private const val READY = OPEN + 4
    private const val RESULT = OPEN + 5
    private const val VERIFY = OPEN + 6
    private const val VERIFIED = OPEN + 7
    private const val TIMEOUT = 30_000L
    private const val MAX_TOKEN = 4096
    private val main = Handler(Looper.getMainLooper())
    private val worker = Executors.newSingleThreadExecutor { r -> Thread(r, "embedded-account-bridge").apply { isDaemon = true } }

    fun attach(context: Context, intent: Intent, launch: EmbeddedLaunch, managed: Boolean) {
        val activity = context as? MainActivity ?: return // Instrumentation has no account capability.
        check(!EmbeddedProfiles.inBrowserProcess(context) && Looper.myLooper() == main.looper)
        intent.putExtras(Bundle().apply { putBinder(EXTRA, Manager(activity, launch, managed)) })
    }

    private data class Binding(val launch: String, val document: Long, val nonce: String, val deadline: Long) {
        fun write(parcel: Parcel) {
            parcel.writeInterfaceToken(DESCRIPTOR)
            parcel.writeString(launch); parcel.writeLong(document); parcel.writeString(nonce); parcel.writeLong(deadline)
        }
        fun matches(parcel: Parcel): Boolean = runCatching { read(parcel) == this }.getOrDefault(false)
        fun timely() = SystemClock.elapsedRealtime().let { it < deadline && deadline - it <= TIMEOUT }
        companion object {
            fun read(parcel: Parcel): Binding {
                parcel.enforceInterface(DESCRIPTOR)
                val binding = Binding(requireNotNull(parcel.readString()), parcel.readLong(),
                    requireNotNull(parcel.readString()), parcel.readLong())
                require(opaqueId.matches(binding.launch) && opaqueId.matches(binding.nonce) && binding.document > 0)
                return binding
            }
        }
    }

    /** Browser-side revocable proof. The main Looper revokes it before changing any page scope;
     * a Binder reader only sees atomic state and never reads a View or a mutable tab collection. */
    class Attempt private constructor(
        private val app: Context,
        private val source: IBinder,
        private val binding: Binding,
        private val explicitConsent: Boolean,
        private val pageCurrent: () -> Boolean,
        private val ready: (Int) -> Unit,
        private val verify: () -> Unit,
        private val result: (Int) -> Unit,
    ) {
        private val live = AtomicBoolean(true)
        private val sent = AtomicBoolean()
        private val settled = AtomicBoolean()
        private val verifying = AtomicBoolean()
        private val confirmed = AtomicBoolean()
        @Volatile private var sink: IBinder? = null
        private val timeout = Runnable { cancel(); result(-1) }
        private val peer = object : Binder() {
            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
                if (code !in setOf(CHECK, READY, RESULT, VERIFY)) return super.onTransact(code, data, reply, flags)
                if (getCallingUid() != Process.myUid() || data.dataSize() > 1024 || !binding.matches(data)) return false
                if (code == CHECK) {
                    if (data.dataAvail() != 0 || reply == null) return false
                    reply.writeInt(if (valid()) 1 else 0)
                    return true
                }
                if (code == VERIFY) {
                    if (data.dataAvail() != 0 || !sent.get() || !verifying.compareAndSet(false, true)) return false
                    return main.post { if (valid()) verify() else cancel() }
                }
                return runCatching {
                    val rc = data.readInt()
                    val received = if (code == READY) data.readStrongBinder() else null
                    require(data.dataAvail() == 0)
                    main.post {
                        if (code == READY) {
                            if (sink != null || !valid()) { received?.let(::cancelSink); return@post }
                            if (rc == 0 && received != null) { sink = received; ready(0) }
                            else { finish(); ready(if (rc == 0) -1 else rc) }
                        } else if (code == RESULT && settled.compareAndSet(false, true)) {
                            val current = valid()
                            finish()
                            // Cancellation still needs a terminal result so the browser side can
                            // release the exact sink and, if needed, request a fresh candidate.
                            result(if (current) rc else -1)
                        }
                    }
                }.getOrDefault(false)
            }
        }

        private fun valid(): Boolean {
            if (!live.get() || !binding.timely() || !EmbeddedPageOwner.unlocked(app)) return false
            if (Looper.myLooper() == main.looper) return runCatching(pageCurrent).getOrDefault(false)
            val check = FutureTask { live.get() && binding.timely() && EmbeddedPageOwner.unlocked(app) &&
                runCatching(pageCurrent).getOrDefault(false) }
            return main.post(check) && runCatching { check.get(750, TimeUnit.MILLISECONDS) }.getOrDefault(false)
        }
        private fun finish() { live.set(false); main.removeCallbacks(timeout) }
        private fun cancelSink(target: IBinder) {
            worker.execute { transact(target, CANCEL) { binding.write(it) } }
        }
        fun cancel() {
            if (!live.getAndSet(false)) return
            main.removeCallbacks(timeout)
            sink?.let(::cancelSink)
        }
        fun verified(sameCandidate: Boolean) {
            val target = sink
            if (!sameCandidate || !valid() || target == null || !verifying.get() || !confirmed.compareAndSet(false, true)) {
                cancel(); return
            }
            worker.execute {
                if (!valid() || !transact(target, VERIFIED) { binding.write(it); it.writeInt(1) }) {
                    main.post { cancel(); result(-1) }
                }
            }
        }
        fun submit(candidate: ByteArray) {
            if (!valid() || !sent.compareAndSet(false, true)) { candidate.fill(0); return }
            val target = sink
            if (target == null) { candidate.fill(0); cancel(); result(-1); return }
            worker.execute {
                val success = try {
                    valid() && transact(target, SUBMIT) { binding.write(it); it.writeByteArray(candidate) }
                } finally { candidate.fill(0) }
                if (!success) main.post {
                    if (settled.compareAndSet(false, true)) { cancel(); result(-1) }
                }
            }
        }
        private fun start() {
            main.postDelayed(timeout, TIMEOUT)
            worker.execute {
                val success = valid() && transact(source, OPEN) {
                    binding.write(it); it.writeInt(if (explicitConsent) 1 else 0); it.writeStrongBinder(peer)
                }
                if (!success) main.post { if (valid()) { finish(); ready(-1) } }
            }
        }
        companion object {
            fun open(context: Context, source: IBinder, launch: String, document: Long, explicitConsent: Boolean,
                     pageCurrent: () -> Boolean, ready: (Int) -> Unit, verify: () -> Unit, result: (Int) -> Unit): Attempt {
                check(Looper.myLooper() == main.looper && document > 0 && opaqueId.matches(launch))
                val binding = Binding(launch, document, UUID.randomUUID().toString().replace("-", ""),
                    SystemClock.elapsedRealtime() + TIMEOUT)
                return Attempt(context.applicationContext, source, binding, explicitConsent, pageCurrent, ready, verify, result).also { it.start() }
            }
        }
    }

    private class Manager(activity: MainActivity, private val launch: EmbeddedLaunch, private val managed: Boolean) : Binder() {
        private val owner = WeakReference(activity)
        private val core = activity.core // Never construct a CoreClient in :embeddedbrowser.
        private var pending = false
        private var active: Sink? = null

        private fun current(): Boolean {
            check(Looper.myLooper() == main.looper)
            val activity = owner.get() ?: return false
            val expected = launch.server
            val server = activity.servers[expected.id] ?: return false
            return !activity.isFinishing && !activity.isDestroyed && EmbeddedPageOwner.unlocked(activity) &&
                activity.webTransportUsable() && server.selected && server.cleanup == null &&
                server.id == expected.id && server.epoch == expected.epoch && server.profile == expected.profile && server.url == expected.url &&
                (if (managed) EmbeddedPageBinding.holdsGrant(launch.nonce) else runCatching {
                    EmbeddedProfiles.closeTarget(activity, expected.profile)?.matches(expected.profile, launch.nonce) == true
                }.getOrDefault(false))
        }

        private fun currentFromWorker(key: NativeBrowserForeground.Key): Boolean {
            fun valid() = current() && owner.get()?.nativeBrowserCurrent(key) == true
            if (Looper.myLooper() == main.looper) return valid()
            val check = FutureTask { valid() }
            if (!main.post(check)) return false
            return runCatching { check.get(2, TimeUnit.SECONDS) }.getOrDefault(false)
        }

        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != OPEN) return super.onTransact(code, data, reply, flags)
            if (getCallingUid() != Process.myUid() || data.dataSize() > 1024) return false
            return runCatching {
                val binding = Binding.read(data)
                val allow = data.readInt()
                val peer = requireNotNull(data.readStrongBinder())
                require(data.dataAvail() == 0 && allow in 0..1 && binding.launch == launch.nonce && binding.timely())
                main.post {
                    if (pending || active != null || !current() || !proven(peer, binding)) {
                        receipt(peer, binding, READY, -1); return@post
                    }
                    pending = true
                    core.request(cmd("account.get", "serverId" to launch.server.id)) { response ->
                        pending = false
                        if (!current() || !proven(peer, binding)) { receipt(peer, binding, READY, -1); return@request }
                        val metadata = response.optJSONObject("data")
                        val account = NativeAccount.parse(metadata.takeIf { response.opt("ok") == true }, launch.server)
                        if (account?.canImportWebSession != true) {
                            receipt(peer, binding, READY, DISABLED); return@request
                        }
                        val activity = owner.get()
                        val server = launch.server
                        if (activity == null || allow == 1 && !WebSessionConsent.grant(activity, server.id, server.epoch, server.profile)) {
                            receipt(peer, binding, READY, -1); return@request
                        }
                        if (!WebSessionConsent.allowed(activity, server.id, server.epoch, server.profile) &&
                            !account.webSessionAuthorized) {
                            receipt(peer, binding, READY, CONSENT_REQUIRED); return@request
                        }
                        val sink = Sink(binding, peer)
                        active = sink
                        sink.start()
                    }
                }
            }.getOrDefault(false)
        }

        private inner class Sink(private val binding: Binding, private val peer: IBinder) : Binder() {
            private val used = AtomicBoolean()
            private val cancelled = AtomicBoolean()
            private val done = AtomicBoolean()
            private val verifiedOnce = AtomicBoolean()
            private val admission = CandidateAdmission()
            private var admitted = false
            private var readySent = false
            private var retiring = false
            private var saving = false
            private var saved = false
            @Volatile private var waitingForReadback = false
            private var candidateDigest: ByteArray? = null
            private var verifiedSession: ByteArray? = null
            private val key = launch.server.let { NativeBrowserForeground.Key(it.id, it.profile, it.epoch,
                it.url, binding.launch, binding.document, binding.nonce) }
            private val expiry = Runnable { cancel() }
            private val death = IBinder.DeathRecipient { cancelled.set(true); main.post { cancel() } }
            private val heartbeat = object : Runnable {
                override fun run() {
                    if (done.get() || cancelled.get()) return
                    if (!current() || !live() || owner.get()?.nativeBrowserRenew(key) != true) { cancel(); return }
                    main.postDelayed(this, NativeBrowserForeground.TTL / 3)
                }
            }
            private fun validClaim() = active === this && current() && owner.get()?.nativeBrowserCurrent(key) == true
            private fun live() = !done.get() && !cancelled.get() && binding.timely() && proven(peer, binding)

            fun start() {
                val activity = owner.get()
                if (activity == null || !current() || !live() || runCatching { peer.linkToDeath(death, 0) }.isFailure) {
                    finish(-1); return
                }
                main.postDelayed(expiry, (binding.deadline - SystemClock.elapsedRealtime()).coerceAtLeast(1))
                activity.nativeBrowserClaim(key) { accepted ->
                    if (!accepted || !validClaim() || !live()) { cancel(); return@nativeBrowserClaim }
                    main.postDelayed(heartbeat, NativeBrowserForeground.TTL / 3)
                    readySent = true
                    if (!receipt(peer, binding, READY, 0, this)) cancel()
                }
            }
            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
                if (code !in setOf(SUBMIT, CANCEL, VERIFIED)) return super.onTransact(code, data, reply, flags)
                if (getCallingUid() != Process.myUid() || data.dataSize() > MAX_TOKEN + 1024 || !binding.matches(data)) return false
                if (code == CANCEL) {
                    if (data.dataAvail() != 0) return false
                    cancelled.set(true)
                    return main.post { cancel() }
                }
                if (code == VERIFIED) {
                    if (!waitingForReadback || data.dataAvail() != 4 || data.readInt() != 1 || data.dataAvail() != 0 ||
                        !binding.timely() || !verifiedOnce.compareAndSet(false, true)) return false
                    return main.post { publishVerified() }
                }
                if (!binding.timely() || !used.compareAndSet(false, true) || cancelled.get() || done.get()) return false
                var candidate: ByteArray? = null
                try {
                    candidate = data.createByteArray()
                    val bytes = requireNotNull(candidate)
                    require(data.dataAvail() == 0 && fullSession(bytes))
                    if (!main.post {
                        if (active !== this || !validClaim() || !live()) { bytes.fill(0); finish(-1); return@post }
                        candidateDigest = java.security.MessageDigest.getInstance("SHA-256").digest(bytes)
                        val server = launch.server
                        try {
                            core.webviewSession(server.id, server.epoch, server.profile, server.url, bytes, true,
                                maySubmit = { live() && currentFromWorker(key) }, admission = admission) { rc ->
                                when (admission.complete()) {
                                    CandidateAdmission.Completion.CANCELLED_AFTER_ADMISSION -> {
                                        retireExact()
                                    }
                                    CandidateAdmission.Completion.CANCELLED_BEFORE_ADMISSION -> finish(-1)
                                    CandidateAdmission.Completion.ALREADY_FINISHED -> Unit
                                    CandidateAdmission.Completion.ACTIVE -> {
                                        admitted = true
                                        if (!live() || !validClaim()) retireExact()
                                        else if (rc == 0) copyForReadback() else finish(rc)
                                    }
                                }
                            }
                        } catch (_: Exception) { cancel() }
                        finally { bytes.fill(0) }
                    }) return false
                    candidate = null // CoreClient now owns and wipes this byte array, including errors.
                    return true
                } catch (_: Exception) { return false }
                finally { candidate?.fill(0) }
            }
            private fun copyForReadback() {
                val server = launch.server
                core.copySession(server.id, server.epoch, true) { verified ->
                    if (!live() || !validClaim() || verified == null) { cancel(); return@copySession }
                    // An unscoped copy might belong to a later login. Only persist an exact
                    // match; retirement below always uses the original candidate, never a guess.
                    val digest = java.security.MessageDigest.getInstance("SHA-256").digest(verified)
                    val matches = candidateDigest?.let { java.security.MessageDigest.isEqual(it, digest) } == true
                    digest.fill(0)
                    if (!matches) { cancel(); return@copySession }
                    verifiedSession = verified.copyOf()
                    waitingForReadback = true
                    if (!transact(peer, VERIFY) { binding.write(it) }) cancel()
                }
            }

            private fun publishVerified() {
                if (!waitingForReadback || !live() || !validClaim()) { cancel(); return }
                val activity = owner.get() ?: run { cancel(); return }
                val bytes = verifiedSession ?: run { cancel(); return }
                verifiedSession = null
                waitingForReadback = false
                val server = launch.server
                saving = true
                try {
                    activity.storage.execute {
                        val written = try {
                            live() && currentFromWorker(key) && activity.secrets.saveSession(server.id, server.epoch, bytes,
                                maySave = { live() && currentFromWorker(key) })
                        } catch (_: Exception) { false }
                        finally { bytes.fill(0) }
                        main.post {
                            saving = false
                            saved = written
                            if (!written || !live() || !validClaim()) { cancel(); return@post }
                            activity.verified += server.id to server.epoch
                            activity.reload(renderAfter = false)
                            finish(0)
                        }
                    }
                } catch (_: Exception) { saving = false; bytes.fill(0); cancel() }
            }

            private fun releaseClaim() {
                main.removeCallbacks(heartbeat)
                main.removeCallbacks(expiry)
                owner.get()?.nativeBrowserRevoke(key)
            }
            fun cancel() {
                if (done.get()) return
                cancelled.set(true)
                val decision = admission.cancel()
                releaseClaim()
                when {
                    saving -> return // The write callback knows whether this sink changed the vault.
                    admitted -> retireExact()
                    decision == CandidateAdmission.CancelResult.WON_BEFORE_ADMISSION -> finish(-1)
                    // The IO callback owns the digest until the admitted core call has returned.
                    else -> return
                }
            }
            private fun retireExact() {
                if (retiring || done.get()) return
                retiring = true
                cancelled.set(true)
                releaseClaim()
                val input = candidateDigest ?: run { finish(-1); return }
                val vault = if (saved) input.copyOf() else null
                core.retireWebSession(key.serverId, key.epoch, input.copyOf()) {
                    val activity = owner.get()
                    if (vault != null && activity != null) {
                        try {
                            activity.storage.execute {
                                try { activity.secrets.forgetSessionIfMatches(key.serverId, key.epoch, vault) }
                                finally { vault.fill(0); main.post { finish(-1) } }
                            }
                        } catch (_: Exception) { vault.fill(0); finish(-1) }
                    } else { vault?.fill(0); finish(-1) }
                }
            }
            private fun finish(rc: Int) {
                if (!done.compareAndSet(false, true)) return
                releaseClaim()
                waitingForReadback = false
                candidateDigest?.fill(0); candidateDigest = null
                verifiedSession?.fill(0); verifiedSession = null
                runCatching { peer.unlinkToDeath(death, 0) }
                if (active === this) active = null
                receipt(peer, binding, if (readySent) RESULT else READY, rc)
            }
        }
    }

    private fun fullSession(bytes: ByteArray): Boolean = bytes.size in 5..MAX_TOKEN &&
        bytes[0] == 'n'.code.toByte() && bytes[1] == 'f'.code.toByte() && bytes[2] == 's'.code.toByte() && bytes[3] == '_'.code.toByte() &&
        bytes.all { (it.toInt() and 255) in 33..126 } // Rust independently rejects partial/MFA/OAuth sessions.

    private fun proven(peer: IBinder, binding: Binding): Boolean {
        if (!peer.isBinderAlive || !binding.timely()) return false
        val request = Parcel.obtain(); val reply = Parcel.obtain()
        return try {
            binding.write(request)
            peer.transact(CHECK, request, reply, 0) && reply.readInt() == 1 && reply.dataAvail() == 0
        } catch (_: Exception) { false }
        finally { request.recycle(); reply.recycle() }
    }

    private fun receipt(peer: IBinder, binding: Binding, code: Int, rc: Int, sink: IBinder? = null): Boolean =
        transact(peer, code) { binding.write(it); it.writeInt(rc); if (code == READY) it.writeStrongBinder(sink) }

    private fun transact(target: IBinder, code: Int, write: (Parcel) -> Unit): Boolean {
        val request = Parcel.obtain(); val reply = Parcel.obtain()
        return try { write(request); target.transact(code, request, reply, 0) }
        catch (_: Exception) { false }
        finally { request.recycle(); reply.recycle() }
    }
}
