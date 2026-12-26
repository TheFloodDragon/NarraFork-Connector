package dev.narrafork.connector

import android.content.Context
import android.os.IBinder
import android.os.SystemClock
import org.json.JSONObject
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.WebExtension

/** Content only, never the embedded_guard background-control delegate. Every message is tied
 * to the actual Gecko sender, the selected visible session and a committed document generation. */
internal class EmbeddedCredentials(
    private val app: Context,
    private val launch: EmbeddedLaunch,
    private val source: IBinder,
    private val current: () -> Scope?,
    private val notice: (String, String) -> Unit,
) {
    data class Scope(val session: GeckoSession, val document: Long, val location: String)
    private data class Connection(val port: WebExtension.Port, val scope: Scope)
    private var connection: Connection? = null
    private var attempt: EmbeddedCredentialSource.Attempt? = null
    private var reading = false
    private var verifying = false
    private var candidateDigest: ByteArray? = null
    private var consent: Pair<Scope, Long>? = null
    private var closed = false

    fun register(session: GeckoSession, extension: WebExtension) {
        check(extension.id == GUARD_ID && extension.isBuiltIn && extension.location == GUARD_LOCATION)
        session.webExtensionController.setMessageDelegate(extension, messages, NATIVE_APP)
    }

    private fun trusted(sender: WebExtension.MessageSender, scope: Scope): Boolean = runCatching {
        !closed && source.isBinderAlive && sender.webExtension.id == GUARD_ID && sender.webExtension.isBuiltIn &&
            sender.webExtension.location == GUARD_LOCATION && sender.session === scope.session && sender.isTopLevel &&
            sender.environmentType == WebExtension.MessageSender.ENV_TYPE_CONTENT_SCRIPT &&
            sender.url == scope.location && scope.document > 0 && current() == scope
    }.getOrDefault(false)

    fun scopeChanged() {
        if (connection?.let { !trusted(it.port.sender, it.scope) } == true) revoke()
        consent?.let { if (SystemClock.elapsedRealtime() > it.second) consent = null }
    }

    /** Called only by the native confirmation. A lost dialog focus cannot itself read a token:
     * reading waits for a newly verified, foreground content port in this exact document. */
    fun authorize(scope: Scope) {
        if (closed) return
        consent = scope to (SystemClock.elapsedRealtime() + 30_000L)
        connection?.takeIf { it.scope == scope && trusted(it.port.sender, scope) }?.let { begin(it, manual = true) }
    }

    private fun cancelCandidate() {
        attempt?.cancel(); attempt = null; reading = false; verifying = false
        candidateDigest?.fill(0); candidateDigest = null
    }

    fun revoke() {
        cancelCandidate()
        val previous = connection
        connection = null
        if (previous != null) {
            runCatching { previous.port.setDelegate(null) }
            runCatching { previous.port.disconnect() }
        }
        consent = null
    }

    fun close() { closed = true; revoke() }

    private fun send(to: Connection, type: String): Boolean = runCatching {
        if (connection !== to || !trusted(to.port.sender, to.scope)) return false
        // Metadata only in the native -> extension direction; never echo a candidate.
        to.port.postMessage(JSONObject().put("type", type).put("version", 1))
        true
    }.getOrDefault(false)

    private fun begin(to: Connection, manual: Boolean = false) {
        if (attempt != null || connection !== to || !trusted(to.port.sender, to.scope)) return
        val explicit = consent?.let { it.first == to.scope && SystemClock.elapsedRealtime() <= it.second } == true
        consent = null
        val showResult = manual || explicit
        var pending: EmbeddedCredentialSource.Attempt? = null
        pending = EmbeddedCredentialSource.Attempt.open(app, source, launch.nonce, to.scope.document, explicit,
            pageCurrent = { connection === to && trusted(to.port.sender, to.scope) },
            ready = ready@ { rc ->
                if (attempt !== pending || connection !== to || !trusted(to.port.sender, to.scope)) { pending?.cancel(); return@ready }
                if (rc == 0) {
                    reading = true
                    if (!send(to, "read")) revoke()
                } else {
                    attempt = null; reading = false
                    if (rc in setOf(EmbeddedCredentialSource.CONSENT_REQUIRED, EmbeddedCredentialSource.DISABLED)) send(to, "pause")
                    else revoke() // A busy or retired metadata attempt may retry from a fresh native port.
                    if (showResult) when (rc) {
                        EmbeddedCredentialSource.CONSENT_REQUIRED -> notice("请通过工具栏确认同步本服务器的网页登录。", "Confirm web sign-in synchronization from the toolbar.")
                        EmbeddedCredentialSource.DISABLED -> notice("请先在管理页启用此服务器的网页登录。", "Enable website sign-in for this server in the manager.")
                        else -> notice("登录来源已失效，请重试。", "The sign-in source expired. Try again.")
                    }
                }
            },
            verify = verify@ {
                if (attempt !== pending || connection !== to || !trusted(to.port.sender, to.scope) || candidateDigest == null) {
                    pending?.cancel(); return@verify
                }
                verifying = true
                if (!send(to, "verify")) revoke()
            },
            result = result@ { rc ->
                if (attempt !== pending) return@result
                attempt = null; reading = false; verifying = false
                candidateDigest?.fill(0); candidateDigest = null
                if (connection !== to || !trusted(to.port.sender, to.scope)) return@result
                send(to, "watch")
                if (rc == -7) notice("网页登录账号与当前服务器绑定不一致，未同步。", "The web account does not match this server binding. Nothing was synchronized.")
                else if (showResult) {
                    if (rc == 0) notice("网页登录已独立验证并同步。", "Web sign-in was independently verified and synchronized.")
                    else notice("无法验证此网页登录，未更改保存的账号。", "This web sign-in could not be verified. Saved account details were not changed.")
                }
            })
        attempt = pending
    }

    private val messages = object : WebExtension.MessageDelegate {
        override fun onConnect(port: WebExtension.Port) {
            val scope = current()
            if (port.name != NATIVE_APP || scope == null || !trusted(port.sender, scope) || connection != null) {
                port.disconnect(); return
            }
            val to = Connection(port, scope)
            connection = to
            port.setDelegate(object : WebExtension.PortDelegate {
                override fun onPortMessage(message: Any, incoming: WebExtension.Port) {
                    if (connection !== to || incoming !== to.port) return
                    if (!trusted(incoming.sender, scope)) { revoke(); return }
                    val value = message as? String ?: run { revoke(); return }
                    if (value in setOf("changed", "absent", "failed")) {
                        // Observation remains live while /me, core copying or vault IO is busy.
                        // Absence and read errors shrink permission; neither is a silent return.
                        cancelCandidate()
                        if (value == "changed") begin(to) else send(to, "watch")
                        return
                    }
                    val capture = attempt
                    if ((!reading && !verifying) || capture == null || value.length !in 5..4096 ||
                        !value.startsWith("nfs_") || value.any { it.code !in 33..126 }) { revoke(); return }
                    // Primitive candidate only; never a page-authored JSON command. Verification
                    // rereads the same key but only its fingerprint reaches the manager's proof.
                    val bytes = runCatching { CoreUtf8.encode(value) }.getOrNull() ?: run { revoke(); return }
                    if (verifying) {
                        verifying = false
                        val actual = java.security.MessageDigest.getInstance("SHA-256").digest(bytes)
                        bytes.fill(0)
                        val matches = candidateDigest?.let { java.security.MessageDigest.isEqual(it, actual) } == true
                        actual.fill(0)
                        capture.verified(matches)
                        if (!matches) { cancelCandidate(); send(to, "watch") }
                    } else {
                        reading = false // Exactly one candidate per native-issued sink.
                        candidateDigest = java.security.MessageDigest.getInstance("SHA-256").digest(bytes)
                        capture.submit(bytes)
                    }
                }
                override fun onDisconnect(port: WebExtension.Port) {
                    if (connection === to && port === to.port) revoke()
                }
            })
            begin(to)
        }
    }

    companion object {
        private const val GUARD_ID = "embedded-guard@narrafork.dev"
        private const val GUARD_LOCATION = "resource://android/assets/embedded-guard/"
        private const val NATIVE_APP = "embedded_credentials"
    }
}
