package dev.narrafork.connector

import org.json.JSONArray
import org.json.JSONObject

/** Persist only opaque registry identities and layout, never a route, title, grant or WebView state. */
internal data class LayoutTab(val id: String, val server: Server)
internal data class MobileLayout(
    val tabs: List<LayoutTab>,
    val active: String?,
    val visible: List<String>,
    val manager: Boolean,
    val split: Int,
) {
    fun encode(): String {
        val records = JSONArray()
        for ((id, server) in tabs) {
            records.put(JSONObject().put("tab", id).put("id", server.id)
                .put("profile", server.profile).put("epoch", server.epoch))
        }
        return JSONObject().put("version", 2).put("tabs", records).put("active", active ?: JSONObject.NULL)
            .put("visible", JSONArray(visible)).put("manager", manager).put("split", split).toString()
    }

    companion object {
        fun decode(raw: String?, servers: Map<String, Server>): MobileLayout? {
            if (raw == null || raw.length !in 1..16384) return null
            return runCatching {
                val root = JSONObject(raw)
                val version = root.get("version")
                if (version != 1 && version != 2) return null
                val rows = root.getJSONArray(if (version == 1) "panes" else "tabs")
                // Gecko grants have their own independent, bounded tab sets.
                val maxTabs = PageRegistry.MAX_LIVE_TABS * (if (BrowserEdition.bundled) BrowserEdition.MAX_SERVERS else 1)
                if (rows.length() !in 1..maxTabs) return null
                val seen = mutableSetOf<String>()
                val tabs = (0 until rows.length()).mapNotNull { index ->
                    val row = rows.optJSONObject(index) ?: return@mapNotNull null
                    val id = row.opt("id") as? String ?: return@mapNotNull null
                    val server = servers[id] ?: return@mapNotNull null
                    val epoch = row.opt("epoch")
                    if (epoch !is Int && epoch !is Long || epoch.toString() != server.epoch.toString() ||
                        server.cleanup != null || !server.selected || server.loginMode == "native") return@mapNotNull null
                    if (version == 2 && row.opt("profile") != server.profile) return@mapNotNull null
                    val tab = if (version == 1) java.util.UUID.randomUUID().toString().replace("-", "")
                        else row.opt("tab") as? String ?: return@mapNotNull null
                    if (!opaqueId.matches(tab) || !seen.add(tab)) return@mapNotNull null
                    LayoutTab(tab, server)
                }
                val counts = tabs.groupingBy { it.server.id }.eachCount()
                if (tabs.isEmpty() || counts.size > BrowserEdition.MAX_SERVERS ||
                    counts.values.any { it > PageRegistry.MAX_LIVE_TABS }) return null
                val visible = if (version == 1) tabs.take(2).map { it.id } else {
                    val ids = root.optJSONArray("visible") ?: JSONArray()
                    (0 until minOf(ids.length(), PageRegistry.MAX_VISIBLE_TABLET)).mapNotNull { ids.opt(it) as? String }
                        .distinct().filter { it in seen }
                }
                val active = (root.opt("active") as? String)?.takeIf { it in seen } ?: visible.lastOrNull() ?: tabs.last().id
                MobileLayout(tabs, active, visible, version == 2 && root.opt("manager") == true,
                    root.optInt("split", 50).coerceIn(25, 75))
            }.getOrNull()
        }
    }
}
