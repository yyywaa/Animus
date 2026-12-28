package dev.animus.android

import kotlinx.coroutines.runBlocking
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test
import java.io.File
import java.io.RandomAccessFile
import kotlin.random.Random

class UploadChunksTest {
    private fun withUpload(size: Int, test: suspend (RandomAccessFile, ByteArray) -> Unit) {
        val source = Random(42).nextBytes(size)
        val temp = File.createTempFile("upload", ".bin")
        try {
            temp.writeBytes(source)
            RandomAccessFile(temp, "r").use { file -> runBlocking { test(file, source) } }
        } finally {
            temp.delete()
        }
    }

    @Test fun slowRelayAndLostAckResumeWithoutCorruption() = withUpload(8 * 1024 * 1024 + 7) { file, source ->
        val received = ByteArray(source.size)
        var cursor = 0
        var attempts = 0
        val result = uploadChunks(file, true, { sent, _ -> assertEquals(cursor.toLong(), sent) }) { offset, bytes ->
            attempts++
            if (attempts == 1) error("write frame body: connection lost")
            if (offset == cursor.toLong()) {
                bytes.copyInto(received, cursor)
                cursor += bytes.size
            }
            if (attempts == 2) error("read frame len: early EOF")
            if (attempts == 3) assertTrue(offset + bytes.size < cursor)
            JSONObject().put("next", cursor).apply {
                if (cursor == source.size) put("attachment", "ok")
            }
        }
        assertEquals("ok", result.getString("attachment"))
        assertArrayEquals(source, received)
    }

    @Test fun neverReplayFinalChatOrPermissionsError() = withUpload(512 * 1024) { file, _ ->
        for (message in listOf("forbidden: file_receive", "upload timed out")) {
            var calls = 0
            val failure = runCatching {
                uploadChunks(file, true, { _, _ -> }) { _, _ ->
                    calls++
                    if (message.startsWith("forbidden") || calls > 1) error(message)
                    JSONObject().put("next", file.length() - 1)
                }
            }.exceptionOrNull()
            assertTrue(failure?.message.orEmpty().contains(message))
            assertEquals(if (message.startsWith("forbidden")) 1 else 2, calls)
        }
    }

    @Test fun smallAttachmentCanRetryBeforeRequest() = withUpload(100) { file, source ->
        var calls = 0
        uploadChunks(file, true, { _, _ -> }) { _, bytes ->
            if (++calls == 1) error("connect timed out")
            assertArrayEquals(source, bytes)
            JSONObject().put("next", source.size)
        }
        assertEquals(2, calls)
    }

    @Test fun boundedRetriesForEmptyFile() = withUpload(0) { file, _ ->
        var calls = 0
        val result = runCatching {
            uploadChunks(file, false, { _, _ -> }) { _, bytes ->
                assertTrue(bytes.isEmpty())
                calls++
                error("connect timed out")
            }
        }
        assertTrue(result.exceptionOrNull() is IllegalStateException)
        assertEquals(3, calls)
    }
}
