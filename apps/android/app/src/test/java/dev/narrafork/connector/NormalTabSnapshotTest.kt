package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test

class NormalTabSnapshotTest {
    private val first = "a".repeat(32)
    private val second = "b".repeat(32)

    @Test fun lastOrdinaryPageCanBeAuthoritativelyClosed() {
        assertTrue(validNormalTabSnapshot(emptyList(), null))
        assertFalse(validNormalTabSnapshot(emptyList(), first))
        assertTrue(validNormalTabSnapshot(listOf(first, second), first))
        assertTrue(validNormalTabSnapshot(listOf(second), null))
    }

    @Test fun emptySupportDoesNotWeakenIdentityOrSizeLimits() {
        assertFalse(validNormalTabSnapshot(listOf(first, first), first))
        assertFalse(validNormalTabSnapshot(listOf(first), second))
        assertFalse(validNormalTabSnapshot(listOf("file:///private"), null))
        assertFalse(validNormalTabSnapshot((1..9).map { "%032x".format(it) }, null))
        assertTrue(validNormalTabSnapshot((1..8).map { "%032x".format(it) }, null))
    }
}
