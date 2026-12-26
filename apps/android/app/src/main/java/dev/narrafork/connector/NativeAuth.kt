package dev.narrafork.connector

import android.app.AlertDialog
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.text.InputType
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.Switch
import java.nio.CharBuffer

/** All passwords, challenges, tokens and data keys stay out of JSON and out of the WebView. */
internal class NativeAuth(private val a: MainActivity) {
    private val ui get() = a.ui
    private val timer = Handler(Looper.getMainLooper())
    @Volatile private var ticket = 0L
    private val session = NativeSessionCheck(a.verified, a.core::request, a::scopes) { a.render() }
    private var pendingCredentials: PendingCredentials? = null
    private var rememberUnavailable = false
    private var expiry: Runnable? = null
    private var challenge: AlertDialog? = null
    private var challengeInput: EditText? = null
    private var manualServer: Server? = null
    private val heldInputs = mutableSetOf<NativeCredentials>()
    // Only operations owned by this controller are canceled; never revoke a completed reader/feed proof.
    private val ownedAuthentications = mutableSetOf<Pair<String, Long>>()
    private class StartupVisit(val server: Server, val ticket: Long) {
        var started = false
        var admitted = false
        var readerGeneration: Long? = null
        var readerReady: ((Boolean) -> Unit)? = null
    }
    private val startups = linkedMapOf<String, StartupVisit>()

    fun abort() {
        ticket++
        session.cancel()
        heldInputs.forEach(NativeCredentials::close); heldInputs.clear()
        pendingCredentials?.close(); pendingCredentials = null
        rememberUnavailable = false
        expiry?.let(timer::removeCallbacks); expiry = null
        challengeInput?.text?.clear(); challengeInput = null
        challenge?.dismiss(); challenge = null
        manualServer = null
        startups.clear()
        val cancel = ownedAuthentications.toList(); ownedAuthentications.clear()
        cancel.forEach { (id, epoch) -> a.core.cancelAuth(id, epoch) }
    }

    fun reconcile() {
        manualServer?.let { s ->
            val now = a.servers[s.id]
            if (!sameBinding(s, now) || !sameAccountScope(s, now) || s.user != null && s.user != now?.user) {
                abort(); return
            }
        }
        startups.values.toList().filter { !sameAccountScope(it.server, a.servers[it.server.id]) ||
            it.admitted && a.servers[it.server.id]?.selected != true }.forEach { finishStartup(it, false) }
        ownedAuthentications.filter { (id, epoch) -> a.servers[id]?.let {
            it.epoch != epoch || it.cleanup != null || !it.selected && startups[id] == null
        } != false }.forEach { (id, epoch) ->
            ownedAuthentications.remove(id to epoch)
            a.core.cancelAuth(id, epoch)
        }
    }

    private fun current(s: Server, n: Long) = a.ready && n == ticket &&
        sameBinding(s, a.servers[s.id]) && sameAccountScope(s, a.servers[s.id])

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
        } finally { chars.fill('\u0000') }
    }

    private fun expire(n: Long) {
        if (expiry != null) return
        expiry = Runnable {
            if (ticket == n) {
                abort()
                if (a.ready) a.notice("登录验证已超时，待保存的凭证已清除。请重新输入。",
                    "Sign-in timed out. Pending credentials were cleared. Enter them again.")
            }
        }.also { timer.postDelayed(it, PENDING_MILLIS) }
    }

    /** Settings are read separately from list's identity proof; this never treats saved metadata as signed in. */
    fun accountPanel(box: LinearLayout, s: Server, attached: () -> Boolean, loginLink: Boolean = false) {
        val generation = a.generation
        val panel = ui.panel().also(box::addView)
        fun active() = a.ready && a.generation == generation && attached() && sameAccountScope(s, a.servers[s.id])
        panel.addView(ui.text(a.t("本机账号与启动登录", "Device account and startup sign-in"), 17, true))
        val status = ui.text(a.t("正在读取账号设置…", "Loading account settings…"), 14, muted = true).also(panel::addView)
        val vaultStatus = ui.text("", 14, muted = true).also(panel::addView)
        val automatic = Switch(ui.controlContext).apply {
            ui.option(this, a.t("启动时自动登录", "Sign in automatically at startup"))
            isEnabled = false
        }.also(panel::addView)
        panel.addView(ui.text(a.t(
            "默认开启。仅在前台解锁后，每次进程启动尝试一次；先恢复会话，再按服务器结果使用已明确保存的完整账号与密码。关闭不会删除凭证，也不改变启动恢复连接或网页预加载。",
            "On by default. Once per process start, while foreground and unlocked: restore the session, then use an explicitly saved username and password only if allowed. Turning this off keeps credentials and does not change connection restoration or page preloading."), 13, muted = true))
        if (loginLink) panel.addView(ui.button(a.t(if (s.selected) "原生登录与账号" else "连接并原生登录",
            if (s.selected) "Native sign-in and account" else "Connect and sign in natively")) {
            if (active()) a.openAccount(s)
        })
        var model: NativeAccount? = null
        fun show(value: NativeAccount) {
            model = value
            status.text = NativeAccount.sourceLabel(value.credentialSource, a.t("zh", "en") == "zh") + "\n" +
                if (value.credentialsSaved) a.t("已记录完整账号与密码的安全保存授权。", "A complete username/password save is authorized.")
                else a.t("尚未保存完整账号与密码；网页会话不会被当作密码。", "No complete username/password is saved; a website session is not a password.")
            automatic.setOnCheckedChangeListener(null)
            automatic.isChecked = value.startupAutoLogin
            automatic.isEnabled = true
            automatic.setOnCheckedChangeListener { _, enabled ->
                val previous = model ?: return@setOnCheckedChangeListener
                if (!active()) return@setOnCheckedChangeListener
                automatic.isEnabled = false
                if (!enabled) cancelStartup(s.id)
                a.core.request(cmd("account.configure", "serverId" to s.id, "authEpoch" to s.epoch,
                    "startupAutoLogin" to enabled)) { reply ->
                    if (!active()) return@request
                    val updated = NativeAccount.parse(reply.optJSONObject("data").takeIf { reply.opt("ok") == true }, s)
                    if (updated == null) {
                        show(previous)
                        a.notice("未能保存自动登录设置。", "Could not save startup sign-in settings.")
                    } else show(updated)
                }
            }
        }
        a.core.request(cmd("account.get", "serverId" to s.id)) { reply ->
            if (!active()) return@request
            val value = NativeAccount.parse(reply.optJSONObject("data").takeIf { reply.opt("ok") == true }, s)
            if (value == null) status.text = a.t("账号设置暂不可用。", "Account settings are unavailable.") else show(value)
        }
        a.storage.execute {
            val state = a.secrets.credentialsState(s.id, s.epoch)
            a.runOnUiThread {
                if (active()) vaultStatus.text = when (state) {
                    SavedCredentialsState.PASSWORD_ONLY -> a.t("此设备仅有旧版密码记录。请填写真实用户名和密码，并重新勾选记住；不会用账号标识猜测用户名。",
                        "This device only has a legacy password. Enter the actual username and password and select Remember again; the account ID is never used as a username.")
                    SavedCredentialsState.UNAVAILABLE -> a.t("安全凭证存储暂不可用，不会自动回退或重试。", "Secure credentials are unavailable; no automatic fallback or retry will occur.")
                    SavedCredentialsState.COMPLETE -> a.t("完整用户名与密码由 Android Keystore 加密保护。", "The complete username and password are encrypted with Android Keystore.")
                    SavedCredentialsState.MISSING -> a.t("此设备没有保存此账号的完整凭证。", "This device has no complete saved credentials for this account.")
                }
            }
        }
    }

    fun page(box: LinearLayout, s: Server?) {
        if (s == null || !s.selected || s.cleanup != null) {
            box.addView(ui.note(a.t("这台服务器当前无法验证账号。请返回清单查看连接状态。",
                "Account verification is unavailable for this server. Check its connection status in the list."), warning = true))
            box.addView(ui.button(a.t("返回服务器列表", "Back to connections")) { a.navigate("home") })
            return
        }
        box.addView(ui.heading(s.name))
        box.addView(ui.text(s.url, 14, muted = true))
        ui.gap(box, 6)
        val chinese = a.t("zh", "en") == "zh"
        box.addView(ui.text(LoginStatus.label(s.loginState, s.user, chinese), 14, true))
        box.addView(ui.text(LoginStatus.source(s.loginMode, chinese) + " · " + LoginStatus.checkedAt(s.verifiedAt, chinese), 14, muted = true))
        ui.transportWarning(s)?.let { warning -> ui.gap(box, 8); box.addView(warning) }
        ui.gap(box, 12)
        accountPanel(box, s, { a.screen == "auth" && a.current == s.id && box.isAttachedToWindow })
        ui.gap(box, 12)
        val form = ui.panel().also(box::addView)
        // /me subject/userId is not necessarily the username accepted by password authentication.
        val user = ui.field("", "", max = CredentialEnvelope.USER_LIMIT)
        val pass = ui.field("", type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD,
            max = CredentialEnvelope.PASSWORD_LIMIT)
        val remember = CheckBox(ui.controlContext).apply {
            ui.option(this, a.t("在此设备安全记住完整用户名与密码", "Securely remember username and password on this device"))
        }
        form.addView(ui.text(a.t("原生登录", "Native sign-in"), 17, true))
        form.addView(ui.text(a.t("用于读取会话、同步消息和接收提醒。原生登录与已独立核验的网页会话可同时使用。",
            "For history, message sync and alerts. Native sign-in and independently verified website sessions can coexist."), 14, muted = true))
        if (s.loginState == "mfa") form.addView(ui.button(a.t("继续多因素验证", "Continue multi-factor verification")) {
            if (!current(s, ticket)) return@button
            // Preserve only this owned MFA challenge while replacing its native form.
            val owned = ownedAuthentications.remove(s.id to s.epoch)
            abort(); manualServer = s
            if (owned) ownedAuthentications.add(s.id to s.epoch)
            result(s, ticket, 1, true)
        })
        ui.gap(form, 10)
        ui.addField(form, a.t("用户名", "Username"), user)
        ui.gap(form, 10)
        ui.addField(form, a.t("密码", "Password"), pass,
            a.t("两项留空可使用已保存的完整账号凭证；旧版仅密码记录不能用于登录。",
                "Leave both fields blank to use a complete saved account. Legacy password-only records cannot sign in."))
        ui.gap(form, 4)
        form.addView(remember)
        ui.gap(form, 8)
        form.addView(ui.primary(a.t("登录并验证账号", "Sign in and verify account")) {
            if (!current(s, ticket)) return@primary
            abort(); manualServer = s
            val n = ticket
            val expectedFence = a.core.authFence(s.id, s.epoch)
            if (expectedFence == 0L) {
                user.text.clear(); pass.text.clear()
                a.notice("原生验证暂不可用，请稍后手动重试。", "Native verification is unavailable. Retry manually later.")
                return@primary
            }
            val username = runCatching { take(user) }.getOrElse {
                pass.text.clear(); a.notice("用户名编码无效。", "Invalid username encoding."); return@primary
            }
            val typed = runCatching { take(pass) }.getOrElse {
                username.fill(0); a.notice("密码编码无效。", "Invalid password encoding."); return@primary
            }
            val input = NativeCredentials(username, typed)
            val save = remember.isChecked
            if (username.size > CredentialEnvelope.USER_LIMIT || typed.size > CredentialEnvelope.PASSWORD_LIMIT ||
                typed.isNotEmpty() && username.isEmpty() || username.any { it == 0.toByte() } || typed.any { it == 0.toByte() }) {
                input.close(); a.notice("请检查用户名和密码长度。", "Check the username and password length.")
                return@primary
            }
            if (typed.isNotEmpty()) authenticate(s, n, input, save)
            else {
                heldInputs.add(input)
                a.storage.execute {
                    val saved = a.secrets.loadCredentials(s.id, s.epoch)
                    val state = if (saved == null) a.secrets.credentialsState(s.id, s.epoch) else SavedCredentialsState.COMPLETE
                    a.runOnUiThread {
                        heldInputs.remove(input)
                        if (!current(s, n)) { input.close(); saved?.close(); return@runOnUiThread }
                        val matches = saved != null && (username.isEmpty() || username.contentEquals(saved.username))
                        input.close()
                        if (!matches) {
                            saved?.close()
                            a.notice(if (state == SavedCredentialsState.PASSWORD_ONLY) "旧版仅保存了密码，请补齐真实用户名和密码并重新勾选记住。"
                                else "没有匹配的完整已保存凭证，请输入用户名和密码。",
                                if (state == SavedCredentialsState.PASSWORD_ONLY) "Only a legacy password is saved. Enter the actual username/password and select Remember again."
                                else "No matching complete credentials are saved. Enter the username and password.")
                        } else authenticate(s, n, saved!!, save)
                    }
                }
            }
        })
        ui.gap(box, 12)
        box.addView(ui.note(a.t("网页登录会话必须由本机独立核验，页面报告的身份不能代替原生身份验证。",
            "Website sessions require independent native verification; a page's identity claim is not native proof.")))
        box.addView(ui.button(a.t("打开原页登录", "Sign in on original site")) { abort(); a.open(s) })
    }

    private fun authenticate(s: Server, n: Long, pair: NativeCredentials, remember: Boolean) {
        fun send(revision: Long?) {
            heldInputs.remove(pair)
            if (!current(s, n)) { pair.close(); return }
            if (remember && revision != null) {
                pendingCredentials = PendingCredentials(revision,
                    NativeCredentials(pair.username.copyOf(), pair.password.copyOf()), SystemClock.elapsedRealtime() + PENDING_MILLIS)
                expire(n)
            } else rememberUnavailable = remember
            ownedAuthentications.add(s.id to s.epoch)
            a.core.authenticate(s.id, s.epoch, pair.username, pair.password, true) { rc ->
                if (current(s, n)) result(s, n, rc, true)
            }
        }
        if (!remember) send(null) else {
            expire(n)
            heldInputs.add(pair)
            a.storage.execute {
                val revision = a.secrets.credentialRevision(s.id, s.epoch)
                a.runOnUiThread { send(revision) }
            }
        }
    }

    /** Invoked once from the first unlocked, online foreground startup snapshot, independently of restoreSelected. */
    fun startup(online: Boolean, gate: NativeStartupGate) {
        val candidates = gate.claim(a.ready && a.canRequestWeb, online, a.servers.values)
        candidates.forEach { s -> startups[s.id] = StartupVisit(s, ticket) }
        nextStartup()
    }

    private fun nextStartup() {
        // Do not saturate CoreClient's bounded IO pool with passwords for many saved accounts.
        if (!a.ready || startups.values.any { it.started }) return
        val visit = startups.values.firstOrNull() ?: return
        if (!active(visit)) { finishStartup(visit, false); return }
        visit.started = true
        val s = visit.server
        a.core.request(cmd("account.get", "serverId" to s.id)) { reply ->
            if (!active(visit)) return@request
            val account = NativeAccount.parse(reply.optJSONObject("data").takeIf { reply.opt("ok") == true }, s)
            if (account?.canStart != true) { finishStartup(visit, null); return@request }
            ownedAuthentications.add(s.id to s.epoch)
            a.core.nativeRequest(cmd("account.startup", "serverId" to s.id, "authEpoch" to s.epoch)) { admitted ->
                if (!active(visit)) return@nativeRequest
                val attempt = StartupAttempt.parse(admitted)
                if (attempt == null) { finishStartup(visit, false); return@nativeRequest }
                a.reload(renderAfter = false, failed = { finishStartup(visit, false) }) {
                    if (!active(visit) || a.servers[s.id]?.selected != true) { finishStartup(visit, false); return@reload }
                    visit.admitted = true
                    startupRestore(visit, attempt)
                }
            }
        }
    }

    private fun active(visit: StartupVisit) = a.ready && visit.ticket == ticket && startups[visit.server.id] === visit &&
        sameAccountScope(visit.server, a.servers[visit.server.id]) &&
        (!visit.admitted || a.servers[visit.server.id]?.selected == true)

    fun cancelStartup(serverId: String) { startups[serverId]?.let { finishStartup(it, false) } }

    private fun finishStartup(visit: StartupVisit, success: Boolean?, cancelPending: Boolean = true) {
        if (startups[visit.server.id] !== visit) return
        startups.remove(visit.server.id)
        if (success == false && cancelPending && ownedAuthentications.remove(visit.server.id to visit.server.epoch))
            a.core.cancelAuth(visit.server.id, visit.server.epoch)
        try {
            if (a.ready && a.current == visit.server.id && visit.readerGeneration == a.generation) {
                val s = a.servers[visit.server.id] ?: return
                if (!sameBinding(visit.server, s) || !sameAccountScope(visit.server, s)) return
                if (success == null) restore(s, true, visit.readerReady) else visit.readerReady?.invoke(success)
            }
        } finally { nextStartup() }
    }

    private fun startupRestore(visit: StartupVisit, attempt: StartupAttempt) {
        val s = visit.server
        a.storage.execute {
            val saved = a.secrets.startupSession(s.id, s.epoch)
            a.runOnUiThread {
                if (!active(visit)) { (saved as? StartupSession.Found)?.token?.fill(0); return@runOnUiThread }
                if (saved === StartupSession.Unavailable) { finishStartup(visit, false); return@runOnUiThread }
                val token = (saved as? StartupSession.Found)?.token ?: ByteArray(0)
                a.core.startupRestore(s.id, s.epoch, attempt.id, token) restored@{ rc ->
                    if (!active(visit)) return@restored
                    if (attempt.fallback(rc)) startupPassword(visit, attempt) else startupResult(visit, rc)
                }
            }
        }
    }

    private fun startupPassword(visit: StartupVisit, attempt: StartupAttempt) {
        val s = visit.server
        a.storage.execute {
            val pair = a.secrets.loadCredentials(s.id, s.epoch)
            a.runOnUiThread {
                if (!active(visit)) { pair?.close(); return@runOnUiThread }
                if (pair == null) { finishStartup(visit, false); return@runOnUiThread }
                // CoreClient owns and wipes both arrays. Never pass a legacy password or /me subject.
                a.core.startupAuthenticate(s.id, s.epoch, attempt.id, pair.username, pair.password) { rc ->
                    if (active(visit)) startupResult(visit, rc)
                }
            }
        }
    }

    private fun startupResult(visit: StartupVisit, rc: Int) {
        val binding = visit.server.id to visit.server.epoch
        // A terminal response no longer owns an in-flight /me; MFA alone remains cancelable.
        if (rc != 1) ownedAuthentications.remove(binding)
        if (rc == 0) promote(visit.server, { active(visit) }, { finishStartup(visit, it) })
        else a.reload(renderAfter = a.screen == "home", failed = { finishStartup(visit, false) }) {
            // MFA is a visible, manual action in the account page. Never loop or silently reuse its password.
            val mfa = active(visit) && rc == 1
            if (mfa) {
                expire(visit.ticket)
                a.notice("启动登录需要手动完成多因素验证，请打开此服务器的原生登录。",
                    "Startup sign-in requires manual multi-factor verification. Open this server's native sign-in.")
            }
            finishStartup(visit, false, cancelPending = !mfa)
        }
    }

    fun restore(s: Server, online: Boolean, readerReady: ((Boolean) -> Unit)?) {
        val generation = a.generation
        startups[s.id]?.takeIf { sameAccountScope(it.server, s) }?.let {
            it.readerGeneration = generation
            if (readerReady != null) it.readerReady = readerReady
            return
        }
        if (s.loginState == "mfa" || s.id to s.epoch in ownedAuthentications) {
            readerReady?.invoke(false)
            return
        }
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
                // Existing reader/session revalidation keeps its verified shortcut; new candidates never use this API.
                a.core.restore(s.id, s.epoch, b, true) { rc ->
                    if (!active()) return@restore
                    if (rc != 0) { done(false); return@restore }
                    a.reload(renderAfter = false, failed = { done(false) }) {
                        if (active()) mountCache(s, active) { done(true) }
                    }
                }
            }
        }
    }

    private fun result(s: Server, n: Long, rc: Int, canMfa: Boolean) {
        if (rc != 1) ownedAuthentications.remove(s.id to s.epoch)
        when {
            rc == 0 -> promote(s, { current(s, n) }, { success -> if (!success && n == ticket) abort() }, { saveRemembered(s, n) })
            rc == 1 && canMfa -> {
                ownedAuthentications.add(s.id to s.epoch)
                expire(n)
                val f = ui.field("", type = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD, max = 128)
                challengeInput = f
                val backup = CheckBox(ui.controlContext).apply { ui.option(this, a.t("使用备用码", "Use backup code")) }
                val box = ui.column()
                ui.addField(box, a.t("验证码或备用码", "TOTP or backup code"), f)
                ui.gap(box, 4); box.addView(backup)
                challenge = ui.dialog(ui.formDialog(a.t("多因素验证", "Multi-factor verification"), box)
                    .setNegativeButton(android.R.string.cancel) { _, _ -> abort() }
                    .setOnCancelListener { abort() }
                    .setPositiveButton(android.R.string.ok) { _, _ ->
                        val code = runCatching { take(f) }.getOrElse { abort(); return@setPositiveButton }
                        challengeInput = null; challenge = null
                        if (!current(s, n)) code.fill(0)
                        else a.core.mfa(s.id, s.epoch, if (backup.isChecked) 2 else 1, code, true) { v ->
                            if (current(s, n)) result(s, n, v, false)
                        }
                    })
            }
            rc == 2 -> {
                abort()
                a.notice("该站点需要原页登录，请打开原页完成验证。", "This deployment requires website sign-in. Open the original site.")
            }
            else -> {
                abort()
                a.tell(when (rc) {
                    -7 -> a.t("身份与当前绑定不符，请先退出原账号。", "Identity mismatch. Sign out before changing accounts.")
                    -5 -> a.t("服务器要求稍后重试。", "The server asked you to try again later.")
                    else -> a.t("未能验证身份；未自动重试。", "Identity could not be verified. No automatic retry was made.")
                })
            }
        }
    }

    private fun saveRemembered(s: Server, n: Long) {
        val pending = pendingCredentials
        if (pending == null) {
            expiry?.let(timer::removeCallbacks); expiry = null
            if (rememberUnavailable) a.notice("登录成功，但安全存储不可用，未保存账号密码。",
                "Signed in, but secure storage is unavailable. Username and password were not saved.")
            rememberUnavailable = false
            return
        }
        a.storage.execute {
            val pair = pending.take(SystemClock.elapsedRealtime())
            val saved = try { pair != null && a.secrets.saveCredentials(s.id, s.epoch, pair, true, pending.revision) }
                finally { pair?.close() }
            a.runOnUiThread {
                if (pendingCredentials === pending) {
                    pendingCredentials = null
                    expiry?.let(timer::removeCallbacks); expiry = null
                }
                if (!current(s, n)) return@runOnUiThread
                if (!saved) a.notice("登录成功，但未保存账号密码。请重新勾选记住后登录。",
                    "Signed in, but credentials were not saved. Sign in again with Remember selected.")
                else a.core.credentialsSaved(s.id, s.epoch, true, true, true) { rc ->
                    if (current(s, n)) {
                        if (rc != 0) a.notice("凭证已加密保存，但自动登录授权未更新。请手动重新登录。",
                            "Credentials were encrypted, but startup authorization was not updated. Sign in manually again.")
                        else if (a.screen == "auth" && a.current == s.id) a.render()
                    }
                }
            }
        }
    }

    fun forgetCredentials(s: Server, done: (deleted: Boolean, metadataUpdated: Boolean) -> Unit) {
        if (!a.ready || !sameAccountScope(s, a.servers[s.id])) return
        abort()
        a.storage.execute {
            val deleted = a.secrets.forgetCredentials(s.id, s.epoch)
            a.runOnUiThread {
                if (!deleted) done(false, false)
                else a.core.credentialsSaved(s.id, s.epoch, false, false, true) { rc -> done(true, rc == 0) }
            }
        }
    }

    private fun promote(s: Server, active: () -> Boolean, done: (Boolean) -> Unit, remember: () -> Unit = {}) {
        a.reload(renderAfter = false, failed = { done(false) }) {
            val bound = a.servers[s.id]
            if (!active() || !sameBinding(s, bound) || bound?.user == null || bound.loginState != "verified") {
                done(false); return@reload
            }
            a.verified.add(s.id to s.epoch)
            remember()
            a.scopes()
            if (a.screen == "home" || a.screen == "auth" && a.current == s.id) a.render()
            a.serviceActions()
            val authorizedTicket = ticket
            val subject = bound.user
            a.core.copySession(s.id, s.epoch, true) { ret ->
                // Completing the startup visit must not discard its newly verified session token.
                if (current(s, authorizedTicket) && a.servers[s.id]?.user == subject && ret != null) {
                    val copy = ret.copyOf()
                    a.storage.execute {
                        try { a.secrets.saveSession(s.id, s.epoch, copy) } finally { copy.fill(0) }
                    }
                }
            }
            mountCache(s, active) { done(true) }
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

    private companion object { const val PENDING_MILLIS = 180_000L }
}
