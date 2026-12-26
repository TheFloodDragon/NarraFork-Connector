package dev.narrafork.connector

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class DownloadCenterContractTest {
    @Test fun publicRowsContainOnlyOpaqueTaskMetadataAndNeverRevealSaF() {
        val json = DownloadLedgerEntry(
            id = "a".repeat(32), serverId = "b".repeat(32), name = "report-123.pdf",
            status = "completed", received = 17, total = 17, reason = null, canReveal = true,
        ).publicJson()
        assertEquals("a".repeat(32), json.getString("id"))
        assertEquals("b".repeat(32), json.getString("serverId"))
        assertEquals("report-123.pdf", json.getString("name"))
        assertEquals("completed", json.getString("status"))
        assertEquals(17, json.getLong("received"))
        assertEquals(17, json.getLong("total"))
        assertFalse(json.getBoolean("canReveal"))
        assertNull(json.get("reason").takeUnless { it === org.json.JSONObject.NULL })
        assertEquals(setOf("id", "serverId", "name", "status", "received", "total", "reason", "canReveal"),
            json.keys().asSequence().toSet())
    }

    @Test fun unknownLengthIsNullAndUnsafeNamesAreNotProjected() {
        val json = DownloadLedgerEntry(
            id = "c".repeat(32), serverId = "d".repeat(32), name = "../private/report.pdf",
            status = "receiving", received = 3, total = null, reason = "DOWNLOAD_INTERRUPTED",
        ).publicJson()
        assertTrue(json.isNull("total"))
        assertEquals("", json.getString("name"))
        assertEquals("DOWNLOAD_INTERRUPTED", json.getString("reason"))
        assertFalse(json.toString().contains("private"))
    }

    @Test fun transitionRulesPermitOnlyRealDownloadLifecycle() {
        assertTrue(downloadTransitionAllowed("choosing", "receiving"))
        assertTrue(downloadTransitionAllowed("receiving", "checking"))
        assertTrue(downloadTransitionAllowed("checking", "completed"))
        assertTrue(downloadTransitionAllowed("receiving", "canceling"))
        assertTrue(downloadTransitionAllowed("canceling", "canceled"))
        assertFalse(downloadTransitionAllowed("completed", "receiving"))
        assertFalse(downloadTransitionAllowed("failed", "completed"))
        assertFalse(downloadTransitionAllowed("choosing", "completed"))
    }

    @Test fun displayNamesRejectPathsControlAndDirectionalOverrides() {
        assertEquals("report.pdf", safeDownloadName("report.pdf"))
        listOf("../report.pdf", "a\\b.pdf", "C:report.pdf", "bad\nname.pdf", "x\u202ey.pdf")
            .forEach { assertEquals("", safeDownloadName(it)) }
    }

    @Test fun ledgerAcceptsOnlyTheMatchingPrivateOrEphemeralPublicProfileShape() {
        fun scope(profile: String, publicPage: Boolean) = FileScope(
            serverId = "b".repeat(32), authEpoch = 3, profileName = profile,
            mountUrl = "https://local.invalid/nf/", documentEpoch = 7, publicPage = publicPage,
        )
        assertTrue(validDownloadScope(scope("c".repeat(32), publicPage = false)))
        assertFalse(validDownloadScope(scope("nf_share_" + "a".repeat(32), publicPage = false)))
        assertTrue(validDownloadScope(scope("nf_share_" + "a".repeat(32), publicPage = true)))
        assertFalse(validDownloadScope(scope("c".repeat(32), publicPage = true)))
    }

    @Test fun fileCopyReportsMonotonicRealBytesWithoutChangingLegacyCallers() {
        val bytes = ByteArray(FileRules.BUFFER + 9)
        val seen = mutableListOf<Long>()
        val copied = FileRules.copy(bytes.inputStream(), java.io.ByteArrayOutputStream(), bytes.size.toLong(),
            { true }, seen::add)
        assertEquals(bytes.size.toLong(), copied)
        assertEquals(listOf(FileRules.BUFFER.toLong(), bytes.size.toLong()), seen)
        assertEquals(bytes.size.toLong(), FileRules.copy(bytes.inputStream(), java.io.ByteArrayOutputStream(), bytes.size.toLong()) { true })
    }
}
