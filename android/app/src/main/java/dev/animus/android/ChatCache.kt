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
data class PendingGroupMessage(
    val id: String,
    val channelId: String,
    val text: String,
    val createdAt: Long,
    val attachments: String = "[]",
)

class ChatCache(
    private val dir: File,
    private val cipher: CacheCipher,
) {
    constructor(context: Context) : this(
        File(context.filesDir, "animus_cache_v2").apply { mkdirs() },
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

    private fun writeEncryptedText(file: File, plaintext: String): Boolean =
        runCatching {
            val aad = file.name.toByteArray(Charsets.UTF_8)
            val enc = cipher.encrypt(aad, plaintext.toByteArray(Charsets.UTF_8))
            val temp = File(file.path + ".tmp")
            temp.writeBytes(enc)
            check(temp.renameTo(file))
        }.isSuccess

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
                                accessRole = CharacterAccessRole.parse(obj.optString("access_role", "chat")),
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
            .filterNot { it.isStreaming }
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

    fun loadPhoneChats(hostId: String): List<PhoneChatSummary> {
        val file = File(dir, "phone_chats_${safeKey(hostId)}.enc")
        val raw = readEncryptedText(file) ?: return emptyList()
        return try {
            val arr = JSONArray(raw)
            buildList {
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val membersArr = obj.optJSONArray("members")
                    val members = buildList {
                        if (membersArr != null) {
                            for (j in 0 until membersArr.length()) {
                                val m = membersArr.optString(j)
                                if (m.isNotBlank()) add(m)
                            }
                        }
                    }
                    add(
                        PhoneChatSummary(
                            channelId = obj.optString("channel_id"),
                            kind = obj.optString("kind", "group"),
                            name = obj.optString("name"),
                            members = members,
                            admin = if (obj.isNull("admin")) null else obj.optString("admin"),
                            isAdmin = obj.optBoolean("is_admin"),
                            dissolved = obj.optBoolean("dissolved"),
                            policy = NotifyPolicy.fromWire(obj.optString("policy")),
                            unreadCount = obj.optInt("unread_count"),
                            lastMessageSender = obj.optString("last_message_sender"),
                            lastMessageText = obj.optString("last_message_text"),
                            lastMessageAt = obj.optLong("last_message_at"),
                            updatedAt = obj.optLong("updated_at"),
                        )
                    )
                }
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    fun savePhoneChats(hostId: String, items: List<PhoneChatSummary>) {
        val file = File(dir, "phone_chats_${safeKey(hostId)}.enc")
        val arr = JSONArray()
        for (item in items) {
            arr.put(
                JSONObject()
                    .put("channel_id", item.channelId)
                    .put("kind", item.kind)
                    .put("name", item.name)
                    .put("members", JSONArray(item.members))
                    .put("admin", item.admin ?: JSONObject.NULL)
                    .put("is_admin", item.isAdmin)
                    .put("dissolved", item.dissolved)
                    .put("policy", item.policy.wire)
                    .put("unread_count", item.unreadCount)
                    .put("last_message_sender", item.lastMessageSender)
                    .put("last_message_text", item.lastMessageText)
                    .put("last_message_at", item.lastMessageAt)
                    .put("updated_at", item.updatedAt)
            )
        }
        writeEncryptedText(file, arr.toString())
    }

    fun loadGroupChat(hostId: String, channelId: String): PhoneChatDetail? {
        val file = File(dir, "phone_group_${safeKey(hostId)}_${safeKey(channelId)}.enc")
        val raw = readEncryptedText(file) ?: return null
        return try {
            val obj = JSONObject(raw)
            val membersArr = obj.optJSONArray("members")
            val members = buildList {
                if (membersArr != null) {
                    for (i in 0 until membersArr.length()) {
                        val m = membersArr.optString(i)
                        if (m.isNotBlank()) add(m)
                    }
                }
            }
            val timelineArr = obj.optJSONArray("timeline")
            val timeline = buildList {
                if (timelineArr != null) {
                    for (i in 0 until timelineArr.length()) {
                        val item = timelineArr.optJSONObject(i) ?: continue
                        val mentionsArr = item.optJSONArray("mentions")
                        val mentions = buildList {
                            if (mentionsArr != null) {
                                for (j in 0 until mentionsArr.length()) {
                                    val m = mentionsArr.optString(j)
                                    if (m.isNotBlank()) add(m)
                                }
                            }
                        }
                        add(
                            PhoneTimelineItem(
                                type = item.optString("type"),
                                eventId = item.optString("event_id"),
                                occurredAt = item.optLong("occurred_at"),
                                sender = item.optString("sender"),
                                text = item.optString("text"),
                                mentions = mentions,
                                mentionAll = item.optBoolean("mention_all"),
                            )
                        )
                    }
                }
            }
            PhoneChatDetail(
                channelId = obj.optString("channel_id", channelId),
                name = if (obj.isNull("name")) null else obj.optString("name"),
                members = members,
                admin = if (obj.isNull("admin")) null else obj.optString("admin"),
                isAdmin = obj.optBoolean("is_admin"),
                dissolved = obj.optBoolean("dissolved"),
                policy = NotifyPolicy.fromWire(obj.optString("policy")),
                timeline = timeline,
                hasMore = obj.optBoolean("has_more"),
            )
        } catch (_: Throwable) {
            null
        }
    }

    fun saveGroupChat(hostId: String, detail: PhoneChatDetail) {
        val file = File(dir, "phone_group_${safeKey(hostId)}_${safeKey(detail.channelId)}.enc")
        val timelineArr = JSONArray()
        for (item in detail.timeline.takeLast(200)) {
            timelineArr.put(
                JSONObject()
                    .put("type", item.type)
                    .put("event_id", item.eventId)
                    .put("occurred_at", item.occurredAt)
                    .put("sender", item.sender)
                    .put("text", item.text)
                    .put("mentions", JSONArray(item.mentions))
                    .put("mention_all", item.mentionAll)
            )
        }
        val root = JSONObject()
            .put("channel_id", detail.channelId)
            .put("name", detail.name ?: JSONObject.NULL)
            .put("members", JSONArray(detail.members))
            .put("admin", detail.admin ?: JSONObject.NULL)
            .put("is_admin", detail.isAdmin)
            .put("dissolved", detail.dissolved)
            .put("policy", detail.policy.wire)
            .put("timeline", timelineArr)
            .put("has_more", detail.hasMore)
        writeEncryptedText(file, root.toString())
    }

    fun loadPendingGroupMessages(hostId: String): List<PendingGroupMessage> {
        val file = File(dir, "phone_pending_${safeKey(hostId)}.enc")
        val raw = readEncryptedText(file) ?: return emptyList()
        return try {
            val arr = JSONArray(raw)
            buildList {
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val id = obj.optString("id")
                    val channelId = obj.optString("channel_id")
                    val text = obj.optString("text")
                    val attachments = obj.optJSONArray("attachments") ?: JSONArray()
                    if (id.isNotBlank() && channelId.isNotBlank() && (text.isNotBlank() || attachments.length() > 0)) {
                        add(
                            PendingGroupMessage(
                                id = id,
                                channelId = channelId,
                                text = text,
                                createdAt = obj.optLong("created_at"),
                                attachments = attachments.toString(),
                            )
                        )
                    }
                }
            }
        } catch (_: Throwable) {
            emptyList()
        }
    }

    fun savePendingGroupMessages(hostId: String, items: List<PendingGroupMessage>): Boolean {
        val file = File(dir, "phone_pending_${safeKey(hostId)}.enc")
        val arr = JSONArray()
        for (item in items) {
            arr.put(
                JSONObject()
                    .put("id", item.id)
                    .put("channel_id", item.channelId)
                    .put("text", item.text)
                    .put("created_at", item.createdAt)
                    .put("attachments", JSONArray(item.attachments))
            )
        }
        return writeEncryptedText(file, arr.toString())
    }

    fun acknowledgeGroupMessage(hostId: String, id: String): Int {
        val current = loadPendingGroupMessages(hostId)
        val remaining = current.filterNot { it.id == id }
        return if (savePendingGroupMessages(hostId, remaining)) remaining.size else current.size
    }

    fun clearAll() {
        runCatching {
            dir.listFiles()?.filterNot { it.name.startsWith("phone_pending_") }?.forEach { it.delete() }
        }
    }
}
