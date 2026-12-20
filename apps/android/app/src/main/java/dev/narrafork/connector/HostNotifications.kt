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
import android.os.SystemClock
import android.os.UserManager
import org.json.JSONObject
import java.util.ArrayDeque
import java.util.concurrent.Executors

private val noticeIo = Executors.newSingleThreadExecutor()

internal object NoticeId {
    const val OPEN = "dev.narrafork.connector.OPEN."
    const val DECIDE = "dev.narrafork.connector.DECIDE."
    const val DISMISS = "dev.narrafork.connector.DISMISS."
    fun valid(value: String) = value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' }
    fun parse(action: String?) = parse(action, OPEN)
    fun parse(action: String?, prefix: String) = action?.takeIf { it.startsWith(prefix) }
        ?.substring(prefix.length)?.takeIf(::valid)
    fun ownerKey(id: String) = "posted.$id"
    fun waitingKey(id: String) = "opened.$id"
    fun quickKey(id: String) = "quick.$id"
    fun decisionKey(id: String) = "decision.$id"
    fun binding(hash: String, epoch: Long) = "$hash:$epoch"
    fun epochOf(binding: String, hash: String): Long? {
        if (!binding.startsWith("$hash:")) return null
        val value = binding.substringAfter(':')
        return value.toLongOrNull()?.takeIf { it >= 0 && it.toString() == value }
    }
}

/** Presentation gates do not grant background execution or an authenticated service capability. */
internal object NotificationPolicy {
    val quickKeys = setOf("quickOutline", "quickPlan")
    val controls = setOf("notifyServer", "notifyOutline", "notifyPlan", "notifyWaiting", "notifyChat", "sound") + quickKeys
    fun enabled(rows: JSONObject, key: String) = rows.optJSONObject(key)?.opt("value") == true
    fun editable(key: String, rows: JSONObject) = key !in controls || enabled(rows, "systemNotifications")
    fun consentKeys(rows: JSONObject, patch: JSONObject): List<String> = quickKeys.filter { key ->
        patch.has(key) && (if (patch.isNull(key)) rows.optJSONObject(key)?.opt("parentValue") == true else patch.opt(key) == true) &&
            !enabled(rows, key)
    }
    fun quickAllowed(detail: String, rows: JSONObject) = enabled(rows, "systemNotifications") && when (detail) {
        "outline" -> enabled(rows, "notifyServer") && enabled(rows, "notifyOutline") && enabled(rows, "quickOutline")
        "plan" -> enabled(rows, "notifyServer") && enabled(rows, "notifyPlan") && enabled(rows, "quickPlan")
        else -> false
    }
}

internal data class NoticeQuick(val actionId: String, val verb: String, val summary: String) {
    fun caption(chinese: Boolean): String = when (verb) {
        "confirmOutline" -> if (chinese) "同意变更" else "Confirm changes"
        "approvePlan" -> if (chinese) "同意计划" else "Approve plan"
        else -> if (chinese) "按草稿执行" else "Execute draft"
    }

    companion object {
        fun parse(raw: JSONObject?, detail: String): NoticeQuick? {
            if (raw == null) return null
            val id = raw.opt("actionId") as? String ?: return null
            val verb = raw.opt("verb") as? String ?: return null
            val summary = raw.opt("summary") as? String ?: return null
            if (!NoticeId.valid(id) || !((detail == "outline" && verb == "confirmOutline") ||
                    (detail == "plan" && verb in setOf("approvePlan", "executeDraft"))) ||
                summary.isBlank() || summary.length > 512 || summary.codePoints().anyMatch { cp ->
                    (Character.isISOControl(cp) && cp != 10) || Character.getType(cp) in setOf(
                        Character.FORMAT.toInt(), Character.SURROGATE.toInt())
                }) return null
            // Do not truncate a decision summary into an apparently complete version.
            return NoticeQuick(id, verb, summary)
        }
    }
}

internal data class NoticeContent(val detail: String, val chinese: Boolean, val quick: NoticeQuick? = null, val result: String? = null) {
    fun text(): String {
        result?.let { return it }
        fun t(zh: String, en: String) = if (chinese) zh else en
        val kind = when (detail) {
            "outline" -> t("大纲变更待处理", "Outline changes need attention")
            "plan" -> t("计划等待审批", "Plan awaiting approval")
            "chat" -> t("聊天提醒", "Chat alert")
            "waiting" -> t("等待处理提醒", "Waiting for input")
            else -> t("打开收件箱查看提醒", "Open the inbox to view this alert")
        }
        return if (quick == null) kind else "$kind\n${quick.summary}"
    }

    companion object {
        fun parse(item: JSONObject, chinese: Boolean): NoticeContent {
            val detail = item.opt("detail") as? String ?: "other"
            return NoticeContent(detail, chinese, NoticeQuick.parse(item.optJSONObject("quick"), detail))
        }
    }
}

/** A clicked decision is held only in this process, briefly. Process death never schedules a retry. */
internal data class NoticeDecision(val serverId: String, val epoch: Long, val noticeId: String,
                                   val actionId: String, val detail: String, val clickedAt: Long) {
    fun binding() = "$serverId:$epoch:$noticeId:$detail"
    fun fresh(now: Long) = now >= clickedAt && now - clickedAt <= 10_000L
    fun request() = cmd("service.decide", "serverId" to serverId, "authEpoch" to epoch, "actionId" to actionId)

    companion object {
        fun parse(actionId: String, value: String, clickedAt: Long): NoticeDecision? {
            val parts = value.split(':')
            if (parts.size != 4 || !NoticeId.valid(actionId) || !NoticeId.valid(parts[0]) || !NoticeId.valid(parts[2]) ||
                parts[3] !in setOf("outline", "plan")) return null
            val epoch = parts[1].toLongOrNull()?.takeIf { it in 0L..9007199254740991L && it.toString() == parts[1] } ?: return null
            return NoticeDecision(parts[0], epoch, parts[2], actionId, parts[3], clickedAt)
        }
        fun status(reply: JSONObject): String = (reply.optJSONObject("data")?.opt("status") as? String)
            ?.takeIf { reply.opt("ok") == true && it in setOf("success", "changed", "denied", "gone", "unknown", "unavailable") }
            ?: "unavailable"
        fun result(status: String, chinese: Boolean): String {
            fun t(zh: String, en: String) = if (chinese) zh else en
            return when (status) {
                "success" -> t("决定已提交成功。", "Decision submitted successfully.")
                "changed" -> t("内容已变化，请打开详情重新核对。未重试。", "Content changed. Open details to review. No retry was made.")
                "denied" -> t("当前不允许此操作。未重试。", "This action is not allowed. No retry was made.")
                "gone" -> t("此请求已失效或已处理。未重试。", "This request is gone or already handled. No retry was made.")
                "unknown" -> t("无法确认提交结果，请打开详情核实。未重试。", "Submission could not be confirmed. Check details. No retry was made.")
                else -> t("当前无法处理，请打开详情核实。未重试。", "This action is unavailable. Check details. No retry was made.")
            }
        }
    }
}

/** The Rust inbox is authoritative. This index stores only opaque IDs, epochs and fixed classifiers;
 * no summary, account, target, route or credentials. Persist ownership before posting. */
class HostNotifications(context: Context) {
    private val app = context.applicationContext
    private val manager get() = requireNotNull(app.getSystemService(NotificationManager::class.java))
    private val index get() = app.getSharedPreferences("nf.host.notifications.v1", Context.MODE_PRIVATE)
    private val retired get() = app.getSharedPreferences("nf.host.notification-retirements.v1", Context.MODE_PRIVATE)
    private val spent get() = app.getSharedPreferences("nf.host.notification-decisions.v1", Context.MODE_PRIVATE)
    @Volatile private var postingAllowed = false
    @Volatile private var version = 0L
    internal val deliveryVersion get() = version

    fun ensureChannel() {
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "收件箱提醒", NotificationManager.IMPORTANCE_DEFAULT).apply {
            description = "提醒打开本机收件箱"
            lockscreenVisibility = Notification.VISIBILITY_SECRET
            setShowBadge(false)
        })
        manager.createNotificationChannel(NotificationChannel(APPROVALS, "待处理决定", NotificationManager.IMPORTANCE_DEFAULT).apply {
            description = "经用户授权的最小摘要与单条操作"
            lockscreenVisibility = Notification.VISIBILITY_SECRET
            setShowBadge(false)
        })
        manager.createNotificationChannel(NotificationChannel(SILENT, "静默收件箱", NotificationManager.IMPORTANCE_LOW).apply {
            lockscreenVisibility = Notification.VISIBILITY_SECRET
            setSound(null, null); enableVibration(false); setShowBadge(false)
        })
    }

    /** Only from a visible, explicit settings gesture; post() never asks for permission. */
    fun requestPermission(activity: Activity) {
        ensureChannel()
        if (Build.VERSION.SDK_INT >= 33 && !hasPermission())
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), PERMISSION_REQUEST)
    }

    private fun hasPermission() = Build.VERSION.SDK_INT < 33 ||
        app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
    fun permissionGranted(): Boolean = attempt(false) { hasPermission() && manager.areNotificationsEnabled() }
    private fun unlocked() = app.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
        app.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true

    internal fun invalidateDelivery() = synchronized(LOCK) { version++ }
    internal fun setPostingAllowed(allowed: Boolean) = synchronized(LOCK) {
        if (postingAllowed != allowed) { postingAllowed = allowed; version++ }
    }
    fun setEnabled(enabled: Boolean): Boolean = attempt(false) {
        if (index.getBoolean(ENABLED, false) != enabled) version++
        check(index.edit().putBoolean(ENABLED, enabled).commit())
        if (!enabled) withdrawAll() else true
    }

    @SuppressLint("MissingPermission") // Checked below; denial never drops the authoritative inbox item.
    internal fun post(serverId: String, actionId: String, sound: Boolean = false, epoch: Long = 0L,
                      content: NoticeContent = NoticeContent("other", true), expectedVersion: Long = version): Boolean = attempt(false) {
        if (!postingAllowed || version != expectedVersion || !index.getBoolean(ENABLED, false) ||
            !NoticeId.valid(serverId) || !NoticeId.valid(actionId) || epoch !in 0L..9007199254740991L ||
            !permissionGranted() || !unlocked()) return@attempt false
        ensureChannel()
        val quick = content.quick?.takeIf { !spent.contains(it.actionId) && spent.all.size < MAX_SPENT_DECISIONS }
        val channel = manager.getNotificationChannel(if (!sound) SILENT else if (quick != null) APPROVALS else CHANNEL)
            ?: return@attempt false
        if (channel.importance == NotificationManager.IMPORTANCE_NONE ||
            (!sound && (channel.sound != null || channel.shouldVibrate()))) return@attempt false
        val owner = SecretScope.serverHash(serverId)
        if (!SecretScope.canUse(epoch, retired.getLong(owner, -1))) return@attempt false
        val binding = NoticeId.binding(owner, epoch)
        val idKey = NoticeId.ownerKey(actionId)
        if (index.getString(idKey, binding) != binding || index.contains(NoticeId.waitingKey(actionId))) return@attempt false
        if (!index.contains(idKey) && index.all.size + 3 >= MAX_INDEX_ENTRIES) return@attempt false
        val previousQuick = index.getString(NoticeId.quickKey(actionId), null)
        if (previousQuick != null && previousQuick != quick?.actionId) removeQuick(actionId)
        val edit = index.edit().putString(idKey, binding)
        if (quick != null) {
            val decision = NoticeDecision(serverId, epoch, actionId, quick.actionId, content.detail, 0L)
            if (index.getString(NoticeId.decisionKey(quick.actionId), decision.binding()) != decision.binding()) return@attempt false
            edit.putString(NoticeId.quickKey(actionId), quick.actionId).putString(NoticeId.decisionKey(quick.actionId), decision.binding())
        }
        check(edit.commit()) // A crash cannot leave an OS reminder without a local binding.
        val shown = content.copy(quick = quick)
        val note = Notification.Builder(app, channel.id)
            .setSmallIcon(android.R.drawable.ic_dialog_info).setContentTitle("NarraFork").setContentText(shown.text())
            .setStyle(Notification.BigTextStyle().bigText(shown.text()))
            .setVisibility(Notification.VISIBILITY_SECRET).setLocalOnly(true).setOnlyAlertOnce(true)
            .setShowWhen(false).setAutoCancel(true).setContentIntent(checkNotNull(pending(actionId, 0)))
            .setDeleteIntent(dismissIntent(actionId, 0))
        if (quick != null) {
            val action = Notification.Action.Builder(android.R.drawable.ic_menu_send, quick.caption(content.chinese),
                checkNotNull(decideIntent(quick.actionId, 0))).setAllowGeneratedReplies(false)
            if (Build.VERSION.SDK_INT >= 31) action.setAuthenticationRequired(true)
            note.addAction(action.build())
        }
        manager.notify(actionId, NOTIFICATION_ID, note.build())
        true
    }

    private fun pending(id: String, flags: Int): PendingIntent? = PendingIntent.getActivity(app, 0,
        Intent(app, NotificationOpenActivity::class.java).setAction(NoticeId.OPEN + id),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT or flags)
    private fun decideIntent(id: String, flags: Int): PendingIntent? = PendingIntent.getActivity(app, 0,
        Intent(app, NotificationOpenActivity::class.java).setAction(NoticeId.DECIDE + id),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT or flags)
    private fun dismissIntent(id: String, flags: Int): PendingIntent? = PendingIntent.getBroadcast(app, 0,
        Intent(app, NotificationDismissReceiver::class.java).setAction(NoticeId.DISMISS + id),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT or flags)

    private fun active(id: String): Boolean {
        val value = index.getString(NoticeId.ownerKey(id), null) ?: return false
        val owner = value.substringBefore(':')
        val epoch = NoticeId.epochOf(value, owner) ?: return false
        return SecretScope.canUse(epoch, retired.getLong(owner, -1))
    }

    internal fun recordOpen(action: String?): Boolean = attempt(false) {
        val id = NoticeId.parse(action) ?: return@attempt false
        if (!unlocked() || !active(id) || index.contains(NoticeId.waitingKey(id))) return@attempt false
        index.edit().putBoolean(NoticeId.waitingKey(id), true).commit()
    }

    /** Consume durably before the handoff; only this explicit button, never body or dismissal, decides. */
    internal fun recordDecision(action: String?): Boolean = attempt(false) {
        val id = NoticeId.parse(action, NoticeId.DECIDE) ?: return@attempt false
        if (!index.getBoolean(ENABLED, false) || !permissionGranted() || !unlocked() || spent.contains(id) || decisions.size >= MAX_PENDING_DECISIONS ||
            spent.all.size >= MAX_SPENT_DECISIONS) return@attempt false
        val binding = index.getString(NoticeId.decisionKey(id), null) ?: return@attempt false
        val decision = NoticeDecision.parse(id, binding, SystemClock.elapsedRealtime()) ?: return@attempt false
        if (!active(decision.noticeId) || index.getString(NoticeId.ownerKey(decision.noticeId), null) !=
            NoticeId.binding(SecretScope.serverHash(decision.serverId), decision.epoch) ||
            index.getString(NoticeId.quickKey(decision.noticeId), null) != id || index.contains(NoticeId.waitingKey(decision.noticeId))) return@attempt false
        check(spent.edit().putString(id, NoticeId.binding(SecretScope.serverHash(decision.serverId), decision.epoch)).commit())
        check(cancel(decision.noticeId))
        decisions.addLast(decision)
        true
    }

    /** Removal precedes service.decide; expired, locked, killed or uncertain operations are never retried. */
    internal fun takePendingDecision(): NoticeDecision? = attempt(null) {
        while (decisions.isNotEmpty()) {
            val decision = decisions.removeFirst()
            if (unlocked() && index.getBoolean(ENABLED, false)) return@attempt decision // Main reports expiry, never submits it.
        }
        null
    }

    fun takePendingAction(): String? = attempt(null) {
        if (!unlocked()) return@attempt null
        val id = index.all.keys.asSequence().filter { it.startsWith("opened.") }.map { it.substringAfter('.') }
            .firstOrNull { NoticeId.valid(it) && active(it) } ?: return@attempt null
        if (cancel(id)) id else null
    }

    private fun removeQuick(noticeId: String) {
        val id = index.getString(NoticeId.quickKey(noticeId), null) ?: return
        if (NoticeId.valid(id)) decideIntent(id, PendingIntent.FLAG_NO_CREATE)?.cancel()
        check(index.edit().remove(NoticeId.quickKey(noticeId)).remove(NoticeId.decisionKey(id)).commit())
    }

    fun cancel(actionId: String): Boolean = attempt(false) {
        if (!NoticeId.valid(actionId)) return@attempt false
        manager.cancel(actionId, NOTIFICATION_ID)
        pending(actionId, PendingIntent.FLAG_NO_CREATE)?.cancel()
        dismissIntent(actionId, PendingIntent.FLAG_NO_CREATE)?.cancel()
        removeQuick(actionId)
        index.edit().remove(NoticeId.ownerKey(actionId)).remove(NoticeId.waitingKey(actionId)).commit()
    }

    /** Narrow OS presentation only; never mark read, dismiss the inbox or retire an identity epoch. */
    fun withdrawAll(): Boolean = attempt(false) {
        version++; decisions.clear()
        index.all.keys.filter { it.startsWith("posted.") }.map { cancel(it.substringAfter('.')) }.all { it }
    }
    fun withdrawServer(serverId: String): Boolean = attempt(false) {
        version++
        val owner = SecretScope.serverHash(serverId)
        decisions.removeIf { it.serverId == serverId }
        index.all.filter { (key, value) -> key.startsWith("posted.") && value is String && NoticeId.epochOf(value, owner) != null }
            .keys.map { cancel(it.substringAfter('.')) }.all { it }
    }

    fun cancelServer(serverId: String, retiredEpoch: Long? = null): Boolean = attempt(false) {
        version++; decisions.removeIf { it.serverId == serverId }
        val owner = SecretScope.serverHash(serverId)
        val ids = index.all.mapNotNull { (key, value) ->
            if (key.startsWith("posted.") && value is String) NoticeId.epochOf(value, owner)?.let { key.substringAfter('.') to it } else null
        }
        val floor = maxOf(retired.getLong(owner, -1), retiredEpoch ?: ids.maxOfOrNull { it.second } ?: 0L)
        check(floor >= 0 && retired.edit().putLong(owner, floor).commit())
        val edit = spent.edit()
        spent.all.filter { (_, value) -> value is String && NoticeId.epochOf(value, owner)?.let { it <= floor } == true }
            .keys.forEach(edit::remove)
        check(edit.commit())
        ids.filter { it.second <= floor }.map { cancel(it.first) }.all { it }
    }

    private inline fun <T> attempt(failure: T, run: () -> T): T = synchronized(LOCK) {
        try { run() } catch (_: Exception) { failure }
    }

    private companion object {
        const val ENABLED = "systemNotifications"
        const val CHANNEL = "nf.inbox.v1"
        const val APPROVALS = "nf.inbox.approvals.v1"
        const val SILENT = "nf.inbox.silent.v1"
        const val PERMISSION_REQUEST = 0x2314
        const val NOTIFICATION_ID = 1 // Full opaque tags, not their hashes, identify reminders.
        const val MAX_INDEX_ENTRIES = 2048
        const val MAX_SPENT_DECISIONS = 512 // Fail closed when full; identity retirement frees old tombstones.
        const val MAX_PENDING_DECISIONS = 8
        val LOCK = Any()
        val decisions = ArrayDeque<NoticeDecision>()
    }
}

/** Non-exported activity reached by independent immutable one-shot PendingIntents. The exported
 * launcher gets no caller-supplied route, server, verb or credentials. Only a brief private handoff. */
class NotificationOpenActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val action = intent?.action
        noticeIo.execute {
            val notifications = HostNotifications(this)
            val accepted = if (NoticeId.parse(action, NoticeId.DECIDE) != null) notifications.recordDecision(action)
                else notifications.recordOpen(action)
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

/** User dismissal only retires OS handles. Never a business read/dismiss or a decision. */
class NotificationDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = NoticeId.parse(intent.action, NoticeId.DISMISS) ?: return
        val result = goAsync()
        noticeIo.execute { try { HostNotifications(context).cancel(id) } finally { result.finish() } }
    }
}
