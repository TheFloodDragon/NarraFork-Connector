package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class CandidateAdmissionTest {
    @Test fun cancellationThatWinsQueuedNeverAdmitsCoreWork() {
        val admission = CandidateAdmission()
        assertEquals(CandidateAdmission.CancelResult.WON_BEFORE_ADMISSION, admission.cancel())
        assertFalse(admission.begin())
        assertEquals(CandidateAdmission.Completion.CANCELLED_BEFORE_ADMISSION, admission.complete())
    }

    @Test fun admissionThatWinsCancellationRemainsStickyUntilExactRetirement() {
        val admission = CandidateAdmission()
        assertTrue(admission.begin())
        assertEquals(CandidateAdmission.CancelResult.LOST_TO_ADMISSION, admission.cancel())
        assertFalse(admission.begin())
        assertEquals(CandidateAdmission.Completion.CANCELLED_AFTER_ADMISSION, admission.complete())
        assertEquals(CandidateAdmission.Completion.ALREADY_FINISHED, admission.complete())
    }

    @Test fun completedCandidateCannotBeRetroactivelyCancelled() {
        val admission = CandidateAdmission()
        assertTrue(admission.begin())
        assertEquals(CandidateAdmission.Completion.ACTIVE, admission.complete())
        assertEquals(CandidateAdmission.CancelResult.ALREADY_FINISHED, admission.cancel())
    }
}
