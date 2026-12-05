package dev.narrafork.connector

import android.app.Activity
import android.content.Context

/** Manager-only adapter. Gecko lives in the separate, non-exported browser process. */
internal object BrowserEdition {
    const val bundled = true
    const val label = "NarraFork 内置引擎版"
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
    fun open(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy): Boolean {
        if (prepared != proxy) return false
        return EmbeddedBrowserHost.open(activity, server, servers, proxy)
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
            val scroll = android.widget.ScrollView(activity)
            scroll.addView(ui.text(text, 14).apply { setTextIsSelectable(true) })
            ui.dialog(android.app.AlertDialog.Builder(activity).setTitle(title).setView(scroll)
                .setPositiveButton(android.R.string.ok, null))
        }
        val body = ui.column()
        body.addView(ui.text(ui.t(
            "Mozilla GeckoView 161.0.20261130185826 随本应用安装。引擎安全补丁通过新版特别版 APK 更新。",
            "Mozilla GeckoView 161.0.20261130185826 is installed with this app. Update the embedded-edition APK to receive engine security fixes.",
        )))
        body.addView(ui.text(ui.t(
            "此版本一次打开一台服务器。弹窗、外部身份提供者和网页文件选择/下载暂不支持；Android 权限、证书校验及系统资源限制仍然有效。",
            "One site window at a time. Popups, external identity providers and browser file selection/downloads are not supported yet. Android permissions, certificate verification and resource limits still apply.",
        )))
        body.addView(ui.button(ui.t("引擎来源与更新说明", "Engine source and updates")) {
            display("geckoview_notice.txt", ui.t("引擎来源与更新", "Engine source and updates"))
        })
        body.addView(ui.button("Mozilla Public License 2.0") { display("mpl_2_0.txt", "Mozilla Public License 2.0") })
        ui.dialog(android.app.AlertDialog.Builder(activity).setTitle(BrowserEdition.label).setView(body)
            .setPositiveButton(android.R.string.ok, null))
    }
}
