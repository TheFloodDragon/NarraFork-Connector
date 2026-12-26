package dev.narrafork.connector

import android.app.Activity
import android.content.Context

/** Edition boundary: the ordinary app never resolves or initializes the bundled engine. */
internal object BrowserEdition {
    const val bundled = false
    const val label = "NarraFork Connector"
    const val MAX_SERVERS = 8

    fun claim(): Long = WebViewNetwork.claim()
    fun release(owner: Long) = WebViewNetwork.release(owner)
    fun ready(owner: Long): Boolean = WebViewNetwork.ready(owner)
    fun configure(context: Context, owner: Long, proxy: HostProxy, done: (String?) -> Unit) =
        WebViewNetwork.ensure(owner, proxy, done)
    fun available(): Boolean = SitePane.available()
    fun sweep(context: Context) = SitePane.sweepTemporary()
    fun beginPage(activity: Activity, token: String, mode: WebBackgroundMode, warm: Boolean,
                  onReady: () -> Unit, onEnded: () -> Unit, onDenied: () -> Unit,
                  profile: String? = null, onRegisteredPage: (String) -> Unit = {},
                  onTabs: (List<String>, String?) -> Unit = { _, _ -> }) = onDenied()
    fun holdsPageGrant(token: String): Boolean = false
    fun pageEngineIdle(context: Context): Boolean = true
    fun updatePage(token: String, mode: WebBackgroundMode, warm: Boolean) = Unit
    fun open(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy): Boolean = false
    fun stage(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy, token: String,
              target: String? = null, restoreTabs: List<String> = emptyList(), selected: String? = null) = false
    fun present(activity: Activity, token: String, newTab: Boolean = false, target: String? = null,
                tabId: String? = null) = false
    fun closeTab(activity: Activity, token: String, tabId: String) = false
    fun updateMounts(activity: Activity, token: String, servers: List<Server>) = false
    fun stopTask(context: Context, token: String) = Unit
    fun observeTask(context: Context, token: String, listener: (Boolean) -> Unit): () -> Unit = {}
    fun clear(context: Context, profile: String, done: (Boolean) -> Unit) =
        done(SitePane.deletePrivate(profile))
    fun requestClose(context: Context, profile: String? = null) = Unit
    fun showInfo(activity: Activity) {
        val ui = (activity as? MainActivity)?.ui ?: return
        ui.dialog(ui.dialogBuilder().setTitle(ui.t("系统 WebView", "System WebView"))
            .setMessage(ui.t(
                "从 Android 8 起支持受控的公开静态 GET 文件及两类 NF 一次性下载票据。不会重放无法验证来源或获取原始响应流的 Blob 或 POST。可选择最多 8 个本机文件，共 16 MiB。",
                "Android 8 and later support verified public static GET files and both NF single-use download tickets. Blob and POST downloads without a verified source or original response are never replayed. Select up to 8 local files (16 MiB total)."))
            .setPositiveButton(android.R.string.ok, null))
    }
}
