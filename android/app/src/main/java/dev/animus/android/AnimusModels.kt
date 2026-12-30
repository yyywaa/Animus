package dev.animus.android

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

enum class CharacterAccessRole {
    OWNER,
    CHAT,
    OBSERVE;

    companion object {
        fun parse(raw: String?): CharacterAccessRole = when (raw?.lowercase()) {
            "observe" -> OBSERVE
            "chat" -> CHAT
            "owner" -> OWNER
            else -> CHAT
        }
    }
}

sealed class ExperienceKind {
    data class Direct(val peerUserId: String) : ExperienceKind()
    data object Group : ExperienceKind()

    companion object {
        fun parse(obj: JSONObject?): ExperienceKind {
            if (obj == null) return Direct("")
            return when (obj.optString("kind", "").lowercase()) {
                "group" -> Group
                else -> Direct(obj.optString("peer_user_id", ""))
            }
        }
    }
}

data class PairedHost(
    val endpointId: String,
    val label: String,
    val directAddr: String = "",
    val relayUrl: String = "",
)

data class CharacterItem(
    val characterId: String,
    val displayName: String,
    val model: String,
    val baseInstructions: String,
    val soulPreview: String = "",
    val reasoningEffort: String = "",
    val characterUuid: String = characterId,
    val ownerUserId: String = "",
    val accessRole: CharacterAccessRole = CharacterAccessRole.CHAT,
    val canManage: Boolean = false,
) {
    fun canSendMessage(): Boolean = accessRole != CharacterAccessRole.OBSERVE
}

data class ChatMessage(
    val id: String,
    val role: String, // "user" | "assistant" | "trigger"
    val content: String,
    val reasoning: String = "",
    val toolLogs: List<String> = emptyList(),
    val occurredAt: Long = System.currentTimeMillis(),
    val isStreaming: Boolean = false,
    val speakerUserId: String? = null,
    val experienceId: String = "",
) {
    fun speakerLabel(): String =
        if (role == "user" && speakerUserId.isNullOrBlank()) "历史身份未知"
        else speakerUserId.orEmpty()
}

data class MemoryLayerState(
    val content: String = "",
    val revision: Int = 0,
)

data class MemorySlotItem(
    val kind: String, // "soul" | "relationship" | "private_long_term" | "private_recent"
    val userId: String? = null,
    val slotKey: String,
    val content: String = "",
    val revision: Int = 0,
)

data class MemorySnapshot(
    val soul: MemoryLayerState = MemoryLayerState(),
    val userLongTerm: MemoryLayerState = MemoryLayerState(),
    val userRecent: MemoryLayerState = MemoryLayerState(),
    val slots: List<MemorySlotItem> = emptyList(),
)

data class PendingChat(
    val id: String,
    val text: String,
    val host: String,
    val character: String,
    val experienceId: String = "",
    val createdAt: Long = System.currentTimeMillis(),
)

class NodePrefs(context: Context) {
    private val prefs = context.getSharedPreferences("animus_node_prefs", Context.MODE_PRIVATE)

    // Read both the original per-chat records and new per-message records.
    fun pendingChats(): List<PendingChat> =
        prefs.all.entries.filter { it.key.startsWith("pending_chat:") }.map {
            val json = JSONObject(it.value as String)
            PendingChat(
                json.getString("id"), json.getString("text"),
                json.getString("host"), json.getString("character"),
                json.optString("experience_id"), json.optLong("created_at"),
            )
        }.sortedBy { it.createdAt }

    fun pendingChats(host: String, character: String) =
        pendingChats().filter { it.host == host && it.character == character }

    fun savePending(message: PendingChat): Boolean {
        val json = JSONObject()
            .put("id", message.id)
            .put("text", message.text)
            .put("host", message.host)
            .put("character", message.character)
            .put("created_at", message.createdAt)
            .put("experience_id", message.experienceId)
        return prefs.edit().putString("pending_chat:${message.id}", json.toString()).commit()
    }

    fun markAccepted(id: String) {
        prefs.edit().putBoolean("accepted:$id", true).apply()
    }

    fun accepted(id: String) = prefs.getBoolean("accepted:$id", false)

    fun clearPending(host: String, character: String, id: String) {
        val oldKey = "pending_chat:" + JSONArray().put(host).put(character)
        val editor = prefs.edit().remove("pending_chat:$id").remove("accepted:$id")
        prefs.getString(oldKey, null)?.let { if (JSONObject(it).getString("id") == id) editor.remove(oldKey) }
        editor.commit()
    }

    fun loadHosts(): List<PairedHost> {
        val raw = prefs.getString("hosts", "[]") ?: "[]"
        val arr = runCatching { JSONArray(raw) }.getOrElse { JSONArray() }
        val out = mutableListOf<PairedHost>()
        for (i in 0 until arr.length()) {
            val obj = arr.optJSONObject(i) ?: continue
            val ep = obj.optString("endpoint_id").trim()
            if (ep.isNotEmpty()) {
                out.add(
                    PairedHost(
                        endpointId = ep,
                        label = obj.optString("label").ifBlank { ep.take(10) },
                        directAddr = obj.optString("direct_addr", ""),
                        relayUrl = obj.optString("relay_url", ""),
                    )
                )
            }
        }
        return out
    }

    fun saveHosts(hosts: List<PairedHost>) {
        val arr = JSONArray()
        hosts.forEach { h ->
            arr.put(
                JSONObject()
                    .put("endpoint_id", h.endpointId)
                    .put("label", h.label)
                    .put("direct_addr", h.directAddr)
                    .put("relay_url", h.relayUrl)
            )
        }
        prefs.edit().putString("hosts", arr.toString()).apply()
    }

    fun saveClusterPeers(id: String, peers: Set<String>) {
        prefs.edit().putStringSet("cluster_peers:$id", peers).apply()
    }

    fun clusterPeers(id: String): Set<String> =
        prefs.getStringSet("cluster_peers:$id", emptySet()).orEmpty()

    fun loadActiveHostId(): String? = prefs.getString("active_host_id", null)

    fun saveActiveHostId(endpointId: String?) {
        prefs.edit().putString("active_host_id", endpointId).apply()
    }
}

enum class NotifyPolicy(val wire: String, val label: String) {
    SPECIAL_CARE("special_care", "特别关心"),
    NORMAL("normal", "普通"),
    DO_NOT_DISTURB("do_not_disturb", "免打扰"),
    MUTED("muted", "屏蔽");

    companion object {
        fun fromWire(raw: String?): NotifyPolicy = when (raw?.lowercase()) {
            "special_care" -> SPECIAL_CARE
            "do_not_disturb", "dnd" -> DO_NOT_DISTURB
            "muted" -> MUTED
            else -> NORMAL
        }
    }
}

data class PhoneChatSummary(
    val channelId: String,
    val kind: String,
    val name: String,
    val members: List<String>,
    val admin: String?,
    val isAdmin: Boolean,
    val dissolved: Boolean,
    val policy: NotifyPolicy,
    val unreadCount: Int,
    val lastMessageSender: String = "",
    val lastMessageText: String = "",
    val lastMessageAt: Long = 0L,
    val updatedAt: Long = 0L,
)

data class PhoneTimelineItem(
    val type: String,
    val eventId: String,
    val occurredAt: Long,
    val sender: String = "",
    val text: String = "",
    val mentions: List<String> = emptyList(),
    val mentionAll: Boolean = false,
)

data class PhoneChatDetail(
    val channelId: String,
    val name: String?,
    val members: List<String>,
    val admin: String?,
    val isAdmin: Boolean,
    val dissolved: Boolean,
    val policy: NotifyPolicy,
    val timeline: List<PhoneTimelineItem>,
    val hasMore: Boolean,
)

data class PhoneApprovalItem(
    val requestId: String,
    val characterUuid: String,
    val characterId: String,
    val action: String,
    val channelId: String?,
    val groupName: String,
    val targetMembers: List<String>,
    val reason: String?,
    val createdAt: Long,
    val status: String,
    val resolvedChannelId: String?,
)
