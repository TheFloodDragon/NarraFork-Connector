package dev.narrafork.connector

import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.webkit.WebView
import androidx.webkit.JavaScriptReplyProxy
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import org.json.JSONObject
import java.security.MessageDigest
import java.util.Base64
import java.util.UUID

internal object WebBridgeRules {
    const val MESSAGE_LIMIT = 48 * 1024
    fun origin(scope: FileScope, source: String, mainFrame: Boolean): Boolean = mainFrame &&
        MountPolicy.networkUri(source)?.let { MountPolicy.parse(scope.mountUrl)?.sameOrigin(it) } == true
    fun session(value: String): Boolean = value.length in 5..4096 && Regex("nfs_[A-Za-z0-9_-]+").matches(value)
}

/** A small, document-scoped protocol, not a JS interface onto CoreClient, the vault or a URL
 * loader. The two listeners have disjoint payloads: metadata/chunks and a one-shot raw token. */
internal class WebDocumentBridge(
    private val web: WebView,
    private val mount: String,
    private val scope: () -> FileScope?,
    private val gesture: (Boolean) -> Boolean,
    private val download: (FileScope, String) -> Unit,
    private val blob: (FileScope, String, String, Long, BlobTransfer, () -> Unit) -> Boolean,
    private val authorizeSession: (FileScope, (Boolean) -> Unit) -> Unit,
    private val session: (FileScope, ByteArray, ByteArray, CandidateAdmission, java.util.concurrent.atomic.AtomicBoolean, (Boolean) -> Unit) -> Unit,
    private val sessionSaved: (FileScope, ByteArray, java.util.concurrent.atomic.AtomicBoolean, (Boolean) -> Unit) -> Unit,
    private val sessionPublished: (FileScope, java.util.concurrent.atomic.AtomicBoolean, (Boolean) -> Unit) -> Unit,
    private val retirePublished: (FileScope, ByteArray, (Int) -> Unit) -> Unit,
    private val unavailable: () -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private var installed = false
    private var binding: FileScope? = null
    private var nonce: String? = null
    private var document: String? = null
    private var proxy: JavaScriptReplyProxy? = null
    private var sessionPermit: String? = null
    private var sessionAttempt: SessionAttempt? = null
    private var sessionQueries = 0
    private var observedRevision = -1L
    private var observedState: String? = null
    private var attemptedRevision = -1L
    private var attemptSerial = 0L
    private var published: PublishedSession? = null
    private var pendingRevocations = 0
    private var active: Export? = null

    private data class Export(val id: String, val scope: FileScope, val body: BlobTransfer)
    private data class PublishedSession(val scope: FileScope, val revision: Long, val digest: ByteArray)
    private data class SessionAttempt(
        val serial: Long,
        val scope: FileScope,
        val revision: Long,
        val admission: CandidateAdmission = CandidateAdmission(),
        val lease: java.util.concurrent.atomic.AtomicBoolean = java.util.concurrent.atomic.AtomicBoolean(true),
        var permit: String? = null,
        var digest: ByteArray? = null,
        var verifying: Boolean = false,
        var saved: Boolean = false,
        var admitted: Boolean = false,
    )

    fun install(): Boolean = runCatching {
        if (!WebViewFeature.isFeatureSupported(WebViewFeature.WEB_MESSAGE_LISTENER) ||
            !WebViewFeature.isFeatureSupported(WebViewFeature.DOCUMENT_START_SCRIPT)) return false
        val origins = setOf(requireNotNull(MountPolicy.parse(mount)).origin)
        WebViewCompat.addWebMessageListener(web, HOST, origins) { view, message, source, top, reply ->
            if (view === web) hostMessage(message.data, source, top, reply)
        }
        WebViewCompat.addWebMessageListener(web, SESSION, origins) { view, message, source, top, _ ->
            if (view === web) sessionMessage(message.data, source, top)
        }
        WebViewCompat.addDocumentStartJavaScript(web, WebDocumentScript.source(mount), origins)
        installed = true
        true
    }.getOrElse {
        runCatching { WebViewCompat.removeWebMessageListener(web, HOST) }
        runCatching { WebViewCompat.removeWebMessageListener(web, SESSION) }
        false
    }

    /** The native document challenge is delivered by evaluateJavascript only after a visible
     * commit. A delayed hello from a replaced same-origin document cannot guess the new value. */
    fun activate(retry: Boolean = false) {
        if (!installed) return
        val current = scope() ?: return
        if (binding != current || nonce == null) {
            reset()
            binding = current
            nonce = random()
            observedRevision = -1L
            observedState = null
            attemptedRevision = -1L
            sessionQueries = 0
        }
        if (retry) {
            sessionQueries = 0
            attemptedRevision = -1L
        }
        web.evaluateJavascript("window.__nfHostDocumentReady && window.__nfHostDocumentReady(${JSONObject.quote(nonce)});", null)
        if (retry) send("observe")
    }

    fun pause(keepTransfer: Boolean) {
        cancelSessionAttempt()
        if (!keepTransfer) reset()
    }

    fun reset() {
        cancelSessionAttempt()
        active?.let { finish(it) }
        binding = null
        nonce = null
        document = null
        proxy = null
        observedRevision = -1L
        observedState = null
        attemptedRevision = -1L
    }

    private fun cancelSessionAttempt(expected: SessionAttempt? = sessionAttempt) {
        if (expected == null || sessionAttempt !== expected) return
        expected.lease.set(false)
        val result = expected.admission.cancel()
        expected.permit = null
        sessionPermit = null
        sessionAttempt = null
        when {
            result == CandidateAdmission.CancelResult.LOST_TO_ADMISSION -> {
                // Leave the digest with the callback; only it knows this exact attempt completed.
                pendingRevocations++
            }
            expected.admitted -> {
                val digest = expected.digest?.copyOf()
                expected.digest?.fill(0); expected.digest = null
                if (digest == null) revocationFinished()
                else {
                    pendingRevocations++
                    retirePublished(expected.scope, digest) { revocationFinished() }
                }
            }
            else -> { expected.digest?.fill(0); expected.digest = null }
        }
    }

    private fun revocationFinished() {
        if (pendingRevocations > 0) pendingRevocations--
        if (pendingRevocations == 0 && observedState == "present")
            scope()?.let { requestSession(it, observedRevision) }
    }

    private fun live(source: Uri, top: Boolean): FileScope? {
        val expected = binding ?: return null
        if (scope() != expected || !WebBridgeRules.origin(expected, source.toString(), top) ||
            WebViewCompat.getProfile(web).name != expected.profileName) return null
        return expected
    }

    private fun fields(value: JSONObject, vararg extra: String): Boolean =
        value.keys().asSequence().toSet() == setOf("v", "op", "document", "nonce", *extra)

    private fun hostMessage(text: String?, source: Uri, top: Boolean, reply: JavaScriptReplyProxy) {
        val current = live(source, top) ?: return
        if (text == null || text.length > WebBridgeRules.MESSAGE_LIMIT) return
        try {
            val message = JSONObject(text)
            if (message.opt("v") != 1 || message.optString("nonce") != nonce) return
            val key = message.optString("document")
            if (!opaqueId.matches(key)) return
            val op = message.optString("op")
            if (op == "hello") {
                if (!fields(message) || document != null && document != key) return
                document = key
                proxy = reply
                send("ready")
                return
            }
            if (document != key || proxy == null) return
            when (op) {
                "link" -> {
                    if (!fields(message, "url") || message.opt("url") !is String) return
                    val url = message.getString("url")
                    val kind = FileRules.downloadKind(mount, url) ?: return
                    if (current.publicPage && kind !in setOf(DownloadKind.Share, DownloadKind.PublicFile)) return
                    if (gesture(kind in setOf(DownloadKind.FsTicket, DownloadKind.ExportTicket))) download(current, url)
                }
                "blob" -> beginBlob(current, message)
                "chunk" -> chunk(message)
                "abort" -> if (fields(message, "id") && message.optString("id") == active?.id) finish(active)
                "blocked" -> if (fields(message) && gesture(false)) unavailable()
                "sessionChanged" -> if (fields(message, "state", "revision") && !current.publicPage) {
                    val state = message.opt("state") as? String ?: return
                    val revision = wireInteger(message.opt("revision")) ?: return
                    onSessionChanged(current, state, revision)
                }
            }
        } catch (_: Exception) { /* Untrusted messages never become diagnostics or fallback requests. */ }
    }

    private fun beginBlob(current: FileScope, message: JSONObject) {
        if (!fields(message, "id", "name", "type", "size")) return
        val id = message.optString("id")
        if (!opaqueId.matches(id)) return
        fun reject() { finishId(id) }
        if (active != null || !gesture(false)) { reject(); return }
        val name = message.opt("name") as? String ?: run { reject(); return }
        val type = message.opt("type") as? String ?: run { reject(); return }
        val size = wireInteger(message.opt("size")) ?: run { reject(); return }
        if (size !in 0..FileRules.MAX_BLOB || name.length > 180 || type.length > 128) {
            reject(); unavailable(); return
        }
        lateinit var export: Export
        val stream = BlobTransfer(size, { sequence -> main.post {
            if (active !== export || binding != current || scope() != current) export.body.close()
            else send("pull", "id" to id, "sequence" to sequence)
        } })
        export = Export(id, current, stream)
        active = export
        if (!blob(current, name, type, size, stream) { finish(export) }) finish(export)
    }

    private fun chunk(message: JSONObject) {
        val export = active ?: return
        if (!fields(message, "id", "sequence", "data") || message.optString("id") != export.id) return
        val sequence = wireInteger(message.opt("sequence"))?.takeIf { it in 0..4096 }?.toInt() ?: run { finish(export); return }
        val encoded = message.opt("data") as? String ?: run { finish(export); return }
        if (encoded.length > (BlobTransfer.CHUNK + 2) / 3 * 4) { finish(export); return }
        val bytes = runCatching { Base64.getDecoder().decode(encoded) }.getOrNull() ?: run { finish(export); return }
        if (!export.body.accept(sequence, bytes)) finish(export)
    }

    private fun finishId(id: String) {
        val current = active
        if (current?.id == id) {
            active = null
            current.body.close()
        }
        send("finish", "id" to id)
    }

    private fun finish(export: Export?) {
        if (export == null || active !== export) return
        finishId(export.id)
    }

    private fun onSessionChanged(current: FileScope, state: String, revision: Long) {
        if (state !in setOf("present", "absent", "failed") || revision < 0 || revision < observedRevision) return
        val previousState = observedState
        val changed = revision != observedRevision || state != observedState
        if (changed) {
            observedRevision = revision
            observedState = state
            // A transient read failure is not evidence that the user's session was removed.
            // Keep the last independently verified session until absence or a different token is confirmed.
            if (state == "absent" || state == "present" && previousState != "failed") retirePublishedCandidate()
            sessionAttempt?.takeIf { it.revision != revision || state != "present" }?.let(::cancelSessionAttempt)
        }
        if (state == "present") requestSession(current, revision)
        else sessionAttempt?.let(::cancelSessionAttempt)
    }

    private fun retirePublishedCandidate() {
        val old = published ?: return
        published = null
        val digest = old.digest.copyOf()
        old.digest.fill(0)
        pendingRevocations++
        retirePublished(old.scope, digest) { revocationFinished() }
    }

    private fun requestSession(current: FileScope, revision: Long) {
        if (sessionAttempt != null || pendingRevocations != 0 || sessionQueries >= 8 || current.publicPage || revision <= attemptedRevision) return
        attemptedRevision = revision
        val attempt = SessionAttempt(++attemptSerial, current, revision)
        sessionAttempt = attempt
        authorizeSession(current) { authorized ->
            if (sessionAttempt !== attempt || !attempt.lease.get() || binding != current || scope() != current) return@authorizeSession
            if (!authorized) { cancelSessionAttempt(attempt); return@authorizeSession }
            val permit = random()
            attempt.permit = permit
            sessionPermit = permit
            send("session", "permit" to permit)
            main.postDelayed({ if (sessionAttempt === attempt && attempt.permit == permit) cancelSessionAttempt(attempt) }, 10_000)
        }
    }

    private fun sessionMessage(text: String?, source: Uri, top: Boolean) {
        val current = live(source, top)?.takeUnless { it.publicPage } ?: return
        if (text == null || text.length > 4200) return
        val parts = text.split('\n', limit = 5)
        if (parts.size != 5 || parts[0] != nonce) return
        val attempt = sessionAttempt ?: return
        val revision = parts[2].toLongOrNull()?.takeIf { it in 0L..9007199254740991L } ?: return
        if (attempt.scope != current || attempt.permit != parts[1] || revision != attempt.revision ||
            revision != observedRevision || observedState != "present") return
        attempt.permit = null
        sessionPermit = null
        if (parts[3] != "present") { onSessionChanged(current, parts[3], revision); return }
        val bytes = try { CoreUtf8.encode(parts[4]) } catch (_: Exception) { cancelSessionAttempt(attempt); return }
        if (!WebBridgeRules.session(parts[4])) { bytes.fill(0); cancelSessionAttempt(attempt); return }
        val actual = MessageDigest.getInstance("SHA-256").digest(bytes)
        if (attempt.digest == null) {
            val previous = published
            if (previous != null && sameAuthBinding(previous.scope, current) && MessageDigest.isEqual(previous.digest, actual)) {
                actual.fill(0); bytes.fill(0)
                attemptedRevision = revision
                sessionAttempt = null
                return
            }
            attempt.digest = actual
            sessionQueries++
            try {
                session(current, bytes, actual.copyOf(), attempt.admission, attempt.lease) { verified ->
                    when (attempt.admission.complete()) {
                        CandidateAdmission.Completion.CANCELLED_AFTER_ADMISSION -> {
                            val retired = attempt.digest?.copyOf()
                            attempt.digest?.fill(0); attempt.digest = null
                            if (retired == null) revocationFinished()
                            else retirePublished(current, retired) { revocationFinished() }
                            return@session
                        }
                        CandidateAdmission.Completion.CANCELLED_BEFORE_ADMISSION,
                        CandidateAdmission.Completion.ALREADY_FINISHED -> {
                            attempt.digest?.fill(0); attempt.digest = null
                            if (sessionAttempt === attempt) sessionAttempt = null
                            return@session
                        }
                        CandidateAdmission.Completion.ACTIVE -> attempt.admitted = true
                    }
                    if (sessionAttempt !== attempt || !attempt.lease.get()) return@session
                    if (!verified || binding != current || scope() != current || observedRevision != revision || observedState != "present") {
                        cancelSessionAttempt(attempt); return@session
                    }
                    attempt.verifying = true
                    issueVerifyPermit(attempt)
                }
            } catch (_: Exception) { bytes.fill(0); cancelSessionAttempt(attempt) }
            return
        }
        bytes.fill(0)
        val expected = attempt.digest ?: run { actual.fill(0); cancelSessionAttempt(attempt); return }
        val equal = attempt.verifying && MessageDigest.isEqual(expected, actual) && binding == current &&
            scope() == current && observedRevision == revision && observedState == "present"
        actual.fill(0)
        if (!equal) { cancelSessionAttempt(attempt); return }
        if (!attempt.saved) {
            sessionSaved(current, expected.copyOf(), attempt.lease) { saved ->
                if (sessionAttempt !== attempt) return@sessionSaved
                if (!saved || !attempt.lease.get() || binding != current || scope() != current ||
                    observedRevision != revision || observedState != "present") cancelSessionAttempt(attempt)
                else { attempt.saved = true; issueVerifyPermit(attempt) }
            }
        } else {
            sessionPublished(current, attempt.lease) { visible ->
                if (sessionAttempt !== attempt) return@sessionPublished
                if (!visible || !attempt.lease.get() || binding != current || scope() != current ||
                    observedRevision != revision || observedState != "present") cancelSessionAttempt(attempt)
                else {
                    retirePublishedCandidate()
                    published = PublishedSession(current, revision, requireNotNull(attempt.digest).copyOf())
                    attempt.digest?.fill(0); attempt.digest = null
                    attemptedRevision = revision
                    sessionAttempt = null
                }
            }
        }
    }

    private fun issueVerifyPermit(attempt: SessionAttempt) {
        if (sessionAttempt !== attempt || !attempt.lease.get()) return
        val permit = random()
        attempt.permit = permit
        sessionPermit = permit
        send("verifySession", "permit" to permit)
        main.postDelayed({ if (sessionAttempt === attempt && attempt.permit == permit) cancelSessionAttempt(attempt) }, 10_000)
    }

    private fun sameAuthBinding(a: FileScope, b: FileScope) = !a.publicPage && !b.publicPage &&
        a.serverId == b.serverId && a.authEpoch == b.authEpoch && a.profileName == b.profileName && a.mountUrl == b.mountUrl

    private fun send(op: String, vararg fields: Pair<String, Any>) {
        val currentNonce = nonce ?: return
        val key = document ?: return
        val channel = proxy ?: return
        val message = JSONObject().put("op", op).put("nonce", currentNonce).put("document", key)
        fields.forEach { (name, value) -> message.put(name, value) }
        runCatching { channel.postMessage(message.toString()) }
    }

    private fun random() = UUID.randomUUID().toString().replace("-", "")
    private companion object { const val HOST = "NarraForkHost"; const val SESSION = "NarraForkSession" }
}
