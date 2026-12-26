package dev.narrafork.connector

import android.content.Context

/** Only a native confirmation writes this bit. It grants one exact account epoch/profile,
 * never a token, password, origin-wide permission or authority to skip independent /me. */
internal object WebSessionConsent {
    private fun key(id: String, epoch: Long, profile: String): String {
        require(opaqueId.matches(id) && opaqueId.matches(profile) && epoch > 0)
        return "$id.$epoch.$profile"
    }

    fun allowed(context: Context, id: String, epoch: Long, profile: String): Boolean = runCatching {
        context.applicationContext.getSharedPreferences("nf.host.web-consent", Context.MODE_PRIVATE)
            .getBoolean(key(id, epoch, profile), false)
    }.getOrDefault(false)

    fun grant(context: Context, id: String, epoch: Long, profile: String): Boolean = runCatching {
        val name = key(id, epoch, profile)
        val prefs = context.applicationContext.getSharedPreferences("nf.host.web-consent", Context.MODE_PRIVATE)
        val edit = prefs.edit()
        prefs.all.keys.filter { it.startsWith("$id.") && it != name }.forEach(edit::remove)
        edit.putBoolean(name, true).commit()
    }.getOrDefault(false)
}
