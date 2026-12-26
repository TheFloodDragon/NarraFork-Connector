package dev.narrafork.connector

import android.app.KeyguardManager
import android.content.Context
import android.content.SharedPreferences
import android.os.UserManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.nio.ByteBuffer
import java.nio.charset.CodingErrorAction
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal enum class SecretKind(val tag: String, val limit: Int) {
    SESSION("session", 16 * 1024), PASSWORD("password", 4096),
    CREDENTIALS("credentials", CredentialEnvelope.LIMIT), CACHE("cache", 32)
}

/** One owned pair, never a data class (its generated toString must not expose credentials). */
internal class NativeCredentials(val username: ByteArray, val password: ByteArray) : AutoCloseable {
    override fun close() { username.fill(0); password.fill(0) }
}

/** A versioned binary pair is sealed in one Keystore slot and one preferences transaction. */
internal object CredentialEnvelope {
    const val USER_LIMIT = 128
    const val PASSWORD_LIMIT = 4096
    const val LIMIT = 12 + USER_LIMIT + PASSWORD_LIMIT
    private const val VERSION = 1

    private fun valid(bytes: ByteArray, limit: Int): Boolean {
        if (bytes.size !in 1..limit || bytes.any { it == 0.toByte() }) return false
        return try {
            val chars = Charsets.UTF_8.newDecoder().onMalformedInput(CodingErrorAction.REPORT)
                .onUnmappableCharacter(CodingErrorAction.REPORT).decode(ByteBuffer.wrap(bytes))
            try { chars.hasRemaining() } finally { if (chars.hasArray()) chars.array().fill('\u0000') }
        } catch (_: java.nio.charset.CharacterCodingException) { false }
    }

    fun pack(username: ByteArray, password: ByteArray): ByteArray {
        require(valid(username, USER_LIMIT) && valid(password, PASSWORD_LIMIT))
        return ByteBuffer.allocate(12 + username.size + password.size).putInt(VERSION)
            .putInt(username.size).putInt(password.size).put(username).put(password).array()
    }

    fun unpack(bytes: ByteArray): NativeCredentials? {
        if (bytes.size !in 14..LIMIT) return null
        val data = ByteBuffer.wrap(bytes)
        if (data.int != VERSION) return null
        val userSize = data.int
        val passwordSize = data.int
        if (userSize !in 1..USER_LIMIT || passwordSize !in 1..PASSWORD_LIMIT ||
            userSize + passwordSize != data.remaining()) return null
        val pair = NativeCredentials(ByteArray(userSize).also { data.get(it) }, ByteArray(passwordSize).also { data.get(it) })
        return if (valid(pair.username, USER_LIMIT) && valid(pair.password, PASSWORD_LIMIT)) pair else {
            pair.close(); null
        }
    }
}

internal enum class SavedCredentialsState { COMPLETE, PASSWORD_ONLY, MISSING, UNAVAILABLE }

/** Missing is distinct from a locked, damaged or lost key: only Missing permits no-session fallback. */
internal sealed class StartupSession {
    object Missing : StartupSession()
    object Unavailable : StartupSession()
    class Found(val token: ByteArray) : StartupSession()
}

/** An explicit remember gesture owns a short-lived pair; cancellation and expiry wipe both fields. */
internal class PendingCredentials(
    val revision: Long,
    private var pair: NativeCredentials?,
    private val expiresAt: Long,
) : AutoCloseable {
    @Synchronized fun take(now: Long): NativeCredentials? {
        if (now >= expiresAt) { close(); return null }
        return pair.also { pair = null }
    }
    @Synchronized override fun close() { pair?.close(); pair = null }
}

internal object SecretScope {
    private const val PREFIX = "nf.host.secret.v1."

    fun serverHash(id: String): String {
        require(id.length == 32 && id.all { it in '0'..'9' || it in 'a'..'f' })
        return MessageDigest.getInstance("SHA-256").digest(id.toByteArray(Charsets.UTF_8))
            .joinToString("") { "%02x".format(java.util.Locale.ROOT, it) }
    }

    fun alias(hash: String, epoch: Long, kind: SecretKind) = "$PREFIX$hash.$epoch.${kind.tag}"
    fun canUse(epoch: Long, retired: Long) = epoch >= 0 && epoch > retired

    fun retiredAlias(key: String, hash: String, floor: Long): Boolean {
        val prefix = "$PREFIX$hash."
        if (!key.startsWith(prefix)) return false
        val parts = key.removePrefix(prefix).split('.')
        if (parts.size != 2 || SecretKind.entries.none { it.tag == parts[1] }) return false
        val epoch = parts[0].toLongOrNull() ?: return false
        return epoch in 0..floor && epoch.toString() == parts[0]
    }

    fun seal(key: SecretKey, alias: String, value: ByteArray): String {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        cipher.updateAAD(alias.toByteArray(Charsets.US_ASCII))
        val iv = cipher.iv
        check(iv.size == 12)
        return Base64.getEncoder().encodeToString(iv + cipher.doFinal(value))
    }

    fun writeCurrent(key: SecretKey, alias: String, value: ByteArray, maySave: () -> Boolean,
                     persist: (String) -> Boolean): Boolean {
        if (!maySave()) return false
        val owned = value.copyOf()
        try {
            if (!maySave()) return false
            val encoded = seal(key, alias, owned)
            return maySave() && persist(encoded)
        } finally { owned.fill(0) }
    }

    fun open(key: SecretKey, alias: String, encoded: String, limit: Int): ByteArray {
        require(encoded.length <= (limit + 32) * 2)
        val blob = Base64.getDecoder().decode(encoded)
        require(blob.size in 29..(28 + limit))
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, blob, 0, 12))
        cipher.updateAAD(alias.toByteArray(Charsets.US_ASCII))
        return cipher.doFinal(blob, 12, blob.size - 12)
    }
}

/** Blocking native-only API. The caller verifies instance/account/epoch and wipes returned arrays.
 * Nothing in this class reads a WebView, logs a credential, or replays a password. */
class PlatformSecrets(context: Context) {
    private val app = context.applicationContext
    private val random = SecureRandom()

    fun saveSession(serverId: String, epoch: Long, token: ByteArray, maySave: () -> Boolean = { true }) =
        save(serverId, epoch, SecretKind.SESSION, token, maySave)
    fun loadSession(serverId: String, epoch: Long) = load(serverId, epoch, SecretKind.SESSION)

    /** Delete only this exact website session; a later native login for the same epoch survives. */
    internal fun forgetSessionIfMatches(serverId: String, epoch: Long, digest: ByteArray): Boolean = safely(false) {
        require(digest.size == 32 && epoch >= 0)
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.SESSION))
        val alias = SecretScope.alias(hash, epoch, SecretKind.SESSION)
        val token = read(prefs, alias, SecretKind.SESSION) ?: return@safely false
        try {
            val actual = MessageDigest.getInstance("SHA-256").digest(token)
            try {
                if (!MessageDigest.isEqual(actual, digest)) return@safely false
                check(prefs.edit().remove(alias).commit())
                keys().deleteEntry(alias)
                true
            } finally { actual.fill(0) }
        } finally { token.fill(0) }
    }

    internal fun startupSession(serverId: String, epoch: Long): StartupSession = safely<StartupSession>(StartupSession.Unavailable) {
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.SESSION))
        val alias = SecretScope.alias(hash, epoch, SecretKind.SESSION)
        if (!prefs.contains(alias)) StartupSession.Missing
        else read(prefs, alias, SecretKind.SESSION)?.let { StartupSession.Found(it) } ?: StartupSession.Unavailable
    }

    /** Capture before a login begins. Forget invalidates this grant, but a new explicit gesture may save again. */
    internal fun credentialRevision(serverId: String, epoch: Long): Long? = safely(null) {
        val prefs = preferences(SecretScope.serverHash(serverId))
        check(usable(prefs, epoch, SecretKind.CREDENTIALS))
        prefs.getLong(CREDENTIAL_REVISION, 0).also { check(it >= 0) }
    }

    internal fun saveCredentials(serverId: String, epoch: Long, pair: NativeCredentials, consented: Boolean,
                                 revision: Long): Boolean = safely(false) {
        check(consented)
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.CREDENTIALS))
        check(revision >= 0 && revision == prefs.getLong(CREDENTIAL_REVISION, 0))
        val alias = SecretScope.alias(hash, epoch, SecretKind.CREDENTIALS)
        val legacy = SecretScope.alias(hash, epoch, SecretKind.PASSWORD)
        val bytes = CredentialEnvelope.pack(pair.username, pair.password)
        try {
            check(write(prefs, alias, bytes, removeAlias = legacy,
                maySave = { usable(prefs, epoch, SecretKind.CREDENTIALS) }))
        } finally { bytes.fill(0) }
        // The new pair is already durable; a failed obsolete-key cleanup must not hide that fact.
        runCatching { keys().deleteEntry(legacy) }
        true
    }

    internal fun loadCredentials(serverId: String, epoch: Long): NativeCredentials? = safely(null) {
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.CREDENTIALS))
        val bytes = read(prefs, SecretScope.alias(hash, epoch, SecretKind.CREDENTIALS), SecretKind.CREDENTIALS)
            ?: return@safely null
        try { CredentialEnvelope.unpack(bytes) } finally { bytes.fill(0) }
    }

    internal fun credentialsState(serverId: String, epoch: Long): SavedCredentialsState = safely(SavedCredentialsState.UNAVAILABLE) {
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.CREDENTIALS))
        when {
            prefs.contains(SecretScope.alias(hash, epoch, SecretKind.CREDENTIALS)) -> {
                val pair = loadCredentials(serverId, epoch)
                if (pair == null) SavedCredentialsState.UNAVAILABLE else {
                    pair.close(); SavedCredentialsState.COMPLETE
                }
            }
            prefs.contains(SecretScope.alias(hash, epoch, SecretKind.PASSWORD)) -> SavedCredentialsState.PASSWORD_ONLY
            else -> SavedCredentialsState.MISSING
        }
    }

    fun forgetCredentials(serverId: String, epoch: Long): Boolean = safely(false) {
        require(epoch >= 0)
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        val pair = SecretScope.alias(hash, epoch, SecretKind.CREDENTIALS)
        val legacy = SecretScope.alias(hash, epoch, SecretKind.PASSWORD)
        val revision = prefs.getLong(CREDENTIAL_REVISION, 0)
        check(revision in 0 until Long.MAX_VALUE)
        // Durable deletion and grant revocation are one commit; a late success cannot re-save the pair.
        check(prefs.edit().remove(pair).remove(legacy).putLong(CREDENTIAL_REVISION, revision + 1)
            .putLong(FORGOT, maxOf(prefs.getLong(FORGOT, -1), epoch)).commit())
        // The ciphertext and any save grant are already gone; an orphan wrapping key contains no password.
        runCatching { keys().deleteEntry(pair) }
        runCatching { keys().deleteEntry(legacy) }
        true
    }

    /** A separate random data key for the Rust store; its wrapping key never leaves Keystore. */
    fun cacheKey(serverId: String, epoch: Long): ByteArray? = safely(null) {
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, SecretKind.CACHE))
        val alias = SecretScope.alias(hash, epoch, SecretKind.CACHE)
        if (prefs.contains(alias)) {
            read(prefs, alias, SecretKind.CACHE)?.also { check(it.size == 32) }
        } else {
            val dataKey = ByteArray(32).also(random::nextBytes)
            try {
                check(write(prefs, alias, dataKey))
                dataKey.copyOf()
            } finally { dataKey.fill(0) }
        }
    }

    /** Protects the shared core's proxy credentials independently of any server login. */
    internal fun proxySettingsKey(): ByteArray? = safely(null) {
        check(app.getSystemService(UserManager::class.java)?.isUserUnlocked == true)
        val prefs = app.getSharedPreferences("nf.host.proxy", Context.MODE_PRIVATE)
        val stored = prefs.getString(PROXY_KEY, null)
        if (stored != null) {
            val key = keys().getKey(PROXY_KEY, null) as? SecretKey ?: return@safely null
            val bytes = SecretScope.open(key, PROXY_KEY, stored, 32)
            if (bytes.size == 32) bytes else { bytes.fill(0); null }
        } else {
            val bytes = ByteArray(32).also(random::nextBytes)
            try {
                check(write(prefs, PROXY_KEY, bytes))
                bytes.copyOf()
            } finally { bytes.fill(0) }
        }
    }

    /** Called on explicit logout/removal after the core persists its cleanup marker.
     * Idempotent after process death; never erases a later epoch or a different server. */
    fun clear(serverId: String, retiredEpoch: Long): Boolean = safely(false) {
        require(retiredEpoch >= 0)
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        val floor = maxOf(prefs.getLong(RETIRED, -1), retiredEpoch)
        check(prefs.edit().putLong(RETIRED, floor).commit())
        val keys = keys()
        val qualified: (String) -> Boolean = { SecretScope.retiredAlias(it, hash, floor) }
        keys.aliases().toList().filter(qualified).forEach(keys::deleteEntry)
        val editor = prefs.edit()
        prefs.all.keys.filter(qualified).forEach(editor::remove)
        editor.commit() // The durable floor survives success and same-ID re-adds.
    }

    private fun preferences(hash: String) = app.getSharedPreferences("nf.host.secrets.$hash", Context.MODE_PRIVATE)

    private fun usable(prefs: SharedPreferences, epoch: Long, kind: SecretKind): Boolean =
        app.getSystemService(UserManager::class.java)?.isUserUnlocked == true &&
            app.getSystemService(KeyguardManager::class.java)?.let { !it.isDeviceLocked && !it.isKeyguardLocked } == true &&
            SecretScope.canUse(epoch, prefs.getLong(RETIRED, -1)) &&
            (kind != SecretKind.PASSWORD || epoch > prefs.getLong(FORGOT, -1))

    private fun save(id: String, epoch: Long, kind: SecretKind, bytes: ByteArray,
                     maySave: () -> Boolean = { true }): Boolean = safely(false) {
        require(bytes.size in 1..kind.limit)
        val hash = SecretScope.serverHash(id)
        val prefs = preferences(hash)
        check(maySave() && usable(prefs, epoch, kind))
        write(prefs, SecretScope.alias(hash, epoch, kind), bytes,
            maySave = { maySave() && usable(prefs, epoch, kind) })
    }

    private fun load(id: String, epoch: Long, kind: SecretKind): ByteArray? = safely(null) {
        val hash = SecretScope.serverHash(id)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, kind))
        read(prefs, SecretScope.alias(hash, epoch, kind), kind)
    }

    private fun read(prefs: SharedPreferences, alias: String, kind: SecretKind): ByteArray? {
        val encoded = prefs.getString(alias, null) ?: return null
        val key = keys().getKey(alias, null) as? SecretKey ?: return null
        return SecretScope.open(key, alias, encoded, kind.limit)
    }

    private fun write(prefs: SharedPreferences, alias: String, bytes: ByteArray, removeAlias: String? = null,
                      maySave: () -> Boolean = { true }): Boolean {
        if (!maySave()) return false
        val key = keys().getKey(alias, null) as? SecretKey ?: run {
            check(!prefs.contains(alias)) // Never silently replace a lost key.
            KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, KEYSTORE).run {
                init(KeyGenParameterSpec.Builder(alias, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                    .setKeySize(256).setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setRandomizedEncryptionRequired(true).build())
                generateKey()
            }
        }
        return SecretScope.writeCurrent(key, alias, bytes, maySave) { sealed ->
            val editor = prefs.edit().putString(alias, sealed).apply { if (removeAlias != null) remove(removeAlias) }
            // Recheck the document/token lease immediately before the durable write, not only before encryption.
            maySave() && editor.commit()
        }
    }

    private fun keys() = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    private inline fun <T> safely(failure: T, action: () -> T): T = synchronized(LOCK) {
        try { action() } catch (_: Exception) { failure }
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val RETIRED = "retired-through"
        const val FORGOT = "password-forgotten-through"
        const val CREDENTIAL_REVISION = "credentials-consent-revision"
        const val PROXY_KEY = "nf.host.proxy.v1.settings-key"
        val LOCK = Any()
    }
}
