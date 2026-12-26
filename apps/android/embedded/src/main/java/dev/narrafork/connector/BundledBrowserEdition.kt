package dev.narrafork.connector

import android.app.Activity
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.os.Build
import android.widget.ScrollView

/** Manager-only adapter. Gecko lives in the separate, non-exported browser process. */
internal object BrowserEdition {
    const val bundled = true
    const val label = "NarraFork Connector"
    const val MAX_SERVERS = EmbeddedBrowserSlots.COUNT
    private var nextOwner = 0L
    private var owner = 0L
    private var prepared: HostProxy? = null

    fun claim(): Long {
        owner = ++nextOwner
        prepared = null
        return owner
    }
    fun release(value: Long) {
        if (value == owner) { prepared = null; owner = ++nextOwner }
    }
    fun ready(value: Long): Boolean = value == owner && prepared != null
    fun configure(context: Context, value: Long, proxy: HostProxy, done: (String?) -> Unit) {
        if (value != owner) return
        // This confirms the manager's native configuration only. Every browser launch separately
        // checks Gecko preferences and the built-in request guard before opening its first page.
        prepared = runCatching { HostProxy.parse(proxy.json()) }.getOrNull()
        done(if (prepared == null) "networkSettingsUnavailable" else null)
    }
    fun available(): Boolean = true
    fun sweep(context: Context) = Unit
    private fun visible(activity: Activity) = !activity.isFinishing && !activity.isDestroyed &&
        activity.hasWindowFocus() && EmbeddedPageOwner.unlocked(activity)

    fun beginPage(activity: Activity, token: String, mode: WebBackgroundMode, warm: Boolean,
                  onReady: () -> Unit, onEnded: () -> Unit, onDenied: () -> Unit,
                  profile: String? = null, onRegisteredPage: (String) -> Unit = {},
                  onTabs: (List<String>, String?) -> Unit = { _, _ -> }) =
        EmbeddedPageBinding.begin(activity, token, mode, warm, onReady, onEnded, onDenied, profile, onRegisteredPage, onTabs)
    fun holdsPageGrant(token: String): Boolean = EmbeddedPageBinding.holdsGrant(token)
    fun pageEngineIdle(context: Context): Boolean = EmbeddedProfiles.hasAvailableSlot(context)
    fun updatePage(token: String, mode: WebBackgroundMode, warm: Boolean) = EmbeddedPageBinding.update(token, mode, warm)
    fun open(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy): Boolean =
        prepared == proxy && visible(activity) && EmbeddedBrowserHost.open(activity, server, servers, proxy)

    fun stage(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy, token: String,
              target: String? = null, restoreTabs: List<String> = emptyList(), selected: String? = null): Boolean =
        prepared == proxy && !activity.isDestroyed && !activity.isFinishing && EmbeddedPageOwner.unlocked(activity) &&
            EmbeddedBrowserHost.stage(activity, server, servers, proxy, token, target, restoreTabs, selected)

    fun present(activity: Activity, token: String, newTab: Boolean = false, target: String? = null,
                tabId: String? = null): Boolean =
        visible(activity) && EmbeddedBrowserHost.present(activity, token, newTab, target, tabId)

    fun closeTab(activity: Activity, token: String, tabId: String): Boolean =
        activity is MainActivity && activity.canRequestWeb && !activity.isDestroyed && !activity.isFinishing &&
            EmbeddedPageOwner.unlocked(activity) && EmbeddedPageBinding.holdsGrant(token) &&
            EmbeddedPageBinding.closeTab(token, tabId)

    fun updateMounts(activity: Activity, token: String, servers: List<Server>): Boolean =
        activity is MainActivity && !activity.isDestroyed && !activity.isFinishing &&
            EmbeddedPageOwner.unlocked(activity) && EmbeddedPageBinding.holdsGrant(token) &&
            EmbeddedPageBinding.updateMounts(token, servers)

    fun stopTask(context: Context, token: String) = EmbeddedBrowserHost.stopTask(context, token)

    /** One post-navigation notification, then one terminal notification, both for this nonce only. */
    fun observeTask(context: Context, token: String, listener: (Boolean) -> Unit): () -> Unit {
        require(opaqueId.matches(token))
        val app = context.applicationContext
        val action = app.packageName + ".embedded.STATE"
        val permission = app.packageName + ".permission.ENGINE_CONTROL"
        var listening = true
        var navigated = false
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (!listening || intent.action != action || intent.`package` != app.packageName ||
                    intent.getStringExtra("nonce") != token) return
                when (intent.getStringExtra("phase")) {
                    "ready" -> if (!navigated && intent.getBooleanExtra("prefsReady", false) &&
                        intent.getBooleanExtra("guardReady", false)) {
                        navigated = true
                        listener(true)
                    }
                    "failed", "closing", "shutdown", "shutdown-timeout" -> {
                        listening = false
                        app.unregisterReceiver(this)
                        listener(false)
                    }
                }
            }
        }
        if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(receiver, IntentFilter(action), permission, null,
            Context.RECEIVER_NOT_EXPORTED)
        else app.registerReceiver(receiver, IntentFilter(action), permission, null)
        return { if (listening) { listening = false; app.unregisterReceiver(receiver) } }
    }

    fun clear(context: Context, profile: String, done: (Boolean) -> Unit) =
        EmbeddedBrowserHost.clear(context, profile, done)
    fun requestClose(context: Context, profile: String? = null) = EmbeddedBrowserHost.requestClose(context, profile)

    fun showInfo(activity: Activity) {
        val ui = (activity as? MainActivity)?.ui ?: NativeUi(activity)
        fun display(file: String, title: String) {
            val text = runCatching {
                activity.assets.open("licenses/$file").bufferedReader().use { it.readText() }
            }.getOrElse { ui.t("此构建缺少引擎许可说明。", "Engine license information is missing from this build.") }
            val scroll = ScrollView(ui.controlContext)
            scroll.addView(ui.text(text, 14).apply {
                setPadding(ui.dp(20), ui.dp(8), ui.dp(20), ui.dp(12))
                setTextIsSelectable(true)
            })
            ui.dialog(ui.dialogBuilder().setTitle(title).setView(scroll)
                .setPositiveButton(android.R.string.ok, null))
        }
        val body = ui.column().apply { setPadding(ui.dp(20), ui.dp(8), ui.dp(20), ui.dp(12)) }
        body.addView(ui.text(ui.t(
            "Mozilla GeckoView 161.0.20261130185826 随本应用安装。引擎安全补丁通过新版特别版 APK 更新。",
            "Mozilla GeckoView 161.0.20261130185826 is installed with this app. Update the embedded-edition APK to receive engine security fixes.",
        )))
        ui.gap(body, 8)
        body.addView(ui.note(ui.t(
            "一次打开一台服务器。支持手势新标签、独立临时分享、确认后在外部打开 HTTPS 链接；可保存符合条件的原始响应（最多 64 MiB），选择本机文件（最多 8 个，共 16 MiB）。不接管跨站认证跳转、脚本弹窗、拍摄或文件夹。",
            "One server at a time. Open a new tab by gesture, use isolated temporary shares or confirm an external HTTPS link. Save eligible responses up to 64 MiB and pick up to 8 local files (16 MiB total). Cross-site sign-in redirects, scripted popups, camera capture and folders are not supported.",
        )))
        ui.gap(body, 12)
        body.addView(ui.button(ui.t("引擎来源与更新说明", "Engine source and updates")) {
            display("geckoview_notice.txt", ui.t("引擎来源与更新", "Engine source and updates"))
        })
        body.addView(ui.button("Mozilla Public License 2.0") { display("mpl_2_0.txt", "Mozilla Public License 2.0") })
        val scroll = ScrollView(ui.controlContext).apply { addView(body) }
        ui.dialog(ui.dialogBuilder().setTitle(BrowserEdition.label).setView(scroll)
            .setPositiveButton(android.R.string.ok, null))
    }
}
