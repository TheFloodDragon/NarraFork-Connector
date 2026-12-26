package dev.narrafork.connector

import java.io.IOException
import java.io.InputStream
import java.util.concurrent.TimeUnit

/** One pull permits exactly one bounded chunk. The producer cannot buffer a whole export in
 * JNI/JSON, send ahead of the disk reader, duplicate a sequence, or change its declared size. */
internal class BlobTransfer(
    val length: Long,
    private val pull: (Int) -> Unit,
    private val timeoutMillis: Long = 30_000L,
) : InputStream() {
    private val gate = java.lang.Object()
    private var stopped = false
    private var pending = -1
    private var sequence = 0
    private var chunk: ByteArray? = null
    private var offset = 0
    private var received = 0L
    private var consumed = 0L

    init { require(length in 0..FileRules.MAX_BLOB && timeoutMillis in 1..60_000L) }

    val complete: Boolean get() = synchronized(gate) { consumed == length }

    /** Takes ownership on every path; a failed offer cannot keep plaintext in a spare queue. */
    fun accept(number: Int, bytes: ByteArray): Boolean = synchronized(gate) {
        if (stopped || pending < 0 || number != pending || chunk != null ||
            bytes.size != minOf(CHUNK.toLong(), length - received).toInt() || bytes.isEmpty()) {
            bytes.fill(0)
            false
        } else {
            pending = -1
            chunk = bytes
            offset = 0
            received += bytes.size
            gate.notifyAll()
            true
        }
    }

    override fun read(): Int {
        val one = ByteArray(1)
        return try { if (read(one, 0, 1) < 0) -1 else one[0].toInt() and 255 }
        finally { one.fill(0) }
    }

    override fun read(bytes: ByteArray, off: Int, len: Int): Int {
        if (off < 0 || len < 0 || off > bytes.size - len) throw IndexOutOfBoundsException()
        if (len == 0) return 0
        val deadline = System.nanoTime() + TimeUnit.MILLISECONDS.toNanos(timeoutMillis)
        while (true) {
            var request = -1
            synchronized(gate) {
                if (stopped) throw IOException("Blob transfer canceled")
                if (consumed == length) return -1
                val ready = chunk
                if (ready != null) {
                    val count = minOf(len, ready.size - offset)
                    ready.copyInto(bytes, off, offset, offset + count)
                    offset += count
                    consumed += count
                    if (offset == ready.size) { ready.fill(0); chunk = null; offset = 0 }
                    return count
                }
                if (pending < 0) { pending = sequence++; request = pending }
            }
            if (request >= 0) {
                try { pull(request) } catch (_: Exception) { close(); throw IOException("Blob producer unavailable") }
            }
            synchronized(gate) {
                while (!stopped && chunk == null) {
                    val left = deadline - System.nanoTime()
                    if (left <= 0) { close(); throw IOException("Blob chunk timed out") }
                    try { TimeUnit.NANOSECONDS.timedWait(gate, left) }
                    catch (_: InterruptedException) { Thread.currentThread().interrupt(); close(); throw IOException("Blob transfer interrupted") }
                }
            }
        }
    }

    override fun close() = synchronized(gate) {
        stopped = true
        chunk?.fill(0)
        chunk = null
        pending = -1
        gate.notifyAll()
    }

    companion object { const val CHUNK = 32 * 1024 }
}
