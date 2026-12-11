package dev.narrafork.connector

import android.app.Activity
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.ServiceConnection
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.Message
import android.os.Messenger
import android.os.Process
import android.os.SystemClock
import android.view.View
import java.util.UUID

/** One in-memory, exact-generation page grant between the manager and the bundled browser. */
internal object EmbeddedPageBinding {
    private const val TOKEN = "nonce"
    private const val REVISION = "revision"
    private const val CALLER = "caller"
    private const val DEADLINE = "deadline"
    private const val TIMEOUT_MS = 10_000L
    private const val POLICY = 1
    private const val ACK = 2
    private const val END = 3
    private val main = Handler(Looper.getMainLooper())
    private val onMain get() = Looper.myLooper() == main.looper

    private var client: Client? = null // manager main Looper
    @Volatile private var slot: Slot? = null // browser main Looper writes; readers may only inspect a snapshot

    fun begin(activity: Activity, token: String, mode: WebBackgroundMode, warm: Boolean,
              onReady: () -> Unit, onEnded: () -> Unit, onDenied: () -> Unit) {
        if (!onMain) { main.post { onDenied() }; return }
        if (client != null || !opaqueId.matches(token) || !managerVisible(activity)) { onDenied(); return }
        // This is an application binding: hiding either Activity must not release an accepted page.
        Client(activity.applicationContext, token, Policy(mode, warm), onReady, onEnded, onDenied).also {
            client = it
            it.connect()
        }
    }

    fun update(token: String, mode: WebBackgroundMode, warm: Boolean) {
        if (!onMain) { main.post { update(token, mode, warm) }; return }
        client?.takeIf { it.token == token }?.update(Policy(mode, warm))
    }

    fun holdsGrant(token: String): Boolean = onMain && client?.let { it.token == token && it.live() } == true
    fun isLive(token: String): Boolean = livePolicy(token) != null
    fun hasHandoffs(): Boolean = slot != null
    fun mode(token: String): WebBackgroundMode = livePolicy(token)?.mode ?: WebBackgroundMode.OFF
    fun canWarm(token: String): Boolean = livePolicy(token)?.warm == true

    /** Revoke locally or tell an existing peer; never bind or start a service in order to stop it. */
    fun end(context: Context, token: String) {
        if (!opaqueId.matches(token)) return
        if (!onMain) {
            val app = context.applicationContext
            main.post { end(app, token) }
            return
        }
        slot?.takeIf { it.token == token }?.finish()
        client?.takeIf { it.token == token }?.finish(explicit = true)
    }

    private fun managerVisible(activity: Activity): Boolean = runCatching {
        val decor = activity.window.peekDecorView()
        activity is MainActivity && activity.ordinaryWebForeground && !activity.isFinishing && !activity.isDestroyed &&
            decor?.isAttachedToWindow == true && decor.windowVisibility == View.VISIBLE &&
            !EmbeddedProfiles.inBrowserProcess(activity) && EmbeddedPageOwner.unlocked(activity)
    }.getOrDefault(false)

    private fun livePolicy(token: String): Policy? {
        val current = slot?.takeIf { it.token == token } ?: return null
        val committed = current.committed ?: return null
        return committed.policy.takeIf { current.usable() && slot === current && current.committed === committed }
    }

    private fun bindAction(context: Context) = context.packageName + ".embedded.BIND_PAGE."
    private fun matchesSender(message: Message, peer: Messenger?): Boolean =
        peer != null && message.sendingUid == Process.myUid() && message.replyTo?.binder == peer.binder

    private fun matchesToken(message: Message, token: String): Boolean =
        runCatching { message.peekData()?.getString(TOKEN) == token }.getOrDefault(false)

    private data class Policy(val mode: WebBackgroundMode, val warm: Boolean)
    private data class Change(val revision: Long, val policy: Policy) {
        companion object {
            fun read(message: Message): Change? = runCatching {
                val revision = message.peekData()?.getLong(REVISION, 0L) ?: return null
                val mode = WebBackgroundMode.entries.getOrNull(message.arg1) ?: return null
                if (revision <= 0L || message.arg2 !in 0..1) return null
                Change(revision, Policy(mode, message.arg2 == 1))
            }.getOrNull()
        }
    }

    private fun send(to: Messenger, from: Messenger, what: Int, token: String, change: Change? = null): Boolean =
        runCatching {
            to.send(Message.obtain(null, what).apply {
                replyTo = from
                data = Bundle().apply {
                    putString(TOKEN, token)
                    if (change != null) putLong(REVISION, change.revision)
                }
                if (change != null) {
                    arg1 = change.policy.mode.ordinal
                    arg2 = if (change.policy.warm) 1 else 0
                }
            })
        }.isSuccess

    private class Client(private val app: Context, val token: String, private var desired: Policy,
                         private var onReady: (() -> Unit)?, private var onEnded: (() -> Unit)?,
                         private var onDenied: (() -> Unit)?) : ServiceConnection {
        private val component = ComponentName(app, EmbeddedPageBindingService::class.java)
        private val deadline = SystemClock.elapsedRealtime() + TIMEOUT_MS
        private val pipe = Messenger(Handler(main.looper) { receive(it); true })
        private val death = IBinder.DeathRecipient { main.post { finish() } }
        private val timeout = Runnable { finish() }
        private var peer: Messenger? = null
        private var revision = 0L
        private var pending: Change? = null
        private var accepted: Policy? = null
        private var ready = false

        fun connect() {
            main.postDelayed(timeout, TIMEOUT_MS)
            // A unique Intent filter gives each attempt its own onBind/onUnbind and Binder, even
            // if an old Android lifecycle callback arrives after a fresh manager attempt.
            val intent = Intent(bindAction(app) + UUID.randomUUID().toString().replace("-", ""))
                .setComponent(component).setPackage(app.packageName).putExtras(Bundle().apply {
                    putString(TOKEN, token); putBinder(CALLER, pipe.binder); putLong(DEADLINE, deadline)
                })
            if (!runCatching { app.bindService(intent, this, Context.BIND_AUTO_CREATE) }.getOrDefault(false)) finish()
        }

        override fun onServiceConnected(name: ComponentName, binder: IBinder) {
            if (client !== this) return
            if (name != component || peer != null || SystemClock.elapsedRealtime() >= deadline ||
                !EmbeddedPageOwner.unlocked(app) || !binder.isBinderAlive) { finish(); return }
            peer = Messenger(binder)
            if (runCatching { binder.linkToDeath(death, 0) }.isFailure) { finish(); return }
            sendPolicy()
        }

        // Do not allow Android to restore a binding after process death or package replacement.
        override fun onServiceDisconnected(name: ComponentName) = finish()
        override fun onBindingDied(name: ComponentName) = finish()
        override fun onNullBinding(name: ComponentName) = finish()

        fun live(): Boolean = ready && peer?.binder?.isBinderAlive == true && EmbeddedPageOwner.unlocked(app)

        fun update(value: Policy) {
            desired = value
            sendPolicy()
        }

        private fun sendPolicy() {
            val remote = peer ?: return
            if (pending != null || accepted == desired) return
            if (!EmbeddedPageOwner.unlocked(app)) { finish(); return }
            // Once granted, Android may freeze either background process. A delayed policy ACK
            // is not evidence of disconnection. Keep at most one change in flight and coalesce.
            val change = Change(++revision, desired)
            pending = change
            if (!send(remote, pipe, POLICY, token, change)) finish()
        }

        private fun receive(message: Message) {
            if (client !== this || !matchesSender(message, peer)) return
            if (!matchesToken(message, token)) { finish(); return }
            if (message.what == END) { finish(notifyPeer = false); return }
            val expected = pending
            if (message.what != ACK || expected == null || Change.read(message) != expected ||
                (!ready && SystemClock.elapsedRealtime() >= deadline) ||
                peer?.binder?.isBinderAlive != true || !EmbeddedPageOwner.unlocked(app)) {
                finish()
                return
            }
            pending = null
            accepted = expected.policy
            if (desired != accepted) {
                // Settings may change while we connect. Do not start STAGE with an older policy.
                sendPolicy()
            } else if (!ready) {
                ready = true
                main.removeCallbacks(timeout)
                val callback = onReady
                onReady = null
                onDenied = null
                callback?.invoke()
            }
        }

        fun finish(explicit: Boolean = false, notifyPeer: Boolean = true) {
            if (client !== this) return
            client = null
            main.removeCallbacks(timeout)
            peer?.let {
                if (notifyPeer) send(it, pipe, END, token)
                runCatching { it.binder.unlinkToDeath(death, 0) }
            }
            peer = null
            runCatching { app.unbindService(this) }
            val callback = if (ready || explicit) onEnded else onDenied
            onReady = null; onEnded = null; onDenied = null
            callback?.invoke()
        }
    }

    fun bind(service: EmbeddedPageBindingService, intent: Intent): IBinder? {
        if (slot != null || !EmbeddedProfiles.inBrowserProcess(service) || !canOffer(service)) return null
        val action = intent.action ?: return null
        val prefix = bindAction(service)
        if (intent.component != ComponentName(service, EmbeddedPageBindingService::class.java) ||
            intent.`package` != service.packageName || !action.startsWith(prefix) ||
            !opaqueId.matches(action.removePrefix(prefix))) return null
        val next = runCatching {
            val token = intent.getStringExtra(TOKEN) ?: return null
            val binder = intent.extras?.getBinder(CALLER) ?: return null
            val deadline = intent.getLongExtra(DEADLINE, 0L)
            val now = SystemClock.elapsedRealtime()
            if (!opaqueId.matches(token) || deadline !in (now + 1)..(now + TIMEOUT_MS) || !binder.isBinderAlive) return null
            Slot(service, action, token, Messenger(binder), deadline)
        }.getOrNull() ?: return null
        slot = next
        return if (next.watch()) next.pipe.binder else { next.finish(); null }
    }

    fun unbind(service: EmbeddedPageBindingService, intent: Intent?) {
        slot?.takeIf { it.service === service && it.action == intent?.action }?.finish()
    }

    fun destroy(service: EmbeddedPageBindingService) {
        slot?.takeIf { it.service === service }?.finish()
    }

    private fun canOffer(context: Context): Boolean = !EmbeddedBrowserProcess.claimed &&
        EmbeddedBrowserProcess.owner == null && EmbeddedPageOwner.unlocked(context)

    private class Slot(val service: EmbeddedPageBindingService, val action: String, val token: String,
                       private val caller: Messenger, private val deadline: Long) {
        private val app = service.applicationContext
        val pipe = Messenger(Handler(main.looper) { receive(it); true })
        @Volatile var committed: Change? = null
            private set
        private val death = IBinder.DeathRecipient { main.post { finish() } }
        private val timeout = Runnable { finish() }
        private var watching = false
        private val lockReceiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (intent.action == Intent.ACTION_SCREEN_OFF || intent.action == Intent.ACTION_USER_BACKGROUND) finish()
            }
        }

        @Suppress("DEPRECATION")
        fun watch(): Boolean = runCatching {
            val filter = IntentFilter(Intent.ACTION_SCREEN_OFF).apply { addAction(Intent.ACTION_USER_BACKGROUND) }
            if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(lockReceiver, filter, Context.RECEIVER_NOT_EXPORTED)
            else app.registerReceiver(lockReceiver, filter)
            watching = true
            caller.binder.linkToDeath(death, 0)
            main.postDelayed(timeout, (deadline - SystemClock.elapsedRealtime()).coerceAtLeast(0L))
        }.getOrDefault(false)

        fun usable(): Boolean = caller.binder.isBinderAlive && EmbeddedPageOwner.unlocked(app)

        private fun receive(message: Message) {
            if (slot !== this || !matchesSender(message, caller)) return
            if (!matchesToken(message, token) || message.what == END) { finish(); return }
            val next = if (message.what == POLICY) Change.read(message) else null
            val previous = committed
            if (next == null || next.revision != (previous?.revision ?: 0L) + 1 || !usable() ||
                (previous == null && (SystemClock.elapsedRealtime() >= deadline || !canOffer(app)))) {
                finish()
                return
            }
            committed = next
            if (previous == null) main.removeCallbacks(timeout)
            if (!send(caller, pipe, ACK, token, next)) { finish(); return }
            if (previous != null && previous.policy != next.policy) EmbeddedBrowserProcess.owner
                ?.takeIf { it.bound && it.token == token }?.renderPolicyChanged()
        }

        fun finish() {
            if (slot !== this) return
            slot = null
            val wasGranted = committed != null
            committed = null
            main.removeCallbacks(timeout)
            runCatching { caller.binder.unlinkToDeath(death, 0) }
            if (watching) runCatching { app.unregisterReceiver(lockReceiver) }
            val owner = EmbeddedBrowserProcess.owner
            if (wasGranted && owner?.bound == true && owner.token == token) owner.closeBrowser()
            else if (owner == null) EmbeddedProfiles.retireIdle(app, token)
            send(caller, pipe, END, token)
        }
    }
}

/** Android owns the lifetime of this ordinary binding. */
class EmbeddedPageBindingService : Service() {
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // A stray same-app start is not a grant and must not extend the bound lifetime.
        stopSelfResult(startId)
        return START_NOT_STICKY
    }
    override fun onBind(intent: Intent): IBinder? = EmbeddedPageBinding.bind(this, intent)
    override fun onUnbind(intent: Intent?): Boolean {
        EmbeddedPageBinding.unbind(this, intent)
        return false
    }
    override fun onDestroy() {
        EmbeddedPageBinding.destroy(this)
        super.onDestroy()
    }
}
