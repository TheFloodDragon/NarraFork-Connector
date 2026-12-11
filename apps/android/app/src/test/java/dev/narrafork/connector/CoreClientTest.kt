package dev.narrafork.connector

import org.junit.Assert.*
import org.junit.Test
import java.nio.charset.CharacterCodingException
import java.util.ArrayDeque
import java.util.concurrent.Executor
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

class CoreClientTest {
    private class Pump : Executor {
        private val pending = ArrayDeque<Runnable>()
        override fun execute(command: Runnable) { pending.addLast(command) }
        fun runAll() { while (pending.isNotEmpty()) pending.removeFirst().run() }
    }

    @Test fun utf8IsStandardAndRejectsLossyConversions() {
        val value = "\u0000\u4e2d\ud83d\ude42"
        val bytes = byteArrayOf(0, 0xe4.toByte(), 0xb8.toByte(), 0xad.toByte(),
            0xf0.toByte(), 0x9f.toByte(), 0x99.toByte(), 0x82.toByte())
        assertArrayEquals(bytes, CoreUtf8.encode(value))
        assertEquals(value, CoreUtf8.decode(bytes))
        assertThrows(CharacterCodingException::class.java) { CoreUtf8.encode("\ud800") }
        assertThrows(CharacterCodingException::class.java) { CoreUtf8.decode(byteArrayOf(0xc0.toByte(), 0x80.toByte())) }
    }

    @Test fun workAndCloseStayOrderedButCallbacksDoNotRevive() {
        val serial = Pump(); val main = Pump(); val queue = CoreQueue(serial, main)
        val seen = mutableListOf<String>()
        val token = byteArrayOf(90)
        queue.submit({ seen += "work"; token }, { seen += "unexpectedCallback" },
            discardInput = { seen += "cleanInput" }, discardResult = { it.fill(0) })
        serial.runAll() // callback waiting in the main queue
        queue.submit({ seen += "unwantedNetwork" }, { seen += "unwantedCallback" }, discardInput = { seen += "cleanQueuedInput" })
        queue.submit({ seen += "pause" }, {}, skipIfClosed = false)
        queue.close { seen += "release" }
        queue.close { seen += "doubleRelease" }
        queue.submit({ seen += "afterClose" }, {}, discardInput = { seen += "cleanRejected" })
        serial.runAll(); main.runAll()
        assertEquals(listOf("work", "cleanInput", "cleanRejected", "cleanQueuedInput", "pause", "release"), seen)
        assertArrayEquals(byteArrayOf(0), token)
    }

    @Test fun callbacksOwnBorrowedTokensOnlyUntilTheyReturn() {
        val serial = Pump(); val main = Pump(); val queue = CoreQueue(serial, main)
        val token = byteArrayOf(97); var released = false
        queue.submit({ token }, { assertArrayEquals(byteArrayOf(97), it); queue.close { released = true } },
            discardResult = { it.fill(0) })
        serial.runAll(); main.runAll(); serial.runAll()
        assertTrue(released); assertArrayEquals(byteArrayOf(0), token)
    }

    @Test fun staleTokenIsWipedWhenMainLooperNoLongerAcceptsMessages() {
        val serial = Pump(); val queue = CoreQueue(serial, Executor { throw RejectedExecutionException() })
        val token = byteArrayOf(7)
        queue.submit({ token }, { fail("unexpected callback") }, discardResult = { it.fill(0) })
        serial.runAll(); assertArrayEquals(byteArrayOf(0), token)
    }

    @Test fun blockedNetworkCannotDelayLockDisconnectOrCloseAndHandleLivesUntilReturn() {
        val control = Executors.newSingleThreadExecutor(); val network = Executors.newSingleThreadExecutor()
        val q = CoreQueue(control, Executor { it.run() }, network)
        val inside = CountDownLatch(1); val unblock = CountDownLatch(1); val locked = CountDownLatch(1)
        val disconnected = CountDownLatch(1); val cancelRust = CountDownLatch(1); val freed = CountDownLatch(1)
        val callbacks = AtomicInteger(); val wipes = AtomicInteger(); val releases = AtomicInteger()
        try {
            q.lease("one", null, { 42L }, { h ->
                assertEquals(42L, h); inside.countDown(); assertTrue(unblock.await(10, TimeUnit.SECONDS))
                assertEquals(0, releases.get()); 1
            }, { -1 }, { callbacks.incrementAndGet() }, { wipes.incrementAndGet() })
            assertTrue(inside.await(3, TimeUnit.SECONDS))
            q.revoke(); q.submit({ locked.countDown() }, {}, skipIfClosed = false)
            q.revoke("one"); q.submit({ disconnected.countDown() }, {}, skipIfClosed = false)
            q.close({ cancelRust.countDown() }) { releases.incrementAndGet(); freed.countDown() }
            q.close { fail("second free") }
            assertTrue(locked.await(3, TimeUnit.SECONDS)); assertTrue(disconnected.await(3, TimeUnit.SECONDS))
            assertTrue(cancelRust.await(3, TimeUnit.SECONDS)); assertEquals(1L, freed.count)
            unblock.countDown(); assertTrue(freed.await(3, TimeUnit.SECONDS))
            assertEquals(1, releases.get()); assertEquals(1, wipes.get()); assertEquals(0, callbacks.get())
        } finally { unblock.countDown(); control.shutdownNow(); network.shutdownNow() }
    }

    @Test fun revokeOnlyDropsTheSelectedServerAndPane() {
        val control = Pump(); val main = Pump(); val io = Pump(); val q = CoreQueue(control, main, io)
        val returned = mutableListOf<String>(); var cleaned = 0
        fun launch(id: String, pane: Long?) = q.lease(id, pane, { 4L }, { "$id:$pane" },
            { "error" }, { returned += it }, { cleaned++ })
        launch("a", null); launch("a", 7L); launch("a", 8L); launch("b", 7L)
        control.runAll(); io.runAll() // All four responses are waiting on the main thread.
        q.revoke("a", 7L); main.runAll(); control.runAll()
        assertEquals(listOf("a:null", "a:8", "b:7"), returned); assertEquals(4, cleaned)
        launch("a", null); q.revoke("a"); control.runAll(); io.runAll(); main.runAll()
        assertEquals(3, returned.size); assertEquals(5, cleaned)
    }

    @Test fun rejectingBusyNetworkReleasesCredentialAndLease() {
        val control = Pump(); val main = Pump(); val q = CoreQueue(control, main, Executor { throw RejectedExecutionException() })
        var cleaned = false; var freed = false; var rc = 0
        q.lease("a", null, { 5L }, { fail("busy executor cannot run work"); 0 }, { -6 }, { rc = it }, { cleaned = true })
        control.runAll(); main.runAll(); q.close { freed = true }; control.runAll()
        assertTrue(cleaned); assertTrue(freed); assertEquals(-6, rc)
    }

    @Test fun canceledReaderReleasesItsBusySlotBeforeAcquireDuringIoAndBeforeDelivery() {
        for (stage in 0..2) {
            val control = Pump(); val main = Pump(); val io = Pump(); val q = CoreQueue(control, main, io)
            var privateCallbacks = 0; var cancellations = 0; var cleaned = 0
            q.lease("one", 7L, { 42L }, { "private result" }, { "error" },
                { privateCallbacks++ }, { cleaned++ }, onCancelled = { cancellations++ })
            if (stage >= 1) control.runAll()
            if (stage >= 2) io.runAll()
            q.revoke("one", 7L)
            control.runAll(); io.runAll(); main.runAll(); control.runAll()
            q.revoke("one", 7L); main.runAll()
            assertEquals(0, privateCallbacks)
            assertEquals(1, cancellations)
            assertEquals(1, cleaned)
        }
    }

    @Test fun destroyedOwnerReceivesNeitherPrivateNorCancellationCallback() {
        val control = Pump(); val main = Pump(); val io = Pump(); val q = CoreQueue(control, main, io)
        q.lease("one", 7L, { 42L }, { "private" }, { "error" },
            { fail("closed owner") }, onCancelled = { fail("closed owner cancellation") })
        control.runAll(); io.runAll()
        q.close {}
        main.runAll(); control.runAll()
    }

    @Test fun revokeWipesCopiedSessionBeforeAnyCallbackMayPersistIt() {
        val control = Pump(); val main = Pump(); val q = CoreQueue(control, main)
        val token = byteArrayOf(91)
        q.submit({ token }, { fail("revoked token must not enter the vault") }, discardResult = { it.fill(0) }, scope = "one")
        control.runAll(); q.revoke("one"); main.runAll()
        assertArrayEquals(byteArrayOf(0), token)
    }
}
