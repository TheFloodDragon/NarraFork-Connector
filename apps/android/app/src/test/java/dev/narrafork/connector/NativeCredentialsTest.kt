package dev.narrafork.connector

import java.nio.ByteBuffer
import javax.crypto.KeyGenerator
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

/** Synthetic JVM fixtures only: no device Keystore, real account, network or browser is opened. */
class NativeCredentialsTest {
    private val server = Server("0".repeat(32), "Fixture", "https://local.invalid/nf/", "1".repeat(32), false, 7, "subject-not-username", null)
    private fun account() = JSONObject().put("serverId", server.id).put("profile", server.profile).put("authEpoch", server.epoch)
        .put("credentialSource", "savedSession").put("savedCredentialsSource", "nativePassword")
        .put("credentialsSaved", true).put("startupAutoLogin", true).put("startupEligible", true)
        .put("startupAttempted", false).put("webEnabled", true).put("nativeEnabled", true)
    private fun attempt(id: Any = 9L, action: Any = "restoreSession") = JSONObject().put("ok", true)
        .put("data", JSONObject().put("attempt", id).put("action", action))
    private fun pair() = NativeCredentials("真实登录名@example.invalid".toByteArray(), "synthetic-password-非真实".toByteArray())

    @Test fun completeBinaryPairRoundTripsWithoutReplacingTheLoginNameWithTheSubject() {
        val owned = pair()
        val packed = CredentialEnvelope.pack(owned.username, owned.password)
        val unpacked = CredentialEnvelope.unpack(packed)!!
        assertArrayEquals(owned.username, unpacked.username)
        assertArrayEquals(owned.password, unpacked.password)
        assertFalse(unpacked.username.contentEquals(server.user!!.toByteArray()))
        assertFalse(unpacked.toString().contains("synthetic-password"))
        assertFalse(unpacked.toString().contains("真实登录名"))
        unpacked.close(); assertTrue(unpacked.username.all { it == 0.toByte() }); assertTrue(unpacked.password.all { it == 0.toByte() })
        owned.close(); packed.fill(0)
    }

    @Test fun malformedTruncatedLegacyAndOversizedRecordsNeverYieldHalfCredentials() {
        val owned = pair()
        val bytes = CredentialEnvelope.pack(owned.username, owned.password)
        for (length in 0 until bytes.size) assertNull("length=$length", CredentialEnvelope.unpack(bytes.copyOf(length)))
        assertNull(CredentialEnvelope.unpack(bytes + 0.toByte()))
        assertNull(CredentialEnvelope.unpack(owned.password))
        for ((offset, value) in listOf(0 to 2, 4 to 0, 4 to -1, 4 to 129, 8 to 0, 8 to -1, 8 to 4097)) {
            val changed = bytes.copyOf()
            ByteBuffer.wrap(changed).putInt(offset, value)
            assertNull(CredentialEnvelope.unpack(changed)); changed.fill(0)
        }
        val malformed = bytes.copyOf().also { it[12] = 0xff.toByte() }
        assertNull(CredentialEnvelope.unpack(malformed))
        malformed.fill(0); owned.close(); bytes.fill(0)
    }

    @Test fun onlyCompleteBoundedUtf8MayBeSealed() {
        val user = "fixture-user".toByteArray()
        val password = "fixture-password".toByteArray()
        for (invalid in listOf(ByteArray(0), ByteArray(129) { 65 }, byteArrayOf(0), byteArrayOf(0xff.toByte())))
            assertThrows(IllegalArgumentException::class.java) { CredentialEnvelope.pack(invalid, password) }
        for (invalid in listOf(ByteArray(0), ByteArray(4097) { 65 }, byteArrayOf(0), byteArrayOf(0xff.toByte())))
            assertThrows(IllegalArgumentException::class.java) { CredentialEnvelope.pack(user, invalid) }
        val edge = CredentialEnvelope.pack(ByteArray(128) { 65 }, ByteArray(4096) { 66 })
        assertEquals(CredentialEnvelope.LIMIT, edge.size)
        CredentialEnvelope.unpack(edge)!!.close(); edge.fill(0); user.fill(0); password.fill(0)
    }

    @Test fun pairCiphertextIsBoundToItsOwnPurposeServerAndEpoch() {
        val key = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
        val hash = SecretScope.serverHash(server.id)
        val alias = SecretScope.alias(hash, server.epoch, SecretKind.CREDENTIALS)
        val owned = pair()
        val bytes = CredentialEnvelope.pack(owned.username, owned.password)
        val sealed = SecretScope.seal(key, alias, bytes)
        assertArrayEquals(bytes, SecretScope.open(key, alias, sealed, CredentialEnvelope.LIMIT))
        for (other in listOf(SecretScope.alias(hash, server.epoch, SecretKind.PASSWORD),
            SecretScope.alias(hash, server.epoch + 1, SecretKind.CREDENTIALS),
            SecretScope.alias(SecretScope.serverHash("2".repeat(32)), server.epoch, SecretKind.CREDENTIALS))) {
            assertThrows(java.security.GeneralSecurityException::class.java) {
                SecretScope.open(key, other, sealed, CredentialEnvelope.LIMIT)
            }
        }
        assertTrue(SecretScope.retiredAlias(alias, hash, server.epoch))
        assertFalse(SecretScope.retiredAlias(alias, hash, server.epoch - 1))
        owned.close(); bytes.fill(0)
    }

    @Test fun pendingMfaPairExpiresAndCancellationClearsBothFields() {
        val expired = pair()
        val pending = PendingCredentials(3, expired, 100)
        assertNull(pending.take(100)); assertNull(pending.take(99))
        assertTrue(expired.username.all { it == 0.toByte() }); assertTrue(expired.password.all { it == 0.toByte() })
        val cancelled = pair()
        val second = PendingCredentials(4, cancelled, 100)
        second.close(); second.close()
        assertNull(second.take(1))
        assertTrue(cancelled.username.all { it == 0.toByte() }); assertTrue(cancelled.password.all { it == 0.toByte() })
    }

    @Test fun pendingPairTransfersOwnershipOnlyOnceBeforeItsDeadline() {
        val owned = pair()
        val pending = PendingCredentials(5, owned, 100)
        assertEquals(5L, pending.revision)
        assertSame(owned, pending.take(99)); assertNull(pending.take(99))
        pending.close() // A completed transfer is now the storage worker's responsibility.
        assertTrue(owned.password.any { it != 0.toByte() })
        owned.close()
    }

    @Test fun startupSnapshotWaitsForForegroundUnlockAndNetworkButNeverRequiresSelection() {
        val gate = NativeStartupGate()
        assertTrue(gate.claim(false, true, listOf(server)).isEmpty())
        assertTrue(gate.claim(true, false, listOf(server)).isEmpty())
        val cleaning = server.copy(id = "2".repeat(32), cleanup = "logout")
        assertEquals(listOf(server), gate.claim(true, true, listOf(server, server.copy(name = "duplicate"), cleaning)))
        assertTrue(gate.claim(true, true, listOf(server.copy(selected = true), server.copy(id = "3".repeat(32)))).isEmpty())
        assertTrue(gate.claim(false, false, listOf(server)).isEmpty())
        assertTrue(gate.claim(true, true, listOf(server)).isEmpty())
    }

    @Test fun accountMetadataNeedsExactBindingStrictBooleansAndACompleteSavedPair() {
        assertTrue(NativeAccount.parse(account(), server)!!.canStart)
        for ((field, invalid) in listOf("serverId" to "2".repeat(32), "profile" to "3".repeat(32), "authEpoch" to 8,
            "authEpoch" to "7", "credentialSource" to "cookie", "savedCredentialsSource" to "webViewSession"))
            assertNull(NativeAccount.parse(account().put(field, invalid), server))
        for (field in listOf("credentialsSaved", "startupAutoLogin", "startupEligible", "startupAttempted", "webEnabled", "nativeEnabled")) {
            assertNull(NativeAccount.parse(account().put(field, "true"), server))
            assertNull(NativeAccount.parse(account().apply { remove(field) }, server))
        }
        assertNull(NativeAccount.parse(account().put("savedCredentialsSource", JSONObject.NULL), server))
        assertNull(NativeAccount.parse(account().put("credentialsSaved", false), server))
        val unsaved = account().put("credentialsSaved", false).put("savedCredentialsSource", JSONObject.NULL)
            .put("credentialSource", JSONObject.NULL)
        assertFalse(NativeAccount.parse(unsaved, server)!!.canStart)
        assertNull(NativeAccount.parse(account().apply { remove("credentialSource") }, server))
        assertFalse(NativeAccount.parse(account(), server)!!.webSessionAuthorized)
        assertTrue(NativeAccount.parse(account().put("webSessionAuthorized", true), server)!!.webSessionAuthorized)
        assertNull(NativeAccount.parse(account().put("webSessionAuthorized", "true"), server))
    }

    @Test fun aWebOnlyFirstLoginCanOfferImportWithoutClaimingItWasAlreadyVerified() {
        val first = account().put("nativeEnabled", false).put("webSessionAuthorized", false)
            .put("credentialSource", JSONObject.NULL).put("credentialsSaved", false)
            .put("savedCredentialsSource", JSONObject.NULL).put("startupEligible", false)
        val parsed = NativeAccount.parse(first, server)!!
        assertTrue(parsed.canImportWebSession)
        assertFalse(parsed.nativeEnabled)
        assertFalse(parsed.webSessionAuthorized)
        assertFalse(parsed.canStart)
        assertFalse(NativeAccount.parse(first.put("webEnabled", false), server)!!.canImportWebSession)
    }

    @Test fun disablingStartupKeepsSavedCredentialMetadataButNeverAdmitsALogin() {
        val disabled = NativeAccount.parse(account().put("startupAutoLogin", false), server)!!
        assertTrue(disabled.credentialsSaved)
        assertEquals("nativePassword", disabled.savedCredentialsSource)
        assertFalse(disabled.canStart)
        assertFalse(NativeAccount.parse(account().put("startupAttempted", true), server)!!.canStart)
        assertFalse(NativeAccount.parse(account().put("startupEligible", false), server)!!.canStart)
    }

    @Test fun startupTicketMustComeFromAnExactSuccessfulCoreInstruction() {
        assertEquals(9L, StartupAttempt.parse(attempt())!!.id)
        for (bad in listOf<Any>("9", 0, -1, 9.5, true, JSONObject.NULL, 9007199254740992L))
            assertNull(StartupAttempt.parse(attempt(bad)))
        for (bad in listOf<Any>("authenticate", "restore", "RESTORESESSION", true, JSONObject.NULL))
            assertNull(StartupAttempt.parse(attempt(action = bad)))
        assertNull(StartupAttempt.parse(attempt().put("ok", false)))
        assertNull(StartupAttempt.parse(attempt().put("ok", "true")))
    }

    @Test fun onlyExplicitCodeThreePermitsOnePasswordFallback() {
        val allowed = StartupAttempt.parse(attempt())!!
        assertTrue(allowed.fallback(3)); assertFalse(allowed.fallback(3))
        for (rc in listOf(0, 1, 2, 4, -1, -2, -3, -4, -5, -6, -7)) {
            val blocked = StartupAttempt.parse(attempt())!!
            assertFalse("rc=$rc", blocked.fallback(rc))
            assertFalse("late rc3 after $rc", blocked.fallback(3))
        }
    }

    @Test fun verifiedWebsiteSessionIsAListModeNotAnAccountSettingProof() {
        val row = JSONObject().put("id", server.id).put("profile", server.profile).put("name", server.name)
            .put("url", server.url).put("selected", true).put("authEpoch", server.epoch)
            .put("userId", server.user).put("cleanup", JSONObject.NULL)
            .put("loginMode", "webviewSession").put("loginState", "verified").put("verifiedAt", 42L)
        assertEquals("webviewSession", Server.parse(row, loginSnapshot = true).loginMode)
        assertEquals("verified", Server.parse(row, loginSnapshot = true).loginState)
        assertEquals("unavailable", Server.parse(row).loginState)
        assertEquals("已核验网页会话", LoginStatus.source("webviewSession", true))
        assertEquals("Verified website session", LoginStatus.source("webviewSession", false))
        val metadata = NativeAccount.parse(account().put("credentialSource", "webViewSession"), server)!!
        assertEquals("webViewSession", metadata.credentialSource)
        assertEquals("subject-not-username", server.user)
    }

    @Test fun accountScopeIncludesMountProfileEpochButNotAConnectionSelectionShortcut() {
        assertTrue(sameAccountScope(server, server.copy(selected = true)))
        assertTrue(sameAccountScope(server, server.copy(name = "Renamed")))
        for (changed in listOf(server.copy(id = "2".repeat(32)), server.copy(profile = "3".repeat(32)),
            server.copy(epoch = 8), server.copy(url = "https://local.invalid/other/"), server.copy(cleanup = "logout")))
            assertFalse(sameAccountScope(server, changed))
        assertFalse(sameAccountScope(server, null))
    }
}
