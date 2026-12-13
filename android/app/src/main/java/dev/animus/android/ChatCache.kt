package dev.animus.android

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.security.KeyStore
import java.security.SecureRandom
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import javax.crypto.spec.SecretKeySpec

data class CachedStream(
    val messages: List<ChatMessage>,
    val hasMore: Boolean,
)

interface CacheCipher {
    fun encrypt(aad: ByteArray, plaintext: ByteArray): ByteArray
    fun decrypt(aad: ByteArray, blob: ByteArray): ByteArray
}

/**
 * AES-256-GCM cipher backed by a 256-bit key (used directly in JVM unit tests
 * or wrapped by [AndroidKeystoreCacheCipher] on Android devices).
 */
class Aes256GcmCipher(private val key: SecretKey) : CacheCipher {
    private val rng = SecureRandom()

    constructor(rawKey32: ByteArray) : this(SecretKeySpec(rawKey32, "AES"))

    override fun encrypt(aad: ByteArray, plaintext: ByteArray): ByteArray {
        val iv = ByteArray(12).also { rng.nextBytes(it) }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key, GCMParameterSpec(128, iv))
        cipher.updateAAD(aad)
        val ct = cipher.doFinal(plaintext)
        return iv + ct
    }

    override fun decrypt(aad: ByteArray, blob: ByteArray): ByteArray {
        require(blob.size > 28) { "encrypted cache blob too short" }
        val iv = blob.copyOfRange(0, 12)
        val ct = blob.copyOfRange(12, blob.size)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, iv))
        cipher.updateAAD(aad)
        return cipher.doFinal(ct)
    }
}

/**
 * Hardware-backed Android Keystore AES-256-GCM cipher so cached chats and
 * character metadata are never stored in plaintext on disk.
 */
class AndroidKeystoreCacheCipher(private val alias: String = "animus_chat_cache_v2") : CacheCipher {
    private fun getOrCreateKey(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getKey(alias, null) as? SecretKey)?.let { return it }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        val spec = KeyGenParameterSpec.Builder(
            alias,
            KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
        )
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        gen.init(spec)
        return gen.generateKey()
    }

    override fun encrypt(aad: ByteArray, plaintext: ByteArray): ByteArray {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, getOrCreateKey())
        cipher.updateAAD(aad)
        val iv = cipher.iv
        require(iv.size == 12) { "expected 12-byte GCM IV" }
        val ct = cipher.doFinal(plaintext)
        return iv + ct
    }

    override fun decrypt(aad: ByteArray, blob: ByteArray): ByteArray {
        require(blob.size > 28) { "encrypted cache blob too short" }
        val iv = blob.copyOfRange(0, 12)
        val ct = blob.copyOfRange(12, blob.size)
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, getOrCreateKey(), GCMParameterSpec(128, iv))
        cipher.updateAAD(aad)
        return cipher.doFinal(ct)
    }
}

/**
 * Hardware-Keystore-encrypted local cache keyed by `(hostId, characterUuid, experienceId)`.
 * Never writes plaintext JSON to disk.
 */
class ChatCache(
    private val dir: File,
    private val cipher: CacheCipher,
) {
    constructor(context: Context) : this(
        File(context.cacheDir, "animus_cache_v2").apply { mkdirs() },
        AndroidKeystoreCacheCipher(),
    )

    init {
        dir.mkdirs()
    }

    private fun safeKey(raw: String): String =
        raw.replace(Regex("[^a-zA-Z0-9._-]"), "_").take(80)

    private fun readEncryptedText(file: File): String? {
        if (!file.isFile) return null
        return runCatching {
            val aad = file.name.toByteArray(Charsets.UTF_8)
            String(cipher.decrypt(aad, file.readBytes()), Charsets.UTF_8)
        }.getOrNull()
    }

    private fun writeEncryptedText(file: File, plaintext: String) {
        runCatching {
            val aad = file.name.toByteArray(Charsets.UTF_8)
            val enc = cipher.encrypt(aad, plaintext.toByteArray(Charsets.UTF_8))
            file.writeBytes(enc)
        }
    }

    fun loadCharacters(hostId: String): List<CharacterItem> {
        val file = File(dir, "chars_${safeKey(hostId)}.enc")
        val raw = readEncryptedText(file) ?: return emptyList()
        return try {
            val arr = JSONArray(raw)
            buildList {
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val id = obj.optString("character_id", "")
                    val uuid = obj.optString("character_uuid", id)
                    if (id.isNotBlank()) {
                        add(
                            CharacterItem(
                                characterId = id,
                                displayName = obj.optString("display_name", id),
                                model = obj.optString("model", ""),
                                soulPreview = obj.optString("soul_preview", ""),
                                reasoningEffort = obj.optString("reasoning_effort", ""),
                                baseInstructions = obj.optString("base_instructions", ""),
                                characterUuid = uuid,
                                ownerUserId = obj.optString("owner_user_id", ""),
                                accessRole = CharacterAccessRole.parse(obj.optString("access_role", "owner")),
                            )
                        )
                    }
                }
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    fun saveCharacters(hostId: String, items: List<CharacterItem>) {
        val file = File(dir, "chars_${safeKey(hostId)}.enc")
        val arr = JSONArray()
        for (item in items) {
            arr.put(
                JSONObject()
                    .put("character_id", item.characterId)
                    .put("character_uuid", item.characterUuid)
                    .put("owner_user_id", item.ownerUserId)
                    .put("access_role", item.accessRole.name.lowercase())
                    .put("display_name", item.displayName)
                    .put("model", item.model)
                    .put("soul_preview", item.soulPreview)
                    .put("reasoning_effort", item.reasoningEffort)
                    .put("base_instructions", item.baseInstructions)
            )
        }
        writeEncryptedText(file, arr.toString())
    }

    private fun streamFile(hostId: String, characterUuid: String, experienceId: String): File {
        val expPart = experienceId.ifBlank { "default" }
        return File(dir, "stream_${safeKey(hostId)}_${safeKey(characterUuid)}_${safeKey(expPart)}.enc")
    }

    fun loadStream(hostId: String, characterUuid: String, experienceId: String = ""): CachedStream? {
        val file = streamFile(hostId, characterUuid, experienceId)
        val raw = readEncryptedText(file) ?: return null
        return try {
            val root = JSONObject(raw)
            val hasMore = root.optBoolean("has_more", false)
            val arr = root.optJSONArray("messages") ?: return null
            val list = buildList {
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val speaker = if (obj.isNull("speaker_user_id")) null else obj.optString("speaker_user_id", "").ifBlank { null }
                    add(
                        ChatMessage(
                            id = obj.optString("id", ""),
                            role = obj.optString("role", "assistant"),
                            content = obj.optString("content", ""),
                            reasoning = obj.optString("reasoning", ""),
                            occurredAt = obj.optLong("occurred_at", 0L),
                            speakerUserId = speaker,
                            experienceId = obj.optString("experience_id", experienceId),
                        )
                    )
                }
            }.filter { it.id.isNotBlank() }
            CachedStream(messages = list, hasMore = hasMore)
        } catch (_: Throwable) {
            null
        }
    }

    fun saveStream(
        hostId: String,
        characterUuid: String,
        messages: List<ChatMessage>,
        hasMore: Boolean,
        experienceId: String = "",
    ) {
        val file = streamFile(hostId, characterUuid, experienceId)
        val persisted = messages
            .filter { !it.isStreaming && !it.id.startsWith("local-") && !it.id.startsWith("reply-") }
            .takeLast(200)
        val arr = JSONArray()
        for (msg in persisted) {
            arr.put(
                JSONObject()
                    .put("id", msg.id)
                    .put("role", msg.role)
                    .put("content", msg.content)
                    .put("reasoning", msg.reasoning)
                    .put("occurred_at", msg.occurredAt)
                    .put("speaker_user_id", msg.speakerUserId ?: JSONObject.NULL)
                    .put("experience_id", msg.experienceId.ifBlank { experienceId })
            )
        }
        val root = JSONObject()
            .put("has_more", hasMore || messages.size > persisted.size)
            .put("messages", arr)
        writeEncryptedText(file, root.toString())
    }

    fun clearStream(hostId: String, characterUuid: String, experienceId: String = "") {
        runCatching { streamFile(hostId, characterUuid, experienceId).delete() }
    }
}
