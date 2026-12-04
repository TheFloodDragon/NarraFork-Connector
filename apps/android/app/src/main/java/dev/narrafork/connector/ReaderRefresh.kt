package dev.narrafork.connector

import org.json.JSONObject

/** One active read plus the latest desired window. Cancel never admits an old callback again. */
internal class LatestRead<T> {
    data class Ticket<T>(val serial: Long, val value: T)

    data class Completed<T>(val display: Boolean, val next: Ticket<T>?)

    private var serial = 0L
    private var active: Ticket<T>? = null
    private var pending: T? = null
    val busy: Boolean
        get() = active != null

    fun request(value: T): Ticket<T>? {
        val running = active
        if (running != null) {
            pending = value.takeUnless { it == running.value }
            return null
        }
        return Ticket(++serial, value).also { active = it }
    }

    fun complete(ticket: Ticket<T>): Completed<T>? {
        if (active != ticket) return null
        active = null
        val desired = pending
        pending = null
        return if (desired == null) Completed(true, null) else Completed(false, request(desired))
    }

    fun cancel() {
        active = null
        pending = null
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
                data.optLong("beforeSeq", -1),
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

        fun due(expiresAt: Long) = if (expiresAt in 1..32503680000L) expiresAt * 1000 else 0L

        fun visible(status: String?, confirmedAt: Long, expiresAt: Long, now: Long): Boolean {
            if (
                status !in setOf("online", "syncing", "offline") ||
                    confirmedAt !in 1..32503680000L ||
                    expiresAt !in 0..32503680000L
            )
                return false
            val due = due(expiresAt)
            return (status != "offline" || due != 0L) && (due == 0L || due > now)
        }
    }
}
