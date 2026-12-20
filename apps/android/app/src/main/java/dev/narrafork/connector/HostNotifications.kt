package dev.narrafork.connector

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.os.SystemClock
import android.os.UserManager
import org.json.JSONObject
import java.util.Locale
import java.util.concurrent.Executors

internal val noticeIo = Executors.newSingleThreadExecutor { r -> Thread(r, "connector-notices").apply { isDaemon = true } }

internal object NoticeId {
    const val OPEN = "dev.narrafork.connector.OPEN."
    const val DISMISS = "dev.narrafork.connector.DISMISS."
    const val APPROVE = "dev.narrafork.connector.APPROVE."
    const val DENY = "dev.narrafork.connector.DENY."
    fun valid(value: String) = value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' }
    fun parse(action: String?, prefix: String = OPEN) = action?.takeIf { it.startsWith(prefix) }
        ?.substring(prefix.length)?.takeIf(::valid)
    fun ownerKey(id: String) = "posted.$id"
    fun waitingKey(id: String) = "opened.$id"
    fun binding(hash: String, epoch: Long) = "$hash:$epoch"
    fun epochOf(binding: String, hash: String): Long? {
        if (!binding.startsWith("$hash:")) return null
        val value = binding.substringAfter(':')
        return value.toLongOrNull()?.takeIf { it >= 0 && it.toString() == value }
    }
}

/** Only core-defined categories and a narrow, non-content request label reach the OS. */
internal data class HostNotice(val id: String, val detail: String, val sound: Boolean, val label: String?) {
    companion object {
        private val tools = setOf("Read", "Glob", "Grep", "Edit", "Write", "Bash", "WebFetch", "StructView", "StructSed")
        fun parse(item: JSONObject): HostNotice? {
            val id = (item.opt("actionId") as? String)?.takeIf(NoticeId::valid) ?: return null
            val kind = item.opt("kind") as? String ?: return null
            val detail = (item.opt("detail") as? String) ?: kind
            if (when (kind) {
                    "done", "chat", "review" -> detail != kind
                    "waiting" -> detail !in setOf("waiting", "permission", "question", "plan", "outline")
                    else -> true
                }) return null
            val label = (item.opt("requestLabel") as? String)?.takeIf {
                kind == "waiting" && detail == "permission" && item.opt("canDecide") == true &&
                    it.substringBefore(' ') in tools && it == "${it.substringBefore(' ')} #${id.take(8)}"
            }
            return HostNotice(id, detail, item.opt("sound") == true, label)
        }
    }
}

internal data class NoticeOpen(val issuedFor: Server?, val id: String, val owner: String,
                               val verb: String?, val label: String?, val expires: Long, val expiredButton: Boolean) {
    fun owns(server: Server) = (issuedFor == null || webBinding(issuedFor, server)) && server.selected &&
        server.cleanup == null && server.user != null &&
        NoticeId.epochOf(owner, SecretScope.serverHash(server.id)) == server.epoch
    fun canDecide(server: Server, now: Long) = issuedFor != null && owns(server) && !expiredButton &&
        server.url.startsWith("https://") && verb in setOf("approve", "deny") && label != null && now < expires
}

/** The Rust inbox is authoritative. Only an opaque binding and a request to view can survive
 * process death. Button authority lives in memory, never in extras, recents or a launcher URI. */
class HostNotifications(context: Context) {
    private val app = context.applicationContext
    private val manager get() = requireNotNull(app.getSystemService(NotificationManager::class.java))
    private val index get() = app.getSharedPreferences("nf.host.notifications.v1", Context.MODE_PRIVATE)
    private val retired get() = app.getSharedPreferences("nf.host.notification-retirements.v1", Context.MODE_PRIVATE)
    private fun t(zh: String, en: String) = if (app.resources.configuration.locales[0]?.language == Locale.CHINESE.language) zh else en

    fun ensureChannel() {
        runCatching {
            // Also remove an old channel on upgrades; no background rendering operation uses it.
            if (manager.getNotificationChannel("nf.web.tasks.v1") != null) manager.deleteNotificationChannel("nf.web.tasks.v1")
            manager.createNotificationChannel(NotificationChannel(CHANNEL, t("收件箱提醒", "Inbox alerts"),
                NotificationManager.IMPORTANCE_DEFAULT).apply {
                lockscreenVisibility = Notification.VISIBILITY_SECRET
                setShowBadge(false)
            })
            manager.createNotificationChannel(NotificationChannel(SILENT, t("静默收件箱", "Silent inbox"),
                NotificationManager.IMPORTANCE_LOW).apply {
                lockscreenVisibility = Notification.VISIBILITY_SECRET
                setSound(null, null); enableVibration(false); setShowBadge(false)
            })
        }
    }

    /** Only call from a visible, explicit settings gesture. Never prompt in a job or in post(). */
    fun requestPermission(activity: Activity) {
        ensureChannel()
        if (Build.VERSION.SDK_INT >= 33 && !hasPermission()) {
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), PERMISSION_REQUEST)
        }
    }

    private fun hasPermission() = Build.VERSION.SDK_INT < 33 ||
        app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun enabled(sound: Boolean): Boolean {
        val c = manager.getNotificationChannel(if (sound) CHANNEL else SILENT) ?: return false
        return c.importance != NotificationManager.IMPORTANCE_NONE && (sound || c.sound == null && !c.shouldVibrate()) &&
            (Build.VERSION.SDK_INT < 28 || c.group == null || manager.getNotificationChannelGroup(c.group)?.isBlocked == false)
    }

    fun allowed(): Boolean = runCatching {
        hasPermission() && manager.areNotificationsEnabled() && (enabled(false) || enabled(true))
    }.getOrDefault(false)

    private fun unlocked() = app.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
        app.getSystemService(PowerManager::class.java)?.isInteractive == true &&
        app.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true

    private fun title(detail: String) = when (detail) {
        "done" -> t("叙述者已完成", "Narrator finished")
        "question" -> t("有问题等待回答", "Question awaiting your reply")
        "plan" -> t("计划等待审阅", "Plan ready for review")
        "outline" -> t("大纲等待审阅", "Outline ready for review")
        "permission" -> t("权限请求", "Permission request")
        "chat" -> t("新聊天消息", "New chat message")
        "review" -> t("有待审阅的变更", "Changes ready for review")
        else -> t("等待你的处理", "Waiting for your input")
    }

    @SuppressLint("MissingPermission") // checked just before posting; denial never drops an inbox item
    internal fun post(server: Server, item: JSONObject): Boolean = attempt(false) {
        val alert = HostNotice.parse(item) ?: return@attempt false
        if (!server.selected || server.cleanup != null || server.user == null || server.epoch <= 0L ||
            !unlocked() || !allowed() || !enabled(alert.sound)) return@attempt false
        val owner = SecretScope.serverHash(server.id)
        if (!SecretScope.canUse(server.epoch, retired.getLong(owner, -1))) return@attempt false
        val binding = NoticeId.binding(owner, server.epoch)
        val id = alert.id
        if (index.contains(NoticeId.ownerKey(id)) || index.contains(NoticeId.waitingKey(id)) ||
            index.all.size >= MAX_INDEX_ENTRIES) return@attempt false
        val label = alert.label?.takeIf { server.url.startsWith("https://") }
        val alias = server.name.filterNot { it.isISOControl() || Character.getType(it) == Character.FORMAT.toInt() }.take(64)
        val body = listOfNotNull(label, alias.takeIf { it.isNotBlank() },
            if (label == null) t("打开收件箱查看", "Open inbox") else null).joinToString(" · ")
        val builder = Notification.Builder(app, if (alert.sound) CHANNEL else SILENT)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle(title(alert.detail)).setContentText(body)
            .setStyle(Notification.BigTextStyle().bigText(body))
            .setVisibility(Notification.VISIBILITY_SECRET).setLocalOnly(true).setOnlyAlertOnce(true)
            .setShowWhen(true).setAutoCancel(true).setContentIntent(pending(id, NoticeId.OPEN))
            .setDeleteIntent(pending(id, NoticeId.DISMISS))
        if (label != null) {
            fun action(prefix: String, name: String) = Notification.Action.Builder(null, name, pending(id, prefix))
                .apply { if (Build.VERSION.SDK_INT >= 31) setAuthenticationRequired(true) }.build()
            builder.addAction(action(NoticeId.APPROVE, t("同意一次", "Approve once")))
            builder.addAction(action(NoticeId.DENY, t("拒绝", "Deny")))
        }
        val note = builder.build()
        // Persist ownership before publishing, but never persist an authorization or a decision.
        check(index.edit().putString(NoticeId.ownerKey(id), binding).commit())
        try {
            if (label != null) grants[id] = Grant(server, binding, label, SystemClock.elapsedRealtime() + 300_000)
            check(unlocked())
            manager.notify(id, NOTIFICATION_ID, note)
            true
        } catch (e: Exception) { cancel(id); throw e }
    }

    internal fun deliver(server: Server, data: JSONObject) {
        val withdrawn = data.optJSONArray("withdrawnActionIds")
        val removed = mutableSetOf<String>()
        if (withdrawn != null) for (i in 0 until withdrawn.length()) {
            val id = (withdrawn.opt(i) as? String)?.takeIf(NoticeId::valid) ?: continue
            removed += id
            attempt(false) {
                val owner = NoticeId.binding(SecretScope.serverHash(server.id), server.epoch)
                if (index.getString(NoticeId.ownerKey(id), null) == owner) cancel(id) else false
            }
        }
        val items = data.optJSONArray("notifications") ?: return
        for (i in 0 until items.length()) {
            val item = items.optJSONObject(i) ?: continue
            if (item.optString("actionId") !in removed) post(server, item)
        }
    }

    private fun pending(id: String, prefix: String, flags: Int = 0): PendingIntent? {
        val options = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT or flags
        return if (prefix == NoticeId.DISMISS) PendingIntent.getBroadcast(app, 0,
            Intent(app, NotificationDismissReceiver::class.java).setAction(prefix + id), options)
        else PendingIntent.getActivity(app, 0,
            Intent(app, NotificationOpenActivity::class.java).setAction(prefix + id), options)
    }

    private fun active(id: String): String? {
        val value = index.getString(NoticeId.ownerKey(id), null) ?: return null
        val owner = value.substringBefore(':')
        val epoch = NoticeId.epochOf(value, owner) ?: return null
        return value.takeIf { SecretScope.canUse(epoch, retired.getLong(owner, -1)) }
    }

    internal fun recordOpen(action: String?): Boolean = attempt(false) {
        val prefix = listOf(NoticeId.OPEN, NoticeId.APPROVE, NoticeId.DENY).firstOrNull { action?.startsWith(it) == true }
            ?: return@attempt false
        val id = NoticeId.parse(action, prefix) ?: return@attempt false
        val owner = active(id) ?: return@attempt false
        if (!unlocked() || index.contains(NoticeId.waitingKey(id))) return@attempt false
        val verb = when (prefix) { NoticeId.APPROVE -> "approve"; NoticeId.DENY -> "deny"; else -> null }
        val grant = grants.remove(id)?.takeIf { it.binding == owner && SystemClock.elapsedRealtime() < it.expires && allowed() }
        // Selecting either button or the body irreversibly consumes both buttons. A pending
        // handoff after process death can only view the inbox, never replay a decision.
        check(index.edit().putBoolean(NoticeId.waitingKey(id), verb != null).commit())
        if (verb != null && grant != null) choices[id] = NoticeOpen(grant.server, id, owner, verb, grant.label, grant.expires, false)
        removeCard(id)
        true
    }

    internal fun takePendingAction(): NoticeOpen? = attempt(null) {
        if (!unlocked()) return@attempt null
        val id = index.all.keys.asSequence().filter { it.startsWith("opened.") }.map { it.substringAfter('.') }
            .firstOrNull { NoticeId.valid(it) && active(it) != null } ?: return@attempt null
        val owner = active(id) ?: return@attempt null
        val choice = choices.remove(id)?.takeIf { it.owner == owner && SystemClock.elapsedRealtime() < it.expires && allowed() }
        val button = index.getBoolean(NoticeId.waitingKey(id), false)
        if (!cancel(id)) null else choice ?: NoticeOpen(null, id, owner, null, null, 0, button)
    }

    internal fun dismiss(id: String) = attempt(false) {
        !index.contains(NoticeId.waitingKey(id)) && cancel(id)
    }

    private fun removeCard(id: String) {
        manager.cancel(id, NOTIFICATION_ID)
        for (prefix in listOf(NoticeId.OPEN, NoticeId.APPROVE, NoticeId.DENY, NoticeId.DISMISS)) {
            pending(id, prefix, PendingIntent.FLAG_NO_CREATE)?.cancel()
        }
    }

    fun cancel(actionId: String): Boolean = attempt(false) {
        if (!NoticeId.valid(actionId)) return@attempt false
        grants.remove(actionId); choices.remove(actionId)
        removeCard(actionId)
        index.edit().remove(NoticeId.ownerKey(actionId)).remove(NoticeId.waitingKey(actionId)).commit()
    }

    /** Disconnect/disable is reversible; only explicit sign-out/removal advances a retirement floor. */
    internal fun withdraw(server: Server) = attempt(false) {
        val binding = NoticeId.binding(SecretScope.serverHash(server.id), server.epoch)
        index.all.filter { it.key.startsWith("posted.") && it.value == binding }.keys
            .map { cancel(it.substringAfter('.')) }.all { it }
    }

    fun cancelServer(serverId: String, retiredEpoch: Long? = null): Boolean = attempt(false) {
        val owner = SecretScope.serverHash(serverId)
        val ids = index.all.mapNotNull { (key, value) ->
            if (key.startsWith("posted.") && value is String) NoticeId.epochOf(value, owner)?.let { key.substringAfter('.') to it } else null
        }
        val floor = maxOf(retired.getLong(owner, -1), retiredEpoch ?: ids.maxOfOrNull { it.second } ?: 0L)
        check(floor >= 0 && retired.edit().putLong(owner, floor).commit())
        ids.filter { it.second <= floor }.map { cancel(it.first) }.all { it }
    }

    internal fun revokeChoices() = synchronized(LOCK) { grants.clear(); choices.clear() }

    private inline fun <T> attempt(failure: T, run: () -> T): T = synchronized(LOCK) {
        try { run() } catch (_: Exception) { failure }
    }

    private data class Grant(val server: Server, val binding: String, val label: String, val expires: Long)
    companion object {
        private const val CHANNEL = "nf.inbox.v1"
        private const val SILENT = "nf.inbox.silent.v1"
        internal const val PERMISSION_REQUEST = 0x2314
        private const val NOTIFICATION_ID = 1 // Full opaque tag, not its hash, identifies each card.
        private const val MAX_INDEX_ENTRIES = 512
        private val LOCK = Any()
        private val grants = mutableMapOf<String, Grant>()
        private val choices = mutableMapOf<String, NoticeOpen>()
    }
}

/** Non-exported Activity reached only by an immutable PendingIntent. Never route caller data
 * through the exported launcher; merely wake the app after the private handoff is durable. */
class NotificationOpenActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(null)
        if (savedInstanceState != null) { finish(); return }
        val action = intent?.action
        noticeIo.execute {
            val accepted = HostNotifications(this).recordOpen(action)
            runOnUiThread {
                try {
                    if (accepted && !isFinishing && !isDestroyed) packageManager.getLaunchIntentForPackage(packageName)?.let { launcher ->
                        startActivity(launcher.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP))
                    }
                } finally { finish() }
            }
        }
    }
}

/** Dismissal retires only the OS activation handle, never a business read. */
class NotificationDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = NoticeId.parse(intent.action, NoticeId.DISMISS) ?: return
        val result = goAsync()
        noticeIo.execute { try { HostNotifications(context).dismiss(id) } finally { result.finish() } }
    }
}
