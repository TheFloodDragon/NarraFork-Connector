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
import java.util.ArrayDeque
import java.util.Locale
import java.util.concurrent.Executors

internal val noticeIo = Executors.newSingleThreadExecutor { r -> Thread(r, "connector-notices").apply { isDaemon = true } }

internal object NoticeId {
    const val OPEN = "dev.narrafork.connector.OPEN."
    const val DECIDE = "dev.narrafork.connector.DECIDE."
    const val DISMISS = "dev.narrafork.connector.DISMISS."
    const val APPROVE = "dev.narrafork.connector.APPROVE."
    const val DENY = "dev.narrafork.connector.DENY."
    fun valid(value: String) = value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' }
fun parse(action: String?, prefix: String = OPEN) = action?.takeIf { it.startsWith(prefix) }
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
    val controls = setOf("notifyServer","notifyOutline","notifyPlan","notifyDone","notifyWaiting","notifyChat","sound","allowApprove") + quickKeys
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
private val spent get() = app.getSharedPreferences("nf.host.notification-decisions.v1",Context.MODE_PRIVATE)
@Volatile private var postingAllowed = false
@Volatile private var version = 0L
internal val deliveryVersion get() = version
private fun t(zh: String,en: String) = if(app.resources.configuration.locales[0]?.language==Locale.CHINESE.language)zh else en
fun ensureChannel() {
    runCatching {
        if(manager.getNotificationChannel("nf.web.tasks.v1")!=null)manager.deleteNotificationChannel("nf.web.tasks.v1")
        for ((id,name) in listOf(CHANNEL to t("收件箱提醒","Inbox alerts"),APPROVALS to t("待处理决定","Pending decisions"),SILENT to t("静默收件箱","Silent inbox"))) {
            manager.createNotificationChannel(NotificationChannel(id,name,if(id==SILENT)NotificationManager.IMPORTANCE_LOW else NotificationManager.IMPORTANCE_DEFAULT).apply {
                lockscreenVisibility=Notification.VISIBILITY_SECRET;setShowBadge(false)
                if(id==SILENT){setSound(null,null);enableVibration(false)}
            })
        }
    }
}
/** Only explicit settings gestures request permission, never jobs or publication. */
    fun requestPermission(activity: Activity) {
        ensureChannel()
        if (Build.VERSION.SDK_INT >= 33 && !hasPermission())
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), PERMISSION_REQUEST)
    }

    private fun hasPermission() = Build.VERSION.SDK_INT < 33 ||
        app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED
    fun permissionGranted(): Boolean = attempt(false) { hasPermission() && manager.areNotificationsEnabled() }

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
        if (!index.getBoolean(ENABLED,false)) return@attempt false
        val quickContent = NoticeContent.parse(item, app.resources.configuration.locales[0]?.language == Locale.CHINESE.language)
        if (quickContent.quick != null) return@attempt post(server.id,item.optString("actionId"),item.opt("sound")==true,server.epoch,quickContent)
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
        setPostingAllowed(unlocked() && index.getBoolean(ENABLED,false))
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

    /** Consume durably before the handoff; only this explicit button, never body or dismissal, decides. */
    internal fun recordDecision(action: String?): Boolean = attempt(false) {
        val id = NoticeId.parse(action, NoticeId.DECIDE) ?: return@attempt false
        if (!index.getBoolean(ENABLED, false) || !permissionGranted() || !unlocked() || spent.contains(id) || decisions.size >= MAX_PENDING_DECISIONS ||
            spent.all.size >= MAX_SPENT_DECISIONS) return@attempt false
        val binding = index.getString(NoticeId.decisionKey(id), null) ?: return@attempt false
        val decision = NoticeDecision.parse(id, binding, SystemClock.elapsedRealtime()) ?: return@attempt false
        if (active(decision.noticeId) == null || index.getString(NoticeId.ownerKey(decision.noticeId), null) !=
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

    private fun removeQuick(noticeId: String) {
        val id = index.getString(NoticeId.quickKey(noticeId), null) ?: return
        if (NoticeId.valid(id)) decideIntent(id, PendingIntent.FLAG_NO_CREATE)?.cancel()
        check(index.edit().remove(NoticeId.quickKey(noticeId)).remove(NoticeId.decisionKey(id)).commit())
    }

    fun cancel(actionId: String): Boolean = attempt(false) {
        if (!NoticeId.valid(actionId)) return@attempt false
        grants.remove(actionId); choices.remove(actionId)
        removeCard(actionId); removeQuick(actionId)
        index.edit().remove(NoticeId.ownerKey(actionId)).remove(NoticeId.waitingKey(actionId)).commit()
    }
    /** Presentation cancellation never marks the server's pending item handled. */
    fun withdrawAll(): Boolean = attempt(false) {
        version++; decisions.clear(); grants.clear(); choices.clear()
        index.all.keys.filter { it.startsWith("posted.") }.map { cancel(it.substringAfter('.')) }.all { it }
    }
    fun withdrawServer(serverId: String): Boolean = attempt(false) {
        version++
        val owner = SecretScope.serverHash(serverId)
        decisions.removeIf { it.serverId == serverId }
        index.all.filter { (key, value) -> key.startsWith("posted.") && value is String && NoticeId.epochOf(value, owner) != null }
            .keys.map { cancel(it.substringAfter('.')) }.all { it }
    }
    internal fun withdraw(server: Server) = attempt(false) {
        val binding = NoticeId.binding(SecretScope.serverHash(server.id), server.epoch)
        index.all.filter { it.key.startsWith("posted.") && it.value == binding }.keys.map { cancel(it.substringAfter('.')) }.all { it }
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

    internal fun revokeChoices() = synchronized(LOCK) { grants.clear(); choices.clear(); decisions.clear(); version++ }

    private inline fun <T> attempt(failure: T, run: () -> T): T = synchronized(LOCK) {
        try { run() } catch (_: Exception) { failure }
    }

private data class Grant(val server: Server,val binding: String,val label: String,val expires: Long)
companion object {
    private const val ENABLED = "systemNotifications"
    private const val CHANNEL = "nf.inbox.v1"
    private const val APPROVALS = "nf.inbox.approvals.v1"
    private const val SILENT = "nf.inbox.silent.v1"
    internal const val PERMISSION_REQUEST = 0x2314
    private const val NOTIFICATION_ID = 1
    private const val MAX_INDEX_ENTRIES = 2048
    private const val MAX_SPENT_DECISIONS = 512
    private const val MAX_PENDING_DECISIONS = 8
    private val LOCK = Any()
    private val decisions = ArrayDeque<NoticeDecision>()
    private val grants = mutableMapOf<String,Grant>()
    private val choices = mutableMapOf<String,NoticeOpen>()
}
}
/** Private one-shot PendingIntents only; never an exported command or a restored write queue. */
class NotificationOpenActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(null)
        if (savedInstanceState != null) { finish(); return }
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

/** Dismissal only removes OS handles; it never approves or marks a server item read. */
class NotificationDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = NoticeId.parse(intent.action, NoticeId.DISMISS) ?: return
        val result = goAsync()
        noticeIo.execute { try { HostNotifications(context).dismiss(id) } finally { result.finish() } }
    }
}
