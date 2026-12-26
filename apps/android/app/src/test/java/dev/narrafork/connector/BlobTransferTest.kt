package dev.narrafork.connector

import java.io.IOException
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Test

class BlobTransferTest {
    @Test fun pullsOneBoundedChunkAtATimeAndCompletesAtExactLength() {
        val source = ByteArray(BlobTransfer.CHUNK + 19) { (it * 31).toByte() }
        val pulled = AtomicInteger()
        var transfer: BlobTransfer? = null
        val stream = BlobTransfer(source.size.toLong(), { sequence ->
            assertEquals(pulled.getAndIncrement(), sequence)
            val start = sequence * BlobTransfer.CHUNK
            val end = minOf(source.size, start + BlobTransfer.CHUNK)
            assertTrue(requireNotNull(transfer).accept(sequence, source.copyOfRange(start, end)))
        })
        transfer = stream
        val result = stream.readBytes()
        assertArrayEquals(source, result)
        assertTrue(transfer.complete)
        assertEquals(2, pulled.get())
        assertEquals(-1, transfer.read())
        transfer.close()
    }

    @Test fun badChunkIsWipedAndClosingUnblocksConsumer() {
        val rejected = ByteArray(4) { 7 }
        val pulls = AtomicInteger()
        val rejects = AtomicInteger()
        var transfer: BlobTransfer? = null
        val stream = BlobTransfer(4, { sequence ->
            pulls.incrementAndGet()
            assertEquals(0, sequence)
            assertFalse(transferAcceptWrongSequence(requireNotNull(transfer), rejected).also { rejects.incrementAndGet() })
            requireNotNull(transfer).close()
        })
        transfer = stream
        val error = assertThrows(IOException::class.java) { stream.read() }
        assertEquals("Blob transfer canceled", error.message)
        assertEquals(1, pulls.get()); assertEquals(1, rejects.get())
        assertArrayEquals(ByteArray(4), rejected)
        stream.close()
    }

    @Test fun extensionlessShareAndApiFallbackStayDistinctFromStaticFiles() {
        val mount = "https://local.invalid:7443/nf-a/"
        val share = "${mount}api/shares/share_123"
        assertEquals(DownloadKind.Share, FileRules.downloadKind(mount, share))
        for (bad in listOf("$share/preview", "$share?x=1", "$share#part", "${mount}api/shares/../x", "${mount}API/SHARES/share_123.pdf")) {
            assertNull(FileRules.downloadKind(mount, bad))
            assertNull(FileRules.target(mount, bad))
        }
        assertEquals(DownloadKind.PublicFile, FileRules.downloadKind(mount, "${mount}files/report.pdf"))
    }

    @Test fun geckoBlobResponseUsesItsOriginalBodyAndExplicitSmallLimit() {
        val mount = "https://local.invalid:7443/nf-a/"
        val url = "blob:https://local.invalid:7443/01234567-89ab-cdef"
        val file = FileRules.responseBlob(mount, url, 200, mapOf(
            "content-type" to "text/html;charset=utf-8", "content-length" to "17"), false)
        assertEquals("download.bin", file.name)
        assertTrue(file.saveOnly)
        assertEquals(17L, file.length)
        assertEquals(FileRules.MAX_BLOB, file.byteLimit)
        assertThrows(IllegalArgumentException::class.java) {
            FileRules.responseBlob(mount, url, 200, mapOf("content-type" to "text/html",
                "content-length" to (FileRules.MAX_BLOB + 1).toString()), false)
        }
        assertThrows(IllegalArgumentException::class.java) {
            FileRules.responseBlob(mount, "blob:https://elsewhere.invalid/01234567", 200,
                mapOf("content-type" to "text/html"), false)
        }
    }

    @Test fun responseCopyHonorsItsByteLimitWithoutADeclaredLength() {
        val response = FileRules.ResponseFile("export.bin", length = null, saveOnly = true, byteLimit = 3)
        val output = java.io.ByteArrayOutputStream()
        val error = assertThrows(DownloadFailure::class.java) {
            FileRules.copy(byteArrayOf(1, 2, 3, 4).inputStream(), output, response, { true }, {})
        }
        assertEquals("DOWNLOAD_SIZE_LIMIT", error.reason)
        assertArrayEquals(ByteArray(0), output.toByteArray())
    }

    @Test fun emptyBlobHasNoPullAndUntrustedSizeIsRejected() {
        val pulled = AtomicInteger()
        val empty = BlobTransfer(0, { pulled.incrementAndGet() })
        assertEquals(-1, empty.read())
        assertEquals(0, pulled.get())
        assertTrue(empty.complete)
        assertThrows(IllegalArgumentException::class.java) { BlobTransfer(FileRules.MAX_BLOB + 1, {}) }
    }

    private fun transferAcceptWrongSequence(transfer: BlobTransfer, bytes: ByteArray): Boolean =
        transfer.accept(1, bytes)
}
