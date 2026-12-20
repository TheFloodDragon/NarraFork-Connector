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
    val warnHttp: Boolean = showHttpWarning(url),
) {
    companion object {
        fun parse(o: JSONObject): Server {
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
                showHttpWarning(url, o),
            )
        }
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
