package dev.narrafork.connector

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.TextUtils
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.HorizontalScrollView
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import org.mozilla.geckoview.GeckoSession
import org.mozilla.geckoview.GeckoView

/** A window onto one exact generation. An Activity intent never recreates a managed document. */
open class EmbeddedBrowserActivity : Activity() {
    private val main = Handler(Looper.getMainLooper())
    private var owner: EmbeddedPageOwner? = null
    private var token: String? = null
    private var pendingNewTab = false
    private var pendingTarget: String? = null
    private var pendingTabId: String? = null
    private var preservedTransfer = false
    private var resumed = false
    private var deadline = 0L
    private var ui: NativeUi? = null
    private var view: GeckoView? = null
    private var status: TextView? = null
    private var loadProgress: android.widget.ProgressBar? = null
    private var overviewButton: TextView? = null
    private var tabScroll: HorizontalScrollView? = null
    private var tabStrip: LinearLayout? = null
    private var overviewPanel: ScrollView? = null
    private var overviewTitle: TextView? = null
    private var overviewList: LinearLayout? = null
    private var overviewServerName = ""
    private var overviewVisible = false
    private val tabNumbers = linkedMapOf<String, Int>()
    private val tabChipViews = linkedMapOf<String, View>()
    private val overviewRowViews = linkedMapOf<String, View>()
    private val tabStateViews = linkedMapOf<String, TextView>()
    private val overviewStateViews = linkedMapOf<String, TextView>()
    private var alert: AlertDialog? = null
    private var confirmedAction: Pair<Long, () -> Unit>? = null
    private var toast: Toast? = null
    private val files = lazy {
        val pageOwner = requireNotNull(owner)
        HostFiles(this, { scope -> pageOwner.ownsFile(this, scope) },
            { message -> if (resumed) notice(message, message) }, { false }, ui = requireNotNull(ui),
            transferCurrent = { scope -> pageOwner.ownsTransfer(scope) },
            isBindingCurrent = { scope -> pageOwner.ownsFileBinding(scope) })
    }
    private var selection: Triple<Int, Int, Intent?>? = null
    internal val pickingFile get() = files.isInitialized() && files.value.isPicking
    internal fun cancelFiles() {
        selection = null
        if (files.isInitialized()) {
            if (owner?.closing != false || !EmbeddedPageOwner.unlocked(this)) files.value.cancel()
            else files.value.cancelDocument()
        }
    }
    internal fun hostFiles(): HostFiles = files.value
    private val waitForStage = Runnable { if (resumed) connectWindow() }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Never restore an old GeckoView or navigate from an Android saved-state Bundle.
        super.onCreate(null)
        if (!EmbeddedProfiles.inBrowserProcess(this)) { finish(); return }
        val requested = EmbeddedLaunch.presentation(this, intent, javaClass)
        val launch = if (requested == null) runCatching { EmbeddedLaunch.fromIntent(this, intent, javaClass) }.getOrNull() else null
        if (!EmbeddedPageOwner.unlocked(this)) {
            protectWindow()
            EmbeddedBrowserProcess.owner?.closeBrowser()
            if (requested != null) EmbeddedPageBinding.end(this, requested.token)
            if (launch != null) runCatching { EmbeddedProfiles.cancelPending(this, launch.server.profile, launch.nonce) }
            finish()
            EmbeddedProfiles.retireIdle(applicationContext, requested?.token)
            return
        }
        if (requested != null) {
            token = requested.token
            pendingNewTab = requested.newTab
            pendingTarget = requested.target
            pendingTabId = requested.tabId
        } else {
            val current = EmbeddedBrowserProcess.owner
            // Cold Android task restoration must not replay a previously claimed launch.
            owner = when {
                launch == null -> null
                current != null -> current.takeIf { !it.managed && it.launch == launch && !it.closing }
                savedInstanceState != null -> null
                else -> EmbeddedPageOwner.legacy(this, launch, intent.extras?.getBinder(EmbeddedProxySource.EXTRA),
                    intent.extras?.getBinder(EmbeddedCredentialSource.EXTRA))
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
        val requested = EmbeddedLaunch.presentation(this, intent, javaClass) ?: return
        if (requested.token != token) {
            // A cancelled, still-empty presenter may receive the new PRESENT via singleTop. A
            // stale envelope can never replace an attached window or bootstrap a new generation.
            if (owner != null || !EmbeddedPageBinding.isLive(requested.token) ||
                EmbeddedBrowserProcess.owner?.let { it.token != requested.token || it.closing } == true) return
            token = requested.token
            deadline = SystemClock.elapsedRealtime() + 3000
        }
        pendingNewTab = requested.newTab
        pendingTarget = requested.target
        pendingTabId = requested.tabId
        setIntent(intent)
        if (resumed) connectWindow()
    }

    private fun connectWindow() {
        main.removeCallbacks(waitForStage)
        val requested = token ?: return
        if (isFinishing || isDestroyed || !resumed) return
        val current = EmbeddedBrowserProcess.owner
        if (!EmbeddedPageOwner.unlocked(this)) {
            protectWindow()
            current?.closeBrowser()
            EmbeddedPageBinding.end(this, requested)
            finish()
            EmbeddedProfiles.retireIdle(applicationContext, requested)
            return
        }
        if (current == null && EmbeddedPageBinding.isLive(requested) && SystemClock.elapsedRealtime() < deadline) {
            // STAGE and PRESENT are different IPCs. Only the former may create a managed owner.
            main.postDelayed(waitForStage, 40)
            return
        }
        if (current == null || current.token != requested || current.closing ||
            (current.managed && !EmbeddedPageBinding.isLive(requested))) {
            // An expired presentation is not authority to cancel some still-pending network task.
            if (current?.token == requested && current.managed && !EmbeddedPageBinding.isLive(requested)) current.closeBrowser()
            finish()
            if (current == null) EmbeddedProfiles.retireIdle(applicationContext)
            return
        }
        owner = current
        try {
            if (view == null) createUi(current.launch)
            if (!current.attach(this)) finish()
            else consumePendingAction()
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
        bar.addView(native.icon(android.R.drawable.ic_menu_revert, native.t("后退", "Back")) { back() })
        bar.addView(native.icon(android.R.drawable.ic_menu_view, native.t("管理页", "Management")) {
            // Returning to the existing manager window only detaches this view. The owner, sessions,
            // profile lease and page binding remain alive for this server.
            finish()
        })
        bar.addView(native.text(launch.server.name, 17, true).apply {
            native.stretch(this)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
        })
        bar.addView(native.icon(android.R.drawable.ic_popup_sync, native.t("刷新", "Reload")) { owner?.reload(this) })
        bar.addView(native.icon(android.R.drawable.ic_lock_lock, native.t("同步网页登录", "Sync web sign-in")) {
            owner?.syncCredentials(this)
        })
        bar.addView(native.icon(android.R.drawable.ic_input_add, native.t("新建标签", "New tab")) { owner?.createTab() }.apply {
            id = R.id.embedded_new_tab
        })
        val overviewAction = native.button("1") { owner?.showOverview(this) }.apply {
            id = R.id.embedded_overview
            contentDescription = native.t("标签总览", "Tab overview")
            tooltipText = contentDescription
            setPadding(0, 0, 0, 0)
            setTextSize(15f)
            background = GradientDrawable().apply {
                setColor(native.tint)
                cornerRadius = native.dp(10).toFloat()
            }
        }
        overviewButton = overviewAction
        bar.addView(overviewAction, LinearLayout.LayoutParams(native.dp(48), ViewGroup.LayoutParams.WRAP_CONTENT))
        root.addView(bar)

        val strip = native.row().apply { setPadding(native.dp(6), native.dp(2), native.dp(6), native.dp(2)) }
        tabStrip = strip
        val tabsScroll = HorizontalScrollView(this).apply {
            id = R.id.embedded_tab_strip
            isHorizontalScrollBarEnabled = false
            setBackgroundColor(native.surface)
            addView(strip, ViewGroup.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT))
        }
        tabScroll = tabsScroll
        root.addView(tabsScroll, LinearLayout.LayoutParams(-1, -2))
        loadProgress = android.widget.ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal).apply {
            max = 100
            progressTintList = android.content.res.ColorStateList.valueOf(native.accent)
            contentDescription = native.t("网页加载进度", "Site loading progress")
            visibility = View.GONE
        }
        root.addView(loadProgress, LinearLayout.LayoutParams(-1, native.dp(3)))

        status = native.text(native.t("正在验证网页网络配置…", "Verifying browser network settings…"), 14, false, true).apply {
            setPadding(native.dp(16), native.dp(4), native.dp(16), native.dp(6))
            setBackgroundColor(native.surface)
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        root.addView(status)
        native.rule(root)

        val content = FrameLayout(this)
        val geckoView = object : GeckoView(this) {
            init {
                isSaveEnabled = false
                importantForAutofill = View.IMPORTANT_FOR_AUTOFILL_NO_EXCLUDE_DESCENDANTS
            }
            override fun dispatchTouchEvent(event: android.view.MotionEvent): Boolean {
                if (event.actionMasked == android.view.MotionEvent.ACTION_UP &&
                    event.flags and android.view.MotionEvent.FLAG_WINDOW_IS_OBSCURED == 0)
                    owner?.recordGesture(this@EmbeddedBrowserActivity, session)
                return super.dispatchTouchEvent(event)
            }
            override fun dispatchKeyEvent(event: android.view.KeyEvent): Boolean {
                if (event.isActivation()) owner?.recordGesture(this@EmbeddedBrowserActivity, session)
                return super.dispatchKeyEvent(event)
            }
        }
        view = geckoView
        content.addView(geckoView, FrameLayout.LayoutParams(-1, -1))
        val overview = ScrollView(this).apply {
            id = R.id.embedded_overview_panel
            visibility = View.GONE
            isFillViewport = true
            isSaveEnabled = false
        }
        overviewPanel = overview
        val overviewContent = native.column().apply {
            setPadding(native.dp(18), native.dp(18), native.dp(18), native.dp(24))
        }
        val closeAll = native.destructive(native.t("全部关闭", "Close all")) {
            if (mayNotify()) alert = native.confirm(native.t("关闭所有标签？", "Close all tabs?"), native.t(
                "未提交的输入可能丢失。登录和网站数据会保留。",
                "Unsaved input may be lost. Sign-in and site data will be kept."),
                native.t("关闭", "Close")) { if (resumed && !isFinishing && overviewVisible) closeRequested() }
        }
        val heading = native.text(native.t("标签总览", "Tab overview"), 20, true)
        if (resources.configuration.fontScale > 1.25f && resources.configuration.screenWidthDp < 400) {
            overviewContent.addView(heading)
            overviewContent.addView(closeAll)
        } else overviewContent.addView(native.row().apply {
            addView(heading.also(native::stretch))
            addView(closeAll)
        })
        val serverTitle = native.text(launch.server.name, 16, true).apply {
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            setPadding(0, native.dp(8), 0, native.dp(10))
        }
        overviewTitle = serverTitle
        overviewContent.addView(serverTitle)
        overviewContent.addView(native.text(native.t("每台服务器独立存储，公开分享使用临时分区。", "Separate storage per server. Public shares use temporary profiles."), 13, muted = true))
        native.gap(overviewContent, 10)
        val list = native.column().apply { id = R.id.embedded_overview_list }
        overviewList = list
        overviewContent.addView(list)
        overview.addView(overviewContent, ViewGroup.LayoutParams(-1, -2))
        content.addView(overview, FrameLayout.LayoutParams(-1, -1))
        root.addView(content, LinearLayout.LayoutParams(-1, 0, 1f))
        setContentView(root)
    }

    internal fun display(session: GeckoSession) {
        val display = requireNotNull(view)
        if (display.session !== session) {
            if (display.session != null) display.releaseSession()
            display.setSession(session)
        }
        overviewVisible = false
        overviewPanel?.visibility = View.GONE
        display.visibility = View.VISIBLE
    }

    internal fun showTabOverview(serverName: String, tabs: List<EmbeddedTabInfo>, currentTabId: String?) {
        overviewVisible = true
        overviewServerName = serverName
        if (view?.session != null) view?.releaseSession()
        view?.visibility = View.GONE
        overviewPanel?.visibility = View.VISIBLE
        renderTabs(serverName, tabs, currentTabId)
    }

    internal fun renderTabs(serverName: String, tabs: List<EmbeddedTabInfo>, currentTabId: String?) {
        val native = ui ?: return
        val strip = tabStrip ?: return
        overviewServerName = serverName
        overviewButton?.apply {
            text = tabs.size.toString()
            contentDescription = native.t("${tabs.size} 个标签页，打开标签总览", "${tabs.size} tabs, open overview")
        }
        tabScroll?.visibility = if (tabs.size > 1) View.VISIBLE else View.GONE
        val previousScroll = tabScroll?.scrollX ?: 0
        strip.removeAllViews()
        tabNumbers.clear()
        tabChipViews.clear()
        tabStateViews.clear()
        tabs.forEachIndexed { index, info ->
            val number = index + 1
            tabNumbers[info.id] = number
            val title = native.t("标签 $number", "Tab $number")
            val chip = native.row().apply {
                id = R.id.embedded_tab_select
                isSelected = info.id == currentTabId
                minimumHeight = native.dp(48)
                setPaddingRelative(native.dp(12), 0, 0, 0)
                background = GradientDrawable().apply {
                    cornerRadius = native.dp(8).toFloat()
                    setColor(if (info.id == currentTabId) native.tint else native.paper)
                    setStroke(native.dp(if (info.id == currentTabId) 2 else 1), if (info.id == currentTabId) native.accent else native.line)
                }
                contentDescription = "$title, ${tabStatusLabel(info)}"
                isFocusable = true
                setOnClickListener { owner?.selectTab(info.id) }
            }
            val labels = native.column()
            labels.importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            labels.addView(native.text(title, 13, true).apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO })
            val state = native.text(tabStatusLabel(info), 11, false, true).apply {
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                maxLines = 1
                ellipsize = TextUtils.TruncateAt.END
            }
            tabStateViews[info.id] = state
            labels.addView(state)
            chip.addView(labels, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            chip.addView(native.icon(android.R.drawable.ic_menu_close_clear_cancel,
                native.t("关闭标签 $number", "Close tab $number")) { owner?.closeTab(info.id) }.apply {
                id = R.id.embedded_tab_close
                layoutParams = LinearLayout.LayoutParams(native.dp(48), native.dp(48))
            })
            tabChipViews[info.id] = chip
            val width = native.dp(if (resources.configuration.fontScale > 1.2f) 205 else 150)
            strip.addView(chip, LinearLayout.LayoutParams(width, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                marginEnd = native.dp(5)
            })
        }
        if (overviewVisible) renderOverview(tabs, currentTabId)
        tabScroll?.post {
            val selected = tabs.indexOfFirst { it.id == currentTabId }
            val child = strip.getChildAt(selected)
            if (child != null) child.requestRectangleOnScreen(android.graphics.Rect(0, 0, child.width, child.height), true)
            else tabScroll?.scrollTo(previousScroll, 0)
        }
    }

    /** Called for progress ticks; updates existing host labels without rebuilding either list. */
    internal fun updateTabProgress(tab: EmbeddedTabInfo) {
        val index = tabNumbers[tab.id] ?: return
        val native = ui ?: return
        val label = tabStatusLabel(tab)
        val title = native.t("标签 $index", "Tab $index")
        tabStateViews[tab.id]?.text = label
        tabChipViews[tab.id]?.contentDescription = "$title, $label"
        if (overviewVisible) {
            overviewStateViews[tab.id]?.text = "$title · $label"
            overviewRowViews[tab.id]?.contentDescription = "$title, $overviewServerName, $label"
        }
    }

    private fun tabStatusLabel(tab: EmbeddedTabInfo): String {
        val native = ui ?: return ""
        if (tab.publicPage && tab.state == EmbeddedTabState.LOADED) return native.t("公开分享 · 临时分区", "Share · temporary profile")
        return when (tab.state) {
            EmbeddedTabState.CONNECTING -> native.t("连接中", "Connecting")
            EmbeddedTabState.LOADING -> native.t("加载中 ${tab.progress}%", "Loading ${tab.progress}%")
            EmbeddedTabState.LOADED -> native.t("已加载", "Loaded")
            EmbeddedTabState.FAILED -> native.t("连接失败", "Connection failed")
        }
    }

    private fun renderOverview(tabs: List<EmbeddedTabInfo>, currentTabId: String?) {
        val native = ui ?: return
        val list = overviewList ?: return
        overviewTitle?.text = overviewServerName
        list.removeAllViews()
        overviewStateViews.clear()
        overviewRowViews.clear()
        tabs.forEachIndexed { index, tab ->
            val number = index + 1
            val title = native.t("标签 $number", "Tab $number")
            val row = native.row().apply {
                id = R.id.embedded_overview_item
                isSelected = tab.id == currentTabId
                minimumHeight = native.dp(68)
                setPadding(native.dp(12), native.dp(6), native.dp(4), native.dp(6))
                background = GradientDrawable().apply {
                    cornerRadius = native.dp(8).toFloat()
                    setColor(if (tab.id == currentTabId) native.tint else native.surface)
                    setStroke(native.dp(1), if (tab.id == currentTabId) native.accent else native.line)
                }
                contentDescription = "$title, $overviewServerName, ${tabStatusLabel(tab)}"
                isFocusable = true
                setOnClickListener { owner?.selectTab(tab.id) }
            }
            val labels = native.column().apply { importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO }
            labels.addView(native.text(overviewServerName, 16, true).apply {
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
                maxLines = 2
                ellipsize = TextUtils.TruncateAt.END
            })
            val state = native.text("$title · ${tabStatusLabel(tab)}", 13, false, true).apply {
                importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO
            }
            overviewStateViews[tab.id] = state
            labels.addView(state)
            row.addView(labels, LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f))
            row.addView(native.icon(android.R.drawable.ic_menu_close_clear_cancel,
                native.t("关闭标签 $number", "Close tab $number")) { closeOverviewTab(tab.id) }.apply {
                id = R.id.embedded_overview_close
                layoutParams = LinearLayout.LayoutParams(native.dp(48), native.dp(48))
            })
            overviewRowViews[tab.id] = row
            list.addView(row, LinearLayout.LayoutParams(-1, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
                bottomMargin = native.dp(8)
            })
        }
    }

    internal fun showStatus(cn: String, en: String, state: EmbeddedTabState? = null, progress: Int = 0) {
        loadProgress?.apply {
            this.progress = progress
            visibility = if (state == EmbeddedTabState.LOADING) View.VISIBLE else View.GONE
        }
        status?.apply {
            text = ui?.t(cn, en)
            visibility = if (state == EmbeddedTabState.LOADED && owner?.currentPublicPage != true ||
                state == EmbeddedTabState.LOADING) View.GONE else View.VISIBLE
        }
    }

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

    internal fun confirmLink(publicShare: Boolean, target: java.net.URI, open: () -> Unit) {
        val native = ui ?: return
        if (!mayNotify() || !showingPage() || alert?.isShowing == true) return
        val title = if (publicShare) native.t("打开公开分享？", "Open public share?")
            else native.t("在外部应用中打开？", "Open in another app?")
        val message = if (publicShare) native.t("分享页使用独立临时分区，不带当前身份。", "A temporary profile opens without your sign-in.")
            else "${target.scheme}://${target.rawAuthority}\n" + native.t("外部应用使用自己的网络与登录设置。", "The other app uses its own network and sign-in settings.")
        alert = native.confirm(title, message, native.t("打开", "Open")) {
            if (showingPage() && !isFinishing && !isDestroyed && EmbeddedPageOwner.unlocked(this)) afterDialog(open)
        }
    }

    internal fun confirmCredentials(mount: String, allow: () -> Unit) {
        val native = ui ?: return
        if (!mayNotify() || !showingPage() || alert?.isShowing == true) return
        alert = native.confirm(native.t("同步本服务器的网页登录？", "Synchronize this server's web sign-in?"),
            mount + "\n\n" + native.t(
                "仅读取当前网页的完整登录会话，不读取密码。确认后，同一服务器账号绑定中的登录变化将自动同步；每个新会话仍由原生核心独立核验。公开分享与其它服务器不参与同步。",
                "Only this page's complete sign-in session is read, never its password. Later sign-in changes in this server binding synchronize automatically, with each new session independently verified by the native core. Public shares and other servers are excluded."),
            native.t("允许同步", "Allow synchronization")) {
            if (showingPage() && !isFinishing && !isDestroyed && EmbeddedPageOwner.unlocked(this)) afterDialog(allow)
        }
    }

    private fun afterDialog(action: () -> Unit) {
        confirmedAction = (SystemClock.elapsedRealtime() + 30_000L) to action
        main.post { completeConfirmedAction() }
    }

    private fun completeConfirmedAction() {
        val pending = confirmedAction ?: return
        if (SystemClock.elapsedRealtime() > pending.first || !showingPage() || !EmbeddedPageOwner.unlocked(this)) {
            confirmedAction = null; return
        }
        if (!hasWindowFocus() || alert?.isShowing == true) return
        confirmedAction = null
        pending.second()
    }

    internal fun pauseDisplay() {
        confirmedAction = null
        alert?.dismiss()
        alert = null
        toast?.cancel()
        toast = null
        if (!pickingFile) {
            if (isFinishing && files.isInitialized()) {
                preservedTransfer = files.value.closeWindow(preserveAcceptedDownload = true)
                if (preservedTransfer) owner?.retainTransfer(files.value)
            } else cancelFiles()
        }
        // Preserve the actual frame for Android's app switcher. Do not release the surface, hide
        // the view, switch tabs or reload on Home. Input/focus and media are controlled separately.
        view?.clearFocus()
    }

    internal fun resumeDisplay(session: GeckoSession) {
        if (!overviewVisible) display(session)
    }

    internal fun releaseDisplay() {
        pauseDisplay()
        if (!preservedTransfer) cancelFiles()
        if (view?.session != null) view?.releaseSession()
        overviewVisible = false
        overviewPanel?.visibility = View.GONE
        view?.visibility = View.INVISIBLE
    }

    private fun protectWindow() {
        window.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        window.decorView.visibility = View.INVISIBLE
    }

    internal fun ownerClosed() {
        protectWindow()
        runCatching { releaseDisplay() }
        finish()
    }

    internal fun showingPage(): Boolean = resumed && !overviewVisible && view?.session != null && !isFinishing && !isDestroyed
    internal fun interactive(session: GeckoSession) = showingPage() && view?.session === session &&
        view?.isShown == true && hasWindowFocus() && !pickingFile && EmbeddedPageOwner.unlocked(this)

    private fun consumePendingAction() {
        if (!resumed || !hasWindowFocus() || isFinishing || isDestroyed) return
        val current = owner ?: return
        val createTab = pendingNewTab
        val target = pendingTarget
        val tabId = pendingTabId
        if (!createTab && target == null && tabId == null) return
        pendingNewTab = false
        pendingTarget = null
        pendingTabId = null
        current.presentAction(this, createTab, target, tabId)
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (resumed) {
            if (hasFocus) {
                consumePendingAction()
                completeSelection()
                completeConfirmedAction()
            }
            owner?.renderPolicyChanged()
        }
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (!pickingFile || !files.value.acceptsResult(requestCode)) return
        if (!EmbeddedPageOwner.unlocked(this)) { cancelFiles(); owner?.closeBrowser(); return }
        // Android often delivers the result before onResume. A stopped or old window must never
        // hand a grant to a tab; wait for presentation, focus and binding revalidation.
        selection = Triple(requestCode, resultCode, data)
        completeSelection()
    }

    private fun completeSelection() {
        val result = selection ?: return
        if (!mayNotify() || !showingPage() || !pickingFile) return
        selection = null
        files.value.onActivityResult(result.first, result.second, result.third)
        owner?.renderPolicyChanged()
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        connectWindow()
        if (!isFinishing && !overviewVisible) view?.visibility = View.VISIBLE
        completeSelection()
    }

    override fun onPause() {
        resumed = false
        main.removeCallbacks(waitForStage)
        if (!EmbeddedPageOwner.unlocked(this)) protectWindow()
        owner?.detach(this)
        super.onPause()
    }

    override fun onStop() {
        if (!EmbeddedPageOwner.unlocked(this)) protectWindow()
        owner?.windowStopped(this, isChangingConfigurations)
        super.onStop()
    }

    override fun onDestroy() {
        main.removeCallbacks(waitForStage)
        runCatching { releaseDisplay() }
        if (files.isInitialized() && !preservedTransfer) files.value.close()
        owner?.forgetWindow(this)
        owner = null
        super.onDestroy()
    }

    @android.annotation.SuppressLint("GestureBackNavigation")
    @Deprecated("API 26–32 back dispatcher")
    override fun onBackPressed() { if (Build.VERSION.SDK_INT < 33) back() }

    private fun closeOverviewTab(tabId: String) {
        val keepOverview = overviewVisible
        if (owner?.closeTab(tabId) == true && keepOverview && !isFinishing) owner?.showOverview(this)
    }

    private fun back() {
        if (overviewVisible) {
            val selected = owner?.currentTabId
            if (selected != null && owner?.selectTab(selected) == true) return
        }
        if (owner?.back(this) != true) finish()
    }

    private fun closeRequested() {
        val requested = token
        val current = EmbeddedBrowserProcess.owner
        if (requested != null && current?.token == requested) current.closeBrowser()
        else if (requested != null && EmbeddedPageBinding.isLive(requested)) EmbeddedPageBinding.end(this, requested)
        finish()
    }
}


/** Each manifest component owns one independent Android process slot. */
class EmbeddedBrowserActivity1 : EmbeddedBrowserActivity()
