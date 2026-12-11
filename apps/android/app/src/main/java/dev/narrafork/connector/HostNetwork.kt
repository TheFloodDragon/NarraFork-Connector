package dev.narrafork.connector

import android.os.Handler
import android.os.Looper
import androidx.webkit.ProxyConfig
import androidx.webkit.ProxyController
import androidx.webkit.WebViewFeature
import java.net.IDN
import java.net.URI
import java.util.Locale
import java.util.concurrent.Executor
import org.json.JSONObject

/** The same explicit routing vocabulary as the native engine; never a system-proxy mode. */
@ConsistentCopyVisibility
internal data class HostProxy
private constructor(val mode: String, val host: String?, val port: Int?, val hasCredentials: Boolean = false) {
    val authority: String
        get() = (if (host?.contains(':') == true) "[$host]" else host.orEmpty()) + ":$port"

    val rule: String
        get() = if (mode == "direct") "direct://" else "$mode://$authority"

    fun routeJson(): JSONObject =
        JSONObject().put("mode", mode).apply {
            if (mode != "direct") {
                put("host", host)
                put("port", port)
            }
        }

    fun json(): JSONObject = routeJson().apply {
        if (hasCredentials) put("hasCredentials", true)
    }

    fun credentialInput(username: String, password: String): JSONObject {
        require(mode != "direct" && (mode != "http" || ':' !in username))
        for (value in listOf(username, password)) {
            require(value.isNotEmpty() && value.none { it.isISOControl() })
            val bytes = CoreUtf8.encode(value)
            try { require(bytes.size <= 255) } finally { bytes.fill(0) }
        }
        return JSONObject().put("username", username).put("password", password)
    }

    fun webViewConfig(): ProxyConfig {
        require(!hasCredentials)
        return ProxyConfig.Builder()
            .apply {
                if (mode == "direct") addDirect()
                else {
                    addProxyRule(rule)
                    // AndroidX 1.18.0 ProxyConfig.java:301-319 removes localhost/link-local bypass.
                    removeImplicitRules()
                }
            }
            .build()
    }

    companion object {
        fun input(mode: String, host: String = "", port: String = ""): HostProxy {
            require(mode in setOf("direct", "http", "socks5"))
            if (mode == "direct") return HostProxy(mode, null, null)
            require(port.isNotEmpty() && port.all { it in '0'..'9' })
            val number = requireNotNull(port.toIntOrNull()).also { require(it in 1..65535) }
            require(
                host.length in 1..1024 &&
                    host.none { it.isWhitespace() || it.isISOControl() || it in "/\\@?#%" }
            )
            val value =
                if (host.startsWith('[') && host.endsWith(']')) host.substring(1, host.length - 1)
                else host
            val canonical =
                if (value.contains(':')) {
                    require(value.none { it == '[' || it == ']' })
                    require(URI("http://[$value]:$number").host != null)
                    value.lowercase(Locale.ROOT)
                } else {
                    require(host == value)
                    val ascii = IDN.toASCII(value, IDN.USE_STD3_ASCII_RULES).lowercase(Locale.ROOT)
                    val labels = ascii.removeSuffix(".").split('.')
                    require(
                        ascii.removeSuffix(".").length in 1..253 &&
                            labels.all {
                                it.length in 1..63 &&
                                    it.first().isLetterOrDigit() &&
                                    it.last().isLetterOrDigit() &&
                                    it.all { c -> c in 'a'..'z' || c in '0'..'9' || c == '-' }
                            }
                    )
                    // Do not reinterpret legacy numeric IPv4 spellings as a different endpoint.
                    if (
                        labels.last().all { it in '0'..'9' } ||
                            labels.last().matches(Regex("0x[0-9a-f]+"))
                    ) {
                        require(
                            labels.size == 4 &&
                                labels.all {
                                    it.all { c -> c in '0'..'9' } &&
                                        (it == "0" || !it.startsWith('0')) &&
                                        it.toIntOrNull() in 0..255
                                } &&
                                !ascii.endsWith('.')
                        )
                    }
                    ascii
                }
            return HostProxy(mode, canonical, number)
        }

        fun parse(o: JSONObject): HostProxy {
            val mode = o.get("mode") as? String ?: throw IllegalArgumentException()
            val hasCredentials = o.has("hasCredentials")
            val expected = if (mode == "direct") setOf("mode") else
                setOf("mode", "host", "port").let { if (hasCredentials) it + "hasCredentials" else it }
            require(o.keys().asSequence().toSet() == expected)
            if (mode == "direct") return input(mode)
            require(!hasCredentials || o.get("hasCredentials") == true)
            val port = o.get("port")
            require(port is Int || port is Long)
            return input(
                mode,
                o.get("host") as? String ?: throw IllegalArgumentException(),
                port.toString(),
            ).copy(hasCredentials = hasCredentials)
        }
    }
}

internal data class HostNetworkState(
    val proxy: HostProxy,
    val activeProxy: HostProxy,
    val restartRequired: Boolean,
) {
    companion object {
        fun parse(o: JSONObject): HostNetworkState {
            require(o.keys().asSequence().toSet() == setOf("proxy", "activeProxy", "restartRequired"))
            val saved = HostProxy.parse(o.getJSONObject("proxy"))
            val active = HostProxy.parse(o.getJSONObject("activeProxy"))
            val restart = o.get("restartRequired") as? Boolean ?: throw IllegalArgumentException()
            require(restart == (saved != active) || (restart && saved.hasCredentials))
            return HostNetworkState(saved, active, restart)
        }
    }
}

/** UI-thread state machine. A newer Activity cannot overtake an unfinished global override. */
internal class ProxySwitch(private val apply: (HostProxy, (String?) -> Unit) -> Unit) {
    @Volatile private var owner = 0L
    @Volatile private var readyOwner: Long? = null
    private var target: HostProxy? = null
    private var applied: HostProxy? = null
    private var inFlight: HostProxy? = null
    private var callback: ((String?) -> Unit)? = null

    fun claim(): Long {
        owner++
        readyOwner = null
        target = null
        callback = null
        return owner
    }

    fun release(lease: Long) {
        if (owner == lease) claim()
    }

    fun ready(lease: Long) = owner == lease && readyOwner == lease

    fun ensure(lease: Long, config: HostProxy, done: (String?) -> Unit) {
        if (lease != owner) return
        readyOwner = null
        target = config
        callback = done
        pump()
    }

    private fun pump() {
        if (inFlight != null) return
        val desired = target ?: return
        if (applied == desired) {
            finish(null)
            return
        }
        inFlight = desired
        apply(desired) { error ->
            check(inFlight == desired)
            inFlight = null
            applied = if (error == null) desired else null
            if (target == desired) finish(error) else pump()
        }
    }

    private fun finish(error: String?) {
        readyOwner = if (error == null) owner else null
        val done = callback
        callback = null
        done?.invoke(error)
    }
}

/** ProxyController is process-global, including persistent and temporary WebView profiles. */
internal object WebViewNetwork {
    private val main = Handler(Looper.getMainLooper())
    private val executor = Executor { main.post(it) }
    private val state = ProxySwitch { proxy, done ->
        try {
            if (proxy.hasCredentials) {
                done("browserProxyCredentialsUnsupported")
            } else if (!WebViewFeature.isFeatureSupported(WebViewFeature.PROXY_OVERRIDE)) {
                done("proxyOverrideUnavailable")
            } else {
                val config = proxy.webViewConfig()
                // clearProxyOverride would restore OS proxy settings, which is not explicit direct.
                ProxyController.getInstance().setProxyOverride(config, executor) { done(null) }
            }
        } catch (_: Exception) {
            done("proxyOverrideFailed")
        } catch (_: LinkageError) {
            done("proxyOverrideFailed")
        }
    }

    fun claim() = state.claim()

    fun release(owner: Long) = state.release(owner)

    fun ready(owner: Long) = state.ready(owner)

    fun ensure(owner: Long, proxy: HostProxy, done: (String?) -> Unit) =
        state.ensure(owner, proxy, done)
}

/** Skip only identical queued facts. Failed delivery permits the same value to be retried. */
internal class ChangedPayloads {
    private val sent = mutableMapOf<String, String>()

    fun changed(key: String, value: String): Boolean {
        if (sent[key] == value) return false
        sent[key] = value
        return true
    }

    fun failed(key: String, value: String) {
        if (sent[key] == value) sent.remove(key)
    }

    fun forget(key: String) {
        sent.remove(key)
    }

    fun retain(keys: Set<String>) {
        sent.keys.retainAll(keys)
    }
}
