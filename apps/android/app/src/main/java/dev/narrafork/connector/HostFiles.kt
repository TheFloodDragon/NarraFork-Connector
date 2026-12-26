package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.content.ComponentName
import android.content.ContentProvider
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.database.Cursor
import android.database.MatrixCursor
import android.net.Uri
import android.os.Binder
import android.os.Build
import android.os.CancellationSignal
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.Process
import android.os.SystemClock
import android.provider.DocumentsContract as Docs
import android.provider.OpenableColumns
import android.webkit.ValueCallback
import android.webkit.WebChromeClient
import android.webkit.WebView
import androidx.webkit.WebViewCompat
import androidx.webkit.WebViewFeature
import java.io.File
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.net.URI
import java.util.Locale
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger

data class FileScope(val serverId: String, val authEpoch: Long, val profileName: String,
                     val mountUrl: String, val documentEpoch: Long, val publicPage: Boolean = false)

internal enum class DownloadKind { FsTicket, ExportTicket, Share, PublicFile }

internal object FileRules {
    const val MAX_DOWNLOAD = 1024L * 1024 * 1024
    const val MAX_BLOB = 64L * 1024 * 1024
    const val MAX_UPLOAD = 16L * 1024 * 1024 // cumulative across one selection
    const val MAX_FILES = 8
    const val BUFFER = 32 * 1024
    fun permitsNativeDownload(proxy: HostProxy?, systemProxy: Boolean): Boolean = proxy != null &&
        when (proxy.mode) {
            "direct" -> !systemProxy
            "http", "socks5" -> true // Core uses the configured route, with no direct fallback.
            else -> false
        }
    private val ticketRoutes = setOf("api/fs/download", "api/storage/export/download")
    private val ticketQuery = Regex("ticket=[A-Za-z0-9._-]{16,512}")

    /** Catch malformed copies too, so an unhandled frame/worker cannot consume a ticket. */
    fun ticketPath(mount: String, input: String): Boolean {
        val root = MountPolicy.parse(mount) ?: return false
        val u = MountPolicy.networkUri(input) ?: return false
        val base = URI(mount).path.trimEnd('/') + "/"
        return root.sameOrigin(u) && u.path.startsWith(base) && u.path.removePrefix(base).trimEnd('/') in ticketRoutes
    }

    fun ticket(mount: String, input: String): URI? {
        val u = MountPolicy.networkUri(input) ?: return null
        if (!ticketPath(mount, input) || !ticketQuery.matches(u.rawQuery.orEmpty()) || u.rawFragment != null) return null
        val route = input.substringBefore('?').removePrefix(mount)
        return u.takeIf { route in ticketRoutes && input == "$mount$route?${u.rawQuery}" }
    }
    /** A download endpoint, not a share preview/document and never a static-file fallback. */
    fun share(mount: String, input: String): URI? {
        if (!input.startsWith(mount)) return null
        val relative = input.removePrefix(mount)
        if (!Regex("api/shares/[A-Za-z0-9_-]{1,128}").matches(relative)) return null
        val u = MountPolicy.networkUri(input) ?: return null
        return u.takeIf { MountPolicy.parse(mount)?.classify(input) == LinkKind.OWN && u.rawQuery == null && u.rawFragment == null }
    }

    fun downloadKind(mount: String, input: String): DownloadKind? = when {
        ticket(mount, input) != null -> if (input.removePrefix(mount).startsWith("api/fs/")) DownloadKind.FsTicket else DownloadKind.ExportTicket
        share(mount, input) != null -> DownloadKind.Share
        target(mount, input) != null -> DownloadKind.PublicFile
        else -> null
    }

    fun publicProfile(name: String) = Regex("nf_share_[0-9a-f]{32}").matches(name)

    fun blob(mount: String, input: String): Boolean {
        if (!input.startsWith("blob:")) return false
        val u = MountPolicy.networkUri(input.removePrefix("blob:")) ?: return false
        return MountPolicy.parse(mount)?.sameOrigin(u) == true && u.rawQuery == null && u.rawFragment == null &&
            Regex("/[A-Za-z0-9-]{1,128}").matches(u.rawPath)
    }

    private val path = Regex("/[A-Za-z0-9._~/-]*")
    private val leaf = Regex("[A-Za-z0-9][A-Za-z0-9._~-]{0,95}")
    val formats = mapOf("txt" to "text/plain", "md" to "text/markdown", "pdf" to "application/pdf", "png" to "image/png",
        "jpg" to "image/jpeg", "jpeg" to "image/jpeg", "webp" to "image/webp", "zip" to "application/zip",
        "json" to "application/json", "csv" to "text/csv", "bin" to "application/octet-stream")

    fun target(mount: String, input: String): URI? {
        val root = MountPolicy.parse(mount) ?: return null
        val u = MountPolicy.networkUri(input) ?: return null
        // Static, named public resources only. Never accept a query ticket, escaped segment,
        // fragment, userinfo, alternate authority interpretation or guessed download method.
        if (input.length > 2048 || u.rawAuthority.endsWith(':') || u.rawQuery != null || u.rawFragment != null ||
            !path.matches(u.rawPath) || root.classify(input) !in setOf(LinkKind.OWN, LinkKind.PUBLIC) ||
            u.rawPath.removePrefix(URI(mount).rawPath.trimEnd('/') + "/").startsWith("api/", ignoreCase = true)) return null
        val name = u.rawPath.substringAfterLast('/')
        return u.takeIf { leaf.matches(name) && name.substringAfterLast('.', "").lowercase(Locale.ROOT) in formats }
    }

    fun mime(name: String) = formats.getValue(name.substringAfterLast('.').lowercase(Locale.ROOT))

    fun verifyHeaders(status: Int, type: String?, encoding: String?, length: String?, mime: String): Long? {
        val responseType = type?.substringBefore(';')?.trim()?.lowercase(Locale.ROOT)
        val markdownType = mime == "text/markdown" && responseType in setOf("text/plain", "application/octet-stream")
        require(status == 200 && (responseType == mime || markdownType))
        require(encoding == null || encoding.equals("identity", true))
        return length?.let { require(it.isNotEmpty() && it.all { c -> c in '0'..'9' }); it.toLong().also { n -> require(n in 0..MAX_DOWNLOAD) } }
    }

    fun safeFilename(name: String): Boolean {
        if (name.isEmpty() || name.toByteArray(Charsets.UTF_8).size > 180 || name.startsWith('.') || name.startsWith(' ') ||
            name.endsWith('.') || name.endsWith(' ') || name.any { it.isISOControl() || it in "/\\\\:<>\"|?*" ||
                it in '\u2028'..'\u202e' || it in '\u2066'..'\u2069' }) return false
        val stem = name.substringBefore('.').trimEnd().uppercase(Locale.ROOT)
        return stem !in setOf("CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$") &&
            !Regex("(?:COM|LPT)[0-9¹²³]").matches(stem)
    }

    /** A leaf is save-only; its suffix never authorizes launching or rendering it. */
    fun attachmentName(hint: String): String = if (safeFilename(hint)) hint else "download.bin"

    fun localChild(parent: String, child: String, name: String): Boolean {
        val volume = parent.substringBefore(':')
        val path = parent.substringAfter(':', "/")
        if (volume.isEmpty() || !volume.all { it.isLetterOrDigit() || it == '-' } ||
            name.isEmpty() || name in setOf(".", "..") || name.any { it == '/' || it == '\\' || it.isISOControl() } ||
            path.any { it == '\\' || it.isISOControl() } ||
            (path.isNotEmpty() && path.split('/').any { it.isEmpty() || it == "." || it == ".." })) return false
        val prefix = if (path.isEmpty()) parent else "$parent/"
        return child == prefix + name
    }

    data class ResponseFile(val name: String, val length: Long?, val saveOnly: Boolean = false,
                            val byteLimit: Long = MAX_DOWNLOAD)

    /** Metadata of a body already returned by the engine, not permission to issue another request.
     * Do not use a query string, a ticket-shaped path or a server-supplied directory as a filename. */
    fun responseFile(url: String, status: Int, headers: Map<String, String>, redirected: Boolean): ResponseFile {
        fun header(key: String): String? {
            val values = headers.entries.filter { it.key.equals(key, true) }
            require(values.size <= 1)
            return values.firstOrNull()?.value?.also { require(it.length <= 2048 && it.none(Char::isISOControl)) }
        }
        require(!redirected && header("Content-Range") == null)
        require(header("X-NarraFork-Starting") == null)
        val rawType = requireNotNull(header("Content-Type")).substringBefore(';').trim().lowercase(Locale.ROOT)
        val type = if (rawType == "application/x-zip-compressed") "application/zip" else rawType
        val disposition = header("Content-Disposition").orEmpty()
        val attachment = disposition.substringBefore(';').trim().equals("attachment", true)
        require(type.matches(Regex("[a-z0-9!#$&^_.+-]+/[a-z0-9!#$&^_.+-]+")))
        val suffix = formats.entries.firstOrNull { it.value == type }?.key ?: if (attachment) "bin" else throw IOException()
        val length = verifyHeaders(status, type, header("Content-Encoding"), header("Content-Length"), type)
        val parameterNames = disposition.split(';').drop(1).map { it.substringBefore('=').trim().lowercase(Locale.ROOT) }
        require(parameterNames.size == parameterNames.distinct().size)
        val extended = Regex("(?i)(?:^|;)\\s*filename\\*=utf-8''([^;]+)").find(disposition)?.groupValues?.get(1)
        val simple = Regex("(?i)(?:^|;)\\s*filename=\\s*\"?([^;\"]+)\"?").find(disposition)?.groupValues?.get(1)
        val hint = when {
            extended != null -> java.net.URLDecoder.decode(extended.replace("+", "%2B"), "UTF-8")
            simple != null -> simple.trim()
            else -> MountPolicy.networkUri(url)?.path?.substringAfterLast('/').orEmpty().takeIf { '.' in it }.orEmpty()
        }
        if (attachment && safeFilename(hint)) return ResponseFile(hint, length, saveOnly = true)
        val fromName = hint.substringAfterLast('.', "").lowercase(Locale.ROOT)
        val ext = when {
            formats[fromName] == type -> fromName
            fromName == "md" && type in setOf("application/octet-stream", "text/plain") -> "md"
            else -> suffix
        }
        val base = hint.substringBeforeLast('.').takeIf { it.length in 1..60 && it.first().isLetterOrDigit() &&
            it.all { c -> c.isLetterOrDigit() || c in "-_ " } } ?: "download"
        return ResponseFile("$base.$ext", length, saveOnly = attachment)
    }

    fun blobFile(name: String, type: String, length: Long): ResponseFile {
        require(length in 0..MAX_BLOB && name.length <= 180 && type.length <= 128 && type.none(Char::isISOControl))
        // Blob exports are intentionally save-only, including HTML, SVG and extensionless data.
        return ResponseFile(attachmentName(name), length, saveOnly = true, byteLimit = MAX_BLOB)
    }

    /** Gecko has already returned a Blob body. Only its metadata is inspected; the body is
     * bounded while streaming directly to a private scratch FD. It is never fetched again. */
    fun responseBlob(mount: String, url: String, status: Int, headers: Map<String, String>, redirected: Boolean): ResponseFile {
        require(blob(mount, url))
        fun header(key: String): String? {
            val values = headers.entries.filter { it.key.equals(key, true) }
            require(values.size <= 1)
            return values.firstOrNull()?.value?.also { require(it.length <= 2048 && it.none(Char::isISOControl)) }
        }
        require(status == 200 && !redirected && header("Content-Range") == null &&
            (header("Content-Encoding") == null || header("Content-Encoding").equals("identity", true)))
        val length = header("Content-Length")?.let {
            require(it.isNotEmpty() && it.all(Char::isDigit))
            it.toLong().also { size -> require(size in 0..MAX_BLOB) }
        }
        val type = header("Content-Type")?.substringBefore(';')?.trim().orEmpty()
        require(type.isEmpty() || type.matches(Regex("[a-zA-Z0-9!#$&^_.+-]+/[a-zA-Z0-9!#$&^_.+-]+")))
        val disposition = header("Content-Disposition").orEmpty()
        val extended = Regex("(?i)(?:^|;)\\s*filename\\*=utf-8''([^;]+)").find(disposition)?.groupValues?.get(1)
        val simple = Regex("(?i)(?:^|;)\\s*filename=\\s*\"?([^;\"]+)\"?").find(disposition)?.groupValues?.get(1)
        val fallback = MountPolicy.networkUri(url.removePrefix("blob:"))?.path?.substringAfterLast('/')
            ?.takeIf { it.contains('.') }.orEmpty()
        val name = when {
            extended != null -> runCatching { java.net.URLDecoder.decode(extended.replace("+", "%2B"), "UTF-8") }.getOrNull()
            simple != null -> simple.trim()
            else -> fallback
        }.orEmpty().ifBlank { "download.bin" }
        return ResponseFile(attachmentName(name), length, saveOnly = true, byteLimit = MAX_BLOB)
    }

    fun copy(input: InputStream, output: OutputStream, limit: Long, live: () -> Boolean): Long {
        val buffer = ByteArray(BUFFER)
        var total = 0L
        try {
            while (live()) {
                val n = input.read(buffer)
                if (n < 0) { check(live()); return total }
                if (n == 0 || n > limit - total || !live()) throw IOException("File limit or cancellation")
                output.write(buffer, 0, n)
                total += n
            }
            throw IOException("Transfer canceled")
        } finally { buffer.fill(0) }
    }

    fun looksLikeMarkup(input: InputStream): Boolean {
        val prefix = ByteArray(4096)
        var count = 0
        while (count < prefix.size) { val n = input.read(prefix, count, prefix.size - count); if (n <= 0) break; count += n }
        val text = String(prefix, 0, count, Charsets.UTF_8).trimStart('\uFEFF', ' ', '\t', '\r', '\n').lowercase(Locale.ROOT)
        return text.startsWith('<') // Includes HTML login pages mislabelled as an allowed attachment.
    }
}

private fun token() = UUID.randomUUID().toString().replace("-", "")

/** Only Gecko's FilePrompt requires a named path. Never give it a system document URI or the
 * user's original file. Other transfers are unlinked immediately and live only through an FD. */
private class Scratch private constructor(private val master: ParcelFileDescriptor, val engineFile: File?) : AutoCloseable {
    private fun open(mode: Int) = ParcelFileDescriptor.open(File("/proc/self/fd/${master.fd}"), mode)
    fun reader() = open(ParcelFileDescriptor.MODE_READ_ONLY)
    fun writer() = open(ParcelFileDescriptor.MODE_WRITE_ONLY)
    fun input() = ParcelFileDescriptor.AutoCloseInputStream(reader())
    fun output() = ParcelFileDescriptor.AutoCloseOutputStream(open(ParcelFileDescriptor.MODE_WRITE_ONLY))
    override fun close() {
        try { master.close() } finally { engineFile?.let { it.delete(); it.parentFile?.delete() } }
    }
    companion object {
        fun create(context: Context, engineName: String? = null): Scratch {
            val folder = if (engineName == null) null else File(context.cacheDir, "nf-gecko-${token()}").also { check(it.mkdir()) }
            val f = if (folder == null) File.createTempFile("nf-host-file-", ".tmp", context.cacheDir) else
                File(folder, requireNotNull(engineName)).also { check(it.parentFile == folder && it.createNewFile()) }
            try {
                val fd = ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_WRITE)
                if (folder == null && !f.delete()) { fd.close(); throw IOException("Cannot isolate temporary file") }
                return Scratch(fd, if (folder == null) null else f)
            } catch (error: Exception) { f.delete(); folder?.delete(); throw error }
        }
    }
}

/** Called under the exclusive browser process lease before opening any Gecko session. Clean up
 * only our private, one-level cache entries from a previous process killed without onDestroy. */
internal fun sweepEngineUploads(context: Context) {
    val cache = context.cacheDir.canonicalFile
    cache.listFiles()?.forEach { dir ->
        if (!dir.name.matches(Regex("nf-gecko-[0-9a-f]{32}")) || dir.canonicalFile != dir) return@forEach
        dir.listFiles()?.forEach { file -> if (file.canonicalFile == file && file.isFile) file.delete() }
        dir.delete()
    }
}

/** Process-local, one-shot claim. Only digests are retained, never page data or raw tickets. */
internal class TicketRedemptions(private val capacity: Int = 4096) {
    private val used = mutableSetOf<java.nio.ByteBuffer>()
    @Synchronized fun claim(value: String): Boolean {
        if (used.size >= capacity) return false
        val digest = java.security.MessageDigest.getInstance("SHA-256").digest(value.toByteArray(Charsets.UTF_8))
        return used.add(java.nio.ByteBuffer.wrap(digest))
    }
}
private val redeemed = TicketRedemptions()

private class Job(val code: Int, val scope: FileScope, val view: WebView?) {
    val live = AtomicBoolean(true)
    var ticket = false
    var kind: DownloadKind? = null
    @Volatile var handedOff = false
    var needsDocument = false
    var saveOnly = false
    var downloadName: String? = null
    var finished: (() -> Unit)? = null
    fun finish() { val done = finished; finished = null; done?.invoke() }
    val signal = CancellationSignal()
    @Volatile var interrupt: (() -> Unit)? = null
    var reply: ValueCallback<Array<Uri>>? = null
    var multiple = false
    var target: URI? = null
    var response: FileRules.ResponseFile? = null
    var body: InputStream? = null
    var copies: List<Scratch> = emptyList()
    var picker = false
    var timeout: Runnable? = null
    var dialog: AlertDialog? = null
    fun abortIo() { signal.cancel(); interrupt?.invoke() }
}

private data class UploadPart(val file: Scratch, val name: String, val mime: String, val size: Long)
private object UploadLeases {
    private data class Lease(val job: Job, val part: UploadPart, val expires: Long)
    private val leases = mutableMapOf<String, Lease>()
    @Synchronized fun issue(context: Context, job: Job, part: UploadPart): Uri {
        check(job.live.get() && leases.size < 64)
        val id = token()
        leases[id] = Lease(job, part, SystemClock.elapsedRealtime() + 5 * 60_000L)
        return Uri.Builder().scheme("content").authority("${context.packageName}.hostuploads").appendPath(id).build()
    }
    @Synchronized fun release(job: Job) {
        leases.entries.removeAll { (_, lease) ->
            if (lease.job !== job) false else { lease.part.file.close(); true }
        }
    }
    @Synchronized fun <T> use(context: Context, uri: Uri, read: (UploadPart) -> T): T {
        val id = uri.lastPathSegment.orEmpty()
        if (Binder.getCallingUid() != Process.myUid() || !opaqueId.matches(id) ||
            uri.toString() != "content://${context.packageName}.hostuploads/$id") throw FileNotFoundException()
        val lease = leases[id] ?: throw FileNotFoundException()
        if (!lease.job.live.get() || SystemClock.elapsedRealtime() >= lease.expires) throw FileNotFoundException()
        return read(lease.part)
    }
}

/** Not exported; no URI grant support. Named paths and original document URIs never enter. */
class HostUploadProvider : ContentProvider() {
    override fun onCreate() = true
    override fun getType(uri: Uri) = UploadLeases.use(requireNotNull(context), uri) { it.mime }
    override fun openFile(uri: Uri, mode: String): ParcelFileDescriptor {
        if (mode != "r") throw FileNotFoundException()
        return UploadLeases.use(requireNotNull(context), uri) { it.file.reader() }
    }
    override fun query(uri: Uri, projection: Array<out String>?, selection: String?, selectionArgs: Array<out String>?, sortOrder: String?): Cursor =
        UploadLeases.use(requireNotNull(context), uri) { part ->
            val cols = projection ?: arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
            require(cols.size <= 16)
            MatrixCursor(cols).apply { addRow(cols.map { when (it) {
                OpenableColumns.DISPLAY_NAME -> part.name
                OpenableColumns.SIZE -> part.size
                else -> null
            } }) }
        }
    override fun insert(uri: Uri, values: ContentValues?): Uri = throw UnsupportedOperationException()
    override fun delete(uri: Uri, selection: String?, selectionArgs: Array<out String>?): Int = throw UnsupportedOperationException()
    override fun update(uri: Uri, values: ContentValues?, selection: String?, selectionArgs: Array<out String>?): Int = throw UnsupportedOperationException()
}

private val fileIo = Executors.newFixedThreadPool(2)
private val stopping = Executors.newSingleThreadExecutor()

/** UI-thread adapter. isCurrent tests the whole tuple against a live committed pane. The owner
 * cancels on navigation, lock, network loss, logout and destruction. URI grants are not persisted. */
internal class HostFiles(private val activity: Activity, private val isCurrent: (FileScope) -> Boolean,
                         private val notice: (String) -> Unit, private val downloadRouteAllowed: () -> Boolean,
                         private val ui: NativeUi = NativeUi(activity),
                         private val isBindingCurrent: (FileScope) -> Boolean = isCurrent) {
    private fun t(cn: String, en: String) = ui.t(cn, en)
    private val main = Handler(Looper.getMainLooper())
    private var current: Job? = null
    private var granted: Job? = null
    private var closed = false
    val isPicking: Boolean get() = current?.picker == true

    private fun matches(view: WebView?, scope: FileScope) = try {
        !closed && !activity.isFinishing && !activity.isDestroyed && scope.authEpoch >= 0 && scope.documentEpoch >= 0 &&
            opaqueId.matches(scope.serverId) &&
            (if (scope.publicPage) FileRules.publicProfile(scope.profileName) else opaqueId.matches(scope.profileName)) && isCurrent(scope) &&
            (view == null || (WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE) &&
                WebViewCompat.getProfile(view).name == scope.profileName &&
                MountPolicy.parse(scope.mountUrl)?.classify(view.url.orEmpty()) ==
                    if (scope.publicPage) LinkKind.PUBLIC else LinkKind.OWN))
    } catch (_: Exception) { false }

    fun chooseUpload(view: WebView, scope: FileScope?, params: WebChromeClient.FileChooserParams,
                     callback: ValueCallback<Array<Uri>>, ownerProven: Boolean = false): Boolean {
        val multi = params.mode == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE
        choose(view, scope, multi, params.acceptTypes, callback,
            ownerProven && (multi || params.mode == WebChromeClient.FileChooserParams.MODE_OPEN) && !params.isCaptureEnabled)
        return true // Host settles every callback, including rejection and cancellation.
    }

    internal fun chooseEngineUpload(scope: FileScope, multiple: Boolean, types: Array<out String>?,
                                    callback: ValueCallback<Array<Uri>>) =
        choose(null, scope, multiple, types, callback, true)

    private fun choose(view: WebView?, scope: FileScope?, multi: Boolean, types: Array<out String>?,
                       callback: ValueCallback<Array<Uri>>, approved: Boolean) {
        if (!approved || scope == null || scope.publicPage || !matches(view, scope) || current != null || !activity.hasWindowFocus()) {
            callback.onReceiveValue(null)
            notice(t("请在当前页面点选本机文件，不支持拍摄或目录上传。", "Select local files on this page. Camera capture and folder uploads are unavailable."))
            return
        }
        cancel()
        val job = create(scope, view) ?: run { callback.onReceiveValue(null); return }
        job.multiple = multi; job.reply = callback
        val filters = types.orEmpty().asSequence().take(12).map { it.trim() }
            .filter { it.length <= 128 && it.matches(Regex("[A-Za-z0-9.+-]+/(?:[A-Za-z0-9.+-]+|[*])")) }.toList()
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*").apply {
            putExtra(Intent.EXTRA_LOCAL_ONLY, true); putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multi)
            if (filters.isNotEmpty()) putExtra(Intent.EXTRA_MIME_TYPES, filters.toTypedArray())
        }
        // Neither engine identifies the requesting frame. Never imply an upload destination is
        // verified: the user must explicitly allow the current site to read the selected bytes.
        val count = if (multi) FileRules.MAX_FILES else 1
        confirm(job, t("允许此页面读取文件？", "Allow this page to read files?"), "${scope.mountUrl}\n\n" + t(
            "选择的本机文件将交给此页面及其中的内容。仅在你信任该页面时继续。最多 $count 个文件，共 16 MiB。",
            "Only proceed if you trust this site and its embedded content with the selected files. File limit: $count, 16 MiB total."),
            t("选择文件", "Choose files"), intent)
    }

    /** Takes ownership of this one response stream, including when validation or picking fails.
     * No URL loader, cookie extraction, redirect, ticket replay or proxy fallback is involved. */
    internal fun saveResponse(scope: FileScope, url: String, status: Int, headers: Map<String, String>,
                              redirected: Boolean, input: InputStream, finished: () -> Unit) {
        val file = runCatching {
            check(current == null && matches(null, scope) && activity.hasWindowFocus())
            val kind = FileRules.downloadKind(scope.mountUrl, url)
            val ownedBlob = FileRules.blob(scope.mountUrl, url)
            check(ownedBlob || MountPolicy.parse(scope.mountUrl)?.classify(url) in setOf(LinkKind.OWN, LinkKind.PUBLIC))
            if (scope.publicPage) check(ownedBlob || kind in setOf(DownloadKind.Share, DownloadKind.PublicFile))
            if (FileRules.ticketPath(scope.mountUrl, url) || kind == DownloadKind.Share) {
                check(kind in setOf(DownloadKind.FsTicket, DownloadKind.ExportTicket, DownloadKind.Share))
                check(headers.entries.singleOrNull { it.key.equals("Content-Disposition", true) }
                    ?.value?.substringBefore(';')?.trim().equals("attachment", true))
            }
            if (ownedBlob) FileRules.responseBlob(scope.mountUrl, url, status, headers, redirected)
            else FileRules.responseFile(url, status, headers, redirected)
        }.getOrNull()
        if (file == null || !saveStream(null, scope, file, input, false, finished)) {
            stopping.execute { runCatching { input.close() } }
            finished()
            notice(t("下载已过期、发生重定向或文件类型不受支持。", "Expired, redirected or unsupported download. Nothing was saved."))
        }
    }

    internal fun saveBlob(view: WebView, scope: FileScope, name: String, type: String, length: Long,
                          input: InputStream, finished: () -> Unit): Boolean {
        val file = runCatching { FileRules.blobFile(name, type, length) }.getOrNull()
        if (file == null || !saveStream(view, scope, file, input, true, finished)) {
            input.close()
            return false
        }
        return true
    }

    private fun saveStream(view: WebView?, scope: FileScope, file: FileRules.ResponseFile, input: InputStream,
                           documentStream: Boolean, finished: () -> Unit): Boolean {
        if (current != null || !matches(view, scope) || !activity.hasWindowFocus()) return false
        val job = create(scope, view) ?: return false
        job.finished = finished
        job.body = input
        job.response = file
        job.saveOnly = file.saveOnly
        job.needsDocument = documentStream
        job.interrupt = { runCatching { input.close() } }
        val limit = if (documentStream) "64 MiB" else "1 GiB"
        confirm(job, t("保存文件？", "Save file?"), "${scope.mountUrl}\n${file.name}\n\n" + t(
            "仅保存本次内容，最大 $limit。不会重新发送请求。请选择本机文件夹。",
            "Save this content only, up to $limit, without repeating a request. Select a local folder."),
            t("选择文件夹", "Choose folder"), Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).putExtra(Intent.EXTRA_LOCAL_ONLY, true))
        return true
    }

    private fun confirm(job: Job, title: String, message: String, positive: String, intent: Intent) {
        try {
            job.dialog = ui.dialog(ui.formDialog(title, ui.text(message))
                .setNegativeButton(t("取消", "Cancel"), null)
                .setPositiveButton(positive) { _, _ -> launch(job, intent) }
                .setOnDismissListener { if (current === job && !job.picker) cancelCurrent() })
        } catch (_: RuntimeException) { if (current === job) cancelCurrent() }
    }

    fun unsupportedWebDownload(url: String?) {
        notice(if (url?.startsWith("blob:", true) == true) t("系统未获得此 Blob 的可保存响应流。", "The system did not provide a stream for this Blob.")
        else t("此下载未提供原始响应流；不会重放 POST 或再次消费票据。", "No response stream is available. POST requests and download tickets will not be replayed."))
    }

    /** Only a native-approved standalone public GET from an owned user action. Never a
     * DownloadListener, page message, ticket, or URL requiring credentials. */
    fun saveGet(view: WebView, scope: FileScope, target: String, ownerProven: Boolean, repeatable: Boolean): Boolean {
        val kind = FileRules.downloadKind(scope.mountUrl, target)
        if (!repeatable || kind !in setOf(DownloadKind.Share, DownloadKind.PublicFile)) return false
        return saveDownload(view, scope, target, ownerProven)
    }

    internal fun acceptsResult(code: Int) = current?.let { it.code == code && it.picker } == true

    private fun create(scope: FileScope, view: WebView?): Job? {
        val code = nextCode.getAndIncrement()
        if (code !in FIRST..LAST) { notice(t("当前文件选择次数已达上限，请重启应用。", "File selection limit reached. Restart the app.")); return null }
        val job = Job(code, scope, view)
        current = job
        job.timeout = Runnable { if (current === job) cancelCurrent() }.also { main.postDelayed(it, 3 * 60_000L) }
        return job
    }

    /** Only SitePane's first, user-initiated top-frame GET may enter here. Never retry or pass
     * the ticket to Android's picker, logs or clipboard, even after a network error. */
    internal fun saveTicket(view: WebView, scope: FileScope, url: String) {
        if (FileRules.ticket(scope.mountUrl, url) != null) saveDownload(view, scope, url, true)
    }

    /** Admission happens before any GET, including a[download] and extensionless shares. */
    internal fun saveDownload(view: WebView, scope: FileScope, url: String, ownerProven: Boolean): Boolean {
        val kind = FileRules.downloadKind(scope.mountUrl, url)
        if (!ownerProven || current != null || kind == null || !matches(view, scope) || !view.hasWindowFocus() ||
            !downloadRouteAllowed() || scope.publicPage && kind !in setOf(DownloadKind.Share, DownloadKind.PublicFile)) {
            notice(t("无法确认下载链接、页面或代理，未发送请求。", "Could not verify the link, page or route. No request was sent."))
            return false
        }
        val parsed = requireNotNull(MountPolicy.networkUri(url))
        val job = create(scope, view) ?: return false
        // Canonicalize only static resources. Capabilities and exact share routes are byte-exact.
        job.target = if (kind == DownloadKind.PublicFile) URI(scope.mountUrl).resolve(parsed.rawPath) else parsed
        job.kind = kind
        job.ticket = kind in setOf(DownloadKind.FsTicket, DownloadKind.ExportTicket)
        job.saveOnly = kind != DownloadKind.PublicFile
        confirm(job, t("保存服务器文件？", "Save server file?"), "${scope.mountUrl}\n\n" + t(
            "选择本机文件夹后只下载一次。上限 1 GiB，不携带网页登录信息，不跟随重定向。过期或中断后请回原页重新发起。",
            "Choose a local folder for one download, up to 1 GiB. No website credentials or redirects. An expired or interrupted download needs a new link."),
            t("选择文件夹", "Choose folder"), Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).putExtra(Intent.EXTRA_LOCAL_ONLY, true))
        return true
    }

    private fun launch(job: Job, intent: Intent) {
        if (current !== job) return
        if (!matches(job.view, job.scope)) { cancelCurrent(); return }
        try {
            val handlers = activity.packageManager.queryIntentActivities(intent, PackageManager.MATCH_SYSTEM_ONLY or PackageManager.MATCH_DEFAULT_ONLY)
                .map { it.activityInfo }.filter { info -> info.exported && info.packageName in setOf("com.android.documentsui", "com.google.android.documentsui") }
            val handler = handlers.distinctBy { it.packageName }.singleOrNull() ?: throw IOException()
            intent.component = ComponentName(handler.packageName, handler.name)
            job.picker = true
            activity.startActivityForResult(intent, job.code)
        } catch (_: Exception) { cancel(); notice(t("此设备没有可验证的系统文件选择器。", "A trusted system file picker is unavailable.")) }
    }

    fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?): Boolean {
        if (requestCode !in FIRST..LAST) return false
        val job = current?.takeIf { it.code == requestCode && it.picker } ?: return true
        job.picker = false
        if (resultCode != Activity.RESULT_OK || data == null || !matches(job.view, job.scope)) { cancel(); return true }
        try {
            val upload = job.target == null && job.response == null
            val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or (if (upload) 0 else Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
            require((data.flags and flags) == flags)
            val clip = data.clipData
            val selected = if (clip == null) listOf(requireNotNull(data.data)) else {
                require(upload && clip.itemCount in 1..(if (job.multiple) FileRules.MAX_FILES else 1))
                (0 until clip.itemCount).map { requireNotNull(clip.getItemAt(it).uri) }
            }
            require(selected.toSet().size == selected.size)
            if (upload) importSelected(job, selected) else download(job, selected.single())
        } catch (_: Exception) { cancel(); notice(t("文件选择结果无效或权限不足。", "Invalid selection or missing file permission.")) }
        return true
    }

    private fun grantedDocument(uri: Uri, flags: Int, tree: Boolean) {
        require(uri.scheme == "content" && uri.authority == LOCAL_PROVIDER && uri.query == null && uri.fragment == null)
        val provider = requireNotNull(activity.packageManager.resolveContentProvider(LOCAL_PROVIDER, PackageManager.MATCH_SYSTEM_ONLY))
        require(provider.readPermission == android.Manifest.permission.MANAGE_DOCUMENTS && provider.applicationInfo.uid != Process.myUid())
        require(activity.checkUriPermission(uri, Process.myPid(), Process.myUid(), flags) == PackageManager.PERMISSION_GRANTED)
        if (tree) require(Docs.isTreeUri(uri) && uri.pathSegments.size == 2) else
            require(Docs.isDocumentUri(activity, uri) && !Docs.isTreeUri(uri) && uri.pathSegments.size == 2)
    }

    private fun importSelected(job: Job, selected: List<Uri>) {
        fileIo.execute {
            val parts = mutableListOf<UploadPart>()
            try {
                var left = FileRules.MAX_UPLOAD
                val resolver = activity.contentResolver
                for (uri in selected) {
                    check(job.live.get())
                    grantedDocument(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION, false)
                    val mime = requireNotNull(resolver.getType(uri)).takeIf { it != Docs.Document.MIME_TYPE_DIR && it.length < 128 } ?: throw IOException()
                    val cols = arrayOf(OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE)
                    val name = resolver.query(uri, cols, null, null, null, job.signal)?.use { row ->
                        check(row.moveToFirst() && (row.isNull(1) || row.getLong(1) in 0..left))
                        row.getString(0).orEmpty().filter { it.isLetterOrDigit() || it in ".-_ " }.take(96).ifBlank { "document" }
                    } ?: throw IOException()
                    val safeName = name.trim(' ', '.').take(80).ifBlank { "document" }
                    val file = Scratch.create(activity, if (job.view == null) safeName else null)
                    try {
                        val fd = resolver.openFileDescriptor(uri, "r", job.signal) ?: throw IOException()
                        val size = ParcelFileDescriptor.AutoCloseInputStream(fd).use { input ->
                            file.output().use { FileRules.copy(input, it, left, job.live::get) }
                        }
                        parts += UploadPart(file, name, mime, size); left -= size
                    } catch (e: Exception) { file.close(); throw e }
                }
                main.post { finishImport(job, parts) }
            } catch (_: Exception) { parts.forEach { it.file.close() }; failed(job) }
        }
    }

    private fun finishImport(job: Job, parts: List<UploadPart>) {
        if (current !== job || !matches(job.view, job.scope)) {
            parts.forEach { it.file.close() }; if (current === job) cancel(); return
        }
        val result = try {
            if (job.view != null) parts.map { UploadLeases.issue(activity, job, it) }.toTypedArray()
            else {
                // GeckoView 161 resolves content URIs into paths. Point it only at bounded,
                // private copies, not WebView's provider (which lives in the manager process).
                job.copies = parts.map { it.file }
                parts.map { Uri.fromFile(requireNotNull(it.file.engineFile)) }.toTypedArray()
            }
        } catch (_: Exception) { parts.forEach { it.file.close() }; cancel(); return }
        job.timeout?.let(main::removeCallbacks)
        current = null; granted = job
        val callback = job.reply; job.reply = null
        job.timeout = Runnable { if (granted === job) revoke(job) }.also { main.postDelayed(it, 5 * 60_000L) }
        runCatching { callback?.onReceiveValue(result) }.onFailure { revoke(job) }
    }

    private fun valid(job: Job): Boolean = if (job.handedOff)
        !closed && !activity.isFinishing && !activity.isDestroyed && isBindingCurrent(job.scope)
        else matches(job.view, job.scope)

    private fun handoff(job: Job) {
        job.handedOff = true
        main.post {
            if (current === job) {
                job.timeout?.let(main::removeCallbacks)
                job.timeout = Runnable { if (current === job) cancelCurrent() }.also { main.postDelayed(it, 30 * 60_000L) }
            }
        }
    }

    /** Worker-side rendezvous. Page admission precedes handoff; then only the account binding
     * and device permission remain authoritative, not a tab that can close after saving. */
    private fun revalidate(job: Job) {
        val gate = CountDownLatch(1)
        main.post {
            val ok = runCatching { current === job && valid(job) &&
                (job.response != null || downloadRouteAllowed()) }.getOrDefault(false)
            if (!ok) job.live.set(false)
            gate.countDown()
        }
        check(gate.await(5, TimeUnit.SECONDS) && job.live.get())
    }

    private fun download(job: Job, tree: Uri) {
        fileIo.execute {
            try {
                val response = job.response
                check(job.live.get())
                grantedDocument(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION, true)
                val dir = Docs.buildDocumentUriUsingTree(tree, Docs.getTreeDocumentId(tree))
                check(flags(dir, job, directory = true) and Docs.Document.FLAG_DIR_SUPPORTS_CREATE != 0)
                Scratch.create(activity).use { stage ->
                    revalidate(job)
                    if (response != null) {
                        if (!job.needsDocument) handoff(job)
                        val size = requireNotNull(job.body).use { input ->
                            stage.output().use { FileRules.copy(input, it,
                                response.byteLimit, job.live::get) }
                        }
                        job.interrupt = null
                        check(response.length == null || response.length == size)
                        if (!job.handedOff) handoff(job) // The Blob no longer needs its creating document.
                    } else {
                        val target = requireNotNull(job.target)
                        if (job.ticket) check(redeemed.claim(target.toASCIIString()))
                        handoff(job)
                        val hint = stage.writer().use { fd ->
                            // The native reader accepts only a private, owner-only regular file FD.
                            android.system.Os.fchmod(fd.fileDescriptor, android.system.OsConstants.S_IRUSR or android.system.OsConstants.S_IWUSR)
                            (activity as MainActivity).core.saveAttachment(job.scope, target.toASCIIString(), job.ticket, fd.fd, job.live)
                        }
                        job.downloadName = if (job.kind == DownloadKind.PublicFile) target.rawPath.substringAfterLast('/')
                            else FileRules.attachmentName(hint)
                    }
                    check(job.live.get())
                    if (!job.saveOnly) stage.input().use { check(!FileRules.looksLikeMarkup(it)) }
                    revalidate(job)
                    publish(job, tree, dir, stage)
                }
                main.post { if (current === job) {
                    current = null
                    job.timeout?.let(main::removeCallbacks)
                    job.finish()
                    if (matches(job.view, job.scope)) notice(t("文件已保存。", "File saved."))
                } }
            } catch (_: Exception) { failed(job) }
            catch (_: LinkageError) { failed(job) } // No fallback to a different network stack.
        }
    }

    private fun flags(uri: Uri, job: Job, directory: Boolean): Int {
        val cols = arrayOf(Docs.Document.COLUMN_FLAGS, Docs.Document.COLUMN_MIME_TYPE)
        return activity.contentResolver.query(uri, cols, null, null, null, job.signal)?.use {
            check(it.moveToFirst() && (it.getString(1) == Docs.Document.MIME_TYPE_DIR) == directory)
            it.getInt(0)
        } ?: throw IOException()
    }

    private fun publish(job: Job, tree: Uri, dir: Uri, stage: Scratch) {
        val resolver = activity.contentResolver
        val targetName = job.response?.name ?: requireNotNull(job.downloadName)
        val newId = token()
        val partName = "nf-$newId.partial"
        val split = targetName.lastIndexOf('.').takeIf { it > 0 && it < targetName.lastIndex }
        val finalName = if (split == null) "$targetName-$newId"
            else "${targetName.substring(0, split)}-$newId${targetName.substring(split)}"
        check(job.live.get())
        // System local provider creates a fresh child. Never open an existing user file for write.
        val part = Docs.createDocument(resolver, dir, "application/octet-stream", partName) ?: throw IOException()
        // API 26–28 lacks public isChildDocument. The local storage provider uses volume:path
        // IDs, so require an exact child (no aliases) of this very tree on every API level.
        fun owned() = part.authority == tree.authority && part != dir && Docs.isTreeUri(part) &&
            Docs.getTreeDocumentId(part) == Docs.getTreeDocumentId(tree) &&
            FileRules.localChild(Docs.getDocumentId(dir), Docs.getDocumentId(part), partName) &&
            (Build.VERSION.SDK_INT < 29 || Docs.isChildDocument(resolver, dir, part)) &&
            resolver.query(part, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
                it.moveToFirst() && it.getString(0) == partName
            } == true
        check(owned())
        var committed = false
        try {
            val needed = Docs.Document.FLAG_SUPPORTS_WRITE or Docs.Document.FLAG_SUPPORTS_DELETE or Docs.Document.FLAG_SUPPORTS_RENAME
            check(flags(part, job, directory = false) and needed == needed && job.live.get())
            val fd = resolver.openFileDescriptor(part, "w", job.signal) ?: throw IOException()
            ParcelFileDescriptor.AutoCloseOutputStream(fd).use { output ->
                stage.input().use { FileRules.copy(it, output, FileRules.MAX_DOWNLOAD, job.live::get) }
                output.fd.sync()
            }
            revalidate(job)
            check(job.live.get() && owned())
            checkNotNull(Docs.renameDocument(resolver, part, finalName))
            committed = true
        } finally {
            if (!committed && !runCatching { owned() && Docs.deleteDocument(resolver, part) }.getOrDefault(false)) {
                main.post { if (!closed && matches(job.view, job.scope)) notice(t("请检查目标文件夹中未能移除的 .partial 临时文件。",
                    "Check the destination folder for a .partial file that could not be removed.")) }
            }
        }
    }

    private fun failed(job: Job) { main.post {
        if (current === job) {
            val visible = matches(job.view, job.scope)
            cancelCurrent()
            if (visible) notice(t("文件操作未完成。请检查类型、大小、权限与网络；一次性链接请重新获取。",
                "File operation failed. Check the type, size, permissions and network. Request a new link for a one-time download."))
        }
    } }

    private fun revoke(job: Job) {
        job.live.set(false); if (granted === job) granted = null
        job.timeout?.let(main::removeCallbacks)
        UploadLeases.release(job)
        job.copies.forEach { runCatching { it.close() } }
        job.copies = emptyList()
    }

    /** Navigation/close invalidates only this pane. Another server's active transfer survives. */
    fun invalidateView(view: WebView) {
        granted?.takeIf { it.view === view }?.let(::revoke)
        if (current?.let { it.view === view && !it.handedOff } == true) cancelCurrent()
    }

    fun cancelServer(id: String) {
        granted?.takeIf { it.scope.serverId == id }?.let(::revoke)
        if (current?.scope?.serverId == id) cancelCurrent()
    }

    /** Losing a document revokes uploads and unadmitted work, not a native-owned response. */
    fun cancelDocument() {
        granted?.let(::revoke)
        if (current?.handedOff != true) cancelCurrent()
    }

    fun cancel() { granted?.let(::revoke); cancelCurrent() }

    private fun cancelCurrent() {
        val job = current ?: return
        current = null; job.picker = false
        revoke(job)
        job.dialog?.dismiss(); job.dialog = null
        val callback = job.reply; job.reply = null
        stopping.execute(job::abortIo)
        job.finish()
        runCatching { callback?.onReceiveValue(null) }
    }

    fun close() { closed = true; cancel() }

    private companion object {
        const val FIRST = 0x4100
        const val LAST = 0x6fff
        const val LOCAL_PROVIDER = "com.android.externalstorage.documents"
        val nextCode = AtomicInteger(FIRST) // No reuse in this process; stale picker results cannot attach to a new job.
    }
}
