package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

/** JVM checks of native policy; no system picker, engine UI or permission is simulated. */
class BrowserCapabilityTest {
    private val mount = requireNotNull(MountPolicy.parse("https://server.test/app/"))
    private val neighbours = listOf(requireNotNull(MountPolicy.parse("https://peer.test/nf/")))
    private val ticket = "https://server.test/app/attachment?ticket=do-not-copy"

    @Test fun fileActivationIsSingleUseBoundToOneDocumentAndShortLived() {
        val gesture = DocumentGesture()
        assertFalse(gesture.consume(0, 10))
        gesture.record(5, 20)
        assertTrue(gesture.consume(5, 21))
        assertFalse(gesture.consume(5, 22))
        gesture.record(5, 20)
        assertFalse(gesture.consume(6, 21))
        assertFalse(gesture.consume(5, 22))
        gesture.record(8, 20)
        assertFalse(gesture.consume(8, 3021))
        gesture.record(8, 20)
        gesture.clear()
        assertFalse(gesture.consume(8, 21))
        gesture.record(8, 20)
        assertTrue(gesture.consume(8, 5520, exactTicket = true))
        assertFalse(gesture.consume(8, 5521, exactTicket = true))
        gesture.record(8, 20)
        assertFalse(gesture.consume(8, 60021, exactTicket = true))
    }

    @Test fun onlyUnrelatedHttpOrHttpsSitesCanBeOfferedToAndroid() {
        assertNotNull(mount.externalBrowserUrl("https://docs.test/help?q=faq#part", neighbours))
        assertNotNull(mount.externalBrowserUrl("http://docs.test/", neighbours))
        for (blocked in listOf(ticket, "https://server.test/outside", "https://peer.test/nf/", "http://docs.test/?ticket=x", "https://idp.test/oauth/authorize",
                "https://user@docs.test/", "https://docs.test:/", "https://docs.test/#access_token=x",
                "https://docs.test/?%74icket=one", "https://docs.test/?code=one", "intent://test/#Intent;end",
                "file:///private", "content://test", "javascript:alert(1)")) {
            assertNull(blocked, mount.externalBrowserUrl(blocked, neighbours))
        }
    }

    @Test fun engineStreamMetadataDoesNotAuthorizeASecondGetOrLeakATicket() {
        assertNull(FileRules.target("https://server.test/app/", ticket))
        val headers = mapOf("content-type" to "text/markdown; charset=utf-8", "Content-length" to "19")
        val file = FileRules.responseFile(ticket, 200, headers, false)
        assertEquals("download.md", file.name)
        assertEquals(19L, file.length)
        fun named(hint: String) = FileRules.responseFile(ticket, 200, headers + ("Content-Disposition" to hint), false).name
        assertEquals("日志.md", named("attachment; filename*=UTF-8''%E6%97%A5%E5%BF%97.md"))
        assertEquals("notes.md", named("attachment; filename=\"notes.md\""))
        assertEquals("download.md", named("attachment; filename=\"../../bad.md\""))
        assertEquals("document.apk", named("attachment; filename=\"document.apk\""))
    }

    @Test fun ticketsNeverBecomeNamesOrGrantASecondRequest() {
        val links = TicketRedemptions(2)
        assertTrue(links.claim("synthetic-ticket-1"))
        assertFalse(links.claim("synthetic-ticket-1"))
        assertTrue(links.claim("synthetic-ticket-2"))
        assertFalse(links.claim("synthetic-ticket-3")) // full is fail-closed, never eviction
        assertEquals("download.bin", FileRules.attachmentName("../name.apk"))
        assertEquals("download.bin", FileRules.attachmentName(".md"))
        assertEquals("下载.MD", FileRules.attachmentName("下载.MD"))
        assertEquals("report.zip", FileRules.attachmentName("report.zip"))
    }

    @Test fun localSaveMayOnlyPublishANewDirectChildOfTheSelectedTree() {
        val leaf = "nf-123.partial"
        assertTrue(FileRules.localChild("primary:", "primary:$leaf", leaf))
        assertTrue(FileRules.localChild("primary:Documents/下载", "primary:Documents/下载/$leaf", leaf))
        for (other in listOf("other:folder/$leaf", "primary:folderx/$leaf", "primary:folder/../$leaf",
            "primary:folder/nested/$leaf", "primary:folder/existing.txt", "primary:folder/$leaf.pdf"))
            assertFalse(FileRules.localChild("primary:folder", other, leaf))
        assertFalse(FileRules.localChild("primary:folder/..", "primary:folder/../$leaf", leaf))
        assertFalse(FileRules.localChild("primary:folder", "primary:folder/../other", "../other"))
    }

    @Test fun engineRejectsRedirectsHtmlErrorsPartialAndOversizedBodies() {
        val headers = mapOf("Content-Type" to "application/pdf")
        fun denied(status: Int = 200, extra: Map<String, String> = emptyMap(), redirect: Boolean = false) {
            assertTrue(runCatching { FileRules.responseFile(ticket, status, headers + extra, redirect) }.isFailure)
        }
        denied(redirect = true)
        listOf(206, 302, 401, 403, 500).forEach { denied(it) }
        denied(extra = mapOf("Content-Type" to "text/html"))
        denied(extra = mapOf("Content-Length" to "${FileRules.MAX_DOWNLOAD + 1}"))
        denied(extra = mapOf("Content-Range" to "bytes 1-3/4"))
        denied(extra = mapOf("Content-Encoding" to "gzip"))
        denied(extra = mapOf("content-type" to "text/plain"))
    }
}
