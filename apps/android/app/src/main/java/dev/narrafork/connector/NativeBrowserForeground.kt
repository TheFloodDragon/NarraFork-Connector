package dev.narrafork.connector

/** Short native-only foreground evidence from another Activity in this application.
 * No webpage/JSON can create a claim. The Binder adapter must freshly prove its visible,
 * unlocked, private top document before each renewal. This changes device facts only,
 * never manager visibility, background permission, selected panes or account authority. */
internal class NativeBrowserForeground {
    data class Key(val serverId: String, val profile: String, val epoch: Long, val mount: String,
                   val launch: String, val document: Long, val nonce: String)
    private data class Claim(val key: Key, val expires: Long)
    private var claim: Claim? = null
    private var lastTime = -1L

    private fun advance(now: Long): Boolean {
        if (now < 0 || now < lastTime) { claim = null; return false }
        lastTime = now
        if (claim?.expires?.let { now >= it } == true) claim = null
        return true
    }
    // A late heartbeat must never resurrect a revoked or expired foreground claim.
    fun renew(key: Key, now: Long): Boolean = holds(key, now) && claim(key, now)
    fun claim(key: Key, now: Long): Boolean {
        if (!advance(now) || !opaqueId.matches(key.serverId) || !opaqueId.matches(key.profile) ||
            !opaqueId.matches(key.launch) || !opaqueId.matches(key.nonce) || key.document <= 0 ||
            key.epoch !in 1L..9007199254740991L || MountPolicy.parse(key.mount) == null || now > Long.MAX_VALUE - TTL) return false
        if (claim?.key?.let { it != key } == true) return false
        claim = Claim(key, now + TTL)
        return true
    }
    fun holds(key: Key, now: Long): Boolean = advance(now) && claim?.key == key
    fun key(now: Long): Key? = if (advance(now)) claim?.key else null
    fun revoke(key: Key): Boolean {
        if (claim?.key != key) return false
        claim = null; return true
    }
    fun clear() { claim = null }
    companion object { const val TTL = 1_500L }
}
