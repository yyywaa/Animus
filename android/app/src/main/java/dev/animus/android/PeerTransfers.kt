package dev.animus.android

import android.content.Context
import android.net.Uri
import android.provider.OpenableColumns
import android.util.Base64
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.withContext
import org.json.JSONObject
import java.io.File
import java.io.RandomAccessFile
import java.security.MessageDigest

data class OfferedFile(val id: Long, val name: String, val size: Long, val digest: String)

private const val CHUNK = 1024 * 1024
private const val MAX_FILE = 128L * CHUNK

class PeerTransfers(private val context: Context, private val host: PairedHost) {
    private suspend fun rpc(action: String, payload: JSONObject = JSONObject()) =
        IrohBridge.clientCall(host.endpointId, action, payload, host.directAddr).getOrThrow()

    suspend fun list(): List<OfferedFile> {
        val rows = rpc("file_offers").getJSONArray("files")
        return List(rows.length()) { i ->
            val row = rows.getJSONObject(i)
            val file = OfferedFile(row.getLong("id"), row.getString("name"), row.getLong("size"), row.getString("digest"))
            require(file.size in 0..MAX_FILE && file.digest.matches(Regex("[a-f0-9]{64}")))
            require(file.name.isNotBlank() && !file.name.contains('/') && !file.name.contains('\\'))
            file
        }
    }

    private fun hash(file: File): String {
        val sha = MessageDigest.getInstance("SHA-256")
        file.inputStream().buffered().use { input ->
            val buf = ByteArray(65536)
            while (true) {
                val count = input.read(buf)
                if (count < 0) break
                sha.update(buf, 0, count)
            }
        }
        return sha.digest().joinToString("") { "%02x".format(it.toInt() and 255) }
    }

    suspend fun send(uri: Uri, progress: (Long, Long) -> Unit) = withContext(Dispatchers.IO) {
        val resolver = context.contentResolver
        val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use {
            if (it.moveToFirst()) it.getString(0) else null
        } ?: "upload.bin"
        val temp = File.createTempFile("transfer", ".part", context.cacheDir)
        try {
            requireNotNull(resolver.openInputStream(uri)).use { input ->
                temp.outputStream().use { output ->
                    val buffer = ByteArray(65536)
                    var total = 0L
                    while (true) {
                        currentCoroutineContext().ensureActive()
                        val count = input.read(buffer)
                        if (count < 0) break
                        total += count
                        require(total <= MAX_FILE) { "Maximum file size is 128 MiB" }
                        output.write(buffer, 0, count)
                    }
                }
            }
            val digest = hash(temp)
            val size = temp.length()
            RandomAccessFile(temp, "r").use { file ->
                var offset = 0L
                do {
                    currentCoroutineContext().ensureActive()
                    val bytes = ByteArray(minOf(CHUNK.toLong(), size - offset).toInt())
                    file.seek(offset)
                    file.readFully(bytes)
                    val payload = JSONObject().put("name", name).put("size", size)
                        .put("digest", digest).put("offset", offset)
                        .put("data", Base64.encodeToString(bytes, Base64.NO_WRAP))
                    val next = rpc("file_upload", payload).getLong("next")
                    check(next in 0..size && (next > offset || size == 0L)) { "Transfer interrupted. Select the file again." }
                    offset = next
                    progress(offset, size)
                } while (offset < size)
            }
        } finally {
            temp.delete()
        }
    }

    suspend fun save(row: OfferedFile, uri: Uri, progress: (Long, Long) -> Unit) = withContext(Dispatchers.IO) {
        val temp = File(context.cacheDir, "receive-" + row.digest + ".part")
        if (temp.length() > row.size) temp.delete()
        temp.outputStreamForAppend().use { out ->
            var offset = temp.length()
            while (offset < row.size) {
                currentCoroutineContext().ensureActive()
                val request = JSONObject().put("id", row.id).put("offset", offset)
                val part = Base64.decode(rpc("file_download", request).getString("data"), Base64.NO_WRAP)
                check(part.size in 1..CHUNK && offset + part.size <= row.size)
                out.write(part)
                offset += part.size
                progress(offset, row.size)
            }
        }
        if (hash(temp) != row.digest) {
            temp.delete()
            error("SHA-256 mismatch")
        }
        requireNotNull(context.contentResolver.openOutputStream(uri, "wt")).use { out ->
            temp.inputStream().use { it.copyTo(out) }
        }
        temp.delete()
        Unit
    }

    private fun File.outputStreamForAppend() = java.io.FileOutputStream(this, true)
}
