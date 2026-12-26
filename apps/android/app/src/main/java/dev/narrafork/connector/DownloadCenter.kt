package dev.narrafork.connector

import android.app.AlertDialog
import android.content.ContentValues
import android.content.Context
import android.database.sqlite.SQLiteDatabase
import android.database.sqlite.SQLiteOpenHelper
import android.os.Handler
import android.os.Looper
import android.view.ViewGroup
import android.widget.LinearLayout
import android.widget.ScrollView
import java.io.File
import java.nio.channels.FileChannel
import java.nio.channels.FileLock
import java.nio.channels.OverlappingFileLockException
import java.nio.file.StandardOpenOption
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import org.json.JSONArray
import org.json.JSONObject

internal data class DownloadTaskRef(
    val id: String,
    val owner: String,
    val scope: FileScope,
)

internal data class DownloadLedgerEntry(
    val id: String,
    val serverId: String,
    val name: String,
    val status: String,
    val received: Long,
    val total: Long?,
    val reason: String?,
    val canReveal: Boolean = false,
) {
    fun publicJson() = JSONObject()
        .put("id", id)
        .put("serverId", serverId)
        .put("name", safeDownloadName(name))
        .put("status", status)
        .put("received", received)
        .put("total", total ?: JSONObject.NULL)
        .put("reason", reason ?: JSONObject.NULL)
        .put("canReveal", false)
}

internal fun safeDownloadName(raw: String): String = raw.takeIf {
    it.length <= 255 && it.none { c -> c == '/' || c == '\\' || c == ':' || c.isISOControl() ||
        c in '\u202a'..'\u202e' || c in '\u2066'..'\u2069' }
}.orEmpty()

internal fun downloadTransitionAllowed(from: String, to: String) = when (from) {
    "choosing" -> to in setOf("choosing", "receiving", "canceling", "failed", "canceled")
    "receiving" -> to in setOf("receiving", "checking", "canceling", "failed", "canceled")
    "checking" -> to in setOf("checking", "completed", "canceling", "failed", "canceled")
    // A committed rename wins if cancellation arrives after the final filesystem commit.
    "canceling" -> to in setOf("canceling", "completed", "failed", "canceled")
    else -> false
}

internal fun validDownloadScope(scope: FileScope): Boolean =
    opaqueId.matches(scope.serverId) &&
        (if (scope.publicPage) FileRules.publicProfile(scope.profileName) else opaqueId.matches(scope.profileName)) &&
        scope.authEpoch >= 0 && scope.documentEpoch >= 0

/** App-private SQLite ledger shared by the manager and all Gecko processes. */
internal object DownloadCenter {
    private const val DB_NAME = "nf-download-center.sqlite"
    private const val DB_VERSION = 1
    private const val MAX_ITEMS = 64
    private const val MAX_BYTES = 64L * 1024 * 1024
    private const val POLL_MS = 300L
    private const val HEARTBEAT_MS = 2_000L

    private val main by lazy(LazyThreadSafetyMode.SYNCHRONIZED) { Handler(Looper.getMainLooper()) }
    private val io = Executors.newSingleThreadExecutor { runnable ->
        Thread(runnable, "nf-download-center").apply { isDaemon = true }
    }
    private val watcher = Executors.newScheduledThreadPool(1) { runnable ->
        Thread(runnable, "nf-download-watch").apply { isDaemon = true }
    }
    private val watchHandles = ConcurrentHashMap<String, ScheduledFuture<*>>()
    private val dbMutex = Any()
    @Volatile private var helper: LedgerDb? = null
    @Volatile private var processOwner: ProcessOwner? = null

    private data class ProcessOwner(
        val id: String,
        val file: File,
        val channel: FileChannel,
        val lock: FileLock,
    ) {
        fun close(removeFile: Boolean) {
            runCatching { lock.release() }
            runCatching { channel.close() }
            if (removeFile) runCatching { file.delete() }
        }
    }

    private class LedgerDb(context: Context) : SQLiteOpenHelper(context, DB_NAME, null, DB_VERSION) {
        override fun onCreate(db: SQLiteDatabase) {
            db.execSQL(
                """CREATE TABLE downloads (
                    id TEXT PRIMARY KEY NOT NULL,
                    owner TEXT NOT NULL,
                    serverId TEXT NOT NULL,
                    authEpoch INTEGER NOT NULL,
                    profileName TEXT NOT NULL,
                    documentEpoch INTEGER NOT NULL,
                    scopeHash TEXT NOT NULL,
                    name TEXT NOT NULL,
                    status TEXT NOT NULL,
                    received INTEGER NOT NULL,
                    total INTEGER,
                    reason TEXT,
                    cancelRequested INTEGER NOT NULL DEFAULT 0,
                    updatedAt INTEGER NOT NULL,
                    CHECK (status IN ('choosing','receiving','checking','canceling','completed','failed','canceled')),
                    CHECK (received >= 0 AND (total IS NULL OR total >= 0))
                )""".trimIndent(),
            )
            db.execSQL("CREATE INDEX downloads_owner_status ON downloads(owner, status)")
            db.execSQL("CREATE INDEX downloads_updated ON downloads(updatedAt DESC)")
        }

        override fun onUpgrade(db: SQLiteDatabase, oldVersion: Int, newVersion: Int) {
            // This database is local operational state. No task can be resumed from an unknown schema.
            db.execSQL("DROP TABLE IF EXISTS downloads")
            onCreate(db)
        }
    }

    private fun db(context: Context): SQLiteDatabase {
        var current = helper
        if (current == null) synchronized(this) {
            current = helper
            if (current == null) {
                current = LedgerDb(context.applicationContext)
                helper = current
            }
        }
        return requireNotNull(current).writableDatabase
    }

    private fun newId() = UUID.randomUUID().toString().replace("-", "")

    private fun scopeHash(scope: FileScope): String {
        val source = listOf(scope.serverId, scope.authEpoch.toString(), scope.profileName,
            scope.mountUrl, scope.documentEpoch.toString()).joinToString("\u0000")
        return MessageDigest.getInstance("SHA-256").digest(source.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(it) }
    }

    private fun owner(context: Context): ProcessOwner = processOwner ?: synchronized(this) {
        processOwner ?: run {
            val root = context.noBackupFilesDir.canonicalFile
            val dir = File(root, "download-owner-locks")
            check((dir.isDirectory || dir.mkdir()) && dir.canonicalFile.parentFile == root)
            val token = newId()
            val file = File(dir, "$token.lock")
            val channel = FileChannel.open(file.toPath(), StandardOpenOption.CREATE, StandardOpenOption.WRITE)
            val lock = try { channel.tryLock() } catch (e: OverlappingFileLockException) { null }
            if (lock == null) { channel.close(); throw IllegalStateException("Download owner lock unavailable") }
            ProcessOwner(token, file, channel, lock).also { processOwner = it }
        }
    }

    private fun isTerminal(status: String) = status in setOf("completed", "failed", "canceled")


    private fun validReason(reason: String?) = reason?.takeIf { it in setOf(
        "DOWNLOAD_BUSY", "DOWNLOAD_POLICY_BLOCKED", "DOWNLOAD_TIMEOUT", "DOWNLOAD_SIZE_LIMIT",
        "DOWNLOAD_SIZE_MISMATCH", "DOWNLOAD_INTERRUPTED", "DOWNLOAD_CLEANUP_FAILED",
        "DOWNLOAD_SOURCE_CLOSED", "DOWNLOAD_UNSUPPORTED_RESPONSE", "DOWNLOAD_NOT_ATTACHMENT",
    ) }

    internal data class Stored(
        val id: String, val owner: String, val serverId: String, val authEpoch: Long,
        val profileName: String, val documentEpoch: Long, val scopeHash: String,
        val name: String, val status: String, val received: Long, val total: Long?,
        val reason: String?, val cancelRequested: Boolean,
    )

    private fun read(db: SQLiteDatabase, id: String): Stored? = db.query(
        "downloads", arrayOf("id", "owner", "serverId", "authEpoch", "profileName", "documentEpoch",
            "scopeHash", "name", "status", "received", "total", "reason", "cancelRequested"),
        "id=?", arrayOf(id), null, null, null,
    ).use { cursor ->
        if (!cursor.moveToFirst()) null else Stored(
            cursor.getString(0), cursor.getString(1), cursor.getString(2), cursor.getLong(3),
            cursor.getString(4), cursor.getLong(5), cursor.getString(6), cursor.getString(7),
            cursor.getString(8), cursor.getLong(9), if (cursor.isNull(10)) null else cursor.getLong(10),
            if (cursor.isNull(11)) null else cursor.getString(11), cursor.getInt(12) != 0,
        )
    }

    private fun refMatches(row: Stored, ref: DownloadTaskRef) = row.owner == ref.owner &&
        row.serverId == ref.scope.serverId && row.authEpoch == ref.scope.authEpoch &&
        row.profileName == ref.scope.profileName && row.documentEpoch == ref.scope.documentEpoch &&
        row.scopeHash == scopeHash(ref.scope)

    /** A lock is held for every process with live transfers. A successful tryLock proves its owner exited. */
    private fun ownerExited(context: Context, id: String): Boolean {
        if (processOwner?.id == id) return false
        if (!Regex("[a-f0-9]{32}").matches(id)) return true
        val root = context.noBackupFilesDir.canonicalFile
        val dir = File(root, "download-owner-locks")
        if (!dir.exists()) return true
        val file = File(dir, "$id.lock")
        if (!file.exists()) return true
        val channel = runCatching { FileChannel.open(file.toPath(), StandardOpenOption.CREATE, StandardOpenOption.WRITE) }.getOrNull()
            ?: return false
        val lock = try { channel.tryLock() } catch (e: OverlappingFileLockException) { null }
        if (lock == null) { runCatching { channel.close() }; return false }
        runCatching { lock.release() }
        runCatching { channel.close() }
        runCatching { file.delete() }
        return true
    }

    private fun pruneExited(context: Context, db: SQLiteDatabase) {
        val owners = mutableSetOf<String>()
        db.query("downloads", arrayOf("owner"), "status NOT IN ('completed','failed','canceled')",
            null, null, null, null).use { c -> while (c.moveToNext()) owners += c.getString(0) }
        val dead = owners.filter { ownerExited(context, it) }
        if (dead.isEmpty()) return
        db.beginTransaction()
        try {
            val values = ContentValues().apply {
                put("status", "failed"); put("reason", "DOWNLOAD_INTERRUPTED")
                put("cancelRequested", 0); put("updatedAt", System.currentTimeMillis())
            }
            dead.forEach { db.update("downloads", values, "owner=? AND status NOT IN ('completed','failed','canceled')", arrayOf(it)) }
            db.setTransactionSuccessful()
        } finally { db.endTransaction() }
    }

    internal fun begin(scope: FileScope, name: String): DownloadTaskRef? {
        require(validDownloadScope(scope))
        val context = DownloadAppContext.require()
        var ownerId: String? = null
        val result = try {
            synchronized(dbMutex) {
                val process = owner(context)
                ownerId = process.id
                val database = db(context)
                pruneExited(context, database)
                database.inTransaction {
                    val count = android.database.DatabaseUtils.longForQuery(database, "SELECT COUNT(*) FROM downloads", null).toInt()
                    if (count >= MAX_ITEMS) {
                        database.execSQL("DELETE FROM downloads WHERE id IN (SELECT id FROM downloads WHERE status IN ('completed','failed','canceled') ORDER BY updatedAt ASC LIMIT ?)", arrayOf(count - MAX_ITEMS + 1))
                    }
                    val remaining = android.database.DatabaseUtils.longForQuery(database, "SELECT COUNT(*) FROM downloads", null).toInt()
                    if (remaining >= MAX_ITEMS) null else {
                        val id = newId()
                        val ref = DownloadTaskRef(id, process.id, scope)
                        val values = ContentValues().apply {
                            put("id", id); put("owner", process.id); put("serverId", scope.serverId)
                            put("authEpoch", scope.authEpoch); put("profileName", scope.profileName)
                            put("documentEpoch", scope.documentEpoch); put("scopeHash", scopeHash(scope))
                            put("name", safeDownloadName(name)); put("status", "choosing")
                            put("received", 0L); putNull("total"); putNull("reason")
                            put("cancelRequested", 0); put("updatedAt", System.currentTimeMillis())
                        }
                        database.insertOrThrow("downloads", null, values)
                        ref
                    }
                }
            }
        } catch (error: Throwable) {
            ownerId?.let { id -> runCatching { synchronized(dbMutex) { releaseOwnerIfIdle(db(context), id) } } }
            throw error
        }
        if (result == null) ownerId?.let { id -> synchronized(dbMutex) { releaseOwnerIfIdle(db(context), id) } }
        return result
    }

    internal fun update(ref: DownloadTaskRef, status: String? = null, received: Long? = null,
                        total: Long? = null, setTotal: Boolean = false, name: String? = null,
                        reason: String? = null, setReason: Boolean = false): Boolean {
        require(status == null || status in setOf("choosing", "receiving", "checking", "canceling", "completed", "failed", "canceled"))
        val context = DownloadAppContext.require()
        return synchronized(dbMutex) {
            val database = db(context)
            var releaseOwner = false
            val changed = database.inTransaction {
                val row = read(database, ref.id) ?: return@inTransaction false
                if (!refMatches(row, ref) || isTerminal(row.status)) return@inTransaction false
                val next = status ?: row.status
                if (status != null && !downloadTransitionAllowed(row.status, status)) return@inTransaction false
                val nextReceived = received?.coerceIn(row.received, MAX_BYTES) ?: row.received
                val values = ContentValues().apply {
                    put("status", next); put("received", nextReceived)
                    if (setTotal) { if (total == null) putNull("total") else put("total", total.coerceIn(0, MAX_BYTES)) }
                    if (name != null) put("name", safeDownloadName(name))
                    if (setReason) { val safe = validReason(reason); if (safe == null) putNull("reason") else put("reason", safe) }
                    if (next != "canceling") put("cancelRequested", 0)
                    put("updatedAt", System.currentTimeMillis())
                }
                database.update("downloads", values, "id=? AND owner=?", arrayOf(ref.id, ref.owner))
                releaseOwner = isTerminal(next)
                true
            }
            if (changed && releaseOwner) releaseOwnerIfIdle(database, ref.owner)
            changed
        }
    }

    private inline fun <T> SQLiteDatabase.inTransaction(block: () -> T): T {
        beginTransaction()
        return try { block().also { setTransactionSuccessful() } } finally { endTransaction() }
    }

    private fun releaseOwnerIfIdle(database: SQLiteDatabase, ownerId: String) {
        val active = android.database.DatabaseUtils.longForQuery(database,
            "SELECT COUNT(*) FROM downloads WHERE owner=? AND status NOT IN ('completed','failed','canceled')", arrayOf(ownerId))
        if (active != 0L) return
        val current = processOwner?.takeIf { it.id == ownerId } ?: return
        current.close(removeFile = true)
        processOwner = null
    }

    internal fun current(ref: DownloadTaskRef): Pair<Boolean, Stored?> {
        val context = DownloadAppContext.require()
        synchronized(dbMutex) {
            val database = db(context)
            pruneExited(context, database)
            val row = read(database, ref.id)
            return (row != null && refMatches(row, ref)) to row
        }
    }

    internal fun watch(ref: DownloadTaskRef, progress: () -> Long, isCurrent: () -> Boolean,
                       onCancel: (String?) -> Unit): () -> Unit {
        val stopped = java.util.concurrent.atomic.AtomicBoolean(false)
        val cancelDelivered = java.util.concurrent.atomic.AtomicBoolean(false)
        var lastReceived = -1L
        var lastHeartbeat = 0L
        val future = watcher.scheduleWithFixedDelay({
            if (stopped.get()) return@scheduleWithFixedDelay
            try {
                val (matches, row) = current(ref)
                if (!matches || row == null || isTerminal(row.status)) {
                    stopWatch(ref.id)
                    return@scheduleWithFixedDelay
                }
                if (!isCurrent()) {
                    if (cancelDelivered.compareAndSet(false, true)) onCancel("DOWNLOAD_SOURCE_CLOSED")
                    return@scheduleWithFixedDelay
                }
                if (row.cancelRequested) {
                    if (cancelDelivered.compareAndSet(false, true)) onCancel(null)
                    return@scheduleWithFixedDelay
                }
                val now = System.currentTimeMillis()
                val bytes = progress().coerceIn(0, MAX_BYTES)
                if (bytes != lastReceived || now - lastHeartbeat >= HEARTBEAT_MS) {
                    update(ref, received = bytes)
                    lastReceived = bytes
                    lastHeartbeat = now
                }
            } catch (_: Exception) { /* Keep transfer fail-closed through its ordinary live-scope checks. */ }
        }, POLL_MS, POLL_MS, TimeUnit.MILLISECONDS)
        watchHandles.put(ref.id, future)?.cancel(true)
        return { if (stopped.compareAndSet(false, true)) stopWatch(ref.id) }
    }

    private fun stopWatch(id: String) { watchHandles.remove(id)?.cancel(true) }

    internal fun cancel(id: String?): Boolean {
        if (id == null || !opaqueId.matches(id)) return false
        val context = DownloadAppContext.require()
        synchronized(dbMutex) {
            val database = db(context)
            pruneExited(context, database)
            database.beginTransaction()
            try {
                val row = read(database, id) ?: return false
                if (isTerminal(row.status)) return false
                val values = ContentValues().apply {
                    put("status", "canceling"); put("cancelRequested", 1); put("updatedAt", System.currentTimeMillis())
                }
                database.update("downloads", values, "id=? AND owner=?", arrayOf(id, row.owner))
                database.setTransactionSuccessful()
                return true
            } finally { database.endTransaction() }
        }
    }

    internal fun clearFinished() {
        val context = DownloadAppContext.require()
        synchronized(dbMutex) {
            val database = db(context)
            pruneExited(context, database)
            database.delete("downloads", "status IN ('completed','failed','canceled')", null)
        }
    }

    internal fun items(): List<DownloadLedgerEntry> {
        val context = DownloadAppContext.require()
        synchronized(dbMutex) {
            val database = db(context)
            pruneExited(context, database)
            return database.query("downloads", arrayOf("id", "serverId", "name", "status", "received", "total", "reason"),
                null, null, null, null, "updatedAt DESC", MAX_ITEMS.toString()).use { cursor ->
                buildList {
                    while (cursor.moveToNext()) add(DownloadLedgerEntry(
                        cursor.getString(0), cursor.getString(1), safeDownloadName(cursor.getString(2)),
                        cursor.getString(3), cursor.getLong(4),
                        if (cursor.isNull(5)) null else cursor.getLong(5),
                        if (cursor.isNull(6)) null else cursor.getString(6), false,
                    ))
                }
            }
        }
    }

    /** Stable app-private provider identity, shared by the manager and embedded process. */
    private object DownloadAppContext {
        @Volatile private var context: Context? = null
        fun install(value: Context) { context = value.applicationContext }
        fun require(): Context = requireNotNull(context) { "DownloadCenter has not been initialized" }
    }

    internal fun install(context: Context) { DownloadAppContext.install(context) }

    fun request(activity: MainActivity, op: String, id: String?, done: (JSONObject) -> Unit) {
        fun error(code: String) = JSONObject().put("ok", false).put("error", code)
        if (!activity.canRequestWeb) { done(error("hostUnavailable")); return }
        install(activity)
        io.execute {
            val result = try {
                val data = when (op) {
                    "downloads.list" -> JSONObject().put("items", JSONArray().apply {
                        items().forEach { put(it.publicJson()) }
                    })
                    "downloads.cancel" -> {
                        require(id != null && opaqueId.matches(id))
                        // Cancellation is idempotent when completion won the race.
                        cancel(id)
                        JSONObject.NULL
                    }
                    "downloads.clear" -> { clearFinished(); JSONObject.NULL }
                    else -> throw IllegalArgumentException("unsupported request")
                }
                JSONObject().put("ok", true).put("data", data)
            } catch (_: Exception) { error("hostUnavailable") }
            main.post { if (activity.canRequestWeb) done(result) }
        }
    }

    fun show(activity: MainActivity): AlertDialog? {
        if (!activity.canRequestWeb) return null
        install(activity)
        val ui = activity.ui
        val list = ui.column()
        val scroll = ScrollView(activity).apply {
            isFillViewport = true
            addView(list, ViewGroup.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        val dialog = ui.dialog(ui.dialogBuilder()
            .setTitle(ui.t("下载中心", "Download center"))
            .setView(scroll)
            .setNegativeButton(ui.t("关闭", "Close"), null)
            .setPositiveButton(ui.t("刷新", "Refresh"), null)
            .setNeutralButton(ui.t("清除已结束", "Clear finished"), null))
        var generation = 0
        var scheduled = false
        lateinit var refresh: () -> Unit
        val refreshAgain = Runnable { scheduled = false; if (dialog.isShowing) refresh.invoke() }
        fun schedule() {
            if (!scheduled && dialog.isShowing) { scheduled = true; main.postDelayed(refreshAgain, 700L) }
        }
        fun render(entries: List<DownloadLedgerEntry>) {
            list.removeAllViews()
            if (entries.isEmpty()) list.addView(ui.note(ui.t("暂无下载记录。", "No downloads yet.")))
            var active = false
            var finished = false
            entries.forEach { entry ->
                val isActive = !isTerminal(entry.status)
                active = active || isActive
                finished = finished || !isActive
                val panel = ui.panel()
                panel.addView(ui.text(entry.name.ifBlank { ui.t("文件", "File") }, 16, bold = true))
                activity.servers[entry.serverId]?.let { panel.addView(ui.text(it.name, 14, muted = true)) }
                val size = if (entry.total == null) formatSize(entry.received) else
                    "${formatSize(entry.received)} / ${formatSize(entry.total)}"
                panel.addView(ui.text("${statusLabel(ui, entry.status)} · $size", 14, muted = true))
                entry.reason?.let { panel.addView(ui.note(reasonLabel(ui, it), warning = true)) }
                if (isActive && entry.status != "canceling") {
                    panel.addView(ui.destructive(ui.t("取消下载", "Cancel download")) {
                        request(activity, "downloads.cancel", entry.id) { refresh() }
                    })
                }
                list.addView(panel, LinearLayout.LayoutParams(-1, -2).apply { bottomMargin = ui.dp(8) })
            }
            dialog.getButton(AlertDialog.BUTTON_NEUTRAL)?.isEnabled = finished
            dialog.getButton(AlertDialog.BUTTON_POSITIVE)?.isEnabled = true
            if (active) schedule()
        }
        refresh = {
            if (dialog.isShowing && activity.canRequestWeb) {
                val ticket = ++generation
                dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = false
                io.execute {
                    val rows = runCatching { items() }.getOrNull()
                    main.post {
                        if (!dialog.isShowing || !activity.canRequestWeb || ticket != generation) return@post
                        if (rows != null) render(rows) else {
                            dialog.getButton(AlertDialog.BUTTON_POSITIVE).isEnabled = true
                            dialog.getButton(AlertDialog.BUTTON_NEUTRAL).isEnabled = false
                            list.removeAllViews()
                            list.addView(ui.note(ui.t("下载状态暂时不可用。", "Download status is temporarily unavailable."), true))
                        }
                    }
                }
            }
        }
        dialog.setOnDismissListener { generation++; main.removeCallbacks(refreshAgain) }
        dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener { refresh() }
        dialog.getButton(AlertDialog.BUTTON_NEUTRAL).apply {
            isEnabled = false
            setOnClickListener { request(activity, "downloads.clear", null) { refresh() } }
        }
        refresh()
        return dialog
    }

    private fun statusLabel(ui: NativeUi, status: String) = when (status) {
        "choosing" -> ui.t("选择保存位置", "Choosing a destination")
        "receiving" -> ui.t("下载中", "Downloading")
        "checking" -> ui.t("校验文件", "Checking file")
        "canceling" -> ui.t("正在取消", "Canceling")
        "completed" -> ui.t("已保存", "Saved")
        "failed" -> ui.t("未保存", "Not saved")
        "canceled" -> ui.t("已取消", "Canceled")
        else -> ui.t("状态未知", "Unknown status")
    }

    private fun reasonLabel(ui: NativeUi, reason: String) = when (reason) {
        "DOWNLOAD_BUSY" -> ui.t("下载任务过多。", "Too many downloads.")
        "DOWNLOAD_POLICY_BLOCKED" -> ui.t("无法安全保存此响应。", "This response cannot be saved safely.")
        "DOWNLOAD_TIMEOUT" -> ui.t("下载已超时。", "The download timed out.")
        "DOWNLOAD_SIZE_LIMIT" -> ui.t("文件超过大小上限。", "File exceeds the size limit.")
        "DOWNLOAD_SIZE_MISMATCH" -> ui.t("文件大小不符。", "File size mismatch.")
        "DOWNLOAD_INTERRUPTED" -> ui.t("传输中断，请从原页重试。", "Transfer interrupted. Retry from its source.")
        "DOWNLOAD_CLEANUP_FAILED" -> ui.t("临时文件未能清理。", "The temporary file could not be removed.")
        "DOWNLOAD_SOURCE_CLOSED" -> ui.t("来源页面或连接已关闭。", "The source page or connection closed.")
        "DOWNLOAD_UNSUPPORTED_RESPONSE" -> ui.t("下载来源不受支持，未重新请求文件。", "Unsupported source. The file was not requested again.")
        "DOWNLOAD_NOT_ATTACHMENT" -> ui.t("服务器未返回可保存的附件。", "The server did not return a downloadable attachment.")
        else -> ui.t("下载未能完成。", "The download did not finish.")
    }

    private fun formatSize(input: Long): String {
        var value = input.toDouble()
        val units = arrayOf("B", "KiB", "MiB", "GiB", "TiB")
        var index = 0
        while (value >= 1024 && index < units.lastIndex) { value /= 1024; index++ }
        return (if (index > 0 && value < 100) "%.1f".format(value) else "%.0f".format(value)) + " " + units[index]
    }
}
