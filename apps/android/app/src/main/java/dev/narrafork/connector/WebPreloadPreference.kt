package dev.narrafork.connector

import android.content.Context
import android.content.SharedPreferences

/** An opt-in for one existing web identity, not a saved page, URL or authorization. */
internal class WebPreloadPreference(
    private val read: () -> String?,
    private val write: (String?) -> Unit,
) {
    constructor(context: Context) : this(context.applicationContext.getSharedPreferences("web-preload-v1", Context.MODE_PRIVATE))

    private constructor(prefs: SharedPreferences) : this(
        { try { prefs.getString("target", null) } catch (_: ClassCastException) { null } },
        { value -> prefs.edit().apply { if (value == null) remove("target") else putString("target", value) }.apply() },
    )

    private data class Binding(val id: String, val profile: String, val epoch: Long) {
        fun encode() = "$id:$profile:$epoch"

        companion object {
            private fun checked(id: String, profile: String, epoch: Long): Binding? =
                if (opaqueId.matches(id) && opaqueId.matches(profile) && epoch in 1L..9007199254740991L)
                    Binding(id, profile, epoch) else null

            fun from(s: Server) = checked(s.id, s.profile, s.epoch)

            fun decode(raw: String?): Binding? {
                if (raw == null || raw.length !in 67..82) return null
                val parts = raw.split(':', limit = 3)
                if (parts.size != 3) return null
                val epoch = parts[2].toLongOrNull() ?: return null
                return checked(parts[0], parts[1], epoch)?.takeIf { it.encode() == raw }
            }
        }
    }

    fun remember(s: Server) {
        if (s.selected && s.cleanup == null) Binding.from(s)?.let { write(it.encode()) }
    }

    fun matches(s: Server): Boolean = Binding.decode(read())?.let { it == Binding.from(s) } == true

    fun forget(id: String) {
        if (Binding.decode(read())?.id == id) write(null)
    }

    fun candidate(servers: Collection<Server>): Server? {
        val binding = Binding.decode(read()) ?: return null
        return servers.singleOrNull { it.id == binding.id }
            ?.takeIf { it.selected && it.cleanup == null && binding == Binding.from(it) }
    }
}
