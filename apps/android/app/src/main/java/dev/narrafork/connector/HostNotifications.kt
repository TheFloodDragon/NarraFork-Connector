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
import android.os.UserManager
import java.util.concurrent.Executors

private val noticeIo = Executors.newSingleThreadExecutor()

internal object NoticeId {
    const val OPEN = "dev.narrafork.connector.OPEN."
    const val DISMISS = "dev.narrafork.connector.DISMISS."
    fun valid(value: String) = value.length == 32 && value.all { it in '0'..'9' || it in 'a'..'f' }
    fun parse(action: String?) = action?.takeIf { it.startsWith(OPEN) }?.substring(OPEN.length)?.takeIf(::valid)
    fun ownerKey(id: String) = "posted.$id"
    fun waitingKey(id: String) = "opened.$id"
    fun binding(hash: String, epoch: Long) = "$hash:$epoch"
    fun epochOf(binding: String, hash: String): Long? {
        if (!binding.startsWith("$hash:")) return null
        val value = binding.substringAfter(':')
        return value.toLongOrNull()?.takeIf { it >= 0 && it.toString() == value }
    }
}

/** The Rust inbox is authoritative. This index contains neither routes nor user/event text.
 * Persist the inbox & action binding before post; verify them again after takePendingAction. */
class HostNotifications(context: Context) {
    private val app = context.applicationContext
    private val manager get() = requireNotNull(app.getSystemService(NotificationManager::class.java))
    private val index get() = app.getSharedPreferences("nf.host.notifications.v1", Context.MODE_PRIVATE)
    private val retired get() = app.getSharedPreferences("nf.host.notification-retirements.v1", Context.MODE_PRIVATE)

    fun ensureChannel() {
        manager.createNotificationChannel(NotificationChannel(CHANNEL, "收件箱提醒", NotificationManager.IMPORTANCE_DEFAULT).apply {
            description = "提醒打开本机收件箱"
            lockscreenVisibility = Notification.VISIBILITY_SECRET
            setShowBadge(false)
        })
        manager.createNotificationChannel(NotificationChannel(SILENT, "静默收件箱", NotificationManager.IMPORTANCE_LOW).apply {
            lockscreenVisibility = Notification.VISIBILITY_SECRET
            setSound(null, null); enableVibration(false); setShowBadge(false)
        })
    }

    /** Only call from a visible, explicit notification settings gesture. Never prompt in post(). */
    fun requestPermission(activity: Activity) {
        ensureChannel()
        if (Build.VERSION.SDK_INT >= 33 && !hasPermission()) {
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), PERMISSION_REQUEST)
        }
    }

    private fun hasPermission() = Build.VERSION.SDK_INT < 33 ||
        app.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun unlocked() = app.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
        app.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true

    @SuppressLint("MissingPermission") // Explicitly checked below; denial never drops an inbox item.
    fun post(serverId: String, actionId: String, sound: Boolean = false, epoch: Long = 0L): Boolean = attempt(false) {
        if (!NoticeId.valid(actionId) || !hasPermission() || !unlocked() || !manager.areNotificationsEnabled()) return@attempt false
        ensureChannel()
        val channel = manager.getNotificationChannel(if (sound) CHANNEL else SILENT) ?: return@attempt false
        if (channel.importance == NotificationManager.IMPORTANCE_NONE ||
            (!sound && (channel.sound != null || channel.shouldVibrate()))) return@attempt false
        val owner = SecretScope.serverHash(serverId)
        if (!SecretScope.canUse(epoch, retired.getLong(owner, -1))) return@attempt false
        val binding = NoticeId.binding(owner, epoch)
        val idKey = NoticeId.ownerKey(actionId)
        check(index.getString(idKey, binding) == binding && !index.contains(NoticeId.waitingKey(actionId)))
        if (!index.contains(idKey) && index.all.size >= MAX_INDEX_ENTRIES) return@attempt false
        // Durable index before notify: process death never leaves a posted but unowned reminder.
        check(index.edit().putString(idKey, binding).commit())
        val pending = checkNotNull(pending(actionId, 0))
        val note = Notification.Builder(app, channel.id)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle("NarraFork").setContentText("打开收件箱查看提醒")
            .setVisibility(Notification.VISIBILITY_SECRET).setLocalOnly(true).setOnlyAlertOnce(true)
            .setShowWhen(false).setAutoCancel(true).setContentIntent(pending).setDeleteIntent(dismissIntent(actionId, 0)).build()
        manager.notify(actionId, NOTIFICATION_ID, note)
        true
    }

    private fun pending(id: String, flags: Int): PendingIntent? {
        val intent = Intent(app, NotificationOpenActivity::class.java).setAction(NoticeId.OPEN + id)
        return PendingIntent.getActivity(app, 0, intent,
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_ONE_SHOT or flags)
    }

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

    /** One-shot handoff after unlock. Not evidence of ownership, recency, or canAct. */
    fun takePendingAction(): String? = attempt(null) {
        if (!unlocked()) return@attempt null
        val id = index.all.keys.asSequence().filter { it.startsWith("opened.") }.map { it.substringAfter('.') }
            .firstOrNull { NoticeId.valid(it) && active(it) } ?: return@attempt null
        if (cancel(id)) id else null
    }

    fun cancel(actionId: String): Boolean = attempt(false) {
        if (!NoticeId.valid(actionId)) return@attempt false
        manager.cancel(actionId, NOTIFICATION_ID)
        pending(actionId, PendingIntent.FLAG_NO_CREATE)?.cancel()
        dismissIntent(actionId, PendingIntent.FLAG_NO_CREATE)?.cancel()
        index.edit().remove(NoticeId.ownerKey(actionId)).remove(NoticeId.waitingKey(actionId)).commit()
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

    private inline fun <T> attempt(failure: T, run: () -> T): T = synchronized(LOCK) {
        try { run() } catch (_: Exception) { failure }
    }

    private companion object {
        const val CHANNEL = "nf.inbox.v1"
        const val SILENT = "nf.inbox.silent.v1"
        const val PERMISSION_REQUEST = 0x2314
        const val NOTIFICATION_ID = 1 // The full opaque tag, not its hash, identifies each reminder.
        const val MAX_INDEX_ENTRIES = 512
        val LOCK = Any()
    }
}

/** Non-exported activity reached only by an immutable PendingIntent. Never routes caller data
 * through the exported launcher; it merely wakes the app after the private handoff is durable. */
class NotificationOpenActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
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

/** User dismissal only retires the OS activation handle. It is never a business read/dismiss. */
class NotificationDismissReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val id = intent.action?.takeIf { it.startsWith(NoticeId.DISMISS) }?.substring(NoticeId.DISMISS.length) ?: return
        if (!NoticeId.valid(id)) return
        val result = goAsync()
        noticeIo.execute { try { HostNotifications(context).cancel(id) } finally { result.finish() } }
    }
}
