package dev.narrafork.connector

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.util.Base64
import javax.crypto.KeyGenerator
import org.junit.Assert.*
import org.junit.Test

/** Synthetic JVM checks; these do not exercise a device Keystore, provider, WebView or OS UI. */
class HostPlatformPolicyTest {
    private val mount = "https://local.invalid:7443/nf-a/"
    private val serverA = "0".repeat(32)
    private val serverB = "1".repeat(32)

    @Test fun ticketAndPublicFileContractsDoNotOverlap() {
        val token = "x".repeat(16)
        for (route in listOf("api/fs/download", "api/storage/export/download")) {
            val link = "$mount$route?ticket=$token"
            assertNotNull(FileRules.ticket(mount, link))
            assertNull(FileRules.target(mount, link))
            assertTrue(FileRules.ticketPath(mount, "$link&extra=1"))
            for (invalid in listOf("$link&extra=1", "$link#fragment", "$link%2B", link.dropLast(1),
                link.replace("api/", "%61pi/"), link.replace("nf-a/", "nf-b/"), link.replace("https:", "http:")))
                assertNull(invalid, FileRules.ticket(mount, invalid))
        }
        assertNull(FileRules.ticket(mount, "${mount}files/test.pdf?ticket=$token"))
    }

    @Test fun markdownLinksAcceptCommonServerMimeTypes() {
        val link = "${mount}files/notes.MD"
        assertEquals(link, FileRules.target(mount, link)?.toString())
        val mime = FileRules.mime("notes.MD")
        assertEquals("text/markdown", mime)
        for (response in listOf("text/markdown", "text/plain; charset=UTF-8", "application/octet-stream")) {
            assertEquals(12L, FileRules.verifyHeaders(200, response, null, "12", mime))
        }
        assertThrows(IllegalArgumentException::class.java) { FileRules.verifyHeaders(200, "text/html", null, null, mime) }
        assertThrows(IllegalArgumentException::class.java) { FileRules.verifyHeaders(200, "text/plain", null, null, "application/pdf") }
        val direct = HostProxy.parse(org.json.JSONObject().put("mode", "direct"))
        assertTrue(FileRules.permitsNativeDownload(direct, false))
        assertFalse(FileRules.permitsNativeDownload(direct, true))
    }
    @Test fun onlyCanonicalPublicStaticTargetsInThatMountAreAccepted() {
        assertNotNull(FileRules.target(mount, "https://LOCAL.invalid:7443/nf-a/files/report.pdf"))
        listOf("http://local.invalid:7443/nf-a/file.pdf", "https://elsewhere.invalid:7443/nf-a/file.pdf",
            "https://local.invalid/nf-a/file.pdf", "https://me@local.invalid:7443/nf-a/file.pdf",
            "$mount../nf-b/file.pdf", "${mount}file.pdf?ticket=synthetic", "${mount}file.pdf#frag",
            "https://local.invalid:7443/nf-ab/file.pdf", "${mount}..%2fother/file.pdf", "${mount}%252e/file.pdf",
            "${mount}folder//file.pdf", "${mount}file.html", "blob:https://local.invalid/id", "file:///unused",
            "$mount%66ile.pdf", "${mount}file.pdf;v=one", "${mount}file.pdf\n", "${mount}dir/").forEach {
            assertNull(it, FileRules.target(mount, it))
        }
    }

    @Test fun ownershipTupleIncludesEachEpochAndActualPartition() {
        val scope = FileScope(serverA, 4, serverA, mount, 9)
        listOf(scope.copy(serverId = serverB), scope.copy(authEpoch = 3), scope.copy(profileName = "Default"),
            scope.copy(mountUrl = "https://other.invalid/"), scope.copy(documentEpoch = 10)).forEach { assertNotEquals(scope, it) }
    }

    @Test fun redirectsLoginErrorsRangesAndUnsupportedEncodingsAreNeverAttachments() {
        fun accepted(code: Int = 200, mime: String = "application/pdf", encoding: String? = null, length: String? = null) =
            FileRules.verifyHeaders(code, mime, encoding, length, "application/pdf")
        assertNull(accepted()); assertEquals(9L, accepted(length = "9")); assertEquals(0L, accepted(length = "0"))
        for (code in listOf(201, 204, 206, 301, 302, 303, 307, 308, 401, 403, 404, 503)) {
            assertThrows(IllegalArgumentException::class.java) { accepted(code = code) }
        }
        listOf("-1", "3,4", "invalid", (FileRules.MAX_DOWNLOAD + 1).toString(), "9".repeat(40)).forEach {
            assertThrows(IllegalArgumentException::class.java) { accepted(length = it) }
        }
        assertThrows(IllegalArgumentException::class.java) { accepted(mime = "text/html;charset=utf-8") }
        assertThrows(IllegalArgumentException::class.java) { accepted(encoding = "gzip") }
        assertTrue(FileRules.looksLikeMarkup("\uFEFF\r\n  <html>login".byteInputStream()))
        assertTrue(FileRules.looksLikeMarkup("<!-- error -->".byteInputStream()))
        assertFalse(FileRules.looksLikeMarkup("%PDF-1.7".byteInputStream()))
    }

    @Test fun streamEnforcesActualBytesWithoutAssumingContentLength() {
        val bytes = ByteArray(FileRules.BUFFER + 7) { it.toByte() }
        val dst = ByteArrayOutputStream()
        assertEquals(bytes.size.toLong(), FileRules.copy(bytes.inputStream(), dst, bytes.size.toLong()) { true })
        assertArrayEquals(bytes, dst.toByteArray())
        val limited = ByteArrayOutputStream()
        assertThrows(IOException::class.java) { FileRules.copy(bytes.inputStream(), limited, FileRules.BUFFER + 2L) { true } }
        assertEquals(FileRules.BUFFER, limited.size())
    }

    @Test fun revocationBetweenReadAndWriteDoesNotWriteTheLastChunk() {
        var live = true
        val src = object : ByteArrayInputStream(ByteArray(20)) {
            override fun read(b: ByteArray, off: Int, len: Int): Int = super.read(b, off, len).also { live = false }
        }
        val dst = ByteArrayOutputStream()
        assertThrows(IOException::class.java) { FileRules.copy(src, dst, 20) { live } }
        assertEquals(0, dst.size())
    }

    @Test fun retirementFiltersOnlyQualifiedAliasesAtOrBelowOneInstancesFloor() {
        val a = SecretScope.serverHash(serverA); val b = SecretScope.serverHash(serverB)
        assertNotEquals(a, b)
        for (kind in SecretKind.entries) {
            assertTrue(SecretScope.retiredAlias(SecretScope.alias(a, 0, kind), a, 4))
            assertTrue(SecretScope.retiredAlias(SecretScope.alias(a, 4, kind), a, 4))
            assertFalse(SecretScope.retiredAlias(SecretScope.alias(a, 5, kind), a, 4))
            assertFalse(SecretScope.retiredAlias(SecretScope.alias(b, 4, kind), a, 4))
        }
        val old = SecretScope.alias(a, 2, SecretKind.SESSION)
        listOf("other-$old", "$old.extra", old.replace(".2.", ".02."), old.replace("session", "unmanaged")).forEach {
            assertFalse(SecretScope.retiredAlias(it, a, 4))
        }
        assertFalse(SecretScope.canUse(-1, -1)); assertTrue(SecretScope.canUse(0, -1))
        assertFalse(SecretScope.canUse(4, 4)); assertFalse(SecretScope.canUse(3, 4)); assertTrue(SecretScope.canUse(5, 4))
    }

    @Test fun ciphertextIsAuthenticatedForInstanceEpochPurposeAndFailsClosedOnDamage() {
        val key = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
        val a = SecretScope.serverHash(serverA); val b = SecretScope.serverHash(serverB)
        val slot = SecretScope.alias(a, 8, SecretKind.SESSION)
        val plain = "synthetic fixture only".toByteArray()
        val blob = SecretScope.seal(key, slot, plain)
        assertNotEquals(blob, SecretScope.seal(key, slot, plain))
        assertArrayEquals(plain, SecretScope.open(key, slot, blob, plain.size))
        listOf(SecretScope.alias(a, 8, SecretKind.PASSWORD), SecretScope.alias(b, 8, SecretKind.SESSION),
            SecretScope.alias(a, 7, SecretKind.SESSION)).forEach { wrong ->
            assertThrows(java.security.GeneralSecurityException::class.java) { SecretScope.open(key, wrong, blob, plain.size) }
        }
        val changed = Base64.getDecoder().decode(blob).also { it[it.lastIndex] = (it.last().toInt() xor 1).toByte() }
        assertThrows(java.security.GeneralSecurityException::class.java) { SecretScope.open(key, slot, Base64.getEncoder().encodeToString(changed), plain.size) }
        assertThrows(IllegalArgumentException::class.java) { SecretScope.open(key, slot, blob, 3) }
    }

    @Test fun onlyAnExplicitlyIdentifiedOrdinaryPermissionCanExposeButtons() {
        val id = "09abcdef".repeat(4)
        val item = org.json.JSONObject().put("actionId", id).put("kind", "waiting").put("detail", "permission")
            .put("canDecide", true).put("requestLabel", "Read #09abcdef")
        assertEquals("Read #09abcdef", HostNotice.parse(item)?.label)
        for (label in listOf("Read #12345678", "Read #09ABCDEF", "Read #09abcdef\nspoof", "Unknown #09abcdef", ""))
            assertNull(HostNotice.parse(item.put("requestLabel", label))?.label)
        item.put("requestLabel", "Read #09abcdef")
        for (detail in listOf("plan", "outline", "question", "waiting"))
            assertNull(HostNotice.parse(item.put("detail", detail))?.label)
        assertNull(HostNotice.parse(item.put("detail", "permission").put("canDecide", "true"))?.label)
        assertNull(HostNotice.parse(item.put("kind", "chat")))
        val server = Server(serverA, "test", mount, serverB, true, 7, "subject", null)
        val owner = NoticeId.binding(SecretScope.serverHash(serverA), 7)
        val choice = NoticeOpen(server, id, owner, "approve", "Read #09abcdef", 100, false)
        assertFalse(choice.canDecide(server.copy(user = "different"), 99))
        assertFalse(choice.canDecide(server.copy(profile = serverA), 99))
        assertFalse(choice.canDecide(server.copy(url = "https://new.invalid/"), 99))
        assertTrue(choice.canDecide(server.copy(name = "rename"), 99))
        assertTrue(choice.canDecide(server, 99))
        assertFalse(choice.canDecide(server, 100))
        assertFalse(choice.canDecide(server.copy(epoch = 8), 99))
        assertFalse(choice.canDecide(server.copy(url = "http://example.invalid/"), 99))
        assertFalse(choice.copy(expiredButton = true).canDecide(server, 10))
        assertFalse(choice.copy(verb = "always").canDecide(server, 10))
    }

    @Test fun notificationUsesOnlyOpaqueCoreIdAndExactEpochOwnership() {
        val id = "09abcdef".repeat(4)
        assertEquals(id, NoticeId.parse(NoticeId.OPEN + id))
        listOf(null, id, NoticeId.DISMISS + id, NoticeId.OPEN + id.uppercase(), NoticeId.OPEN + id + "?route=/",
            NoticeId.OPEN + id.take(31), NoticeId.OPEN + "０".repeat(32), NoticeId.OPEN + "https://local.invalid/").forEach {
            assertNull(NoticeId.parse(it))
        }
        val owner = SecretScope.serverHash(serverA); val binding = NoticeId.binding(owner, 7)
        assertEquals(7L, NoticeId.epochOf(binding, owner))
        assertNull(NoticeId.epochOf(binding, SecretScope.serverHash(serverB)))
        listOf("$owner:07", "$owner:-1", "$owner:7:8").forEach { assertNull(NoticeId.epochOf(it, owner)) }
    }
}
