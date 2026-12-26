package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class MountPolicyTest {
    private val a = requireNotNull(MountPolicy.parse("https://example.test/nf/"))
    private val b = requireNotNull(MountPolicy.parse("https://example.test/nf/other/"))

    @Test
    fun acceptsExactAuthorityAndMount() {
        for (s in
            listOf(
                "https://EXAMPLE.test:443/nf",
                "https://example.test/nf/",
                "https://example.test/nf/narrators/7?view=run#msg",
            )) assertEquals(LinkKind.OWN, a.classify(s))
    }

    @Test
    fun registeredNestedMountBelongsOnlyToItself() {
        assertEquals(LinkKind.BLOCK, a.classify("https://example.test/nf/other/a", listOf(b)))
        assertEquals(LinkKind.OWN, b.classify("https://example.test/nf/other/a", listOf(a)))
        assertEquals(LinkKind.BLOCK, a.classify("https://example.test/nf2/user"))
    }

    @Test
    fun publicRoutesCannotOpenAsPrivatePanes() {
        for (s in listOf("shared/narrators/abc", "SHARE/abc", "%70ublic/shares")) assertEquals(
            LinkKind.PUBLIC,
            a.classify("https://example.test/nf/$s"),
        )
    }

    @Test
    fun externalIsAClassificationNotPermission() {
        assertEquals(LinkKind.EXTERNAL, a.classify("https://example.test:9443/nf/"))
        assertEquals(LinkKind.EXTERNAL, a.classify("https://idp.test/authorize?code=example"))
    }

    @Test
    fun rejectsAmbiguousAndNonNetworkAddresses() {
        for (s in
            listOf(
                "file:///nf/",
                "https://user@example.test/nf/",
                "https://example.test/nf/../other",
                "https://example.test/nf/%252e%252e",
                "https://example.test/nf/one%2ftwo",
                "https://example.test/nf/a%5cb",
                "https://example.test/nf//other",
                "https://example.test/nf/a%00b",
                "https://example.test/nf/a;ignored",
            )) assertEquals(s, LinkKind.BLOCK, a.classify(s))
    }

    @Test
    fun httpUsesItsOwnSchemeAndDefaultPort() {
        val http = requireNotNull(MountPolicy.parse("http://example.test/nf/"))
        assertEquals("http://example.test", http.origin)
        assertEquals(LinkKind.OWN, http.classify("http://EXAMPLE.test:80/nf/messages"))
        assertEquals(LinkKind.EXTERNAL, http.classify("https://example.test:80/nf/messages"))
        assertEquals(LinkKind.EXTERNAL, http.classify("http://example.test:443/nf/messages"))
        assertEquals(LinkKind.EXTERNAL, a.classify("http://example.test:443/nf/messages"))
        assertEquals(LinkKind.EXTERNAL, http.classify("https://example.test/nf/messages"))
    }

    @Test
    fun httpRetainsMountIsolationAndHttpsOnlyIdentityProviders() {
        val http = requireNotNull(MountPolicy.parse("http://example.test/nf/"))
        val nested = requireNotNull(MountPolicy.parse("http://example.test/nf/other/"))
        assertEquals(
            LinkKind.BLOCK,
            http.classify("http://example.test/nf/other/private", listOf(nested)),
        )
        assertEquals(LinkKind.OWN, http.classify("http://example.test/nf/other/private", listOf(b)))
        assertEquals(LinkKind.BLOCK, http.classify("http://example.test/nf/%2e%2e/private"))
        assertEquals(LinkKind.PUBLIC, http.classify("http://example.test/nf/shared/message"))
        assertNull(MountPolicy.secureUri("http://idp.test/authorize"))
        assertNotNull(MountPolicy.secureUri("https://idp.test/authorize"))
        assertNull(MountPolicy.parse("http://example.test/nf/?token=private"))
    }

    @Test fun explicitLinksResolveTheLongestRegisteredMountBeforeHandoff() {
        val root = "https://example.test/nf/"
        val child = root + "other/"
        val mounts = listOf(root, child, "http://remote.test/")
        val target = "https://EXAMPLE.test:443/nf/other/narrators/one?view=run#msg"
        assertEquals(child, MountPolicy.registeredMount(target, mounts))
        assertTrue(MountPolicy.siteLink(child, target, mounts))
        assertFalse(MountPolicy.siteLink(root, target, mounts))
        assertTrue(MountPolicy.siteLink(root, root, mounts))
        assertNull(MountPolicy.registeredMount("https://other.example.test/nf/", mounts))
        for (item in listOf("api/fs/download?ticket=t", "share/abc", "auth/login", "login", "oauth/callback", "nested/oauth/return", "?%74oken=x", "#access_token=x", "%2e%2e/escape")) {
            assertFalse(item, MountPolicy.siteLink(child, child + item, mounts))
        }
        assertEquals(setOf(child), MountPolicy.nestedMounts(root, mounts + "https://example.test/nf-two/"))
        assertEquals(emptySet<String>(), MountPolicy.nestedMounts(child, mounts))
    }

    @Test
    fun savedEntryRejectsSensitiveQueryAndFragment() {
        assertNull(MountPolicy.parse("https://example.test/nf/?ticket=example"))
        assertNull(MountPolicy.parse("https://example.test/nf/#secret"))
    }
}
