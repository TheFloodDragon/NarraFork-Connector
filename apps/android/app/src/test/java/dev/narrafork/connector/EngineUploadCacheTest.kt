package dev.narrafork.connector

import java.io.File
import java.io.IOException
import java.nio.file.Files
import org.junit.Assert.*
import org.junit.Assume.assumeNoException
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

class EngineUploadCacheTest {
    @get:Rule val temporary = TemporaryFolder()
    private val a = "a".repeat(32)
    private val b = "b".repeat(32)

    private fun link(path: File, target: File) {
        try { Files.createSymbolicLink(path.toPath(), target.toPath()) }
        catch (error: UnsupportedOperationException) { assumeNoException(error) }
        catch (error: IOException) { assumeNoException(error) }
    }

    @Test fun startingAnotherProfileCannotSweepLiveUploadsOrLegacyGlobalCopies() {
        val cache = temporary.newFolder("cache")
        val live = EngineUploadCache.create(cache, a, "selected.txt").apply { writeText("live A") }
        val stale = EngineUploadCache.create(cache, b, "selected.txt").apply { writeText("stale B") }
        val legacy = File(cache, "nf-gecko-${"1".repeat(32)}").apply { check(mkdir()) }
        val legacyFile = File(legacy, "selected.txt").apply { writeText("unattributed") }

        EngineUploadCache.sweep(cache, b)

        assertEquals("nf-gecko-uploads", live.parentFile.parentFile.name)
        assertEquals(a, live.parentFile.parentFile.parentFile.name)
        assertEquals("live A", live.readText())
        assertFalse(stale.exists())
        assertFalse(stale.parentFile.exists())
        assertEquals("unattributed", legacyFile.readText())
        EngineUploadCache.sweep(cache, a)
        assertFalse(live.exists())
        assertEquals("unattributed", legacyFile.readText())
    }

    @Test fun sameNamedSelectionsHaveSeparatePrivateCopies() {
        val cache = temporary.newFolder("cache")
        val first = EngineUploadCache.create(cache, a, "same name.txt").apply { writeText("first") }
        val second = EngineUploadCache.create(cache, a, "same name.txt").apply { writeText("second") }
        assertNotEquals(first.parentFile, second.parentFile)
        assertEquals("first", first.readText())
        assertEquals("second", second.readText())
        EngineUploadCache.sweep(cache, a)
        assertFalse(first.exists())
        assertFalse(second.exists())
    }

    @Test fun profileCleanupRootContainsAllNamedCopiesWithoutOwningAnotherProfilesCache() {
        val cache = temporary.newFolder("cache")
        val retired = EngineUploadCache.create(cache, a, "retired.txt").apply { writeText("retired") }
        val live = EngineUploadCache.create(cache, b, "live.txt").apply { writeText("live") }
        val profileCache = File(cache, a).canonicalFile
        assertEquals(profileCache, retired.parentFile.parentFile.parentFile)
        assertTrue(profileCache.deleteRecursively()) // Same exact cache root used by profile cleanup.
        assertFalse(retired.exists())
        assertEquals("live", live.readText())
    }

    @Test fun invalidProfilesAndNamesNeverCreateOrSweepDirectories() {
        val cache = temporary.newFolder("cache")
        for (profile in listOf("", "../$a", "a".repeat(31), "A".repeat(32))) {
            assertThrows(IllegalArgumentException::class.java) { EngineUploadCache.create(cache, profile, "file.txt") }
            assertThrows(IllegalArgumentException::class.java) { EngineUploadCache.sweep(cache, profile) }
        }
        for (name in listOf("", ".", "..", "../file.txt", "dir/file.txt", "dir\\file.txt", "bad\u0000.txt")) {
            assertThrows(IllegalArgumentException::class.java) { EngineUploadCache.create(cache, a, name) }
        }
        assertTrue(cache.listFiles()!!.isEmpty())
    }

    @Test fun profileDirectoryAliasesCannotExposeAnotherProfilesFiles() {
        val cache = temporary.newFolder("cache")
        val live = EngineUploadCache.create(cache, a, "live.txt").apply { writeText("keep") }
        link(File(cache, b), live.parentFile.parentFile.parentFile)
        assertThrows(IllegalStateException::class.java) { EngineUploadCache.create(cache, b, "other.txt") }
        EngineUploadCache.sweep(cache, b)
        assertEquals("keep", live.readText())
    }

    @Test fun aliasedCacheRootCannotCreateOrSweepOutsideThePrivateNamespace() {
        val cache = temporary.newFolder("cache")
        val outside = temporary.newFolder("outside")
        val task = File(outside, "2".repeat(32)).apply { check(mkdir()) }
        val file = File(task, "keep.txt").apply { writeText("outside") }
        val profile = File(cache, a).apply { check(mkdir()) }
        link(File(profile, "nf-gecko-uploads"), outside)
        assertThrows(IllegalStateException::class.java) { EngineUploadCache.create(cache, a, "other.txt") }
        EngineUploadCache.sweep(cache, a)
        assertEquals("outside", file.readText())
    }

    @Test fun sweepDoesNotFollowEntryLinksOrDeleteUnknownNestedFiles() {
        val cache = temporary.newFolder("cache")
        val own = EngineUploadCache.create(cache, a, "own.txt").apply { writeText("stale") }
        val owner = own.parentFile.parentFile
        val outside = temporary.newFolder("outside")
        val foreign = File(outside, "keep.txt").apply { writeText("foreign") }
        link(File(owner, "3".repeat(32)), outside)
        link(File(own.parentFile, "linked.txt"), foreign)
        val unknown = File(owner, "unknown").apply { check(mkdir()) }
        val unknownFile = File(unknown, "keep.txt").apply { writeText("unknown") }
        val nested = File(own.parentFile, "nested").apply { check(mkdir()) }
        val nestedFile = File(nested, "keep.txt").apply { writeText("nested") }

        EngineUploadCache.sweep(cache, a)

        assertFalse(own.exists())
        assertEquals("foreign", foreign.readText())
        assertEquals("unknown", unknownFile.readText())
        assertEquals("nested", nestedFile.readText())
        assertTrue(Files.isSymbolicLink(File(owner, "3".repeat(32)).toPath()))
        assertTrue(Files.isSymbolicLink(File(own.parentFile, "linked.txt").toPath()))
    }
}
