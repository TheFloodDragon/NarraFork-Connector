package dev.narrafork.connector

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Build
import android.provider.Settings
import android.text.InputType
import android.text.Editable
import android.text.TextWatcher
import android.text.format.Formatter
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.AdapterView
import android.widget.ArrayAdapter
import android.widget.Spinner
import android.widget.Switch
import org.json.JSONArray
import org.json.JSONObject

/** A directory or one category. Navigation lives in the activity; each view owns one scoped snapshot. */
internal class NativeSettings(
    private val a: MainActivity,
    private val box: LinearLayout,
    private val server: Server?,
    private val categoryKey: String?,
    private val viewState: ViewState = ViewState(),
    navigationMotion: Boolean = false,
    private val attached: () -> Boolean,
) {
    private val ui = a.ui
    private val generation = a.generation
    private val capabilities get() = a.settingsCapabilities
    private val group = SettingsGroup.fromKey(categoryKey)
    private val pageState = viewState.page(group)
    private val scope = if (server == null) "global" else "server"
    private val chinese = ui.t("zh", "en") == "zh"
    private val target get() = server?.let { t("仅此服务器：${it.name}", "This server only: ${it.name}") }
        ?: t("本机默认值", "Device defaults")
    private var dialog: AlertDialog? = null
    private var snapshot: Snapshot? = null
    private var saving: Boolean
        get() = viewState.pending
        set(value) { viewState.pending = value }
    private val controls = mutableListOf<android.view.View>()
    private var statusArea: LinearLayout? = null
    private var trackingStatus: android.widget.TextView? = null
    private var syncRestrictions: android.widget.TextView? = null
    private var resetArea: LinearLayout? = null
    private val rowViews = linkedMapOf<String, RowView>()
    private val focusViews = linkedMapOf<String, View>()
    private var searchInput: EditText? = null
    private var scrollView: ScrollView? = null
    private var presentationReady = false
    private var contentReady = false
    private var restoringPresentation = false
    private var presentationLayout: ViewTreeObserver.OnGlobalLayoutListener? = null
    private var refreshDirectory: (() -> Unit)? = null
    private var navigationRequested = navigationMotion
    private var pendingNavigationMotion = false
    private var pendingSavedMotion = false
    private var expansionMotionTarget: View? = null
    private val motionTargets = mutableSetOf<View>()
    private var observedSavedSequence = viewState.savedSequence
    private val receiveResult: () -> Unit = { acceptState() }

    /** One scope owns transactions; its directory and canonical categories own only presentation context. */
    internal class ViewState {
        internal class PageState {
            var query = ""
            var modifiedOnly = false
            var advanced = false
            var focusTarget: String? = null
            var focusControl = -1
            var scrollY = 0
            var selectionStart = 0
            var selectionEnd = 0
            var locateKey: String? = null

            fun clear() {
                query = ""; modifiedOnly = false; advanced = false; focusTarget = null; focusControl = -1; scrollY = 0
                selectionStart = 0; selectionEnd = 0; locateKey = null
            }
        }

        var pending = false
        var status = ""
        var focusKey: String? = null
        var drafts = JSONObject()
        var latest: JSONObject? = null
        var listener: (() -> Unit)? = null
        var savedSequence = 0L
        private val pages = linkedMapOf<String, PageState>()

        fun page(group: SettingsGroup?): PageState = pages.getOrPut(group?.key.orEmpty()) { PageState() }

        fun locate(row: SettingsCatalog.SearchRow) {
            page(row.group).apply {
                query = row.key; advanced = advanced || row.advanced
                selectionStart = query.length; selectionEnd = query.length
                focusTarget = "row:${row.key}"; focusControl = -1; locateKey = row.key
            }
        }

        fun clear() {
            pending = false; status = ""; focusKey = null; drafts = JSONObject(); latest = null; listener = null; savedSequence = 0L
            pages.values.forEach { it.clear() }; pages.clear()
        }
    }
    private data class RowView(val parent: LinearLayout, val view: LinearLayout, val signature: String, val controls: List<android.view.View>)

    private data class Snapshot(val data: JSONObject, val rows: JSONObject, val revision: Long)

    private fun t(zh: String, en: String) = ui.t(zh, en)
    private fun label(key: String) = SettingsCatalog.label(key, chinese)
    private fun format(key: String, value: Any?) = SettingsCatalog.format(key, value, chinese)
    private fun integer(value: Any?) = (value as? Number)?.toString()?.toLongOrNull()?.takeIf { it >= 0 }
    private fun strings(array: JSONArray?) = array?.let { a -> (0 until a.length()).mapNotNull { a.opt(it) as? String } }.orEmpty()

    private fun current(): Boolean {
        if (!attached() || !a.ready || a.generation != generation || a.current != server?.id ||
            a.screen != (if (categoryKey == null) "settings" else "settingsCategory")) return false
        // A disconnected server is configurable, but a different login or profile is not this scope.
        val s = server ?: return true
        val now = a.servers[s.id] ?: return false
        return s.cleanup == null && now.cleanup == null && now.profile == s.profile && now.epoch == s.epoch &&
            now.user == s.user && now.url == s.url && now.selected == s.selected
    }

    private fun stopMotion() {
        pendingNavigationMotion = false; pendingSavedMotion = false; expansionMotionTarget = null
        motionTargets.forEach(ui::finishSettingsMotion); motionTargets.clear(); ui.finishSettingsMotion(box)
    }

    private fun playMotion() {
        val navigating = pendingNavigationMotion
        val saved = pendingSavedMotion && viewState.status == "saved"
        val expansion = expansionMotionTarget
        pendingNavigationMotion = false; pendingSavedMotion = false; expansionMotionTarget = null
        if (!navigating && expansion == null && searchInput?.hasFocus() == true) return
        val target = if (navigating || saved) box else expansion ?: return
        // The confirmed global snapshot can precede policyChanged/applyAppearance; never animate enabling reduced motion.
        val reduceNow = server == null && snapshot?.rows?.optJSONObject("reduceMotion")?.opt("value") == true
        motionTargets.add(target)
        ui.settingsMotion(target, userAction = navigating || expansion === target, confirmedSaved = saved,
            reduceMotionNow = reduceNow, current = ::current)
    }

    fun close() {
        rememberPresentation()
        stopMotion()
        removePresentationLayout()
        scrollView?.setOnScrollChangeListener(null as View.OnScrollChangeListener?)
        scrollView = null; searchInput = null; refreshDirectory = null; focusViews.clear(); presentationReady = false; contentReady = false
        dialog?.dismiss()
        dialog = null
        snapshot = null
        controls.clear(); rowViews.clear(); statusArea = null; resetArea = null; trackingStatus = null; syncRestrictions = null
        if (viewState.listener === receiveResult) viewState.listener = null
    }

    private fun rememberPresentation() {
        if (!presentationReady || restoringPresentation) return
        scrollView?.let { pageState.scrollY = it.scrollY }
        searchInput?.let {
            pageState.selectionStart = it.selectionStart.coerceAtLeast(0)
            pageState.selectionEnd = it.selectionEnd.coerceAtLeast(0)
            if (it.hasFocus()) { pageState.focusTarget = "search"; pageState.focusControl = -1 }
        }
    }

    private fun rememberTarget(key: String) {
        searchInput?.clearFocus()
        // A new navigation/expansion/edit intent supersedes only queued focus, never the scope's transaction or draft.
        viewState.focusKey = null; pageState.locateKey = null
        pageState.focusTarget = key; pageState.focusControl = -1
    }

    private fun trackFocus(view: View, key: String) {
        focusViews[key] = view
        view.setOnFocusChangeListener { _, focused ->
            if (focused && current() && !restoringPresentation && focusViews[key] === view) {
                pageState.focusTarget = key; pageState.focusControl = -1
            }
        }
    }

    private fun removePresentationLayout() {
        presentationLayout?.let { if (box.viewTreeObserver.isAlive) box.viewTreeObserver.removeOnGlobalLayoutListener(it) }
        presentationLayout = null
    }

    /** Focus is a read-only operation, including rows without an editing control. Never perform a click. */
    private fun focusRow(key: String, control: Int): Boolean {
        val row = rowViews[key] ?: return false
        val actual = rowSnapshot(row.view, key) ?: return false
        val category = group ?: return false
        if (key !in SettingsCatalog.keys(category, server != null, actual.rows, capabilities)) return false
        val target = row.controls.getOrNull(control) ?: row.view
        target.isFocusable = true; target.isFocusableInTouchMode = true
        if (!target.requestFocus()) return false
        pageState.focusTarget = "row:$key"; pageState.focusControl = control
        return true
    }

    private fun restorePresentation() {
        // A same-scope write can finish before this view's initial read; the loading layout must not replace saved scroll.
        if (!contentReady) return
        removePresentationLayout()
        restoringPresentation = true
        val savedScroll = pageState.scrollY
        val layout = object : ViewTreeObserver.OnGlobalLayoutListener {
            override fun onGlobalLayout() {
                removePresentationLayout()
                if (!current()) return
                val locate = pageState.locateKey
                val pending = viewState.focusKey?.takeIf { it in rowViews }
                val rowKey = locate ?: pending
                val located = rowKey != null && focusRow(rowKey, if (locate != null) -1 else pageState.focusControl)
                if (located) {
                    if (locate != null) { pageState.locateKey = null; viewState.focusKey = null }
                    else if (viewState.focusKey == rowKey) viewState.focusKey = null
                } else {
                    val focus = pageState.focusTarget
                    if (focus?.startsWith("row:") == true) focusRow(focus.removePrefix("row:"), pageState.focusControl)
                    else focusViews[focus]?.let {
                        it.isFocusableInTouchMode = true; it.requestFocus()
                        if (it === searchInput) searchInput?.let { search ->
                            val length = search.text.length
                            search.setSelection(pageState.selectionStart.coerceIn(0, length), pageState.selectionEnd.coerceIn(0, length))
                        }
                    }
                }
                scrollView?.scrollTo(0, savedScroll)
                if (located) rowViews[rowKey]?.view?.let {
                    it.requestRectangleOnScreen(Rect(0, 0, it.width, it.height), true)
                }
                pageState.scrollY = scrollView?.scrollY ?: savedScroll
                restoringPresentation = false; presentationReady = true
                playMotion()
            }
        }
        presentationLayout = layout
        box.viewTreeObserver.addOnGlobalLayoutListener(layout)
        box.requestLayout()
    }

    private fun open(builder: AlertDialog.Builder): AlertDialog {
        dialog?.dismiss()
        return track(ui.dialog(builder))
    }

    private fun track(next: AlertDialog): AlertDialog = next.also {
        dialog = next
        next.setOnDismissListener { if (dialog === next) dialog = null }
    }

    private fun parse(data: JSONObject?): Snapshot? {
        if (data == null || data.opt("scope") != scope || !data.has("serverId") ||
            (if (server == null) !data.isNull("serverId") else data.opt("serverId") != server.id)) return null
        val revision = integer(data.opt("revision")) ?: return null
        return Snapshot(data, data.optJSONObject("settings") ?: return null, revision)
    }

    fun show() {
        rememberPresentation()
        stopMotion(); observedSavedSequence = viewState.savedSequence
        removePresentationLayout()
        restoringPresentation = true; presentationReady = false; contentReady = false
        scrollView = box.parent as? ScrollView
        scrollView?.setOnScrollChangeListener(View.OnScrollChangeListener { _, _, y, _, _ ->
            if (current() && presentationReady && !restoringPresentation) pageState.scrollY = y
        })
        snapshot = null; searchInput = null; refreshDirectory = null; focusViews.clear(); resetArea = null; trackingStatus = null; syncRestrictions = null
        controls.clear(); rowViews.clear(); viewState.listener = receiveResult
        box.removeAllViews()
        if (!current()) {
            box.addView(ui.note(t("此设置范围已不可用。请返回连接列表。", "These settings are unavailable. Return to Connections."), true))
            return
        }
        if (categoryKey != null && group == null) {
            box.addView(ui.note(t("此分类不可用，请返回设置目录。", "This category is unavailable. Return to settings."), true))
            return
        }
        box.addView(ui.heading(group?.let { t(it.zh, it.en) } ?: server?.name ?: t("设置", "Settings")))
        if (server == null && group == null) {
            box.addView(ui.text(t("未单独设置的服务器会使用这些默认值。", "Servers without their own overrides use these defaults."), 14, muted = true))
        } else {
            box.addView(ui.tag(if (server != null && group == null) t("仅此服务器", "This server only") else target), -2, -2)
            if (server != null) box.addView(ui.text(server.url + "\n" + LoginStatus.label(server.loginState,server.user,chinese),14,muted=true))
        }
        if (server != null && group == null) ui.transportWarning(server)?.let { warning ->
            ui.gap(box, 8)
            box.addView(warning)
        }
        if (server != null && group == null) {
            ui.gap(box, 10)
            a.auth.accountPanel(box, server, ::current, loginLink = true)
        }
        ui.gap(box, 10)
        statusArea = ui.column().apply { accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE }.also(box::addView)
        val content = ui.column().also(box::addView)
        content.addView(ui.note(t("正在读取设置…", "Loading settings…")))
        updateStatus()
        a.core.request(cmd("policy.get", "scope" to scope, "serverId" to server?.id)) { reply ->
            if (!current()) return@request
            val read = if (reply.optBoolean("ok")) parse(reply.optJSONObject("data")) else null
            val kept = parse(viewState.latest)
            val model = if (kept != null && (read == null || kept.revision > read.revision)) kept else read
            if (read == null && kept != null) viewState.status = "unavailable"
            snapshot = model
            if (model != null) viewState.latest = model.data
            content.removeAllViews()
            if (model == null) {
                content.addView(ui.note(t("无法读取此范围的设置。请重试。", "Could not read settings for this scope. Try again."), true))
                content.addView(ui.button(t("重试", "Retry")) { if (current()) show() })
            }
            if (group == null) directory(content, model) else details(content, group, model)
            contentReady = true
            pendingNavigationMotion = navigationRequested && read != null
            navigationRequested = false
            controls.forEach { it.isEnabled = !saving }
            updateStatus()
            restorePresentation()
        }
    }

    private fun permitted(o: JSONObject) = (!o.has("editable") || o.opt("editable") == true) &&
        (!o.has("readOnly") || o.opt("readOnly") == false)

    private fun editable(model: Snapshot, row: JSONObject): Boolean {
        if (!permitted(model.data) || !permitted(row) || !row.has("override") || row.isNull("parentValue")) return false
        if (row.has("supported") && row.opt("supported") != true) return false
        if (row.optString("scope") !in setOf("globalOnly", "both") ||
            (server != null && (row.optString("scope") != "both" || row.optBoolean("globalOnly")))) return false
        val source = row.optString("source")
        if (source !in setOf("builtin", "global", "server") || (server == null && source == "server") ||
            (source == scope) != !row.isNull("override")) return false
        val value = row.opt("value")
        return when (row.optString("type")) {
            "boolean" -> value is Boolean && row.opt("parentValue") is Boolean
            "choice" -> value is String && choices(row).let { value in it && row.opt("parentValue") in it }
            "integer" -> integer(value)?.let { it in (bounds(row) ?: return false) } == true && integer(row.opt("parentValue")) != null
            else -> false
        }
    }

    private fun choices(row: JSONObject) = strings(row.optJSONArray("choices")).distinct()

    private fun bounds(row: JSONObject): LongRange? {
        val min = integer(row.opt("min")) ?: return null
        val max = integer(row.opt("max")) ?: return null
        return (min..max).takeUnless { it.isEmpty() }
    }

    private fun edit(model: Snapshot, key: String, row: JSONObject) {
        rememberTarget("row:$key")
        val local = if (viewState.drafts.has(key)) { if (viewState.drafts.isNull(key)) null else viewState.drafts.opt(key) }
            else if (row.isNull("override")) null else row.opt("override")
        val parent = format(key, row.opt("parentValue"))
        val inherit = if (server == null) t("使用内置默认：$parent", "Use built-in default: $parent")
            else t("继承本机默认：$parent", "Inherit device default: $parent")
        val form = ui.column().apply { addView(ui.text(target, 14, muted = true)) }
        val builder = ui.formDialog(label(key), form).setNegativeButton(t("取消", "Cancel"), null)
        val save = t("保存", "Save")
        if (row.optString("type") != "integer") {
            val options: List<Any?> = listOf(null) + if (row.optString("type") == "boolean") listOf(true, false) else choices(row)
            val group = android.widget.RadioGroup(ui.controlContext)
            val ids = options.map { value ->
                val option = android.widget.RadioButton(ui.controlContext).apply {
                    id = View.generateViewId()
                    ui.option(this, if (value == null) inherit else format(key, value))
                }
                group.addView(option, -1, -2)
                option.id
            }
            ids.getOrNull(options.indexOf(local))?.let(group::check)
            form.addView(group)
            open(builder.setPositiveButton(save) { _, _ ->
                val selected = ids.indexOf(group.checkedRadioButtonId)
                if (selected in options.indices) change(model, key, options[selected])
            })
            return
        }
        val range = bounds(row) ?: return
        val initial = integer(local) ?: integer(row.opt("value")) ?: return
        val restore = if (server == null) t("恢复默认", "Use default") else t("恢复继承", "Inherit")
        val limits = format(key, range.first) + " – " + format(key, range.last)
        val field = ui.field(label(key), initial.toString(), InputType.TYPE_CLASS_NUMBER, 19)
        field.selectAll()
        form.addView(ui.text(inherit, 14, muted = true))
        form.addView(ui.text(t("允许范围：", "Allowed range: ") + limits, 14, muted = true))
        ui.gap(form, 8)
        form.addView(field)
        val d = open(builder
            .setNeutralButton(restore) { _, _ -> change(model, key, null) }
            .setPositiveButton(save, null))
        d.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener {
            val v = field.text.toString().trim().toLongOrNull()
            if (v == null || v !in range) field.error = t("请输入范围内的整数：", "Enter a whole number in this range: ") + limits
            else { d.dismiss(); change(model, key, v) }
        }
    }

    private fun change(model: Snapshot, key: String, value: Any?) {
        val category = group ?: return
        if (!current() || snapshot !== model || saving || key !in SettingsCatalog.keys(category, server != null, model.rows, capabilities)) return
        val row = model.rows.optJSONObject(key) ?: return
        if (!editable(model, row) || !NotificationPolicy.editable(key, model.rows)) return
        if (value != null && !when (row.optString("type")) {
                "boolean" -> value is Boolean
                "choice" -> value is String && value in choices(row)
                "integer" -> integer(value)?.let { it in (bounds(row) ?: return) } == true
                else -> false
            }) return
        val old = if (row.isNull("override")) null else row.opt("override")
        if (value == old || (value is Number && old is Number && integer(value) == integer(old))) return
        write(model, JSONObject().put(key, value ?: JSONObject.NULL))
    }

    private fun resetKeys(model: Snapshot): List<String>? {
        if (!permitted(model.data)) return null
        return SettingsCatalog.resetKeys(server != null, model.rows, model.data.optJSONArray("resetKeys"), capabilities) { row ->
            editable(model, row) && model.rows.keys().asSequence().firstOrNull { model.rows.opt(it) === row }
                ?.let { NotificationPolicy.editable(it, model.rows) } == true
        }
    }

    private fun resetControl(p: LinearLayout, model: Snapshot) {
        val panel = ui.column().also(p::addView); resetArea = panel; renderResetControl(panel, model)
    }

    private fun renderResetControl(p: LinearLayout, model: Snapshot) {
        val keys = resetKeys(model)
        p.addView(ui.section(t("恢复默认值", "Restore defaults")))
        val card = ui.panel().also(p::addView)
        if (keys.isNullOrEmpty()) {
            card.addView(ui.text(if (keys == null) t("无法验证此范围的覆盖，不能重置。", "Cannot verify this scope’s overrides; reset is unavailable.")
                else t("此范围没有可重置的可见覆盖。", "No visible overrides can be reset in this scope."), 14, false, true))
        }
        card.addView(ui.destructive(t("重置可见设置的覆盖", "Reset visible overrides")) {
            if (current() && !saving && snapshot === model && !keys.isNullOrEmpty()) {
                val summary = if (server != null) t("仅重置“${server.name}”的以下设置，恢复继承本机值。", "Reset only these settings for ${server.name} and inherit device defaults.")
                    else t("仅重置以下本机设置，恢复内置默认值。继承这些值的服务器也会随之更改。", "Restore only these device settings to built-in defaults. Servers inheriting them will also change.")
                confirm(t("恢复继承？", "Restore inherited values?"), summary + "\n\n" + keys.joinToString(t("、", ", "), transform = ::label) +
                    "\n\n" + t("不执行清理，保留登录、网站数据和收件箱。隐藏、未知与只读覆盖保持不变；缓存仍按恢复后的配额和保留策略正常管理。",
                        "No cleanup is requested. Sign-in, site data and inbox items are kept. Hidden, unknown and read-only overrides are preserved; restored cache quotas and retention still apply."), t("重置", "Reset")) {
                    if (snapshot === model && resetKeys(model) == keys) write(model, JSONObject().apply { keys.forEach { put(it, JSONObject.NULL) } })
                }
            }
        }.apply { isEnabled = !keys.isNullOrEmpty() })
    }

    private fun validPatch(model: Snapshot, patch: JSONObject): Boolean {
        val keys = patch.keys().asSequence().toList()
        val visible = SettingsGroup.values().flatMap { SettingsCatalog.keys(it, server != null, model.rows, capabilities) }.toSet()
        return keys.isNotEmpty() && keys.all { key ->
            val row = model.rows.optJSONObject(key) ?: return@all false
            if (key !in visible || !editable(model, row) || !NotificationPolicy.editable(key, model.rows)) return@all false
            if (patch.isNull(key)) true else when (row.optString("type")) {
                "boolean" -> patch.opt(key) is Boolean
                "choice" -> patch.opt(key) is String && patch.opt(key) in choices(row)
                "integer" -> integer(patch.opt(key))?.let { it in (bounds(row) ?: return@all false) } == true
                else -> false
            }
        }
    }

    private fun write(model: Snapshot, patch: JSONObject, quickConsent: Boolean = false) {
        if (!current() || snapshot !== model || saving || !validPatch(model, patch)) return
        val consent = NotificationPolicy.consentKeys(model.rows, patch)
        if (consent.isNotEmpty() && !quickConsent) {
            if (server == null) return // Quick decisions are never offered as a device default.
            viewState.focusKey = consent.singleOrNull()
            confirm(t("允许在通知中直接同意？", "Allow direct notification decisions?"), target + "\n\n" +
                consent.joinToString(t("、", ", "), transform = ::label) + "\n\n" + t(
                    "启用后，系统通知会显示最小摘要。点击“同意变更”“同意计划”或“按草稿执行”会直接提交决定，不再弹窗确认。仅在设备解锁且账号、权限与所见版本仍有效时处理；失败或结果不确定不会自动重试。",
                    "System notifications will show a minimal summary. Confirm changes, Approve plan or Execute draft submits the decision directly, without another confirmation. The device must be unlocked and the account, permission and shown version must still match. Failed or uncertain requests are never retried."),
                t("允许直接同意", "Allow direct decisions")) { write(model, patch, quickConsent = true) }
            val confirmation = dialog
            confirmation?.setOnDismissListener {
                if (dialog === confirmation) dialog = null
                if (current() && !saving) acceptState() // A cancelled consent must restore the displayed selection.
            }
            return
        }
        stopMotion()
        val core = a.core; val pass = a.policyGeneration; val expected = model.revision
        val attempted = JSONObject(patch.toString())
        attempted.keys().forEach { key -> viewState.drafts.put(key, attempted.opt(key)) }
        viewState.latest = model.data; viewState.focusKey = attempted.keys().asSequence().singleOrNull()
        saving = true; viewState.status = "saving"; controls.forEach { it.isEnabled = false }; updateStatus()
        fun finish(next: Snapshot?, status: String, confirmed: Boolean) {
            if (a.core !== core || a.policyGeneration != pass || !a.ready) { saving = false; return }
            saving = false; viewState.status = status
            if (confirmed && status == "saved") viewState.savedSequence++
            if (next != null) viewState.latest = next.data
            if (confirmed) attempted.keys().forEach { key ->
                if (viewState.drafts.opt(key) == attempted.opt(key)) viewState.drafts.remove(key)
            }
            val enablePreload = confirmed && server == null && attempted.opt("preloadWebPage") == true &&
                model.rows.optJSONObject("preloadWebPage")?.opt("value") != true && next?.rows?.optJSONObject("preloadWebPage")?.opt("value") == true
            // Host policy refresh is not conditional on this particular settings view still being attached.
            if (next != null) {
                if (attempted.keys().asSequence().any { it == "systemNotifications" || it in NotificationPolicy.controls })
                    a.notificationPolicyChanged(server, next.rows)
                a.policyChanged(enablePreload, pass)
            }
            if (confirmed && current() && server == null && attempted.opt("systemNotifications") == true &&
                !NotificationPolicy.enabled(model.rows, "systemNotifications")) a.notifications.requestPermission(a)
            viewState.listener?.invoke()
        }
        core.request(cmd("policy.set", "scope" to scope, "serverId" to server?.id, "expectedRevision" to expected, "patch" to attempted)) { reply ->
            if (a.core !== core || a.policyGeneration != pass || !a.ready) { saving = false; return@request }
            val saved = if (reply.optBoolean("ok")) parse(reply.optJSONObject("data")) else null
            if (saved != null && saved.revision > expected && SettingsCatalog.patchMatches(saved.rows, attempted)) {
                finish(saved, "saved", true)
            } else {
                val conflict = reply.optString("error") == "revisionConflict"
                core.request(cmd("policy.get", "scope" to scope, "serverId" to server?.id)) { read ->
                    if (a.core !== core || a.policyGeneration != pass || !a.ready) { saving = false; return@request }
                    val latest = if (read.optBoolean("ok")) parse(read.optJSONObject("data")) else null
                    if (latest == null || latest.revision < expected) finish(null, "unavailable", false)
                    else {
                        val found = latest.revision > expected && SettingsCatalog.patchMatches(latest.rows, attempted)
                        finish(latest, if (conflict) "conflict" else if (found) "uncertain" else "failed", !conflict && found)
                    }
                }
            }
        }
    }

    private fun updateStatus() {
        val parent = statusArea ?: return
        parent.removeAllViews()
        val status = when (viewState.status) {
            "saving" -> t("正在保存设置…", "Saving settings…")
            "saved" -> t("设置已确认保存。", "Settings saved and confirmed.")
            "conflict" -> t("设置已在别处更改，已重新读取；请核对后再应用草稿。", "Settings changed elsewhere. Values were reloaded; review them before applying the draft.")
            "failed" -> t("修改未保存，当前值已核对；草稿保留。", "The change was not saved. Current values were checked; the draft is kept.")
            "uncertain" -> t("当前值包含所选修改，但应用结果未确认；没有重试。", "Current values contain the chosen change, but application was not confirmed. No retry was made.")
            "unavailable" -> t("无法确认结果，显示上次读取值；草稿保留，请重新读取。", "Results could not be confirmed. Last-read values and the draft are kept; reload to review.")
            "already" -> t("草稿已与当前值一致，没有重复写入。", "The draft already matches the current value; no duplicate write was made.")
            else -> ""
        }
        if (status.isNotEmpty()) {
            parent.addView(ui.note(status, viewState.status in setOf("failed", "conflict", "unavailable")))
            ui.gap(parent, 8)
        }
        if (viewState.drafts.length() > 0 && !saving) {
            parent.addView(ui.text(t("未保存的修改：", "Unsaved changes: ") + viewState.drafts.keys().asSequence().joinToString(t("；", "; ")) {
                label(it) + " · " + format(it, viewState.drafts.opt(it))
            }, 14, false, true))
            val model = snapshot
            parent.addView(ui.button(t("应用草稿", "Apply draft")) {
                val actual = snapshot ?: return@button
                if (!current() || saving || !validPatch(actual, viewState.drafts)) return@button
                if (SettingsCatalog.patchMatches(actual.rows, viewState.drafts)) {
                    viewState.drafts = JSONObject(); viewState.status = "already"; updateStatus()
                } else write(actual, JSONObject(viewState.drafts.toString()))
            }.apply { isEnabled = model != null && validPatch(model, viewState.drafts) })
            parent.addView(ui.button(t("丢弃草稿", "Discard draft")) { if (current() && !saving) { viewState.drafts = JSONObject(); viewState.status = ""; acceptState() } })
            parent.addView(ui.button(t("重新读取", "Reload settings")) { if (current() && !saving) show() })
        }
    }

    private fun updateTracking(model: Snapshot) {
        syncRestrictions?.let { status ->
            val reasons = reasons(model.data.optJSONArray("blockedReasons"))
            status.visibility = if (reasons.isEmpty()) View.GONE else View.VISIBLE
            if (reasons.isNotEmpty()) {
                ui.styleNote(status, warning = model.rows.optJSONObject("background")?.opt("value") == true)
                status.text = t("当前后台同步限制：", "Background sync restrictions: ") + reasons.joinToString(t("；", "; "))
            }
        }
        val note = trackingStatus ?: return
        val budgets = SettingsCatalog.trackingLimits(model.rows)
        note.text = budgets?.let { (hot, total) -> t("当前有效预算：正文 $hot 个，总量 $total 个。", "Current effective budgets: $hot message sessions, $total total sessions.") }.orEmpty()
        note.visibility = if (budgets == null) android.view.View.GONE else android.view.View.VISIBLE
    }

    private fun acceptState() {
        if (!current()) return
        val freshSaved = viewState.savedSequence != observedSavedSequence
        observedSavedSequence = viewState.savedSequence
        if (freshSaved && viewState.status == "saved") pendingSavedMotion = true
        else if (viewState.status != "saved") stopMotion()
        rememberPresentation()
        restoringPresentation = true
        val previous = snapshot; val next = parse(viewState.latest)
        if (next != null && (previous == null || next.revision >= previous.revision)) snapshot = next
        if (!saving) {
            val actual = snapshot
            if (actual != null) {
                val shown = if (syncRestrictions != null) reasons(actual.data.optJSONArray("blockedReasons")).toSet() else emptySet()
                val visible = group?.let { SettingsCatalog.keys(it, server != null, actual.rows, capabilities) }.orEmpty()
                val dependencies = previous != null && (permitted(previous.data) != permitted(actual.data) ||
                    listOf("background", "cacheMessages", "pauseAll", "privateBudgetMiB", "systemNotifications").any {
                        previous.rows.optJSONObject(it)?.opt("value") != actual.rows.optJSONObject(it)?.opt("value")
                    })
                for ((key, old) in rowViews.toMap()) {
                    val row = actual.rows.optJSONObject(key)
                    if (row == null || key !in visible) {
                        controls.removeAll(old.controls.toSet()); old.parent.removeView(old.view); rowViews.remove(key); continue
                    }
                    if (dependencies || key == viewState.focusKey || viewState.drafts.has(key) || old.signature != row.toString()) {
                        val index = old.parent.indexOfChild(old.view); controls.removeAll(old.controls.toSet()); old.parent.removeView(old.view)
                        settingRow(old.parent, actual, key, shown, index)
                    }
                }
                resetArea?.let { it.removeAllViews(); renderResetControl(it, actual) }
                updateTracking(actual)
                refreshDirectory?.invoke()
            }
            controls.forEach { it.isEnabled = true }
        }
        updateStatus()
        restorePresentation()
    }

    private fun confirm(title: String, message: String, action: String, done: () -> Unit) {
        if (current()) open(ui.formDialog(title, ui.text(message))
            .setNegativeButton(t("取消", "Cancel"), null)
            .setPositiveButton(action) { _, _ -> if (current()) done() })
    }

    private fun reasons(raw: JSONArray?) = SettingsCatalog.blockedReasons(raw, capabilities).map { code ->
        when (code) {
            "notSelected" -> t("服务器未连接", "Server disconnected")
            "backgroundOff" -> t("后台同步已关闭", "Background sync is off")
            "ineligible" -> t("当前不满足 Android 后台运行条件", "Android background execution is currently unavailable")
            "notificationPermissionDenied" -> t("Android 未允许系统通知", "System notifications are not allowed by Android")
            "pausedAll" -> t("本机已暂停所有服务器的自动跟踪与后台同步", "Automatic tracking and background sync paused for all servers")
            "locked" -> t("设备已锁定", "Device locked")
            "offline" -> t("当前离线", "Offline")
            "metered" -> t("正在使用计量网络", "Metered network")
            "notCharging" -> t("设备未在充电", "Device not charging")
            "powerSaving" -> t("设备处于省电模式", "Power saving mode")
            "identityUnverified" -> t("身份未验证", "Identity not verified")
            "globalCeiling" -> t("受本机上限约束", "Limited by the device ceiling")
            else -> t("其他运行限制", "Other device restriction")
        }
    }.distinct()

    private fun categoryActions(p: LinearLayout, category: SettingsGroup): Boolean {
        val s = server
        when {
            s == null && category == SettingsGroup.CONNECTION -> p.addView(ui.entry(t("配置代理", "Configure proxy"),
                t("查看当前生效与已保存的方式；代理仅作用于本机，重启后生效。", "See the active and saved routes. Proxy settings are device-wide and take effect after restart.")) {
                if (current()) a.navigate("network")
            })
            s == null && category == SettingsGroup.ABOUT -> {
                val version = runCatching { a.packageManager.getPackageInfo(a.packageName, 0).versionName }.getOrNull()
                val card = ui.panel().also(p::addView)
                card.addView(ui.text("NarraFork Connector", 18, true))
                version?.takeIf { it.isNotBlank() }?.let { card.addView(ui.tag("V$it"), -2, -2) }
                card.addView(ui.text(if (BrowserEdition.bundled) t("内置浏览器引擎", "Bundled browser engine")
                    else t("系统浏览器引擎", "System browser engine"), 14, muted = true))
                val engine = if (BrowserEdition.bundled) t("内置引擎与许可", "Bundled engine and licenses")
                    else t("系统 WebView", "System WebView")
                val details = if (BrowserEdition.bundled) t("引擎来源、更新说明与开源许可", "Engine source, updates and open-source licenses")
                    else t("网页文件、下载与系统支持", "Site files, downloads and platform support")
                ui.gap(p, 8)
                p.addView(ui.listPanel().apply {
                    addView(ui.entry(engine, details) { if (current()) BrowserEdition.showInfo(a) })
                })
            }
            s == null && category == SettingsGroup.NOTIFICATIONS -> {
                val allowed = a.notifications.permissionGranted()
                p.addView(ui.note(a.notificationState()))
                p.addView(ui.entry(t("系统通知权限", "System notification permission"),
                    t("本机提醒与后台同步、网页渲染各自独立。", "Device alerts, background synchronization and web rendering are independent.") + "\n" +
                        if (allowed) t("Android 已允许通知", "Android notifications are allowed")
                        else t("Android 未允许通知", "Android notifications are not allowed")) {
                    if (current()) notificationPermission()
                })
            }
            s != null && category == SettingsGroup.NOTIFICATIONS -> {
                p.addView(ui.note(a.notificationState(s)))
                p.addView(ui.entry(t("本机系统通知与权限", "Device notifications and permission"),
                    t("总开关优先于此服务器的设置；其他设备不受影响。", "The device switch takes precedence. Other devices are unaffected.")) {
                    if (current()) a.navigate("settingsCategory", null, SettingsGroup.NOTIFICATIONS.key)
                })
            }
            s != null && category == SettingsGroup.STORAGE -> {
                p.addView(ui.entry(t("查看缓存与清理", "Inspect and clear cache"),
                    t("查看公共资源用量或清除此服务器的缓存", "View public asset usage or clear this server’s cache")) {
                    if (current()) storage(s)
                })
                p.addView(ui.entry(t("忘记保存的账号与密码", "Forget saved username and password"),
                    t("仅删除此服务器加密保存的用户名、密码和旧版密码记录，不退出现有会话。", "Delete this server's encrypted username/password and legacy password record without signing out of the current session.")) {
                    confirm(t("忘记保存的账号与密码？", "Forget saved credentials?"), target + "\n" + s.url,
                        t("忘记凭证", "Forget credentials")) {
                        a.auth.forgetCredentials(s) { deleted, metadataUpdated ->
                            if (current()) when {
                                !deleted -> a.notice("未能清除保存的凭证。", "Could not remove saved credentials.")
                                !metadataUpdated -> a.notice("凭证已删除，但账号状态暂未更新；不会保留可重放的密码。", "Credentials were deleted, but account metadata could not be updated. No replayable password remains.")
                                else -> a.notice("已忘记保存的用户名和密码。", "Saved username and password removed.")
                            }
                        }
                    }
                })
            }
            else -> return false
        }
        return true
    }

    private fun notificationPermission() {
        fun systemSettings() {
            if (!current()) return
            try {
                a.startActivity(Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).putExtra(Settings.EXTRA_APP_PACKAGE, a.packageName))
            } catch (_: ActivityNotFoundException) {
                a.notice("请在 Android 系统设置中打开应用通知。", "Open app notifications in Android settings.")
            }
        }
        if (Build.VERSION.SDK_INT >= 33 && a.checkSelfPermission(android.Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
val message=t("允许 Android 显示已开启的收件箱提醒。权限本身不会开启提醒分类、后台同步或网页渲染；通知内直接同意需另行授权。拒绝后仍可查看应用内收件箱。", "Allow enabled inbox alerts. Permission alone does not enable categories, background sync or web rendering; direct decisions require separate consent. The in-app inbox remains available if declined.")
open(ui.formDialog(t("系统通知权限", "System notification permission"),ui.text(message))
                .setPositiveButton(t("请求权限", "Request permission")) { _, _ -> if (current()) a.notifications.requestPermission(a) }
                .setNeutralButton(t("系统设置", "System settings")) { _, _ -> systemSettings() }
                .setNegativeButton(t("取消", "Cancel"), null))
        } else systemSettings()
    }

    private fun serverAction(s: Server, op: String, done: (JSONObject) -> Unit) {
        if (!current() || s != server) return
        a.core.request(cmd(op, "serverId" to s.id)) { result ->
            if (!current()) return@request
            if (result.optBoolean("ok")) done(result) else a.error(result)
        }
    }

    private fun storage(s: Server) {
        serverAction(s, "assets.usage") { result ->
            val usage = result.optJSONObject("data")
            val bytes = integer(usage?.opt("bytes"))
            val count = integer(usage?.opt("items"))
            if (bytes == null || count == null || usage?.opt("serverId") != s.id) {
                a.notice("无法读取缓存用量。请重试。", "Could not read cache usage. Try again.")
                return@serverAction
            }
            val summary = Formatter.formatShortFileSize(a, bytes)
            val menu = linkedMapOf<String, () -> Unit>()
            menu[t("清除公共资源", "Clear public resources")] = {
                confirm(s.name, t("只清本实例公共引用，不清登录或其他服务器数据。", "Clear only this server’s public references, keeping sign-in and other servers."), t("清除", "Clear")) {
                    serverAction(s, "assets.clear") { storage(s) }
                }
            }
            menu[t("清除私有消息", "Clear private history")] = {
                confirm(s.name, t("只清除此服务器的私有消息，不退出账号或清除原页存储。", "Clear private messages for this server, keeping the account and original site storage."), t("清除", "Clear")) {
                    serverAction(s, "reader.clear") { storage(s) }
                }
            }
            val content = ui.column().apply {
                addView(ui.text(t("公共资源：$count 项，$summary", "Public assets: $count items, $summary")))
                addView(ui.text(t("原页提供网络响应", "Responses come from the original site"), 14, muted = true))
                ui.gap(this, 8)
                menu.forEach { (label, action) -> addView(ui.destructive(label) { if (current()) action() }) }
            }
            open(ui.formDialog(s.name, content).setNegativeButton(t("取消", "Cancel"), null))
        }
    }

    private fun addSearch(p: LinearLayout, label: String, search: EditText) {
        if (p.childCount > 0) ui.gap(p, 10)
        search.hint = t("搜索", "Search")
        ui.searchField(p, label, search)
    }

    private fun chooseScope() {
        if (!current() || saving) return
        val choices = ui.listPanel()
        fun switchTo(destination: Server?) {
            if (!current() || saving || (destination != null && a.servers[destination.id] != destination)) return
            if (viewState.drafts.length() == 0) a.navigate("settings", destination?.id)
            else confirm(t("切换设置范围？", "Switch settings scope?"),
                t("切换后将丢弃此范围内未保存的草稿。", "Switching discards unsaved drafts in this scope."),
                t("丢弃并切换", "Discard and switch")) {
                if (!saving && (destination == null || a.servers[destination.id] == destination)) a.navigate("settings", destination?.id)
            }
        }
        if (server != null) choices.addView(ui.entry(t("本机默认值", "Device defaults"),
            t("切换范围不会修改服务器的自定义设置。", "Switching does not modify any server overrides.")) { switchTo(null) })
        a.servers.values.filter { it.cleanup == null && it.id != server?.id }.forEach { candidate ->
            choices.addView(ui.entry(candidate.name, candidate.url) { switchTo(candidate) })
        }
        if (choices.childCount > 0) open(ui.formDialog(t("切换设置范围", "Switch settings scope"), choices)
            .setNegativeButton(t("取消", "Cancel"), null))
    }

    private fun directory(p: LinearLayout, model: Snapshot?) {
        if (server != null || a.servers.values.any { it.cleanup == null }) {
            val scopes = ui.listPanel().also(p::addView)
            scopes.addView(ui.entry(t("切换设置范围", "Switch settings scope"), target, ::chooseScope).also(controls::add))
        }
        val searchLabel = t("搜索当前范围的设置、分类与高级项", "Search settings, categories and advanced options in this scope")
        val search = ui.field("", max = Int.MAX_VALUE).apply {
            contentDescription = searchLabel
            imeOptions = android.view.inputmethod.EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            isSaveEnabled = false
        }
        searchInput = search
        addSearch(p, searchLabel, search)
        val modified = if (model == null) null else android.widget.CheckBox(ui.controlContext).apply {
            ui.option(this, t("仅显示已自定义项", "Show modified settings only"))
            isChecked = pageState.modifiedOnly
        }.also(p::addView)
        val list = ui.column().also(p::addView)
        fun filter(value: String) {
            if (!current()) return
            list.removeAllViews(); focusViews.clear(); trackFocus(search, "search")
            modified?.let { trackFocus(it, "modifiedOnly") }
            pageState.query = value
            val rows = snapshot?.rows ?: model?.rows ?: JSONObject()
            val onlyModified = modified?.isChecked == true
            val groups = SettingsCatalog.groups(server != null, rows, capabilities)
            val visible = if (onlyModified) emptyList() else groups.filter { SettingsCatalog.matches(it, value, server != null, rows, capabilities) }
            val matches = if (value.isBlank() && !onlyModified) emptyList() else SettingsCatalog.searchRows(value, server != null, rows, capabilities)
            val hits = if (onlyModified) SettingsCatalog.modifiedRows(matches, rows) else matches
            if (hits.isNotEmpty()) {
                list.addView(ui.section(t("定位设置项（不会修改）", "Locate settings without changing them") + " · ${hits.size}"))
                val results = ui.listPanel().also(list::addView)
                for (hit in hits) {
                    val focus = "result:${hit.key}"
                    val row = rows.optJSONObject(hit.key) ?: continue
                    val result = listOf(t(hit.group.zh, hit.group.en),
                        if (hit.advanced) t("高级设置", "Advanced setting") else t("常用设置", "Common setting"),
                        format(hit.key, row.opt("value")))
                    val entry = ui.entry(label(hit.key), result.joinToString(" · ")) {
                        if (!current() || (modified?.isChecked == true) != onlyModified) return@entry
                        val actual = snapshot ?: return@entry
                        if (hit !in SettingsCatalog.searchRows(pageState.query, server != null, actual.rows, capabilities)) return@entry
                        if (onlyModified && actual.rows.optJSONObject(hit.key)?.isNull("override") != false) return@entry
                        rememberTarget(focus); viewState.locate(hit)
                        a.openSettingsCategory(hit.group.key)
                    }
                    trackFocus(entry, focus); results.addView(entry)
                }
            }
            if (visible.isNotEmpty()) {
                list.addView(ui.section(t("设置分类", "Categories")))
                val categories = ui.listPanel().also(list::addView)
                for (category in visible) {
                    val focus = "category:${category.key}"
                    val entry = ui.categoryEntry(category, t(category.hintZh, category.hintEn)) {
                        if (!current() || category !in SettingsCatalog.groups(server != null, snapshot?.rows ?: JSONObject(), capabilities)) return@categoryEntry
                        rememberTarget(focus); a.openSettingsCategory(category.key)
                    }
                    trackFocus(entry, focus); categories.addView(entry)
                }
            }
            if (visible.isEmpty() && hits.isEmpty()) {
                ui.gap(list, 8)
                list.addView(ui.note(if (onlyModified) t("没有匹配的已自定义设置。", "No modified settings match.")
                    else t("当前范围没有匹配的可用设置。", "No available settings match in this scope.")))
            }
        }
        modified?.setOnCheckedChangeListener { _, enabled ->
            if (!current()) return@setOnCheckedChangeListener
            stopMotion(); rememberTarget("modifiedOnly")
            pageState.modifiedOnly = enabled
            filter(search.text.toString())
        }
        search.setText(pageState.query); filter(pageState.query)
        search.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {
                if (!current()) return
                removePresentationLayout(); restoringPresentation = false; presentationReady = contentReady
                viewState.focusKey = null; pageState.locateKey = null
                pageState.focusTarget = "search"; pageState.focusControl = -1
                stopMotion(); filter(s?.toString().orEmpty())
            }
            override fun afterTextChanged(s: Editable?) = Unit
        })
        refreshDirectory = { filter(search.text.toString()) }
        if (model != null) resetControl(p, model)
    }

    private fun legacyStreaming(p: LinearLayout, s: Server) {
        if (!s.selected || s.user == null) return
        val control = ui.column().also(p::addView)
        fun load() {
            a.core.request(cmd("service.status", "serverId" to s.id)) { reply ->
                if (!current()) return@request
                control.removeAllViews()
                val status = reply.optJSONObject("data").takeIf { reply.optBoolean("ok") }
                if (status?.opt("verified") != true || wireInteger(status.opt("authEpoch")) != s.epoch) return@request
                val enabled = status.opt("legacySocketConsent") as? Boolean ?: return@request
                fun setConsent(allow: Boolean) {
                    if (!current() || !a.canRequestWeb) return
                    a.core.nativeRequest(cmd("service.streaming", "serverId" to s.id, "authEpoch" to s.epoch, "allow" to allow)) { result ->
                        if (!current()) return@nativeRequest
                        if (!result.optBoolean("ok") || result.optJSONObject("data")?.opt("allowed") != allow)
                            a.notice("未更新旧版实时连接许可。", "Legacy live connection consent was not updated.")
                        load()
                    }
                }
                control.addView(ui.section(t("旧版原生实时连接", "Legacy native live connection")))
                control.addView(ui.button(if (enabled) t("撤销许可", "Revoke consent") else t("允许旧版实时连接…", "Allow legacy live connection…")) {
                    if (!current()) return@button
                    if (enabled) setConsent(false)
                    else confirm(t("允许此服务器的旧版实时连接？", "Allow a legacy live connection to this server?"), t(
                        "旧版连接会在 WebSocket URL 中携带会话凭据；服务器或代理可能将其写入日志。仅为此已验证的服务器授权，不会开启后台同步。",
                        "This legacy connection puts a session credential in the WebSocket URL. Servers or proxies may write it to logs. Consent applies only to this verified server and does not enable background sync."
                    ), t("我了解，允许", "Allow")) { setConsent(true) }
                })
            }
        }
        load()
    }

    private fun details(p: LinearLayout, category: SettingsGroup, model: Snapshot?) {
        val action = categoryActions(p, category)
        if (category == SettingsGroup.SYNC && server != null) legacyStreaming(p, server)
        if (model == null) return
        val keys = SettingsCatalog.keys(category, server != null, model.rows, capabilities)
        if (keys.isEmpty()) {
            if (!action) p.addView(ui.note(t("此范围没有可用的设置。", "No settings are available in this scope.")))
            return
        }
        if (category == SettingsGroup.WORKSPACE && "preloadWebPage" in keys) p.addView(ui.note(t(
            "连接后可预加载已有网页登录授权、尚未打开的原页，不开启通知或音效。关闭后台渲染不会关闭已打开的网页。",
            "Preload unopened pages for connected servers with website sign-in, without enabling notifications or audio. Turning off background rendering does not close open pages.",
        )))
        if (category == SettingsGroup.SYNC && "background" in keys) {
            syncRestrictions = ui.note("").apply {
                accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
            }.also(p::addView)
            updateTracking(model)
        }
        if (category == SettingsGroup.STORAGE) {
            if (action) ui.gap(p, 8)
            p.addView(ui.note(t(
                "缓存配额是限定上限，不会预分配空间；仍按当前配额和保留时间管理。",
                "Cache quotas are limits, not preallocated storage; current quotas and retention still apply.")))
        }
        // Use the translated setting name in the field. The focus target remains the exact core key.
        pageState.locateKey?.takeIf { it in keys && pageState.query == it }?.let { key ->
            pageState.query = label(key)
            pageState.selectionStart = pageState.query.length
            pageState.selectionEnd = pageState.query.length
        }
        val searchLabel = t("搜索此分类（含高级设置）", "Search this category, including advanced settings")
        val search = ui.field("", max = Int.MAX_VALUE).apply {
            contentDescription = searchLabel
            imeOptions = android.view.inputmethod.EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING
            isSaveEnabled = false
        }
        searchInput = search
        addSearch(p, searchLabel, search)
        val list = ui.column().also(p::addView)
        if (category == SettingsGroup.SYNC && "hotLimit" in keys && "activityLimit" in keys) {
            p.addView(ui.section(t("跟踪预算", "Tracking limits")))
            val budget = ui.panel().also(p::addView)
            trackingStatus = ui.text("", 14, true).also(budget::addView)
            budget.addView(ui.text(t("移动端实际运行上限：正文 6 个会话，总量 16 个；总量至少包含正文预算。策略值不是实际容量，也不是预分配。",
                "Mobile runtime ceilings: 6 message sessions and 16 total; the total includes the message budget. Policy values are not actual capacity or preallocation."), 14, muted = true))
            budget.addView(ui.text(t("自动发现与跟踪受运行条件和会话上限约束，不阻断手动阅读。",
                "Run conditions and session limits restrict automatic discovery and tracking, not manual reading."), 14, muted = true))
            updateTracking(model)
        }
        var advancedExpanded = pageState.advanced
        fun filter(query: String) {
            if (!current()) return
            controls.removeAll(rowViews.values.flatMap { it.controls }.toSet()); rowViews.clear(); pageState.query = query
            list.removeAllViews(); focusViews.clear(); trackFocus(search, "search")
            val actual = snapshot ?: model
            val currentShown = if (syncRestrictions != null) reasons(actual.data.optJSONArray("blockedReasons")).toSet() else emptySet()
            val selection = SettingsCatalog.detailSelection(category, query, advancedExpanded, server != null, actual.rows, capabilities)
            if (selection.basic.isNotEmpty()) {
                list.addView(ui.section(t("常用设置", "Common settings")))
                val basic = ui.listPanel().also(list::addView)
                selection.basic.forEach { settingRow(basic, actual, it, currentShown) }
            }
            if (selection.advanced.isNotEmpty()) {
                val searchingAdvanced = query.isNotBlank()
                val advanced = ui.button(if (selection.expanded) t("收起高级设置", "Collapse advanced settings")
                    else t("展开高级设置", "Expand advanced settings")) {
                    if (!current()) return@button
                    stopMotion(); rememberPresentation(); restoringPresentation = true; rememberTarget("advanced")
                    advancedExpanded = !selection.expanded
                    pageState.advanced = advancedExpanded
                    filter(search.text.toString()); expansionMotionTarget = list; restorePresentation()
                }.apply { isEnabled = !searchingAdvanced }
                trackFocus(advanced, "advanced")
                ui.gap(list, 6)
                list.addView(advanced)
                val extra = ui.listPanel()
                if (selection.expanded) selection.advanced.forEach { settingRow(extra, actual, it, currentShown) }
                if (extra.childCount > 0) list.addView(extra)
            }
            if (selection.basic.isEmpty() && selection.advanced.isEmpty()) {
                ui.gap(list, 8)
                list.addView(ui.note(t("没有匹配的设置。", "No matching settings.")))
            }
            controls.forEach { it.isEnabled = !saving }
        }
        search.setText(pageState.query); filter(pageState.query)
        search.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) {
                if (!current()) return
                removePresentationLayout(); restoringPresentation = false; presentationReady = contentReady
                viewState.focusKey = null; pageState.locateKey = null
                pageState.focusTarget = "search"; pageState.focusControl = -1
                stopMotion(); filter(s?.toString().orEmpty())
            }
            override fun afterTextChanged(s: Editable?) = Unit
        })
    }

    private fun rowSnapshot(holder: LinearLayout, key: String): Snapshot? {
        if (!current() || saving || rowViews[key]?.view !== holder) return null
        val actual = snapshot ?: return null
        return actual.takeIf { it.rows.has(key) }
    }

    // The platform spinner and its drop-down both force a single line; the latter also fixes the row height.
    private fun choiceAdapter(captions: List<String>) = object : ArrayAdapter<String>(
        ui.controlContext, android.R.layout.simple_spinner_item, captions,
    ) {
        init { setDropDownViewResource(android.R.layout.simple_spinner_dropdown_item) }

        private fun wrap(view: View): View = (view as android.widget.TextView).apply {
            ui.wrapLabel(this)
            layoutParams?.height = ViewGroup.LayoutParams.WRAP_CONTENT
            minimumHeight = ui.dp(48)
            setTextSize(15f)
            setTextColor(ui.ink)
            setPaddingRelative(paddingStart, ui.dp(6), paddingEnd, ui.dp(6))
        }

        override fun getView(position: Int, convertView: View?, parent: ViewGroup) =
            wrap(super.getView(position, convertView, parent))

        override fun getDropDownView(position: Int, convertView: View?, parent: ViewGroup) =
            wrap(super.getDropDownView(position, convertView, parent))
    }

    private fun instantRow(p: LinearLayout, model: Snapshot, key: String, row: JSONObject, summary: String): Boolean {
        val type = row.optString("type")
        if (type != "boolean" && type != "choice") return false
        val local = if (row.isNull("override")) null else row.opt("override")
        val group = ui.column().apply { setPadding(ui.dp(12), ui.dp(8), ui.dp(12), ui.dp(8)) }
        if (type == "boolean" && server == null) {
            val currentValue = row.getBoolean("value")
            val toggle = Switch(ui.controlContext).apply {
                ui.option(this, label(key))
                contentDescription = label(key)
                isChecked = currentValue
                setOnCheckedChangeListener { _, enabled ->
                    val actual = rowSnapshot(p, key) ?: return@setOnCheckedChangeListener
                    if (enabled != currentValue) change(actual, key, enabled)
                }
            }
            controls.add(toggle); group.addView(toggle)
            group.addView(ui.text(summary, 14, false, true))
            if (local != null) group.addView(ui.button(t("恢复内置默认", "Restore built-in default")) {
                rowSnapshot(p, key)?.let { change(it, key, null) }
            }.also(controls::add))
        } else {
            val values: List<Any?> = listOf(null) + if (type == "boolean") listOf(true, false) else choices(row)
            val initial = values.indexOf(local)
            if (initial < 0) return false
            val parent = format(key, row.opt("parentValue"))
            val inherited = if (server == null) t("使用内置默认：$parent", "Use built-in value: $parent")
                else t("继承本机：$parent", "Inherit device value: $parent")
            val captions = values.map { if (it == null) inherited else format(key, it) }
            group.addView(ui.text(label(key), 16, true))
            val selection = Spinner(ui.controlContext).apply {
                contentDescription = label(key)
                minimumHeight = ui.dp(48)
                dropDownWidth = ViewGroup.LayoutParams.MATCH_PARENT
                adapter = choiceAdapter(captions)
                setSelection(initial, false)
            }
            selection.onItemSelectedListener = object : AdapterView.OnItemSelectedListener {
                override fun onItemSelected(parent: AdapterView<*>?, view: android.view.View?, position: Int, id: Long) {
                    val actual = rowSnapshot(p, key) ?: return
                    if (SettingsCatalog.selectionChanged(position, selection.selectedItemPosition, initial, values.size))
                        change(actual, key, values[position])
                }
                override fun onNothingSelected(parent: AdapterView<*>?) = Unit
            }
            controls.add(selection); group.addView(selection); group.addView(ui.text(summary, 14, false, true))
        }
        p.addView(group)
        return true
    }

    private fun settingRow(p: LinearLayout, model: Snapshot, key: String, shown: Set<String>, index: Int? = null) {
        val holder = ui.column(); val before = controls.size
        renderSettingRow(holder, model, key, shown)
        if (viewState.drafts.has(key) && !saving) {
            holder.addView(ui.text(t("未保存：", "Unsaved: ") + format(key, viewState.drafts.opt(key)), 14, false, true))
            if (editable(model, model.rows.getJSONObject(key)) && model.rows.getJSONObject(key).optString("type") == "integer")
                holder.addView(ui.button(t("继续编辑草稿", "Continue editing draft")) { rowSnapshot(holder, key)?.let { edit(it, key, it.rows.getJSONObject(key)) } }.also(controls::add))
        }
        if (index == null || index < 0) p.addView(holder) else p.addView(holder, index)
        val owned = controls.drop(before); rowViews[key] = RowView(p, holder, model.rows.getJSONObject(key).toString(), owned)
        holder.contentDescription = label(key)
        fun rememberFocus(view: View, control: Int) {
            view.setOnFocusChangeListener { _, focused ->
                if (focused && current() && !restoringPresentation && rowViews[key]?.view === holder) {
                    pageState.focusTarget = "row:$key"; pageState.focusControl = control
                }
            }
        }
        rememberFocus(holder, -1)
        owned.forEachIndexed { control, view -> rememberFocus(view, control) }
    }

    private fun renderSettingRow(p: LinearLayout, model: Snapshot, key: String, shown: Set<String>) {
        val row = model.rows.getJSONObject(key)
        val local = if (row.isNull("override")) null else row.opt("override")
        val value = row.opt("value")
        val source = when (row.optString("source")) {
            "server" -> t("此服务器覆盖", "Server override")
            "global" -> if (server == null) t("本机设置", "Device override") else t("继承本机默认", "Inherited from device defaults")
            "builtin" -> t("内置默认", "Built-in default")
            else -> t("来源未知", "Source unavailable")
        }
        val summary = buildString {
            append(format(key, value)); append(" · "); append(source)
            if (local != null && local != value) append("\n" + t("已设置：", "Configured: ") + format(key, local))
            val help = when (key) {
                "background" -> t(
                    "由 Android 调度补同步，可能延迟，不会常驻。系统回收应用后，需开启「启动时恢复已选服务器」并保留可恢复的原生授权。锁屏或强制停止时不运行。",
                    "Android schedules catch-up sync; it may be delayed and is not always running. After process removal, enable “Restore selected servers on startup” and keep a restorable native sign-in. Sync stops while locked or force-stopped.")
                "autoFollowActive" -> t("自动发现正在运行或等待处理的叙述者，不会自动开启后台同步。",
                    "Discover running narrators and those waiting for input. This does not enable background sync.")
                "autoFollowUnread" -> t("独立发现已完成但仍未读的会话，不会标记已读，也不改变活跃跟踪设置。",
                    "Independently discover completed, unread conversations. This neither marks them read nor changes active tracking.")
                "status", "messages", "chat", "review" -> if (model.rows.optJSONObject("background")?.opt("value") == false)
                    t("后台同步已关闭，此偏好仍会保留。", "Background sync is off. This preference is kept.") else null
                "notifyWaiting" -> t("包括问题、权限请求和需要查看的计划。", "Includes questions, permission requests and plans that need review.")
                "allowApprove" -> t("仅普通权限可在通知中快捷同意或拒绝，需解锁并逐条确认。问题、计划和大纲只可查看。",
                    "Only standard permissions can be approved or denied from a notification, after unlocking and confirming each request. Questions, plans and outlines are view-only.")
                "sound" -> t("最终声音由 Android 通知渠道和系统免打扰设置决定。",
                    "Android notification channels and Do Not Disturb determine whether a sound plays.")
                else -> null
            }
            if (help != null) append("\n$help")
            if ((key == "autoFollowActive" || key == "autoFollowUnread") && model.rows.optJSONObject("pauseAll")?.opt("value") == true)
                append("\n" + t("本机已暂停自动跟踪；此偏好保留，不阻断手动阅读。", "Automatic tracking is paused on this device. This preference is kept; manual reading is unaffected."))
            if (key in setOf("messageBudgetMiB", "retentionDays", "offlineLeaseMinutes") &&
                model.rows.optJSONObject("cacheMessages")?.opt("value") == false)
                append("\n" + t("正文缓存已关闭；限额配置保留，修改不会自动开启缓存。", "Message caching is off. Limits are kept; editing them does not enable caching."))
            if (key in NotificationPolicy.controls && !NotificationPolicy.enabled(model.rows, "systemNotifications"))
                append("\n" + t("本机系统通知已关闭。先在本机设置中开启，当前覆盖仍保留。", "Device notifications are off. Enable the device switch first; this override is kept."))
            if (key in NotificationPolicy.quickKeys)
                append("\n" + t("开启后显示最小摘要；点击通知按钮将直接提交决定，不自动重试。", "Shows a minimal summary; a notification button submits a direct decision with no automatic retry."))
            val limits = reasons(row.optJSONArray("blockedReasons")) - shown
            if (limits.isNotEmpty()) append("\n" + limits.joinToString(t("；", "; ")))
        }
        if (editable(model, row) && NotificationPolicy.editable(key, model.rows)) {
            if (instantRow(p, model, key, row, summary)) return
            p.addView(ui.entry(label(key), summary) { rowSnapshot(p, key)?.let { edit(it, key, it.rows.getJSONObject(key)) } }.also(controls::add))
        } else {
            p.setPadding(ui.dp(12), ui.dp(9), ui.dp(12), ui.dp(9))
            p.addView(ui.text(label(key), 16, true))
            p.addView(ui.text(summary + " · " + t("只读", "Read only"), 14, false, true))
        }
    }
}
