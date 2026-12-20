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

/** Home drops the UI's verified flag, but restoring an already-live core session destroys its reader. */
internal class NativeSessionCheck(
    private val verified: MutableSet<Pair<String, Long>>,
    private val request: (JSONObject, (JSONObject) -> Unit) -> Unit,
    private val scopes: () -> Unit,
    private val render: () -> Unit,
) {
    private class Visit(val server: Server, val generation: Long, var readerReady: ((Boolean) -> Unit)?)
    private var pending: Visit? = null

    fun cancel() { pending = null }

    fun verify(
        server: Server, generation: Long, online: Boolean, readerReady: ((Boolean) -> Unit)?,
        currentServer: () -> Server?,
        restore: (active: () -> Boolean, done: (Boolean) -> Unit) -> Unit,
    ) {
        if (!online || server.user == null) {
            // The core alone decides whether an offline projection is still available.
            readerReady?.invoke(server.user != null)
            return
        }
        // A user refresh can arrive while a shell-initiated restoration is still in flight.
        pending?.takeIf { it.generation == generation && webBinding(it.server, server) }?.let {
            if (readerReady != null) it.readerReady = readerReady
            return
        }
        val visit = Visit(server, generation, readerReady)
        pending = visit
        val binding = server.id to server.epoch
        val wasVerified = binding in verified
        fun active() = pending === visit && webBinding(server, currentServer())
        fun finish(success: Boolean) {
            if (!active()) return
            pending = null
            val changed = if (success) verified.add(binding) else verified.remove(binding)
            if (changed) scopes()
            val open = visit.readerReady
            if (open != null) open(success) else if (changed || success != wasVerified) render()
        }
        var checked = false
        request(cmd("service.status", "serverId" to server.id)) { reply ->
            if (checked || !active()) return@request
            checked = true
            val data = reply.optJSONObject("data").takeIf { reply.opt("ok") == true }
            when {
                wireInteger(data?.opt("authEpoch")) != server.epoch -> finish(false)
                data?.opt("verified") == true -> finish(true)
                data?.opt("verified") == false -> {
                    if (verified.remove(binding)) scopes()
                    restore(::active, ::finish)
                }
                else -> finish(false)
            }
        }
    }
}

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

    /** A manual open waits for this visit's account check, including its optional cache mount. */
    fun open(
        server: String, topic: String, manual: Boolean,
        current: () -> Boolean,
        verify: ((Boolean) -> Unit) -> Unit,
        request: (JSONObject, (JSONObject) -> Unit) -> Unit,
        display: (JSONObject?) -> Unit,
        readLatest: () -> Unit,
    ) {
        val check = begin()
        fun ready(allowed: Boolean) {
            if (pending !== check || !current()) return
            if (!allowed) {
                pending = null
                display(null)
                return
            }
            val ticket = begin()
            request(openReaderCommand(server, topic, manual)) { reply ->
                val data = reply.optJSONObject("data").takeIf { reply.optBoolean("ok") }
                val opened = wireInteger(data?.opt("paneHandle"))?.let { ReaderPane(server, topic, it) }
                if (!complete(ticket, opened, current())) return@request
                display(if (opened == null) null else data?.optJSONObject("preview"))
                if (manual && opened != null) readLatest()
            }
        }
        if (manual) verify(::ready) else ready(true)
    }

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
