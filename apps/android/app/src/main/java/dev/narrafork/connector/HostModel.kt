package dev.narrafork.connector

import org.json.JSONObject

internal val opaqueId = Regex("[0-9a-f]{32}")

internal data class Server(
    val id: String,
    val name: String,
    val url: String,
    val profile: String,
    val selected: Boolean,
    val epoch: Long,
    val user: String?,
    val cleanup: String?,
) {
    companion object {
        fun parse(o: JSONObject): Server {
            val id = o.getString("id")
            val profile = o.getString("profile")
            val epoch = o.getLong("authEpoch")
            require(opaqueId.matches(id) && opaqueId.matches(profile) && epoch >= 0)
            val cleanup = if (o.isNull("cleanup")) null else o.getString("cleanup")
            require(cleanup == null || cleanup == "logout" || cleanup == "remove")
            return Server(
                id,
                o.getString("name"),
                o.getString("url"),
                profile,
                o.getBoolean("selected"),
                epoch,
                if (o.isNull("userId")) null else o.getString("userId"),
                cleanup,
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
