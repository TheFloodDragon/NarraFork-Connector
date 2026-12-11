package dev.narrafork.connector

import android.content.Context
import android.content.Intent
import android.os.Binder
import android.os.Bundle
import android.os.IBinder
import android.os.Parcel
import android.os.Process
import java.util.concurrent.atomic.AtomicBoolean
import org.json.JSONObject

/** The launch carries a same-UID capability for one in-memory copy of the active credentials. */
internal object EmbeddedProxySource {
    const val EXTRA = "dev.narrafork.connector.embedded.PROXY_SOURCE"
    private const val READ = IBinder.FIRST_CALL_TRANSACTION

    fun attach(context: Context, intent: Intent, proxy: HostProxy) {
        if (!proxy.hasCredentials) return
        val core = (context as MainActivity).core
        val app = context.applicationContext
        val source = object : Binder() {
            private val used = AtomicBoolean()

            override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
                if (code != READ) return super.onTransact(code, data, reply, flags)
                if (getCallingUid() != Process.myUid() || data.dataAvail() != 0 || reply == null ||
                    !EmbeddedPageOwner.unlocked(app) || !used.compareAndSet(false, true)) return false
                val packed = core.copyActiveProxyCredentials() ?: return false
                try { reply.writeByteArray(packed) } finally { packed.fill(0) }
                return true
            }
        }
        intent.putExtras(Bundle().apply { putBinder(EXTRA, source) })
    }

    fun copy(source: IBinder, proxy: HostProxy): JSONObject {
        val request = Parcel.obtain()
        val reply = Parcel.obtain()
        try {
            check(source.transact(READ, request, reply, 0))
            val packed = requireNotNull(reply.createByteArray())
            try {
                require(packed.size in 3..511)
                val split = 1 + (packed[0].toInt() and 255)
                require(split in 2 until packed.size)
                val username = packed.copyOfRange(1, split)
                val password = packed.copyOfRange(split, packed.size)
                try {
                    val pair = proxy.credentialInput(CoreUtf8.decode(username), CoreUtf8.decode(password))
                    return proxy.routeJson().put("username", pair.getString("username"))
                        .put("password", pair.getString("password"))
                } finally {
                    username.fill(0)
                    password.fill(0)
                }
            } finally {
                packed.fill(0)
            }
        } finally {
            reply.recycle()
            request.recycle()
        }
    }
}
