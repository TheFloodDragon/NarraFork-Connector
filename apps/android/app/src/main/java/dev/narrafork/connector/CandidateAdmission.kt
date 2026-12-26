package dev.narrafork.connector

import java.util.concurrent.atomic.AtomicInteger

/** Linearizes native queue cancellation against the exact guarded-JNI admission point.
 * QUEUED cancellation guarantees no JNI entry; ADMITTED cancellation never revokes another
 * native login and instead waits for that candidate's exact digest retirement. */
internal class CandidateAdmission {
    enum class CancelResult { WON_BEFORE_ADMISSION, LOST_TO_ADMISSION, ALREADY_FINISHED }
    enum class Completion { ACTIVE, CANCELLED_BEFORE_ADMISSION, CANCELLED_AFTER_ADMISSION, ALREADY_FINISHED }

    private val state = AtomicInteger(QUEUED)

    /** Called only from CoreClient's serialized IO closure immediately before guarded JNI. */
    fun begin(): Boolean = state.compareAndSet(QUEUED, ADMITTED)

    fun cancel(): CancelResult = when {
        state.compareAndSet(QUEUED, CANCELLED_QUEUED) -> CancelResult.WON_BEFORE_ADMISSION
        state.compareAndSet(ADMITTED, CANCELLED_ADMITTED) -> CancelResult.LOST_TO_ADMISSION
        state.get() in setOf(CANCELLED_QUEUED, CANCELLED_ADMITTED) -> CancelResult.ALREADY_FINISHED
        else -> CancelResult.ALREADY_FINISHED
    }

    /** Completes exactly once; caller retires an admitted cancelled candidate by exact digest. */
    fun complete(): Completion {
        while (true) {
            when (val current = state.get()) {
                QUEUED -> if (state.compareAndSet(current, FINISHED)) return Completion.CANCELLED_BEFORE_ADMISSION
                ADMITTED -> if (state.compareAndSet(current, FINISHED)) return Completion.ACTIVE
                CANCELLED_QUEUED -> if (state.compareAndSet(current, FINISHED)) return Completion.CANCELLED_BEFORE_ADMISSION
                CANCELLED_ADMITTED -> if (state.compareAndSet(current, FINISHED)) return Completion.CANCELLED_AFTER_ADMISSION
                else -> return Completion.ALREADY_FINISHED
            }
        }
    }

    companion object {
        private const val QUEUED = 0
        private const val ADMITTED = 1
        private const val CANCELLED_QUEUED = 2
        private const val CANCELLED_ADMITTED = 3
        private const val FINISHED = 4
    }
}
