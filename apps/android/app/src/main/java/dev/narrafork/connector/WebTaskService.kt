package dev.narrafork.connector

import android.Manifest
import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.PowerManager
import android.os.RemoteException
import android.os.SystemClock
import android.os.UserManager
import android.view.View
import java.util.Locale
import java.util.UUID

/** A lease on a user-visible foreground service, not a command to open or restore a document. */
class WebTaskService : Service() {
    companion object {
        private const val CHANNEL = "nf.web.tasks.v1"
        private const val NOTICE_ID = 0x4e4657
        private const val BEGIN = "dev.narrafork.connector.web.BEGIN"
        private const val TOKEN = "generation"
        private const val CLIENT = "caller"
        private const val DEADLINE = "deadline"
        private const val START_WINDOW_MS = 10_000L
        private const val OFFER = 1
        private const val ACCEPT = 2
        private const val READY = 3
        private const val STOP = 4
        private const val DENIED = 5
        private const val USER_CLOSE = 6
        private val main = Handler(Looper.getMainLooper())
        private val clients = mutableMapOf<String, Client>() // caller's main looper; never persisted
        @Volatile private var service: WebTaskService? = null // owner process only

        /** Dispatch while the Activity is still visible, not from an async page/network callback. */
        fun begin(activity: Activity, token: String, onReady: () -> Unit, onStopped: () -> Unit, onDenied: () -> Unit) =
            beginForRendering(activity, token, onReady, onStopped, onDenied, onStopped)

        fun beginForRendering(activity: Activity, token: String, onReady: () -> Unit, onStopped: () -> Unit,
                              onDenied: () -> Unit, onUserClose: () -> Unit) {
            if (Looper.myLooper() != Looper.getMainLooper()) { main.post(onDenied); return }
            if (!opaqueId.matches(token) || clients.containsKey(token)) { onDenied(); return }
            if (!unlocked(activity)) {
                if (!BrowserEdition.bundled) BrowserEdition.ownerStopped(activity.applicationContext, token)
                onStopped(); return
            }
            val window = activity.window.peekDecorView()
            if (activity.isFinishing || activity.isDestroyed || window?.isAttachedToWindow != true ||
                window.windowVisibility != View.VISIBLE || !canNotify(activity, create = true)) {
                onDenied(); return
            }
            val client = Client(token, SystemClock.elapsedRealtime() + START_WINDOW_MS, onReady, onStopped, onDenied, onUserClose)
            clients[token] = client
            main.postDelayed(client.timeout, START_WINDOW_MS)
            val started = try {
                activity.startForegroundService(Intent(activity, WebTaskService::class.java).setAction(BEGIN)
                    .putExtras(Bundle().apply {
                        putString(TOKEN, token); putBinder(CLIENT, client.pipe.binder); putLong(DEADLINE, client.deadline)
                    })) != null
            } catch (_: RuntimeException) { false } // includes API 31+ start restrictions and SecurityException
            if (!started) client.finish(DENIED)
        }

        /** Contact only an existing local lease or its Binder. Never start/bind a service to stop it. */
        fun end(context: Context, token: String) {
            if (Looper.myLooper() != Looper.getMainLooper()) { main.post { end(context.applicationContext, token) }; return }
            service?.let { owner -> owner.slots[token]?.let { owner.remove(it, STOP) } }
            clients[token]?.let { client -> client.finish(STOP, cancel = true) }
        }

        /** Only the process actually running the page can query a grant. Also checks the lock before a queued broadcast. */
        fun isLive(token: String): Boolean {
            val owner = service ?: return false
            if (owner.grants[token]?.isBinderAlive != true) return false
            return owner.permitted()
        }

        /** Manager-side check before an IPC presentation; the owner still checks isLive before use. */
        fun holdsGrant(token: String): Boolean = Looper.myLooper() == Looper.getMainLooper() &&
            clients[token]?.let { it.ready == null && it.owner?.binder?.isBinderAlive == true } == true

        /** Pins a pending handoff as well as a grant; this is NOT permission to open a page. */
        fun hasLiveTask(): Boolean = service?.hasHandoffs == true

        private fun send(to: Messenger?, what: Int, from: Messenger? = null): Boolean = try {
            if (to == null) false else { to.send(Message.obtain(null, what).apply { replyTo = from }); true }
        } catch (_: RemoteException) { false }

        private fun unlocked(context: Context): Boolean = try {
            context.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
                context.getSystemService(PowerManager::class.java)?.isInteractive == true &&
                context.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true
        } catch (_: RuntimeException) { false }

        private fun zh(context: Context) = context.resources.configuration.locales[0]?.language == Locale.CHINESE.language

        private fun canNotify(context: Context, create: Boolean = false): Boolean = try {
            val nm = requireNotNull(context.getSystemService(NotificationManager::class.java))
            if (create) nm.createNotificationChannel(NotificationChannel(CHANNEL,
                if (zh(context)) "网页任务" else "Web page tasks", NotificationManager.IMPORTANCE_LOW).apply {
                lockscreenVisibility = Notification.VISIBILITY_SECRET
                setSound(null, null); enableVibration(false); setShowBadge(false)
            })
            val channel = nm.getNotificationChannel(CHANNEL)
            (Build.VERSION.SDK_INT < 33 || context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) &&
                nm.areNotificationsEnabled() && channel != null && channel.importance != NotificationManager.IMPORTANCE_NONE &&
                (Build.VERSION.SDK_INT < 28 || channel.group == null || nm.getNotificationChannelGroup(channel.group)?.isBlocked == false)
        } catch (_: RuntimeException) { false }
    }

    /** One independent return address per generation. A cancelled/expired caller cannot accept a late offer. */
    private class Client(val token: String, val deadline: Long, var ready: (() -> Unit)?,
                         var stopped: (() -> Unit)?, var denied: (() -> Unit)?, var userClose: (() -> Unit)?) {
        val pipe = Messenger(Handler(Looper.getMainLooper()) { message -> receive(message); true })
        var owner: Messenger? = null
        val death = IBinder.DeathRecipient { main.post { finish(STOP) } }
        val timeout = Runnable { finish(DENIED, cancel = true) }

        private fun receive(message: Message) {
            val from = message.replyTo
            if (clients[token] !== this) { if (message.what == OFFER || message.what == READY) send(from, STOP); return }
            when (message.what) {
                OFFER -> {
                    if (from == null || owner != null) return
                    if (SystemClock.elapsedRealtime() >= deadline) { send(from, STOP); finish(DENIED); return }
                    owner = from
                    try { from.binder.linkToDeath(death, 0) } catch (_: RemoteException) { finish(STOP); return }
                    if (!send(from, ACCEPT)) finish(STOP)
                }
                READY -> {
                    if (from == null || from.binder != owner?.binder || ready == null) return
                    if (!from.binder.isBinderAlive) { finish(STOP); return }
                    if (SystemClock.elapsedRealtime() >= deadline) { finish(DENIED, cancel = true); return }
                    main.removeCallbacks(timeout)
                    val callback = ready; ready = null; denied = null
                    callback?.invoke()
                }
                STOP, DENIED -> if (owner == null || from?.binder == owner?.binder) finish(message.what)
                USER_CLOSE -> if (owner != null && from?.binder == owner?.binder) finish(USER_CLOSE)
            }
        }

        fun finish(result: Int, cancel: Boolean = false) {
            if (!clients.remove(token, this)) return
            main.removeCallbacks(timeout)
            if (cancel) send(owner, STOP)
            owner?.binder?.let { runCatching { it.unlinkToDeath(death, 0) } }; owner = null
            val callback = when {
                result == USER_CLOSE -> userClose
                result == DENIED && ready != null -> denied
                else -> stopped
            }
            ready = null; stopped = null; denied = null; userClose = null
            callback?.invoke()
        }
    }

    private inner class Slot(val token: String, val client: Messenger, val deadline: Long) {
        var granted = false
        val pipe = Messenger(Handler(Looper.getMainLooper()) { message ->
            if (slots[token] === this) when (message.what) {
                ACCEPT -> accept(this)
                STOP -> remove(this, STOP)
            }
            true
        })
        val death = IBinder.DeathRecipient { main.post { remove(this, STOP) } }
        val timeout = Runnable { remove(this, DENIED) }
    }

    private val slots = mutableMapOf<String, Slot>()
    @Volatile private var grants: Map<String, IBinder> = emptyMap()
    @Volatile private var hasHandoffs = false
    private var lastStart = 0
    private var destroying = false
    private var systemRegistered = false
    private var stopRegistered = false
    private val stopAction by lazy { "$packageName.web.STOP.${UUID.randomUUID()}" }
    private var noticeGeneration: String? = null
    private var stopIntent: PendingIntent? = null
    private var requestCode = 0

    // API 26–28 lack at least one of the block-state broadcasts. Only audit while a lease
    // exists. This main-looper timer cannot wake the device and never touches page/network state.
    private val legacyPolicyCheck = object : Runnable {
        override fun run() {
            if (slots.isEmpty()) return
            if (!permitted()) removeAll(STOP) else main.postDelayed(this, 1_000L)
        }
    }

    private val stopReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == stopAction && intent.`package` == packageName && noticeGeneration != null &&
                intent.getStringExtra(TOKEN) == noticeGeneration) removeAll(USER_CLOSE)
        }
    }
    private val systemReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == Intent.ACTION_SCREEN_OFF || intent.action == Intent.ACTION_USER_BACKGROUND || !permitted()) removeAll(STOP)
        }
    }

    override fun onCreate() {
        super.onCreate()
        service = this
        try {
            register(systemReceiver, IntentFilter().apply {
                addAction(Intent.ACTION_SCREEN_OFF); addAction(Intent.ACTION_SCREEN_ON); addAction(Intent.ACTION_USER_BACKGROUND)
                if (Build.VERSION.SDK_INT >= 28) {
                    addAction(NotificationManager.ACTION_NOTIFICATION_CHANNEL_BLOCK_STATE_CHANGED)
                    addAction(NotificationManager.ACTION_NOTIFICATION_CHANNEL_GROUP_BLOCK_STATE_CHANGED)
                }
                if (Build.VERSION.SDK_INT >= 29) addAction(NotificationManager.ACTION_APP_BLOCK_STATE_CHANGED)
            }, null)
            systemRegistered = true
            register(stopReceiver, IntentFilter(stopAction), "$packageName.permission.STOP_WEB_TASK")
            stopRegistered = true
        } catch (_: RuntimeException) { /* A missing lock listener or stop control forbids any grant. */ }
    }

    @Suppress("DEPRECATION")
    private fun register(receiver: BroadcastReceiver, filter: IntentFilter, permission: String?) {
        if (Build.VERSION.SDK_INT >= 33) registerReceiver(receiver, filter, permission, null, Context.RECEIVER_NOT_EXPORTED)
        else registerReceiver(receiver, filter, permission, null)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        lastStart = startId
        val extras = intent?.extras
        val binder = extras?.getBinder(CLIENT)
        val token = extras?.getString(TOKEN)
        val deadline = extras?.getLong(DEADLINE) ?: 0L
        if (intent?.action != BEGIN || token == null || !opaqueId.matches(token) || binder == null) {
            stopIfEmpty(); return START_NOT_STICKY
        }
        val slot = Slot(token, Messenger(binder), deadline)
        if (flags and (START_FLAG_REDELIVERY or START_FLAG_RETRY) != 0) {
            if (slots.isEmpty()) publish() // discharge any FGS obligation, never reconstruct a grant
            reject(slot, STOP); stopIfEmpty(); return START_NOT_STICKY
        }
        val locked = !unlocked(this)
        val now = SystemClock.elapsedRealtime()
        val admit = !locked && systemRegistered && stopRegistered && binder.isBinderAlive &&
            deadline > now && deadline - now <= START_WINDOW_MS && !slots.containsKey(token) &&
            (!BrowserEdition.bundled || slots.isEmpty()) && BrowserEdition.canStartTask(this, token)
        if (admit) {
            if (slots.isEmpty() && Build.VERSION.SDK_INT <= 28) main.postDelayed(legacyPolicyCheck, 1_000L)
            slots[token] = slot; hasHandoffs = true
        }
        // Even a just-cancelled startForegroundService needs its foreground obligation discharged.
        // This provisional notice conveys no page grant. Only a still-live caller can accept it.
        val visible = publish() && permitted()
        if (!visible || locked) {
            val reason = if (locked || !unlocked(this)) STOP else DENIED
            if (admit) detach(slot, reason) else reject(slot, reason)
            removeAll(STOP)
        } else if (!admit) {
            reject(slot, DENIED); stopIfEmpty()
        } else {
            try {
                binder.linkToDeath(slot.death, 0)
                if (send(slot.client, OFFER, slot.pipe)) main.postDelayed(slot.timeout, (deadline - SystemClock.elapsedRealtime()).coerceAtLeast(0L))
                else remove(slot, STOP)
            } catch (_: RemoteException) { remove(slot, STOP) }
        }
        return START_NOT_STICKY
    }

    private fun permitted() = unlocked(this) && canNotify(this) && systemRegistered && stopRegistered

    private fun accept(slot: Slot) {
        if (slot.granted) return
        if (!permitted()) { removeAll(STOP); return }
        if (SystemClock.elapsedRealtime() >= slot.deadline || !BrowserEdition.canStartTask(this, slot.token)) { remove(slot, DENIED); return }
        if (!slot.client.binder.isBinderAlive) { remove(slot, STOP); return }
        slot.granted = true
        main.removeCallbacks(slot.timeout)
        grants = grants + (slot.token to slot.client.binder)
        if (!send(slot.client, READY, slot.pipe)) remove(slot, STOP)
    }

    private fun reject(slot: Slot, reason: Int) {
        if ((reason != DENIED || BrowserEdition.bundled) && !slots.containsKey(slot.token)) BrowserEdition.ownerStopped(this, slot.token)
        send(slot.client, reason, slot.pipe)
    }

    private fun detach(slot: Slot, reason: Int) {
        if (!slots.remove(slot.token, slot)) return
        grants = grants - slot.token; hasHandoffs = slots.isNotEmpty()
        main.removeCallbacks(slot.timeout)
        runCatching { slot.client.binder.unlinkToDeath(slot.death, 0) }
        // The browser is in this process. Quiesce it before telling the manager, even if IPC died.
        reject(slot, if (slot.granted && reason != USER_CLOSE) STOP else reason)
    }

    private fun remove(slot: Slot, reason: Int) {
        if (slots[slot.token] !== slot) return
        detach(slot, reason)
        if (slots.isEmpty()) stopIfEmpty()
        else if (!publish() || !permitted()) removeAll(STOP)
    }

    private fun removeAll(reason: Int) {
        slots.values.toList().forEach { detach(it, reason) }
        stopIfEmpty()
    }

    private fun stopIfEmpty() {
        if (slots.isNotEmpty()) return
        main.removeCallbacks(legacyPolicyCheck)
        noticeGeneration = null; stopIntent?.cancel(); stopIntent = null
        stopForeground(STOP_FOREGROUND_REMOVE)
        if (!destroying && lastStart != 0) stopSelfResult(lastStart)
    }

    @Suppress("DEPRECATION")
    private fun publish(): Boolean {
        val generation = UUID.randomUUID().toString()
        val stop = try {
            PendingIntent.getBroadcast(this, ++requestCode, Intent(stopAction).setPackage(packageName)
                .addFlags(Intent.FLAG_RECEIVER_REGISTERED_ONLY).putExtra(TOKEN, generation),
                PendingIntent.FLAG_ONE_SHOT or PendingIntent.FLAG_IMMUTABLE)
        } catch (_: RuntimeException) { return false }
        return try {
            val chinese = zh(this)
            val note = Notification.Builder(this, CHANNEL).setSmallIcon(android.R.drawable.ic_menu_view)
                .setContentTitle(applicationInfo.loadLabel(packageManager))
                .setContentText(if (chinese) "网页任务正在运行" else "Web page tasks are running")
                .setOngoing(true).setOnlyAlertOnce(true).setLocalOnly(true).setShowWhen(false)
                .setVisibility(Notification.VISIBILITY_SECRET).setCategory(Notification.CATEGORY_SERVICE)
                .setDeleteIntent(stop).addAction(android.R.drawable.ic_menu_close_clear_cancel,
                    if (chinese) "关闭所有当前网页" else "Close all current pages", stop)
                .apply {
                    if (Build.VERSION.SDK_INT >= 31) setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
                }.build()
            if (Build.VERSION.SDK_INT >= 34) startForeground(NOTICE_ID, note, ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE)
            else startForeground(NOTICE_ID, note)
            val previous = stopIntent
            noticeGeneration = generation; stopIntent = stop; previous?.cancel()
            true
        } catch (_: RuntimeException) { stop.cancel(); false }
    }

    override fun onTaskRemoved(rootIntent: Intent?) { removeAll(STOP); super.onTaskRemoved(rootIntent) }
    override fun onTimeout(startId: Int) { removeAll(STOP) }
    override fun onTimeout(startId: Int, fgsType: Int) { removeAll(STOP) }
    override fun onDestroy() {
        destroying = true
        if (service === this) service = null
        removeAll(STOP)
        if (stopRegistered) unregisterReceiver(stopReceiver)
        if (systemRegistered) unregisterReceiver(systemReceiver)
        super.onDestroy()
    }
}
