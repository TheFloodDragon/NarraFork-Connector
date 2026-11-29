package dev.narrafork.connector

import java.net.URI
import java.util.Locale

/** A navigation boundary, not an identity verifier. WebView remains the network owner. */
internal class MountPolicy private constructor(private val root: URI) {
    val origin: String = "https://${root.rawAuthority.lowercase(Locale.ROOT)}"
    private val prefix = root.path.trimEnd('/') + "/"

    fun classify(target: String, neighbours: Collection<MountPolicy> = emptyList()): LinkKind {
        val uri = secureUri(target) ?: return LinkKind.BLOCK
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

    fun sameOrigin(uri: URI): Boolean = uri.host.equals(root.host, true) && port(uri) == port(root)

    private fun contains(u: URI): Boolean =
        u.path.startsWith(prefix) || u.path == prefix.trimEnd('/')

    companion object {
        private val ambiguous = Regex("%(?:2f|5c|2e|25|00|3b|3f|23)", RegexOption.IGNORE_CASE)

        fun secureUri(s: String): URI? {
            if (s.length !in 1..8192 || s.any { it <= ' ' || it == '\\' || it == '\u007f' })
                return null
            val u = runCatching { URI(s) }.getOrNull() ?: return null
            if (
                !u.scheme.equals("https", true) ||
                    u.isOpaque ||
                    u.host.isNullOrEmpty() ||
                    u.rawUserInfo != null ||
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
            secureUri(mount)
                ?.takeIf { it.rawQuery == null && it.rawFragment == null }
                ?.let(::MountPolicy)

        fun port(u: URI): Int = if (u.port < 0) 443 else u.port
    }
}

internal enum class LinkKind {
    OWN,
    PUBLIC,
    EXTERNAL,
    BLOCK,
}
