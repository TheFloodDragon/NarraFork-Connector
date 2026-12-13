package dev.narrafork.connector

import android.app.AlertDialog
import android.text.InputType
import android.view.View
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.ScrollView
import java.nio.CharBuffer

/** All passwords, challenges, tokens and data keys stay out of JSON and out of the WebView. */
internal class NativeAuth(private val a: MainActivity) {
    private val ui
        get() = a.ui

    private var ticket = 0L
    private val session = NativeSessionCheck(a.verified, a.core::request, a::scopes) { a.render() }
    private var pendingPassword: ByteArray? = null
    private var challenge: AlertDialog? = null

    fun abort() {
        ticket++
        session.cancel()
        pendingPassword?.fill(0)
        pendingPassword = null
        challenge?.dismiss()
        challenge = null
    }

    private fun current(s: Server, n: Long) =
        a.ready && n == ticket && sameBinding(s, a.servers[s.id])

    private fun take(edit: EditText): ByteArray {
        val text = edit.text
        val chars = CharArray(text.length) { text[it] }
        text.clear()
        return try {
            val b = Charsets.UTF_8.newEncoder().encode(CharBuffer.wrap(chars))
            ByteArray(b.remaining()).also {
                b.get(it)
                if (b.hasArray()) b.array().fill(0)
            }
        } finally {
            chars.fill('\u0000')
        }
    }

    fun page(box: LinearLayout, s: Server?) {
        if (s == null || !s.selected || s.cleanup != null) {
            box.addView(ui.note(a.t(
                "这台服务器当前无法验证账号。请返回清单查看连接状态。",
                "Account verification is unavailable for this server. Check its connection status in the list.",
            ), warning = true))
            box.addView(ui.button(a.t("返回服务器列表", "Back to connections")) { a.navigate("home") })
            return
        }
        box.addView(ui.heading(s.name))
        box.addView(ui.text(s.url, 14, false, true))
        ui.transportWarning(s.url)?.let(box::addView)
        if (s.id to s.epoch in a.verified)
            box.addView(ui.text(a.t("已验证：", "Verified: ") + (s.user ?: ""), 14, true))
        ui.gap(box, 12)
        val form = ui.panel()
        box.addView(form)
        val user = ui.field("", s.user ?: "", max = 128).apply { id = View.generateViewId() }
        val pass =
            ui.field(
                "",
                type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
                max = 4096,
            ).apply { id = View.generateViewId() }
        val remember =
            CheckBox(ui.controlContext).apply {
                text = a.t("在此设备记住此账号的密码", "Remember this password on this device")
                setTextColor(ui.ink)
                minimumHeight = ui.dp(48)
                isSaveEnabled = false
            }
        form.addView(ui.text(a.t("用户名", "Username"), 14, true).apply { labelFor = user.id })
        form.addView(user)
        ui.gap(form, 8)
        form.addView(ui.text(a.t("密码", "Password"), 14, true).apply { labelFor = pass.id })
        form.addView(pass)
        form.addView(remember)
        ui.gap(form, 8)
        form.addView(
            ui.primary(a.t("验证账号", "Verify account")) {
                if (!a.ready || !sameBinding(s, a.servers[s.id])) return@primary
                abort()
                val n = ticket
                val username = CoreUtf8.encode(user.text.toString())
                val typed = take(pass)
                if (username.isEmpty() || username.size > 128 || typed.size > 4096) {
                    username.fill(0)
                    typed.fill(0)
                    a.notice("请检查用户名和密码长度。", "Check the username and password length.")
                    return@primary
                }
                fun send(secret: ByteArray) {
                    if (!current(s, n)) {
                        secret.fill(0)
                        username.fill(0)
                        return
                    }
                    if (remember.isChecked) pendingPassword = secret.copyOf()
                    a.core.authenticate(s.id, s.epoch, username, secret, true) { rc ->
                        if (current(s, n)) result(s, n, rc, true)
                    }
                }
                if (typed.isNotEmpty()) send(typed)
                else
                    a.storage.execute {
                        val saved = a.secrets.loadPassword(s.id, s.epoch)
                        a.runOnUiThread {
                            if (saved == null) {
                                username.fill(0)
                                a.notice("没有已保存的密码。", "No saved password is available.")
                            } else send(saved)
                        }
                    }
            }
        )
        ui.gap(box, 12)
        box.addView(ui.note(a.t(
            "在应用内验证后，如需改用网页登录，请先退出这台服务器上的账号。",
            "After verifying in the app, sign out of this server before switching to website sign-in.",
        )))
        box.addView(
            ui.button(a.t("打开原页登录", "Sign in on original site")) {
                abort()
                a.open(s)
            }
        )
    }

    fun restore(s: Server, online: Boolean, readerReady: ((Boolean) -> Unit)?) {
        val generation = a.generation
        session.verify(s, generation, online, readerReady, {
            a.servers[s.id]?.takeIf { a.canRequestWeb && a.current == s.id && a.generation == generation }
        }) { active, done -> restoreSession(s, active, done) }
    }

    private fun restoreSession(s: Server, active: () -> Boolean, done: (Boolean) -> Unit) {
        a.storage.execute {
            val b = a.secrets.loadSession(s.id, s.epoch)
            a.runOnUiThread {
                if (!active()) { b?.fill(0); return@runOnUiThread }
                if (b == null) { done(false); return@runOnUiThread }
                a.core.restore(s.id, s.epoch, b, true) { rc ->
                    if (!active()) return@restore
                    if (rc != 0) { done(false); return@restore }
                    a.reload(renderAfter = false, failed = { done(false) }) {
                        // Installing the optional store invalidates in-flight reads. Open only afterwards.
                        if (active()) mountCache(s, active) { done(true) }
                    }
                }
            }
        }
    }

    private fun result(s: Server, n: Long, rc: Int, canMfa: Boolean) {
        when {
            rc == 0 -> authorized(s, n)
            rc == 1 && canMfa -> {
                val f =
                    ui.field(
                        a.t("验证码或备用码", "TOTP or backup code"),
                        type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
                        max = 128,
                    )
                val backup = CheckBox(ui.controlContext).apply {
                    text = a.t("使用备用码", "Use backup code")
                    setTextColor(ui.ink)
                    minimumHeight = ui.dp(48)
                    isSaveEnabled = false
                }
                val box =
                    ui.column().apply {
                        setPadding(ui.dp(22), 0, ui.dp(22), 0)
                        addView(f)
                        addView(backup)
                    }
                challenge =
                    ui.dialog(
                        ui.dialogBuilder()
                            .setTitle(a.t("多因素验证", "Multi-factor verification"))
                            .setView(ScrollView(ui.controlContext).apply { addView(box) })
                            .setNegativeButton(android.R.string.cancel) { _, _ -> abort() }
                            .setOnCancelListener { abort() }
                            .setPositiveButton(android.R.string.ok) { _, _ ->
                                val code = take(f)
                                if (!current(s, n)) code.fill(0)
                                else
                                    a.core.mfa(
                                        s.id,
                                        s.epoch,
                                        if (backup.isChecked) 2 else 1,
                                        code,
                                        true,
                                    ) { v ->
                                        if (current(s, n)) result(s, n, v, false)
                                    }
                            }
                    )
            }
            rc == 2 -> {
                abort()
                a.notice(
                    "该站点需要原页登录。请先退出当前原生登录方式，再打开原页。",
                    "This deployment requires website sign-in. Sign out of native mode before opening the site.",
                )
            }
            else -> {
                abort()
                a.tell(
                    when (rc) {
                        -7 ->
                            a.t(
                                "身份与当前绑定不符，请先退出原账号。",
                                "Identity mismatch. Sign out before changing accounts.",
                            )
                        -5 -> a.t("服务器要求稍后重试。", "The server asked you to try again later.")
                        else ->
                            a.t(
                                "未能验证身份；未自动重试。",
                                "Identity could not be verified. No automatic retry was made.",
                            )
                    }
                )
            }
        }
    }

    private fun authorized(s: Server, n: Long) {
        a.reload(renderAfter = false) {
            val bound = a.servers[s.id]
            if (!current(s, n) || bound?.user == null) {
                if (n == ticket) abort()
                return@reload
            }
            val password = pendingPassword
            pendingPassword = null
            a.verified.add(s.id to s.epoch)
            a.scopes()
            a.render()
            if (password != null)
                a.storage.execute {
                    try {
                        a.secrets.savePassword(s.id, s.epoch, password, true)
                    } finally {
                        password.fill(0)
                    }
                }
            a.core.copySession(s.id, s.epoch, true) { ret ->
                if (current(s, n) && ret != null) {
                    val copy = ret.copyOf()
                    a.storage.execute {
                        try {
                            a.secrets.saveSession(s.id, s.epoch, copy)
                        } finally {
                            copy.fill(0)
                        }
                    }
                }
            }
            mountCache(s, { current(s, n) }) {}
        }
    }

    private fun mountCache(s: Server, active: () -> Boolean, done: () -> Unit) {
        a.storage.execute {
            val key = a.secrets.cacheKey(s.id, s.epoch)
            a.runOnUiThread {
                if (!active()) { key?.fill(0); return@runOnUiThread }
                // A disabled or unavailable disk cache still permits an authorized in-memory read.
                if (key == null) done() else a.core.cacheKey(s.id, s.epoch, key, true) { done() }
            }
        }
    }
}
