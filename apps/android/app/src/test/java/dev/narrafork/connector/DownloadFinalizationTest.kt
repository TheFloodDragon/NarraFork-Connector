package dev.narrafork.connector

import java.io.File
import java.io.IOException
import java.nio.file.Files
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import org.junit.Assert.*
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class DownloadFinalizationTest {
    @get:Rule val temporary = TemporaryFolder()

    @Test fun cancellationDuringBlockingRenameDoesNotWaitOrClaimThatNothingWasSaved() {
        val directory = temporary.newFolder("destination")
        val partial = File(directory, "report.partial").apply { writeText("verified bytes") }
        val saved = File(directory, "report.txt")
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker()
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val worker = Executors.newSingleThreadExecutor()
        val control = Executors.newSingleThreadExecutor()
        try {
            val result = worker.submit<DownloadOutcome> {
                state.commit(saved.name) {
                    entered.countDown()
                    assertTrue(release.await(10, TimeUnit.SECONDS))
                    Files.move(partial.toPath(), saved.toPath())
                }
                state.finishWorker()
            }
            assertTrue(entered.await(3, TimeUnit.SECONDS))
            val cancellation = control.submit<DownloadOutcome?> {
                assertTrue(state.requestCancel())
                state.cancelOutcome()
            }
            assertNull("Cancellation must return while the rename is still blocked", cancellation.get(3, TimeUnit.SECONDS))
            assertFalse(live.get())
            assertFalse(result.isDone)
            assertTrue(partial.isFile)
            assertFalse(saved.exists())
            release.countDown()
            val outcome = result.get(3, TimeUnit.SECONDS)
            assertEquals(DownloadOutcome("completed", saved.name), outcome)
            assertEquals("verified bytes", saved.readText())
            assertFalse(partial.exists())
            assertSame(outcome, state.cancelOutcome())
        } finally {
            release.countDown()
            worker.shutdownNow()
            control.shutdownNow()
        }
    }

    @Test fun cancelingAQueuedWorkerCannotFinishBeforeItsPartialFileCleanup() {
        val partial = temporary.newFile("report.partial").apply { writeText("bounded bytes") }
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker() // The UI reserves the worker before dispatching IO.
        assertTrue(state.requestCancel("DOWNLOAD_SOURCE_CLOSED"))
        assertNull(state.cancelOutcome())
        val renames = AtomicInteger()
        assertThrows(IllegalStateException::class.java) { state.commit("report.txt") { renames.incrementAndGet() } }
        assertEquals(0, renames.get())
        assertTrue(partial.exists())
        assertNull("A canceled transfer is not terminal until worker cleanup returns", state.cancelOutcome())
        assertTrue(partial.delete())
        val outcome = state.finishWorker("DOWNLOAD_INTERRUPTED")
        assertEquals(DownloadOutcome("canceled", reason = "DOWNLOAD_SOURCE_CLOSED"), outcome)
        assertSame(outcome, state.cancelOutcome())
        assertFalse(partial.exists())
    }

    @Test fun cleanupFailureRemainsFailedEvenWhenCancellationWonBeforeCommit() {
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker()
        state.requestCancel()
        assertNull(state.cancelOutcome())
        assertEquals(DownloadOutcome("failed", reason = "DOWNLOAD_CLEANUP_FAILED"),
            state.finishWorker("DOWNLOAD_CLEANUP_FAILED"))
    }

    @Test fun failedRenameAfterCancellationSettlesOnlyWhenWorkerReturns() {
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker()
        assertThrows(IOException::class.java) {
            state.commit("report.txt") {
                state.requestCancel("DOWNLOAD_TIMEOUT")
                assertNull(state.cancelOutcome())
                throw IOException("The provider did not rename the file")
            }
        }
        assertEquals(DownloadOutcome("canceled", reason = "DOWNLOAD_TIMEOUT"),
            state.finishWorker("DOWNLOAD_INTERRUPTED"))
    }

    @Test fun aCommittedFileWinsOverLateCancellationAndLaterScratchCloseFailure() {
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker()
        state.commit("report.txt") {}
        state.requestCancel("DOWNLOAD_SOURCE_CLOSED")
        assertNull(state.cancelOutcome())
        assertEquals(DownloadOutcome("completed", "report.txt"), state.finishWorker("DOWNLOAD_INTERRUPTED"))
    }

    @Test fun terminalWorkerOutcomeCannotBeOverwrittenOrDeliveredAsCanceled() {
        val state = DownloadFinalization(AtomicBoolean(true))
        state.beginWorker()
        state.commit("report.txt") {}
        val outcome = state.finishWorker()
        assertFalse(state.requestCancel("DOWNLOAD_SOURCE_CLOSED"))
        assertSame(outcome, state.cancelOutcome())
        assertSame(outcome, state.finishWorker("DOWNLOAD_CLEANUP_FAILED"))
    }

    @Test fun choosingCancellationIsImmediateIdempotentAndKeepsTheFirstReason() {
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        assertTrue(state.requestCancel("DOWNLOAD_TIMEOUT"))
        val outcome = state.cancelOutcome()
        assertEquals(DownloadOutcome("canceled", reason = "DOWNLOAD_TIMEOUT"), outcome)
        assertFalse(state.requestCancel("DOWNLOAD_SOURCE_CLOSED"))
        assertSame(outcome, state.cancelOutcome())
        assertFalse(live.get())
        assertThrows(IllegalStateException::class.java) { state.beginWorker() }
        val userCancel = DownloadFinalization(AtomicBoolean(true))
        userCancel.beginWorker()
        assertTrue(userCancel.requestCancel())
        assertFalse(userCancel.requestCancel("DOWNLOAD_SOURCE_CLOSED"))
        assertEquals(DownloadOutcome("canceled"), userCancel.finishWorker("DOWNLOAD_INTERRUPTED"))
    }

    @Test fun scopeRevocationPreventsAnyFilesystemCommit() {
        val live = AtomicBoolean(true)
        val state = DownloadFinalization(live)
        state.beginWorker()
        live.set(false) // The existing UI scope/route revalidation revokes this exact transfer.
        val renames = AtomicInteger()
        assertThrows(IllegalStateException::class.java) { state.commit("report.txt") { renames.incrementAndGet() } }
        assertEquals(0, renames.get())
        assertEquals(DownloadOutcome("canceled"), state.finishWorker("DOWNLOAD_INTERRUPTED"))
    }

    @Test fun ordinaryWorkerFailuresStayFailedAndNeverPretendToHaveCommitted() {
        val state = DownloadFinalization(AtomicBoolean(true))
        state.beginWorker()
        assertEquals(DownloadOutcome("failed", reason = "DOWNLOAD_SIZE_MISMATCH"),
            state.finishWorker("DOWNLOAD_SIZE_MISMATCH"))
    }
}
