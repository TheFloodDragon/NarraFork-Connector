package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextUtils
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView
import android.widget.Toast
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoView

/** A window onto one exact generation. An Activity intent never recreates a managed document. */
class EmbeddedBrowserActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())
    private var owner: EmbeddedPageOwner? = null
    private var token: String? = null
    private var resumed = false
    private var deadline = 0L
    private var ui: NativeUi? = null
    private var view: GeckoView? = null
    private var status: TextView? = null
    private var alert: AlertDialog? = null
    private var toast: Toast? = null
    private val waitForStage = Runnable { if (resumed) connectWindow() }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Never restore an old GeckoView or navigate from an Android saved-state Bundle.
        super.onCreate(null)
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        if (!EmbeddedProfiles.inBrowserProcess(this)) { finish(); return }
        val requested = EmbeddedLaunch.presentation(this, intent)
        val launch = if (requested == null) runCatching { EmbeddedLaunch.fromIntent(this, intent) }.getOrNull() else null
        if (!EmbeddedPageOwner.unlocked(this)) {
            EmbeddedBrowserProcess.owner?.closeBrowser()
            if (requested != null) WebTaskService.end(this, requested)
            if (launch != null) runCatching { EmbeddedProfiles.cancelPending(this, launch.server.profile, launch.nonce) }
            finish()
            EmbeddedProfiles.retireIdle(applicationContext, requested)
            return
        }
        if (requested != null) {
            token = requested
        } else {
            val current = EmbeddedBrowserProcess.owner
            // Cold Android task restoration must not replay a previously claimed launch.
            owner = when {
                launch == null -> null
                current != null -> current.takeIf { !it.managed && it.launch == launch && !it.closing }
                savedInstanceState != null -> null
                else -> EmbeddedPageOwner.legacy(this, launch)
            }
            token = owner?.token
        }
        if (token == null) {
            finish()
            EmbeddedProfiles.retireIdle(applicationContext)
            return
        }
        deadline = SystemClock.elapsedRealtime() + 3000
        if (Build.VERSION.SDK_INT >= 33) onBackInvokedDispatcher.registerOnBackInvokedCallback(
            android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::back,
        )
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        val requested = EmbeddedLaunch.presentation(this, intent) ?: return
        if (requested != token) {
            // A cancelled, still-empty presenter may receive the new PRESENT via singleTop. A
            // stale envelope can never replace an attached window or bootstrap a new generation.
            if (owner != null || !WebTaskService.isLive(requested) ||
                EmbeddedBrowserProcess.owner?.let { it.token != requested || it.closing } == true) return
            token = requested
            setIntent(intent)
            deadline = SystemClock.elapsedRealtime() + 3000
        }
        if (resumed) connectWindow()
    }

    private fun connectWindow() {
        main.removeCallbacks(waitForStage)
        val requested = token ?: return
        if (isFinishing || isDestroyed || !resumed) return
        val current = EmbeddedBrowserProcess.owner
        if (!EmbeddedPageOwner.unlocked(this)) {
            current?.closeBrowser()
            WebTaskService.end(this, requested)
            finish()
            EmbeddedProfiles.retireIdle(applicationContext, requested)
            return
        }
        if (current == null && WebTaskService.isLive(requested) && SystemClock.elapsedRealtime() < deadline) {
            // STAGE and PRESENT are different IPCs. Only the former may create a managed owner.
            main.postDelayed(waitForStage, 40)
            return
        }
        if (current == null || current.token != requested || current.closing ||
            (current.managed && !WebTaskService.isLive(requested))) {
            // An expired presentation is not authority to cancel some still-pending network task.
            if (current?.token == requested && current.managed && !WebTaskService.isLive(requested)) current.closeBrowser()
            finish()
            if (current == null) EmbeddedProfiles.retireIdle(applicationContext)
            return
        }
        owner = current
        try {
            if (view == null) createUi(current.launch)
            if (!current.attach(this)) finish()
        } catch (_: Exception) {
            current.closeBrowser()
            finish()
        } catch (_: LinkageError) {
            current.closeBrowser()
            finish()
        }
    }

    private fun createUi(launch: EmbeddedLaunch) {
        val native = NativeUi(this).also {
            it.theme = launch.theme
            it.language = launch.language
            it.paintWindow()
        }
        ui = native
        val root = native.column().apply { setBackgroundColor(native.paper) }
        root.setOnApplyWindowInsetsListener { v, ins ->
            @Suppress("DEPRECATION")
            v.setPadding(ins.systemWindowInsetLeft, ins.systemWindowInsetTop,
                ins.systemWindowInsetRight, ins.systemWindowInsetBottom)
            ins
        }
        val bar = native.toolbar()
        bar.addView(native.icon(android.R.drawable.ic_media_previous, native.t("后退", "Back")) { back() })
        bar.addView(native.column().apply {
            native.stretch(this)
            addView(native.text(launch.server.name, 17, true).apply {
                maxLines = 2
                ellipsize = TextUtils.TruncateAt.END
            })
            addView(native.text(native.t("内置 GeckoView", "Bundled GeckoView"), 13, false, true))
        })
        bar.addView(native.icon(android.R.drawable.ic_popup_sync, native.t("刷新", "Reload")) { owner?.reload(this) })
        bar.addView(native.icon(android.R.drawable.ic_menu_close_clear_cancel, native.t("关闭", "Close")) { closeRequested() })
        root.addView(bar)
        status = native.text(native.t("正在验证网页网络配置…", "Verifying browser network settings…"), 14, false, true).apply {
            setPadding(native.dp(16), native.dp(4), native.dp(16), native.dp(6))
            setBackgroundColor(native.surface)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        root.addView(status)
        native.transportWarning(launch.server.url)?.let(root::addView)
        native.rule(root)
        view = GeckoView(this).apply {
            isSaveEnabled = false
            importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
        }
        root.addView(view, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(root)
    }

    internal fun display(session: GeckoSession) {
        val display = requireNotNull(view)
        if (display.session !== session) display.setSession(session)
    }

    internal fun showStatus(cn: String, en: String) { status?.text = ui?.t(cn, en) }

    private fun mayNotify() = resumed && !isFinishing && !isDestroyed && hasWindowFocus() &&
        EmbeddedPageOwner.unlocked(this)

    internal fun notice(cn: String, en: String) {
        if (!mayNotify()) return
        toast?.cancel()
        toast = Toast.makeText(this, ui?.t(cn, en) ?: cn, Toast.LENGTH_LONG).also { it.show() }
    }

    internal fun certificateError() {
        val native = ui ?: return
        if (!mayNotify() || alert?.isShowing == true) return
        alert = native.dialog(native.dialogBuilder()
            .setTitle(native.t("无法验证服务器证书", "Server certificate could not be verified"))
            .setMessage(native.t("连接已停止。请检查服务器证书和设备时间后重试。", "The connection was stopped. Check the server certificate and device time before retrying."))
            .setPositiveButton(android.R.string.ok, null))
    }

    internal fun releaseDisplay() {
        alert?.dismiss()
        alert = null
        toast?.cancel()
        toast = null
        view?.visibility = View.INVISIBLE
        if (view?.session != null) view?.releaseSession()
    }

    internal fun ownerClosed() {
        runCatching { releaseDisplay() }
        finish()
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        connectWindow()
        if (!isFinishing) view?.visibility = View.VISIBLE
    }

    override fun onPause() {
        resumed = false
        main.removeCallbacks(waitForStage)
        // Relinquish only the presentation. GeckoView releases its display, not the document.
        owner?.detach(this)
        super.onPause()
    }

    override fun onStop() {
        // An explicit foreground-only fallback has no service entitlement after it is hidden.
        owner?.windowStopped(this, isChangingConfigurations)
        super.onStop()
    }

    override fun onDestroy() {
        main.removeCallbacks(waitForStage)
        owner?.forgetWindow(this)
        owner = null
        super.onDestroy()
    }

    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("API 26–32 back dispatcher")
    override fun onBackPressed() { if (Build.VERSION.SDK_INT < 33) back() }

    private fun back() { if (owner?.back(this) != true) closeRequested() }

    private fun closeRequested() {
        val requested = token
        val current = EmbeddedBrowserProcess.owner
        if (requested != null && current?.token == requested) current.closeBrowser()
        else if (requested != null && WebTaskService.isLive(requested)) WebTaskService.end(this, requested)
        finish()
    }
}
