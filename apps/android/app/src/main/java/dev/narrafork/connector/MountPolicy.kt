package dev.narrafork.connector

import java.net.URI
import java.util.Locale

/** A navigation boundary, not an identity verifier. WebView remains the network owner. */
internal class MountPolicy private constructor(private val root: URI) {
    val origin: String =
        "${root.scheme.lowercase(Locale.ROOT)}://${root.rawAuthority.lowercase(Locale.ROOT)}"
    private val prefix = root.path.trimEnd('/') + "/"

    fun classify(target: String, neighbours: Collection<MountPolicy> = emptyList()): LinkKind {
        val uri = networkUri(target) ?: return LinkKind.BLOCK
        if (!sameOrigin(uri)) return LinkKind.EXTERNAL
        if (!contains(uri)) return LinkKind.BLOCK
        if (
            neighbours.any {
                it !== this &&
                    it.prefix.length > prefix.length &&
                    it.sameOrigin(uri) &&
                    it.contains(uri)
            }
        )
            return LinkKind.BLOCK
        val first = uri.path.removePrefix(prefix).substringBefore('/').lowercase(Locale.ROOT)
        return if (first in setOf("shared", "share", "public")) LinkKind.PUBLIC else LinkKind.OWN
    }

    /** A confirmed hand-off must never hand the current or another configured account to Android. */
    fun externalBrowserUrl(target: String, neighbours: Collection<MountPolicy>): URI? {
        val uri = networkUri(target) ?: return null
        if (classify(target, neighbours) != LinkKind.EXTERNAL || neighbours.any { it.sameOrigin(uri) }) return null
        // A native sign-in continuation may contain these, but it stays inside its original partition.
        if (sensitive(uri) || identityRoute(uri)) return null
        return uri
    }

    fun sameOrigin(uri: URI): Boolean =
        uri.scheme.equals(root.scheme, true) &&
            uri.host.equals(root.host, true) &&
            port(uri) == port(root)

    private fun contains(u: URI): Boolean =
        u.path.startsWith(prefix) || u.path == prefix.trimEnd('/')

    companion object {
        private val ambiguous = Regex("%(?:2f|5c|2e|25|00|3b|3f|23)", RegexOption.IGNORE_CASE)
        private val privateParameter = Regex("(?:^|[?&;])(?:code|state|ticket|token|access_token|id_token|refresh_token|authorization|password|secret|session|api_key)=", RegexOption.IGNORE_CASE)

        private fun sensitive(uri: URI) = listOfNotNull(uri.query, uri.fragment).any {
            privateParameter.containsMatchIn(it) || '%' in it && Regex("%[a-fA-F0-9]{2}").containsMatchIn(it)
        }
        private fun identityRoute(uri: URI) = identityRoute(uri.path.lowercase(Locale.ROOT))
        private fun identityRoute(path: String) = path.split('/').any {
            it in setOf("oauth", "oauth2", "authorize", "login", "logout", "signin", "sso", "callback", "auth")
        }

        /** A registered target is never external, even if its server is disconnected. */
        fun registeredMount(target: String, mounts: Collection<String>): String? {
            val uri = networkUri(target) ?: return null
            return mounts.mapNotNull { raw ->
                val candidate = parse(raw) ?: return@mapNotNull null
                if (candidate.sameOrigin(uri) && candidate.contains(uri)) raw to candidate.prefix.length else null
            }.maxByOrNull { it.second }?.first
        }

        /** Only ordinary first-party documents may cross to a new site binding. */
        fun siteLink(mount: String, target: String, mounts: Collection<String>): Boolean {
            val uri = networkUri(target) ?: return false
            val owner = parse(mount) ?: return false
            if (registeredMount(target, mounts) != mount || owner.classify(target) != LinkKind.OWN || sensitive(uri)) return false
            val path = uri.path.removePrefix(owner.prefix).lowercase(Locale.ROOT)
            return path.substringBefore('/') !in setOf("api", "assets", "static", "download") && !identityRoute(path)
        }

        /** An unrelated host or sibling path cannot change what the current document owns. */
        fun nestedMounts(mount: String, mounts: Collection<String>): Set<String> {
            val owner = parse(mount) ?: return emptySet()
            return mounts.filterTo(mutableSetOf()) { other ->
                val candidate = parse(other) ?: return@filterTo false
                candidate.prefix.length > owner.prefix.length && owner.sameOrigin(candidate.root) && owner.contains(candidate.root)
            }
        }
        /** External identity providers remain HTTPS-only. */
        fun secureUri(s: String): URI? = networkUri(s)?.takeIf { it.scheme.equals("https", true) }

        fun networkUri(s: String): URI? {
            if (s.length !in 1..8192 || s.any { it <= ' ' || it == '\\' || it == '\u007f' })
                return null
            val u = runCatching { URI(s) }.getOrNull() ?: return null
            if (
                u.scheme?.lowercase(Locale.ROOT) !in setOf("http", "https") ||
                    u.isOpaque ||
                    u.host.isNullOrEmpty() ||
                    u.rawUserInfo != null || u.rawAuthority.endsWith(':') || '%' in u.rawAuthority ||
                    u.port !in -1..65535 ||
                    u.port == 0
            )
                return null
            val p = u.rawPath.orEmpty()
            if (
                p.contains("//") ||
                    p.contains(';') ||
                    ambiguous.containsMatchIn(p) ||
                    u.path.split('/').any { it == "." || it == ".." } ||
                    u.path.any { it.code < 32 }
            )
                return null
            return u
        }

        fun parse(mount: String): MountPolicy? =
            networkUri(mount)
                ?.takeIf { it.rawQuery == null && it.rawFragment == null }
                ?.let(::MountPolicy)

        fun port(u: URI): Int =
            if (u.port >= 0) u.port else if (u.scheme.equals("http", true)) 80 else 443
    }
}

/** File prompts don't expose a frame or gesture. Tie a single native activation to a committed
 * document and still require the user to authorize the recipient in a native dialog. */
internal class DocumentGesture {
    private var epoch = -1L
    private var at = 0L
    fun record(document: Long, now: Long) { epoch = document; at = now }
    fun clear() { epoch = -1L }
    fun consume(document: Long, now: Long, exactTicket: Boolean = false): Boolean {
        // Only a canonical NF ticket, still subject to native confirmation, may be delivered
        // asynchronously after the server mints it. A file picker cannot use that longer grant.
        val ttl = if (exactTicket) 60_000L else 3_000L
        val valid = epoch >= 0 && document == epoch && now >= at && now - at <= ttl
        clear()
        return valid
    }
}

internal enum class LinkKind {
    OWN,
    PUBLIC,
    EXTERNAL,
    BLOCK,
}
