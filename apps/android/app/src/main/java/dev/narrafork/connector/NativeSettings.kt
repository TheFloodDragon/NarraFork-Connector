package dev.narrafork.connector

import android.app.AlertDialog
import android.app.TimePickerDialog
import android.content.ActivityNotFoundException
import android.content.DialogInterface
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.provider.Settings
import android.text.InputType
import android.text.Editable
import android.text.TextWatcher
import android.text.format.Formatter
import android.view.WindowManager
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import org.json.JSONArray
import org.json.JSONObject

/** A directory or one category. Navigation lives in the activity; each view owns one scoped snapshot. */
internal class NativeSettings(
    private val a: MainActivity,
    private val box: LinearLayout,
    private val server: Server?,
    private val categoryKey: String?,
    private val attached: () -> Boolean,
) {
    private val ui = a.ui
    private val generation = a.generation
    private val group = SettingsGroup.values().firstOrNull { it.key == categoryKey }
    private val scope = if (server == null) "global" else "server"
    private val chinese = ui.t("zh", "en") == "zh"
    private val target get() = server?.let { t("仅此服务器：${it.name}", "This server only: ${it.name}") }
        ?: t("本机默认值", "Device defaults")
    private var dialog: AlertDialog? = null
    private var snapshot: Snapshot? = null
    private var saving = false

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

    fun close() {
        dialog?.dismiss()
        dialog = null
        snapshot = null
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
        snapshot = null
        box.removeAllViews()
        if (!current()) {
            box.addView(ui.note(t("此设置范围已不可用。请返回连接列表。", "These settings are unavailable. Return to Connections."), true))
            return
        }
        if (categoryKey != null && group == null) {
            box.addView(ui.note(t("此分类不可用，请返回设置目录。", "This category is unavailable. Return to settings."), true))
            return
        }
        box.addView(ui.heading(group?.let { t(it.zh, it.en) } ?: server?.name ?: t("设置", "Device defaults")))
        box.addView(ui.text(when {
            server != null -> (if (group == null) t("仅此服务器", "This server only") else target) + "\n" +
                server.url + "\n" + (server.user ?: t("身份未验证", "Unverified identity"))
            group != null -> target
            else -> t("未单独设置的服务器会使用这些默认值。", "Servers without their own overrides use these defaults.")
        }, 14, false, true))
        if (server != null && group == null) ui.transportWarning(server.url)?.let(box::addView)
        ui.gap(box, 6)
        val content = ui.column().also(box::addView)
        content.addView(ui.note(t("正在读取设置…", "Loading settings…")))
        a.core.request(cmd("policy.get", "scope" to scope, "serverId" to server?.id)) { reply ->
            if (!current()) return@request
            val model = if (reply.optBoolean("ok")) parse(reply.optJSONObject("data")) else null
            snapshot = model
            content.removeAllViews()
            if (model == null) {
                content.addView(ui.note(t("无法读取此范围的设置。请重试。", "Could not read settings for this scope. Try again."), true))
                content.addView(ui.button(t("重试", "Retry")) { if (current()) show() })
            }
            if (group == null) directory(content, model) else details(content, group, model)
        }
    }

    private fun permitted(o: JSONObject) = (!o.has("editable") || o.opt("editable") == true) && !o.optBoolean("readOnly")

    private fun editable(model: Snapshot, row: JSONObject): Boolean {
        if (!permitted(model.data) || !permitted(row) || !row.has("override") || row.isNull("parentValue")) return false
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
        val local = if (row.isNull("override")) null else row.opt("override")
        val parent = format(key, row.opt("parentValue"))
        val inherit = if (server == null) t("使用内置默认：$parent", "Use built-in default: $parent")
            else t("继承本机默认：$parent", "Inherit device default: $parent")
        val title = ui.column().apply {
            setPadding(ui.dp(24), ui.dp(16), ui.dp(24), ui.dp(4))
            addView(ui.text(label(key), 20, true))
            addView(ui.text(target, 14, false, true))
        }
        val cancel = t("取消", "Cancel")
        val builder = ui.dialogBuilder().setCustomTitle(title).setNegativeButton(cancel, null)
        val save = t("保存", "Save")
        if (row.optString("type") != "integer") {
            val options: List<Any?> = listOf(null) + if (row.optString("type") == "boolean") listOf(true, false) else choices(row)
            var selected = options.indexOf(local)
            val labels = options.map { if (it == null) inherit else format(key, it) }.toTypedArray()
            open(builder.setSingleChoiceItems(labels, selected) { _, i -> selected = i }
                .setPositiveButton(save) { _, _ -> if (selected in options.indices) change(model, key, options[selected]) })
            return
        }
        val range = bounds(row) ?: return
        val initial = integer(local) ?: integer(row.opt("value")) ?: return
        val restore = if (server == null) t("恢复默认", "Use default") else t("恢复继承", "Inherit")
        if (key == "quietStart" || key == "quietEnd") {
            if (initial !in 0L..1439L || range.last > 1439L) return
            // The default API 28 clock dialog suppresses custom titles, including the scope.
            val clockTheme = android.util.TypedValue().apply {
                ui.controlContext.theme.resolveAttribute(android.R.attr.alertDialogTheme, this, true)
            }
            val clock = TimePickerDialog(ui.controlContext, clockTheme.resourceId, { _, hour, minute ->
                val v = SettingsCatalog.clockMinutes(hour, minute).toLong()
                if (v in range) change(model, key, v) else a.notice("时刻超出允许范围。", "Time is outside the allowed range.")
            }, (initial / 60).toInt(), (initial % 60).toInt(), true)
            title.addView(ui.text(inherit, 14, false, true))
            clock.setCustomTitle(title)
            // Use the platform dialog listener for typed time validation, not a hidden TimePicker API.
            clock.setButton(AlertDialog.BUTTON_POSITIVE, save, clock as DialogInterface.OnClickListener)
            clock.setButton(AlertDialog.BUTTON_NEGATIVE, cancel, null as DialogInterface.OnClickListener?)
            clock.setButton(AlertDialog.BUTTON_NEUTRAL, restore) { _, _ -> change(model, key, null) }
            dialog?.dismiss()
            clock.window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
            clock.show()
            track(clock)
            return
        }
        val limits = format(key, range.first) + " – " + format(key, range.last)
        val field = ui.field(label(key), initial.toString(), InputType.TYPE_CLASS_NUMBER, 19)
        field.selectAll()
        val form = ui.column().apply {
            setPadding(ui.dp(16), ui.dp(4), ui.dp(16), 0)
            addView(ui.text(inherit, 14, false, true))
            addView(ui.text(t("允许范围：", "Allowed range: ") + limits, 14, false, true))
            addView(field)
        }
        val d = open(builder.setView(ScrollView(ui.controlContext).apply { addView(form) })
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
        if (!current() || snapshot !== model || saving || key !in SettingsCatalog.keys(category, server != null, model.rows)) return
        val row = model.rows.optJSONObject(key) ?: return
        if (!editable(model, row)) return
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

    // A reset clears the whole scope in core. Do not offer it if that includes hidden or read-only keys.
    private fun resetKeys(model: Snapshot): List<String>? {
        val raw = model.data.optJSONArray("resetKeys") ?: return null
        val keys = strings(raw)
        val stored = model.rows.keys().asSequence().filter { model.rows.optJSONObject(it)?.isNull("override") == false }.toSet()
        if (!permitted(model.data) || raw.length() != keys.size || keys.size != keys.distinct().size || keys.toSet() != stored) return null
        val visible = SettingsGroup.values().flatMap { SettingsCatalog.keys(it, server != null, model.rows) }.toSet()
        return keys.takeIf { it.all { k -> k in visible && editable(model, model.rows.getJSONObject(k)) } }
    }

    private fun resetControl(p: LinearLayout, model: Snapshot) {
        val keys = resetKeys(model)
        ui.gap(p, 12)
        p.addView(ui.section(t("恢复默认值", "Restore defaults")))
        if (keys.isNullOrEmpty()) {
            p.addView(ui.text(if (keys == null) t("此范围不能整体重置。", "A reset is not available for this scope.")
                else t("此范围没有单独设置的值。", "No overrides in this scope."), 14, false, true))
        }
        p.addView(ui.destructive(t("重置此范围的覆盖", "Reset these overrides")) {
            if (current() && !saving && snapshot === model && !keys.isNullOrEmpty()) {
                val summary = if (server != null) t("仅清除“${server.name}”的以下设置，恢复继承本机值。", "Remove these overrides only for ${server.name} and inherit device defaults.")
                    else t("清除以下本机设置，恢复内置默认值。继承这些值的服务器也会随之更改。", "Restore these device settings to built-in defaults. Servers inheriting them will also change.")
                confirm(t("恢复继承？", "Restore inherited values?"), summary + "\n\n" + keys.joinToString(t("、", ", "), transform = ::label) +
                    "\n\n" + t("不会删除登录、网站数据、缓存或收件箱。", "Sign-in, site data, caches and inbox items are kept."), t("重置", "Reset")) {
                    if (snapshot === model && resetKeys(model) == keys) write(model, null)
                }
            }
        }.apply { isEnabled = !keys.isNullOrEmpty() })
    }

    private fun write(model: Snapshot, patch: JSONObject?) {
        if (!current() || snapshot !== model || saving) return
        saving = true
        val command = cmd(if (patch == null) "policy.reset" else "policy.set", "scope" to scope,
            "serverId" to server?.id, "expectedRevision" to model.revision, "patch" to patch)
        a.core.request(command) { reply ->
            if (!current() || snapshot !== model) return@request
            saving = false
            val next = if (reply.optBoolean("ok")) parse(reply.optJSONObject("data")) else null
            when {
                reply.optString("error") == "revisionConflict" -> a.notice("设置已在别处更改。已重新读取，请核对后再试。", "Settings changed elsewhere. Review the refreshed values and try again.")
                !reply.optBoolean("ok") -> a.error(reply)
                next == null || next.revision <= model.revision -> a.notice("未能确认保存结果，正在重新读取。", "Could not confirm the change. Reloading settings.")
                else -> {
                    a.notice("设置已保存。", "Settings saved.")
                    val enablePreload = server == null && patch?.opt("preloadWebPage") == true &&
                        model.rows.optJSONObject("preloadWebPage")?.opt("value") != true &&
                        next.rows.optJSONObject("preloadWebPage")?.opt("value") == true
                    a.policyChanged(enablePreload)
                }
            }
            a.render()
        }
    }

    private fun confirm(title: String, message: String, action: String, done: () -> Unit) {
        if (current()) open(ui.dialogBuilder().setTitle(title).setMessage(message)
            .setNegativeButton(t("取消", "Cancel"), null)
            .setPositiveButton(action) { _, _ -> if (current()) done() })
    }

    private fun reasons(raw: JSONArray?) = strings(raw).map { code ->
        when (code) {
            "notSelected" -> t("服务器未连接", "Server disconnected")
            "backgroundOff" -> t("后台同步已关闭", "Background sync is off")
            "pausedAll" -> t("本机已暂停全部后台同步", "Background sync paused for all servers")
            "locked" -> t("设备已锁定", "Device locked")
            "offline" -> t("当前离线", "Offline")
            "ineligible" -> t("系统不允许后台运行", "Background execution not allowed")
            "metered" -> t("正在使用计量网络", "Metered network")
            "notCharging" -> t("设备未在充电", "Device not charging")
            "powerSaving" -> t("设备处于省电模式", "Power saving mode")
            "identityUnverified" -> t("身份未验证", "Identity not verified")
            "globalCeiling" -> t("受本机上限约束", "Limited by the device ceiling")
            "gitLimitZero" -> t("Git 工作区上限为零", "Git workspace limit is zero")
            "accelerationOff" -> t("公共资源加速已关闭", "Public asset acceleration is off")
            "publicBudgetZero" -> t("公共资源上限为零", "Public asset limit is zero")
            "notificationPermissionDenied" -> t("系统未授权通知", "Notification permission denied")
            "quietHours" -> t("当前处于勿扰时段", "Quiet hours are active")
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
                p.addView(ui.note(if (version == null) t("NarraFork Connector", "NarraFork Connector") else
                    t("NarraFork Connector · 版本 $version", "NarraFork Connector · version $version")))
                if (BrowserEdition.bundled) p.addView(ui.entry(t("内置引擎与许可", "Bundled engine and licenses"),
                    t("引擎来源、更新说明与开源许可", "Engine source, updates and open-source licenses")) {
                    if (current()) BrowserEdition.showInfo(a)
                })
            }
            s == null && category == SettingsGroup.NOTIFICATIONS -> {
                val manager = a.getSystemService(android.app.NotificationManager::class.java)
                val allowed = manager.areNotificationsEnabled()
                p.addView(ui.entry(t("系统通知权限", "System notification permission"),
                    if (allowed) t("Android 已允许通知", "Android notifications are allowed")
                    else t("Android 未允许通知", "Android notifications are not allowed")) {
                    if (current()) notificationPermission()
                })
            }
            s != null && category == SettingsGroup.STORAGE -> p.addView(ui.entry(t("查看缓存与清理", "Inspect and clear cache"),
                t("查看公共资源用量、重建索引或清除本服缓存", "View public asset usage, rebuild the index or clear this server’s cache")) {
                if (current()) storage(s)
            })
            s != null && category == SettingsGroup.ACCOUNT -> p.addView(ui.entry(t("忘记此账号的密码", "Forget saved password"),
                t("仅移除此服务器保存的密码，不退出账号。", "Remove the saved password for this server without signing out.")) {
                confirm(t("忘记此账号的密码？", "Forget saved password?"), target + "\n" + (s.user ?: s.url), t("忘记密码", "Forget password")) {
                    a.storage.execute {
                        val ok = a.secrets.forgetPassword(s.id, s.epoch)
                        a.runOnUiThread {
                            if (current()) {
                                if (ok) a.notice("已忘记保存的密码。", "Saved password removed.")
                                else a.notice("未能清除密码。", "Could not remove the password.")
                            }
                        }
                    }
                }
            })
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
            open(ui.dialogBuilder().setTitle(t("系统通知权限", "System notification permission"))
                .setMessage(t("允许 Android 显示收件箱提醒。如果之前已拒绝，也可前往系统设置修改。", "Allow Android to show inbox alerts. You can also change a previous denial in system settings."))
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
            menu[t("重建公共索引", "Rebuild public index")] = {
                serverAction(s, "assets.rebuild") {
                    a.notice("已登记重建；新版本完整后才切换。", "Rebuild requested. The current version remains until the replacement is complete.")
                }
            }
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
            val title = ui.column().apply {
                setPadding(ui.dp(24), ui.dp(16), ui.dp(24), ui.dp(4))
                addView(ui.text(s.name, 20, true))
                addView(ui.text(t("公共资源：$count 项，$summary", "Public assets: $count items, $summary")))
                addView(ui.text(t("原页提供网络响应", "Responses come from the original site"), 14, false, true))
            }
            open(ui.dialogBuilder().setCustomTitle(title).setItems(menu.keys.toTypedArray()) { _, i -> if (current()) menu.values.elementAt(i)() }
                .setNegativeButton(t("取消", "Cancel"), null))
        }
    }

    private fun directory(p: LinearLayout, model: Snapshot?) {
        if (server != null) p.addView(ui.entry(t("本机默认值", "Device defaults"),
            t("切换到本机范围；不会修改此服务器的自定义设置。", "Switch to the device scope without changing this server’s overrides.")) {
            if (current()) a.navigate("settings")
        })
        val searchLabel = t("搜索设置分类", "Search settings categories")
        val search = EditText(ui.controlContext).apply {
            hint = searchLabel
            contentDescription = searchLabel
            inputType = InputType.TYPE_CLASS_TEXT
            setSingleLine(true)
            minHeight = ui.dp(48)
        }
        p.addView(search)
        p.addView(ui.section(t("设置分类", "Categories")))
        val list = ui.column().also(p::addView)
        val rows = model?.rows ?: JSONObject()
        val groups = SettingsCatalog.groups(server != null, rows)
        fun filter(value: String) {
            if (!current()) return
            list.removeAllViews()
            val visible = groups.filter { SettingsCatalog.matches(it, value, server != null, rows) }
            for (category in visible) list.addView(ui.entry(t(category.zh, category.en), t(category.hintZh, category.hintEn)) {
                if (current()) a.openSettingsCategory(category.key)
            })
            if (visible.isEmpty()) list.addView(ui.note(t("当前范围没有匹配的设置分类。", "No settings categories match in this scope.")))
        }
        filter("")
        search.addTextChangedListener(object : TextWatcher {
            override fun beforeTextChanged(s: CharSequence?, start: Int, count: Int, after: Int) = Unit
            override fun onTextChanged(s: CharSequence?, start: Int, before: Int, count: Int) { filter(s?.toString().orEmpty()) }
            override fun afterTextChanged(s: Editable?) = Unit
        })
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
                        "旧版连接会在 WebSocket URL 中携带会话凭据；服务器或代理可能将其写入日志。仅为此已验证的服务器授权，与网页后台任务无关。",
                        "This legacy connection puts a session credential in the WebSocket URL. Servers or proxies may write it to logs. Consent applies only to this verified server and does not enable web background tasks."
                    ), t("我了解，允许", "Allow")) { setConsent(true) }
                })
            }
        }
        load()
    }

    private fun details(p: LinearLayout, category: SettingsGroup, model: Snapshot?) {
        if (category == SettingsGroup.SYNC) {
            p.addView(ui.note(t("此设备没有消息后台运行资格。离开应用时暂停同步。",
                "Background messaging is not enabled on this device. Sync pauses outside the app.")))
            val limits = reasons(model?.data?.optJSONArray("blockedReasons"))
            if (limits.isNotEmpty()) p.addView(ui.note(t("当前限制：", "Current restrictions: ") + limits.joinToString(t("；", "; ")), true))
        }
        val action = categoryActions(p, category)
        if (category == SettingsGroup.SYNC && server != null) legacyStreaming(p, server)
        if (model == null) return
        val keys = SettingsCatalog.keys(category, server != null, model.rows)
        if (keys.isEmpty()) {
            if (!action) p.addView(ui.note(t("此范围没有可用的设置。", "No settings are available in this scope.")))
            return
        }
        if (category == SettingsGroup.WEB_LOADING) p.addView(ui.note(t(
            "连接后可预加载已有网页登录授权、尚未打开的原页，不开启通知或音效。关闭后台渲染不会关闭已打开的网页。",
            "Preload unopened pages for connected servers with website sign-in, without enabling notifications or audio. Turning off background rendering does not close open pages.",
        )))
        val shown = if (category == SettingsGroup.SYNC) reasons(model.data.optJSONArray("blockedReasons")).toSet() else emptySet()
        if (category == SettingsGroup.SYNC) {
            if ("autoFollowActive" in keys) {
                p.addView(ui.section(t("自动跟踪", "Automatic tracking")))
                p.addView(ui.note(t("仅控制自动发现，不影响打开的阅读窗格或最近人工查看。",
                    "Controls automatic discovery, not open readers or recent manual views.")))
                settingRow(p, model, "autoFollowActive", shown)
            }
            keys.filterNot { it == "autoFollowActive" }.groupBy { key ->
                when (key) {
                    "background", "pauseAll", "unmeteredOnly", "chargingOnly", "respectPowerSaving" -> t("运行条件", "Run conditions")
                    "hotLimit", "activityLimit", "gitLimit", "gitIntervalSeconds", "taskIntervalSeconds" -> t("数量与频率", "Limits and frequency")
                    else -> t("同步内容", "Content to sync")
                }
            }.forEach { (heading, rows) ->
                p.addView(ui.section(heading))
                rows.forEach { key -> settingRow(p, model, key, shown) }
            }
        } else {
            if (action) p.addView(ui.section(t("策略设置", "Policy settings")))
            keys.forEach { key -> settingRow(p, model, key, shown) }
        }
    }

    private fun settingRow(p: LinearLayout, model: Snapshot, key: String, shown: Set<String>) {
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
            val limits = reasons(row.optJSONArray("blockedReasons")) - shown
            if (limits.isNotEmpty()) append("\n" + limits.joinToString(t("；", "; ")))
        }
        if (editable(model, row)) {
            p.addView(ui.entry(label(key), summary) { if (current() && !saving && snapshot === model) edit(model, key, row) })
        } else {
            p.addView(ui.text(label(key), 16, true))
            p.addView(ui.text(summary + " · " + t("只读", "Read only"), 14, false, true))
            ui.rule(p)
        }
    }
}
