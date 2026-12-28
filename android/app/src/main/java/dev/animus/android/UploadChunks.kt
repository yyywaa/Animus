package dev.animus.android

import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import org.json.JSONObject
import java.io.RandomAccessFile

// A node allows 15 seconds for the entire encrypted request, including Base64.
internal suspend fun uploadChunks(
    file: RandomAccessFile,
    chat: Boolean,
    progress: (Long, Long) -> Unit,
    send: suspend (Long, ByteArray) -> JSONObject,
): JSONObject {
    val size = file.length()
    var offset = 0L
    var limit = 256 * 1024
    var failures = 0
    while (true) {
        currentCoroutineContext().ensureActive()
        val bytes = ByteArray(minOf(limit.toLong(), size - offset).toInt())
        file.seek(offset)
        file.readFully(bytes)
        val started = System.nanoTime()
        val response = try {
            send(offset, bytes)
        } catch (e: IllegalStateException) {
            currentCoroutineContext().ensureActive()
            val message = e.message.orEmpty()
            // Only transport errors from the JNI bridge. Never retry a remote rejection.
            val beforeRequest = message.startsWith("connect failed:") || message == "connect timed out" ||
                message.startsWith("open_bi failed:") || message == "open_bi timed out" ||
                message == "ServerHello timed out"
            val transient = beforeRequest || message == "upload timed out" ||
                message.startsWith("write frame ") || message.startsWith("read frame ")
            if (!transient) throw e
            // A final chat RPC consumes the staging row and creates a new attachment.
            if (!beforeRequest && chat && offset + bytes.size == size) {
                throw IllegalStateException("未收到附件确认，请检查接收端后再试 · $message", e)
            }
            if (++failures > 2) throw e
            limit = maxOf(64 * 1024, limit / 2)
            delay(300L * failures)
            continue
        }
        val next = response.getLong("next")
        check(next in 0..size && (next > offset || size == 0L)) { "Transfer interrupted. Select the file again." }
        progress(next, size)
        if (next == size) return response
        // The previous acknowledgement may have been lost. Trust the node's cursor.
        offset = next
        val elapsed = System.nanoTime() - started
        if (elapsed > 5_000_000_000L) limit = maxOf(64 * 1024, limit / 2)
        if (elapsed < 1_000_000_000L && failures == 0) limit = minOf(1024 * 1024, limit * 2)
        failures = 0
    }
}
