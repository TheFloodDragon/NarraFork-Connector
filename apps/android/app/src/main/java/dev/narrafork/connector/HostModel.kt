package dev.narrafork.connector

import org.json.JSONObject

internal val opaqueId = Regex("[0-9a-f]{32}")

// Only an explicit boolean from the shared core may hide an HTTP warning.
internal fun showHttpWarning(url: String, result: JSONObject? = null) =
    url.trimStart().startsWith("http:", ignoreCase = true) && result?.opt("warnHttp") != false

internal data class Server(
    val id: String,
    val name: String,
    val url: String,
    val profile: String,
    val selected: Boolean,
    val epoch: Long,
    val user: String?,
    val cleanup: String?,
    // Only list supplies a current, read-only identity projection. Other responses are not proof.
    val loginMode: String? = null,
    val loginState: String = "unavailable",
    val verifiedAt: Long? = null,
    val warnHttp: Boolean = showHttpWarning(url),
) {
    companion object {
        fun parse(o: JSONObject, loginSnapshot: Boolean = false): Server {
            val id = o.getString("id")
            val profile = o.getString("profile")
            val epoch = o.getLong("authEpoch")
            val url = o.getString("url")
            require(opaqueId.matches(id) && opaqueId.matches(profile) && epoch >= 0)
            val cleanup = if (o.isNull("cleanup")) null else o.getString("cleanup")
            require(cleanup == null || cleanup == "logout" || cleanup == "remove")
            return Server(
                id,
                o.getString("name"),
                url,
                profile,
                o.getBoolean("selected"),
                epoch,
                if (o.isNull("userId")) null else o.getString("userId"),
                cleanup,
                if (loginSnapshot) (o.opt("loginMode") as? String)?.takeIf { it in setOf("web", "native", "webviewSession") } else null,
                if (loginSnapshot) LoginStatus.snapshotState(o) else "unavailable",
                if (loginSnapshot) LoginStatus.timestamp(o.opt("verifiedAt")) else null,
                showHttpWarning(url, o),
            )
        }
    }
}

/** No URL, saved userId, web page or host health check can establish signed-in state. */
internal object LoginStatus {
    private val states = setOf("locked", "cleanup", "disconnected", "offline", "checking", "verified", "unverified",
        "webUnknown", "signedOut", "mfa", "expired", "unavailable", "mismatch")

    fun timestamp(raw: Any?): Long? = (raw as? Number)?.toString()?.toLongOrNull()?.takeIf { it in 0L..9007199254740991L }

    fun snapshotState(row: JSONObject): String {
        // Missing or malformed projections from older cores stay usable, but never show a logged-in identity.
        if (!row.has("loginMode") || !row.has("verifiedAt") ||
            (!row.isNull("loginMode") && row.opt("loginMode") !in setOf("web", "native", "webviewSession")) ||
            (!row.isNull("verifiedAt") && timestamp(row.opt("verifiedAt")) == null)) return "unavailable"
        return (row.opt("loginState") as? String)?.takeIf { it in states } ?: "unavailable"
    }

    fun state(server: Server, locked: Boolean, online: Boolean): String = when {
        locked -> "locked"
        server.cleanup != null -> "cleanup"
        !server.selected -> "disconnected"
        !online -> "offline"
        else -> server.loginState
    }

    fun label(state: String, user: String?, chinese: Boolean): String {
        fun t(zh: String, en: String) = if (chinese) zh else en
        return when (state) {
            "locked" -> t("设备已锁定", "Device locked")
            "cleanup" -> t("清理待完成", "Cleanup pending")
            "disconnected" -> t("未连接", "Disconnected")
            "offline" -> t("离线，保留登录状态", "Offline; sign-in is kept")
            "checking" -> t("正在核验登录状态", "Checking sign-in")
            "verified" -> t("已验证", "Verified") + user?.takeIf { it.isNotBlank() }?.let { ": $it" }.orEmpty()
            "unverified" -> t("身份待核验", "Identity not verified")
            "webUnknown" -> t("网页登录状态待核验", "Website sign-in not yet verified")
            "signedOut" -> t("未登录", "Signed out")
            "mfa" -> t("需完成多因素验证", "Complete multi-factor verification")
            "expired" -> t("需重新登录", "Sign in again")
            "mismatch" -> t("账号已变化，请重新核验", "Account changed; verify again")
            else -> t("暂时无法核验", "Verification unavailable")
        }
    }

    fun source(mode: String?, chinese: Boolean): String = when (mode) {
        "web" -> if (chinese) "网页登录" else "Website sign-in"
        "native" -> if (chinese) "应用内登录" else "In-app sign-in"
        "webviewSession" -> if (chinese) "已核验网页会话" else "Verified website session"
        else -> if (chinese) "未选择登录方式" else "No sign-in method selected"
    }

    fun checkedAt(timestamp: Long?, chinese: Boolean): String {
        if (timestamp == null) return if (chinese) "尚无成功核验时间" else "No successful verification yet"
        val locale = if (chinese) java.util.Locale.SIMPLIFIED_CHINESE else java.util.Locale.ENGLISH
        val text = java.text.DateFormat.getDateTimeInstance(java.text.DateFormat.SHORT, java.text.DateFormat.SHORT, locale)
            .format(java.util.Date(timestamp))
        return if (chinese) "最近核验：$text" else "Last verified: $text"
    }
}

internal fun cmd(op: String, vararg items: Pair<String, Any?>) =
    JSONObject().put("op", op).apply {
        items.forEach { (key, value) -> if (value != null) put(key, value) }
    }

internal fun sameBinding(a: Server, b: Server?) =
    b != null &&
        a.id == b.id &&
        a.profile == b.profile &&
        a.epoch == b.epoch &&
        b.cleanup == null &&
        b.selected

/** Non-secret account settings are not a /me proof and must never supply a login username. */
internal data class NativeAccount(
    val credentialSource: String?,
    val savedCredentialsSource: String?,
    val credentialsSaved: Boolean,
    val startupAutoLogin: Boolean,
    val startupEligible: Boolean,
    val startupAttempted: Boolean,
    val webEnabled: Boolean,
    val nativeEnabled: Boolean,
    // Persisted native consent to verify candidates, never proof that a new candidate is valid.
    val webSessionAuthorized: Boolean = false,
) {
    val canStart get() = startupAutoLogin && credentialsSaved && savedCredentialsSource == "nativePassword" &&
        startupEligible && !startupAttempted
    // First import creates nativeEnabled only after independent /me succeeds. Requiring it
    // here would make a web-only account unable to authorize its first candidate.
    val canImportWebSession get() = webEnabled

    companion object {
        private val sources = setOf("nativePassword", "savedPassword", "savedSession", "webViewSession")

        fun parse(data: JSONObject?, server: Server): NativeAccount? {
            if (data == null || data.opt("serverId") != server.id || data.opt("profile") != server.profile ||
                wireInteger(data.opt("authEpoch")) != server.epoch) return null
            val flags = listOf("credentialsSaved", "startupAutoLogin", "startupEligible", "startupAttempted", "webEnabled", "nativeEnabled")
            if (flags.any { data.opt(it) !is Boolean } || !data.has("credentialSource") || !data.has("savedCredentialsSource") ||
                data.has("webSessionAuthorized") && data.opt("webSessionAuthorized") !is Boolean) return null
            val source = if (data.isNull("credentialSource")) null else {
                (data.opt("credentialSource") as? String)?.takeIf { it in sources } ?: return null
            }
            val savedSource = if (data.isNull("savedCredentialsSource")) null else {
                (data.opt("savedCredentialsSource") as? String)?.takeIf { it == "nativePassword" } ?: return null
            }
            val saved = data.opt("credentialsSaved") == true
            if (saved != (savedSource != null)) return null
            return NativeAccount(source, savedSource, saved, data.opt("startupAutoLogin") == true,
                data.opt("startupEligible") == true, data.opt("startupAttempted") == true,
                data.opt("webEnabled") == true, data.opt("nativeEnabled") == true,
                data.opt("webSessionAuthorized") == true)
        }

        fun sourceLabel(source: String?, chinese: Boolean): String = when (source) {
            "nativePassword" -> if (chinese) "本次原生密码登录" else "Native password sign-in"
            "savedPassword" -> if (chinese) "已保存的账号与密码" else "Saved username and password"
            "savedSession" -> if (chinese) "已保存的会话" else "Saved session"
            "webViewSession" -> if (chinese) "独立核验的网页会话" else "Independently verified website session"
            else -> if (chinese) "尚无已核验凭证" else "No verified credential yet"
        }
    }
}

internal fun sameAccountScope(a: Server, b: Server?) = b != null && a.id == b.id && a.epoch == b.epoch &&
    a.profile == b.profile && a.url == b.url && a.cleanup == null && b.cleanup == null

/** Held by the activity's companion: rotation, resume, policy refresh and reconnect never reset it. */
internal class NativeStartupGate {
    private var claimed = false

    fun claim(ready: Boolean, online: Boolean, servers: Collection<Server>): List<Server> {
        if (claimed || !ready || !online) return emptyList()
        claimed = true
        // Selection is intentionally absent: the core admits and selects its eligible startup accounts.
        return servers.filter { it.cleanup == null }.distinctBy { it.id }
    }
}

internal class StartupAttempt private constructor(val id: Long) {
    private var mayFallback = true

    fun fallback(rc: Int): Boolean {
        if (!mayFallback) return false
        mayFallback = false
        return rc == 3
    }

    companion object {
        fun parse(reply: JSONObject): StartupAttempt? {
            val data = reply.optJSONObject("data").takeIf { reply.opt("ok") == true } ?: return null
            if (data.opt("action") != "restoreSession") return null
            return wireInteger(data.opt("attempt"))?.let(::StartupAttempt)
        }
    }
}
