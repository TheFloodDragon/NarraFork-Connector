package dev.narrafork.connector

/** UI-thread, session-local reservations. The caller still needs openExistingWeb before any navigation. */
internal class WebPreloadPreference {
    var enabled = false
        private set
    private val attempted = mutableSetOf<String>()
    private val pending = linkedMapOf<String, Server>()

    fun update(enabled: Boolean, enableHere: Boolean, connected: Collection<Server>) {
        this.enabled = enabled
        if (!enabled) clearPending()
        else if (enableHere) {
            clearPending()
            attempted.clear() // An explicit enable starts a new round; a settings read does not.
            connected.forEach(::offer)
        }
    }

    fun offer(server: Server) {
        if (enabled && server.selected && server.cleanup == null && attempted.add(server.id))
            pending[server.id] = server
    }

    fun skip(id: String) {
        attempted.add(id)
        pending.remove(id)
    }

    fun forget(id: String) {
        attempted.remove(id)
        pending.remove(id)
    }

    fun clearPending() = pending.clear()

    fun take(servers: Map<String, Server>, occupied: (String) -> Boolean): Server? {
        if (!enabled) return null
        val entries = pending.values.iterator()
        while (entries.hasNext()) {
            val requested = entries.next()
            entries.remove()
            val current = servers[requested.id] ?: continue
            if (webBinding(requested, current) && !occupied(current.id)) return current
        }
        return null
    }
}
