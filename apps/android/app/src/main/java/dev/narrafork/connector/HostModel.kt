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
                if (loginSnapshot) (o.opt("loginMode") as? String)?.takeIf { it in setOf("web", "native") } else null,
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
            (!row.isNull("loginMode") && row.opt("loginMode") !in setOf("web", "native")) ||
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
