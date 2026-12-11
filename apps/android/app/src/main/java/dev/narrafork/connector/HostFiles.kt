package dev.narrafork.connector

import android.annotation.TargetApi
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
                     val mountUrl: String, val documentEpoch: Long)

internal object FileRules {
    const val MAX_DOWNLOAD = 64L * 1024 * 1024
    const val MAX_UPLOAD = 16L * 1024 * 1024 // cumulative across one selection
    const val MAX_FILES = 8
    const val BUFFER = 32 * 1024
    fun hasPublicTransport(sdk: Int, sExtensions: Int) = sdk >= 34 && sExtensions >= 7
    fun permitsSystemDownload(mode: String?, systemProxy: Boolean) = mode == "direct" && !systemProxy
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
            !path.matches(u.rawPath) || root.classify(input) !in setOf(LinkKind.OWN, LinkKind.PUBLIC)) return null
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

/** Unlinked on creation: no private attachments survive process death, incl. halfway through a
 * picker or transfer. An independently seekable FD is opened only for a live in-process lease. */
private class Scratch private constructor(private val master: ParcelFileDescriptor) : AutoCloseable {
    private fun open(mode: Int) = ParcelFileDescriptor.open(File("/proc/self/fd/${master.fd}"), mode)
    fun reader() = open(ParcelFileDescriptor.MODE_READ_ONLY)
    fun input() = ParcelFileDescriptor.AutoCloseInputStream(reader())
    fun output() = ParcelFileDescriptor.AutoCloseOutputStream(open(ParcelFileDescriptor.MODE_WRITE_ONLY))
    override fun close() = master.close()
    companion object {
        fun create(context: Context): Scratch {
            val f = File.createTempFile("nf-host-file-", ".tmp", context.cacheDir)
            try {
                val fd = ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_WRITE)
                if (!f.delete()) { fd.close(); throw IOException("Cannot isolate temporary file") }
                return Scratch(fd)
            } finally { if (f.exists()) f.delete() }
        }
    }
}

private class Job(val code: Int, val scope: FileScope, val view: WebView) {
    val live = AtomicBoolean(true)
    val signal = CancellationSignal()
    @Volatile var interrupt: (() -> Unit)? = null
    var reply: ValueCallback<Array<Uri>>? = null
    var multiple = false
    var target: URI? = null
    var picker = false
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
        if (Binder.getCallingUid() != Process.myUid() || !NoticeId.valid(id) ||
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
class HostFiles(private val activity: Activity, private val isCurrent: (FileScope) -> Boolean,
                private val notice: (String) -> Unit, private val downloadRouteAllowed: () -> Boolean) {
    private val main = Handler(Looper.getMainLooper())
    private var current: Job? = null
    private var granted: Job? = null
    private var closed = false
    val isPicking: Boolean get() = current?.picker == true

    private fun matches(view: WebView, scope: FileScope) = try {
        !closed && !activity.isFinishing && !activity.isDestroyed && scope.authEpoch >= 0 && scope.documentEpoch >= 0 &&
            isCurrent(scope) && scope.profileName.isNotBlank() && scope.profileName != "Default" &&
            WebViewFeature.isFeatureSupported(WebViewFeature.MULTI_PROFILE) &&
            WebViewCompat.getProfile(view).name == scope.profileName &&
            MountPolicy.parse(scope.mountUrl)?.classify(view.url.orEmpty()) == LinkKind.OWN
    } catch (_: Exception) { false }

    fun chooseUpload(view: WebView, scope: FileScope?, params: WebChromeClient.FileChooserParams,
                     callback: ValueCallback<Array<Uri>>, ownerProven: Boolean = false): Boolean {
        val multi = params.mode == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE
        if (!ownerProven || scope == null || !matches(view, scope) || current != null ||
            (!multi && params.mode != WebChromeClient.FileChooserParams.MODE_OPEN) || params.isCaptureEnabled) {
            callback.onReceiveValue(null)
            notice("无法验证本次选取的页面与上传目标，或此选取方式不受支持。未授予文件权限。")
            return true
        }
        cancel()
        val job = create(scope, view) ?: run { callback.onReceiveValue(null); return true }
        job.multiple = multi; job.reply = callback
        val filters = params.acceptTypes.orEmpty().asSequence().take(12).map { it.trim() }
            .filter { it.matches(Regex("[A-Za-z0-9.+-]+/(?:[A-Za-z0-9.+-]+|[*])")) }.toList()
        launch(job, Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*").apply {
            putExtra(Intent.EXTRA_LOCAL_ONLY, true); putExtra(Intent.EXTRA_ALLOW_MULTIPLE, multi)
            if (filters.isNotEmpty()) putExtra(Intent.EXTRA_MIME_TYPES, filters.toTypedArray())
        })
        return true
    }

    fun unsupportedWebDownload(url: String?) {
        notice(if (url?.startsWith("blob:", true) == true) "此 Blob 只能由原页读取；系统未获得可安全另存的响应流。"
        else "网页下载未提供请求方法、所属文档和响应流；不会重放 POST 或再次消费下载票据。")
    }

    /** Only a native-approved standalone public GET from an owned user action. Never a
     * DownloadListener, page message, ticket, or URL requiring credentials. */
    fun saveGet(view: WebView, scope: FileScope, target: String, ownerProven: Boolean, repeatable: Boolean): Boolean {
        val uri = FileRules.target(scope.mountUrl, target)
        if (!ownerProven || !repeatable || uri == null || !matches(view, scope) || current != null) {
            notice("只支持本服务器挂载内、无查询参数的公开静态文件。此地址未发送。")
            return false
        }
        if (!downloadRouteAllowed()) { notice("当前代理配置不支持宿主公开文件保存；未发送请求，也不会绕过代理。"); return false }
        if (!hasTransport()) { notice("此设备缺少受控的公开下载传输（需要 Android 14 或以上及相应系统扩展）。"); return false }
        val job = create(scope, view) ?: return false
        job.target = uri
        job.dialog = AlertDialog.Builder(activity).setTitle("保存公开文件？")
            .setMessage("${uri.toASCIIString()}\n\n仅限公开、可重复读取的文件；不带登录信息，不跟随重定向。选择本机目标文件夹后开始。")
            .setNegativeButton("取消") { _, _ -> cancel() }.setOnCancelListener { cancel() }
            .setPositiveButton("选择文件夹") { _, _ -> launch(job, Intent(Intent.ACTION_OPEN_DOCUMENT_TREE).putExtra(Intent.EXTRA_LOCAL_ONLY, true)) }.show()
        return true
    }

    private fun create(scope: FileScope, view: WebView): Job? {
        val code = nextCode.getAndIncrement()
        if (code !in FIRST..LAST) { notice("当前文件选择次数已达上限，请重启应用。"); return null }
        return Job(code, scope, view).also { current = it }
    }

    private fun hasTransport(): Boolean {
        if (Build.VERSION.SDK_INT < 34) return false
        return try {
            FileRules.hasPublicTransport(Build.VERSION.SDK_INT, android.os.ext.SdkExtensions.getExtensionVersion(Build.VERSION_CODES.S))
        } catch (_: LinkageError) { false } catch (_: RuntimeException) { false }
    }

    private fun launch(job: Job, intent: Intent) {
        if (current !== job || !matches(job.view, job.scope)) { cancel(); return }
        try {
            val handlers = activity.packageManager.queryIntentActivities(intent, PackageManager.MATCH_SYSTEM_ONLY or PackageManager.MATCH_DEFAULT_ONLY)
                .map { it.activityInfo }.filter { info -> info.exported && info.packageName in setOf("com.android.documentsui", "com.google.android.documentsui") }
            val handler = handlers.distinctBy { it.packageName }.singleOrNull() ?: throw IOException()
            intent.component = ComponentName(handler.packageName, handler.name)
            job.picker = true
            activity.startActivityForResult(intent, job.code)
        } catch (_: Exception) { cancel(); notice("此设备没有可验证的系统文件选择器。") }
    }

    fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?): Boolean {
        if (requestCode !in FIRST..LAST) return false
        val job = current?.takeIf { it.code == requestCode && it.picker } ?: return true
        job.picker = false
        if (resultCode != Activity.RESULT_OK || data == null || !matches(job.view, job.scope)) { cancel(); return true }
        try {
            val upload = job.target == null
            val flags = Intent.FLAG_GRANT_READ_URI_PERMISSION or (if (upload) 0 else Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
            require((data.flags and flags) == flags)
            val clip = data.clipData
            val selected = if (clip == null) listOf(requireNotNull(data.data)) else {
                require(upload && clip.itemCount in 1..(if (job.multiple) FileRules.MAX_FILES else 1))
                (0 until clip.itemCount).map { requireNotNull(clip.getItemAt(it).uri) }
            }
            require(selected.toSet().size == selected.size)
            if (upload) importSelected(job, selected) else download(job, selected.single())
        } catch (_: Exception) { cancel(); notice("文件选择结果无效或权限不足。") }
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
                    val file = Scratch.create(activity)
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
        val result = try { parts.map { UploadLeases.issue(activity, job, it) }.toTypedArray() }
        catch (_: Exception) { parts.forEach { it.file.close() }; cancel(); return }
        current = null; granted = job
        val callback = job.reply; job.reply = null
        callback?.onReceiveValue(result)
        main.postDelayed({ if (granted === job) revoke(job) }, 5 * 60_000L)
    }

    private fun download(job: Job, tree: Uri) {
        fileIo.execute {
            try {
                check(hasTransport() && job.live.get() && downloadRouteAllowed())
                grantedDocument(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION, true)
                val dir = Docs.buildDocumentUriUsingTree(tree, Docs.getTreeDocumentId(tree))
                check(flags(dir, job, directory = true) and Docs.Document.FLAG_DIR_SUPPORTS_CREATE != 0)
                Scratch.create(activity).use { stage ->
                    Api34PublicGet.fetch(activity.applicationContext, requireNotNull(job.target), job, stage, downloadRouteAllowed)
                    check(job.live.get())
                    stage.input().use { check(!FileRules.looksLikeMarkup(it)) }
                    // Recheck ownership on the main thread before creating a user-visible document.
                    val allow = CountDownLatch(1)
                    main.post { if (current !== job || !matches(job.view, job.scope)) job.live.set(false); allow.countDown() }
                    check(allow.await(5, TimeUnit.SECONDS) && job.live.get())
                    publish(job, tree, dir, stage)
                }
                main.post { if (current === job) { current = null; notice("已保存公开文件。") } }
            } catch (_: Exception) { failed(job) }
            catch (_: LinkageError) { failed(job) } // Incomplete/vendor HttpEngine: no alternate network stack.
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
        // Downloads already require API 34; keep the document ownership check safe independently.
        if (Build.VERSION.SDK_INT < 29) throw IOException("documentOwnershipUnavailable")
        val resolver = activity.contentResolver
        val targetName = requireNotNull(job.target).rawPath.substringAfterLast('/')
        val newId = token()
        val partName = "nf-$newId.partial"
        val finalName = "${targetName.substringBeforeLast('.')}-$newId.${targetName.substringAfterLast('.')}"
        check(job.live.get())
        // System local provider creates a fresh child. Never open an existing user file for write.
        val part = Docs.createDocument(resolver, dir, "application/octet-stream", partName) ?: throw IOException()
        fun owned() = Build.VERSION.SDK_INT >= 29 && part.authority == tree.authority && part != dir &&
            Docs.isChildDocument(resolver, dir, part) && resolver.query(part, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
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
            check(job.live.get() && owned())
            checkNotNull(Docs.renameDocument(resolver, part, finalName))
            committed = true
        } finally {
            if (!committed && owned() && !Docs.deleteDocument(resolver, part)) {
                main.post { if (!closed) notice("目标目录中的 .partial 临时文件未能移除，请在系统文件中检查。") }
            }
        }
    }

    private fun failed(job: Job) { main.post {
        if (current === job) { cancel(); notice("文件操作未完成：请检查文件类型、大小、权限、重定向与网络。") }
    } }

    private fun revoke(job: Job) {
        job.live.set(false); if (granted === job) granted = null
        UploadLeases.release(job)
    }

    /** Navigation/close invalidates only this pane. Another server's active transfer survives. */
    fun invalidateView(view: WebView) {
        granted?.takeIf { it.view === view }?.let(::revoke)
        if (current?.view === view) cancelCurrent()
    }

    fun cancelServer(id: String) {
        granted?.takeIf { it.scope.serverId == id }?.let(::revoke)
        if (current?.scope?.serverId == id) cancelCurrent()
    }

    fun cancel() { granted?.let(::revoke); cancelCurrent() }

    private fun cancelCurrent() {
        val job = current ?: return
        current = null; job.live.set(false); job.picker = false
        job.dialog?.dismiss(); job.dialog = null
        val callback = job.reply; job.reply = null
        callback?.onReceiveValue(null)
        UploadLeases.release(job)
        stopping.execute(job::abortIo)
    }

    fun close() { closed = true; cancel() }

    private companion object {
        const val FIRST = 0x4100
        const val LAST = 0x6fff
        const val LOCAL_PROVIDER = "com.android.externalstorage.documents"
        val nextCode = AtomicInteger(FIRST) // No reuse in this process; stale picker results cannot attach to a new job.
    }
}

/** Fresh system engine per transfer: no storage path, shared cookies, Authenticator, WebView
 * cookie reads, client certs, Referer, custom trust manager, automatic redirect or app retry. */
@TargetApi(34)
private object Api34PublicGet {
    fun fetch(context: Context, url: URI, job: Job, file: Scratch, routeAllowed: () -> Boolean) {
        check(routeAllowed())
        val engine = android.net.http.HttpEngine.Builder(context)
            .setEnableHttpCache(android.net.http.HttpEngine.Builder.HTTP_CACHE_DISABLED, 0L)
            .setEnableQuic(false).setUserAgent("NarraFork-file/1").build()
        val executor = Executors.newSingleThreadExecutor()
        val done = CountDownLatch(1)
        val ok = AtomicBoolean(false)
        try {
            file.output().use { output ->
                val response = object : android.net.http.UrlRequest.Callback {
                    val chunk = java.nio.ByteBuffer.allocateDirect(FileRules.BUFFER)
                    val bytes = ByteArray(FileRules.BUFFER)
                    var total = 0L
                    var expected: Long? = null
                    override fun onRedirectReceived(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo, newLocationUrl: String) {
                        request.cancel() // Includes 30x to same host; never inspect or request Location.
                    }
                    override fun onResponseStarted(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo) {
                        check(job.live.get() && routeAllowed() && info.urlChain.size == 1 && URI(info.url) == url && !info.wasCached())
                        val headers = info.headers.asList
                        fun one(key: String): String? {
                            val matched = headers.filter { it.key.equals(key, true) }
                            require(matched.size <= 1); return matched.firstOrNull()?.value
                        }
                        expected = FileRules.verifyHeaders(info.httpStatusCode, one("Content-Type"), one("Content-Encoding"),
                            one("Content-Length"), FileRules.mime(url.rawPath.substringAfterLast('/')))
                        require(one("Content-Range") == null)
                        request.read(chunk)
                    }
                    override fun onReadCompleted(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo, byteBuffer: java.nio.ByteBuffer) {
                        byteBuffer.flip(); val count = byteBuffer.remaining()
                        check(job.live.get() && routeAllowed() && count in 1..bytes.size && count <= FileRules.MAX_DOWNLOAD - total)
                        byteBuffer.get(bytes, 0, count); output.write(bytes, 0, count); total += count
                        byteBuffer.clear(); request.read(byteBuffer)
                    }
                    override fun onSucceeded(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo) {
                        ok.set(job.live.get() && (expected == null || expected == total)); done.countDown()
                    }
                    override fun onFailed(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo?, error: android.net.http.HttpException) { done.countDown() }
                    override fun onCanceled(request: android.net.http.UrlRequest, info: android.net.http.UrlResponseInfo?) { done.countDown() }
                }
                val request = engine.newUrlRequestBuilder(url.toASCIIString(), executor, response)
                    .setCacheDisabled(true).setHttpMethod("GET").build()
                job.interrupt = request::cancel
                try {
                    check(job.live.get() && routeAllowed()); request.start()
                    if (!job.live.get()) request.cancel()
                    if (!done.await(60, TimeUnit.SECONDS) || !ok.get()) throw IOException()
                } finally {
                    request.cancel(); job.interrupt = null; done.await(1, TimeUnit.SECONDS)
                }
            }
        } finally {
            try { engine.shutdown() } finally { executor.shutdown() }
        }
    }
}
