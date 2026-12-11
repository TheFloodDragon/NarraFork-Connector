package dev.narrafork.connector

import android.app.Activity
import android.content.Context

/** Edition boundary: the ordinary app never resolves or initializes the bundled engine. */
internal object BrowserEdition {
    const val bundled = false
    const val label = "NarraFork"

    fun claim(): Long = WebViewNetwork.claim()
    fun release(owner: Long) = WebViewNetwork.release(owner)
    fun ready(owner: Long): Boolean = WebViewNetwork.ready(owner)
    fun configure(context: Context, owner: Long, proxy: HostProxy, done: (String?) -> Unit) =
        WebViewNetwork.ensure(owner, proxy, done)
    fun available(): Boolean = SitePane.available()
    fun sweep(context: Context) = SitePane.sweepTemporary()
    fun beginPage(activity: Activity, token: String, mode: WebBackgroundMode, warm: Boolean,
                  onReady: () -> Unit, onEnded: () -> Unit, onDenied: () -> Unit) = onDenied()
    fun holdsPageGrant(token: String): Boolean = false
    fun pageEngineIdle(context: Context): Boolean = true
    fun updatePage(token: String, mode: WebBackgroundMode, warm: Boolean) = Unit
    fun open(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy): Boolean = false
    fun stage(activity: Activity, server: Server, servers: List<Server>, proxy: HostProxy, token: String) = false
    fun present(activity: Activity, token: String) = false
    fun canStartTask(context: Context, token: String) = true
    fun stopTask(context: Context, token: String) = Unit
    private val observers = mutableMapOf<String, (Boolean) -> Unit>() // manager and service share the UI looper
    fun observeTask(context: Context, token: String, listener: (Boolean) -> Unit): () -> Unit {
        check(opaqueId.matches(token) && token !in observers)
        observers[token] = listener
        return { observers.remove(token, listener) }
    }
    fun ownerStopped(context: Context, token: String) { observers.remove(token)?.invoke(false) }
    fun clear(context: Context, profile: String, done: (Boolean) -> Unit) =
        done(SitePane.deletePrivate(profile))
    fun requestClose(context: Context, profile: String? = null) = Unit
    fun showInfo(activity: Activity) = Unit
}
