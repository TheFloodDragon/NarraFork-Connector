package dev.narrafork.connector

import org.json.JSONObject

internal val narratorId = Regex("[A-Za-z0-9_-]{1,128}")
internal const val MAX_WIRE_INTEGER = 9_007_199_254_740_991L
internal const val MAX_READER_SECONDS = 32_503_680_000L

internal fun wireInteger(value: Any?): Long? = when (value) {
    is Int -> value.toLong()
    is Long -> value
    else -> null
}?.takeIf { it in 1..MAX_WIRE_INTEGER }

internal fun openReaderCommand(server: String, topic: String, manual: Boolean) =
    cmd("reader.open", "serverId" to server, "narratorId" to topic, "manual" to manual)

internal data class ReaderPane(val server: String, val topic: String, val handle: Long) {
    fun preview(before: Long?) = command("reader.preview", before)
    fun read(before: Long?) = command(if (before == null) "reader.view" else "reader.page", before)
    fun release() = command("reader.release", null)

    private fun command(op: String, before: Long?) =
        cmd(op, "serverId" to server, "narratorId" to topic, "paneHandle" to handle, "beforeSeq" to before)
}

/** A canceled open may still return a handle. Release only that handle, never its replacement. */
internal class ReaderPaneSlot(private val release: (ReaderPane) -> Unit) {
    private var pending: Any? = null
    var pane: ReaderPane? = null
        private set

    fun begin(): Any {
        clear()
        return Any().also { pending = it }
    }

    fun complete(ticket: Any, opened: ReaderPane?, current: Boolean): Boolean {
        if (pending !== ticket) {
            opened?.let(release)
            return false
        }
        pending = null
        if (!current) {
            opened?.let(release)
            return false
        }
        pane = opened
        return true
    }

    fun clear() {
        pending = null
        val old = pane
        pane = null
        old?.let(release)
    }
}

internal data class RecentNarrator(val id: String, val lastViewedAt: Long, val trackingUntil: Long?) {
    companion object {
        fun parse(data: JSONObject?): List<RecentNarrator> {
            val items = data?.optJSONArray("items") ?: return emptyList()
            return (0 until items.length().coerceAtMost(100)).mapNotNull { i ->
                val row = items.optJSONObject(i) ?: return@mapNotNull null
                val id = row.opt("narratorId") as? String ?: return@mapNotNull null
                val at = wireInteger(row.opt("lastViewedAt"))?.takeIf { it <= MAX_READER_SECONDS }
                val until = wireInteger(row.opt("trackingUntil"))?.takeIf { it <= MAX_READER_SECONDS }
                if (!narratorId.matches(id) || at == null || (until == null && !row.isNull("trackingUntil"))) null
                else RecentNarrator(id, at, until)
            }.distinctBy { it.id }
        }
    }
}

internal data class ReaderBlock(val kind: String, val text: String)

internal data class ReaderRow(val role: String, val time: String, val blocks: List<ReaderBlock>)

/** Only content that affects the window; renewing a lease must not replace selectable TextViews. */
internal data class ReaderWindow(
    val anchorLost: Boolean,
    val older: Long,
    val rows: List<ReaderRow>,
) {
    companion object {
        fun parse(data: JSONObject): ReaderWindow {
            val rows = data.getJSONArray("rows")
            return ReaderWindow(
                data.optBoolean("anchorLost"),
                wireInteger(data.opt("beforeSeq")) ?: -1L,
                (0 until rows.length().coerceAtMost(100)).map { i ->
                    val row = rows.getJSONObject(i)
                    val blocks = row.optJSONArray("blocks")
                    ReaderRow(
                        row.optString("role"),
                        row.optString("time"),
                        (0 until (blocks?.length() ?: 0).coerceAtMost(256)).mapNotNull { j ->
                            blocks?.optJSONObject(j)?.let { block ->
                                val kind = block.optString("kind")
                                ReaderBlock(
                                    kind,
                                    if (kind == "text") block.optString("text") else "",
                                )
                            }
                        },
                    )
                },
            )
        }

        fun leaseDue(status: String?, source: String?, confirmedAt: Long, expiresAt: Long, now: Long): Long {
            if (status !in setOf("online", "syncing", "offline") ||
                confirmedAt !in 1..MAX_READER_SECONDS || confirmedAt * 1000 > now ||
                expiresAt !in 0..MAX_READER_SECONDS) return 0
            // Only an older online reply may omit the deadline; cached material always needs one.
            val due = when {
                expiresAt > 0 -> expiresAt * 1000
                status == "online" && source.isNullOrEmpty() -> confirmedAt * 1000 + 60_000
                else -> return 0
            }
            return due.takeIf { it > now } ?: 0
        }
    }
}
