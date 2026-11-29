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
                "http://example.test/nf/",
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
    fun savedEntryRejectsSensitiveQueryAndFragment() {
        assertNull(MountPolicy.parse("https://example.test/nf/?ticket=example"))
        assertNull(MountPolicy.parse("https://example.test/nf/#secret"))
    }
}
