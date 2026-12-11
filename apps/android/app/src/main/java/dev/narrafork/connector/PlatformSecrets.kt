package dev.narrafork.connector

import android.app.KeyguardManager
import android.content.Context
import android.content.SharedPreferences
import android.os.UserManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.util.Base64
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

internal enum class SecretKind(val tag: String, val limit: Int) {
    SESSION("session", 16 * 1024), PASSWORD("password", 4096), CACHE("cache", 32)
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

    fun saveSession(serverId: String, epoch: Long, token: ByteArray) = save(serverId, epoch, SecretKind.SESSION, token)
    fun loadSession(serverId: String, epoch: Long) = load(serverId, epoch, SecretKind.SESSION)

    fun savePassword(serverId: String, epoch: Long, password: ByteArray, consented: Boolean): Boolean =
        consented && save(serverId, epoch, SecretKind.PASSWORD, password)

    fun loadPassword(serverId: String, epoch: Long) = load(serverId, epoch, SecretKind.PASSWORD)

    fun forgetPassword(serverId: String, epoch: Long): Boolean = safely(false) {
        require(epoch >= 0)
        val hash = SecretScope.serverHash(serverId)
        val prefs = preferences(hash)
        val alias = SecretScope.alias(hash, epoch, SecretKind.PASSWORD)
        // Latch opt-out before deletion so a late successful login cannot restore it.
        check(prefs.edit().remove(alias).putLong(FORGOT, maxOf(prefs.getLong(FORGOT, -1), epoch)).commit())
        keys().deleteEntry(alias)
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

    private fun save(id: String, epoch: Long, kind: SecretKind, bytes: ByteArray): Boolean = safely(false) {
        require(bytes.size in 1..kind.limit)
        val hash = SecretScope.serverHash(id)
        val prefs = preferences(hash)
        check(usable(prefs, epoch, kind))
        write(prefs, SecretScope.alias(hash, epoch, kind), bytes)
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

    private fun write(prefs: SharedPreferences, alias: String, bytes: ByteArray): Boolean {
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
        return prefs.edit().putString(alias, SecretScope.seal(key, alias, bytes)).commit()
    }

    private fun keys() = KeyStore.getInstance(KEYSTORE).apply { load(null) }

    private inline fun <T> safely(failure: T, action: () -> T): T = synchronized(LOCK) {
        try { action() } catch (_: Exception) { failure }
    }

    private companion object {
        const val KEYSTORE = "AndroidKeyStore"
        const val RETIRED = "retired-through"
        const val FORGOT = "password-forgotten-through"
        const val PROXY_KEY = "nf.host.proxy.v1.settings-key"
        val LOCK = Any()
    }
}
