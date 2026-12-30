package dev.animus.android

import android.content.Context
import android.util.Log
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

fun interface StreamCallback {
    fun onEvent(eventJson: String)
}

internal fun interface UploadProgress {
    fun onProgress(sent: Long, total: Long): Boolean
}

object IrohBridge {
    init {
        System.loadLibrary("animus_iroh")
    }

    @JvmStatic
    private external fun nativeStart(
        appContext: Context,
        keyPath: String,
        relayUrl: String,
    ): String

    @JvmStatic
    private external fun nativeGetDeviceIdentityJson(): String

    @JvmStatic
    private external fun nativeImportDeviceDelegationJson(delegationJson: String): String

    @JvmStatic
    private external fun nativeImportUserKeyJson(userKeyB64: String): String

    @JvmStatic
    private external fun nativeUpsertTrustedUserJson(userJson: String): String

    @JvmStatic
    private external fun nativePairStep(
        peerEndpointId: String,
        directAddr: String,
        mode: String,
        token: String,
        label: String,
        expectedOwnerUserId: String,
    ): String

    @JvmStatic
    external fun stopPhoneUpdates()

    @JvmStatic
    private external fun nativeClientCall(
        peerEndpointId: String,
        directAddr: String,
        action: String,
        payloadJson: String,
    ): String

    @JvmStatic
    private external fun nativeUpload(
        peerEndpointId: String,
        directAddr: String,
        fd: Int,
        metadata: String,
        callback: UploadProgress,
    ): String

    internal fun upload(host: PairedHost, fd: Int, metadata: JSONObject, callback: UploadProgress) =
        unwrapOk(nativeUpload(host.endpointId, host.directAddr, fd, metadata.toString(), callback), "Upload failed")

    @JvmStatic
    private external fun nativeChatStream(
        peerEndpointId: String,
        directAddr: String,
        characterUuid: String,
        experienceId: String,
        content: String,
        requestId: String,
        callback: StreamCallback,
    ): String

    @JvmStatic
    private external fun nativeShutdown()

    private val lifecycle = Mutex()
    private var users = 0

    // A foreground chat and a scheduled retry may share the same native endpoint.
    suspend fun <T> withEndpoint(
        context: Context,
        keyPath: String,
        relayUrl: String,
        block: suspend (String) -> T,
    ): T {
        var acquired = false
        try {
            val id = withContext(Dispatchers.IO) {
                lifecycle.withLock {
                    val raw = nativeStart(context.applicationContext, keyPath, relayUrl)
                    Log.i("AnimusIroh", "start -> $raw")
                    val resp = JSONObject(raw)
                    check(resp.optBoolean("ok")) { resp.optString("error", "Failed to start Iroh node") }
                    val endpoint = resp.getJSONObject("data").getString("endpoint_id")
                    users++
                    acquired = true
                    endpoint
                }
            }
            return block(id)
        } finally {
            if (acquired) withContext(NonCancellable + Dispatchers.IO) {
                lifecycle.withLock {
                    if (--users == 0) nativeShutdown()
                }
            }
        }
    }

    suspend fun getDeviceIdentityJson(): Result<JSONObject> = withContext(Dispatchers.IO) {
        runCatching { unwrapOk(nativeGetDeviceIdentityJson(), "Failed to read device identity") }
    }

    suspend fun importDeviceDelegationJson(delegationJson: String): Result<JSONObject> =
        withContext(Dispatchers.IO) {
            runCatching {
                unwrapOk(
                    nativeImportDeviceDelegationJson(delegationJson),
                    "Failed to import device delegation",
                )
            }
        }

    suspend fun importUserKeyJson(userKeyB64: String): Result<JSONObject> =
        withContext(Dispatchers.IO) {
            runCatching { unwrapOk(nativeImportUserKeyJson(userKeyB64), "Failed to import user.key") }
        }

    suspend fun upsertTrustedUserJson(userJson: String): Result<JSONObject> =
        withContext(Dispatchers.IO) {
            runCatching {
                unwrapOk(nativeUpsertTrustedUserJson(userJson), "Failed to upsert trusted user")
            }
        }

    suspend fun pairClaim(
        peerEndpointId: String,
        directAddr: String,
        token: String,
        label: String,
        expectedOwnerUserId: String,
    ): Result<JSONObject> = withContext(Dispatchers.IO) {
        runCatching {
            unwrapOk(
                nativePairStep(peerEndpointId, directAddr, "claim", token, label, expectedOwnerUserId),
                "Failed to request pairing",
            )
        }
    }

    suspend fun pairPoll(
        peerEndpointId: String,
        directAddr: String,
        token: String,
        expectedOwnerUserId: String,
    ): Result<JSONObject> = withContext(Dispatchers.IO) {
        runCatching {
            unwrapOk(
                nativePairStep(peerEndpointId, directAddr, "poll", token, "", expectedOwnerUserId),
                "Failed to poll pairing confirmation",
            )
        }
    }

    suspend fun clientCall(
        peerEndpointId: String,
        action: String,
        payload: JSONObject = JSONObject(),
        directAddr: String = "",
    ): Result<JSONObject> = withContext(Dispatchers.IO) {
        runCatching {
            val raw = nativeClientCall(peerEndpointId, directAddr, action, payload.toString())
            unwrapOk(raw, "P2P request failed")
        }
    }

    suspend fun chatStream(
        peerEndpointId: String,
        characterUuid: String,
        content: String,
        directAddr: String = "",
        requestId: String = "",
        experienceId: String = "",
        onEvent: (JSONObject) -> Unit,
    ): Result<Unit> = coroutineScope {
        val consumer = this
        withContext(Dispatchers.IO) {
            runCatching {
                val raw = nativeChatStream(
                    peerEndpointId,
                    directAddr,
                    characterUuid,
                    experienceId,
                    content,
                    requestId,
                ) { line ->
                    runCatching { JSONObject(line) }.getOrNull()?.let { event -> consumer.launch { onEvent(event) } }
                }
                unwrapOk(raw, "Chat stream failed")
                Unit
            }
        }
    }

    suspend fun phoneListChats(
        peerEndpointId: String,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_list_chats",
        JSONObject(),
        directAddr,
    )

    suspend fun phoneCreateGroup(
        peerEndpointId: String,
        name: String,
        members: List<String>,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_create_group",
        JSONObject()
            .put("name", name)
            .put("members", org.json.JSONArray(members)),
        directAddr,
    )

    suspend fun phoneGetChat(
        peerEndpointId: String,
        channelId: String,
        before: String = "",
        limit: Int = 50,
        directAddr: String = "",
    ): Result<JSONObject> {
        val payload = JSONObject()
            .put("channel_id", channelId)
            .put("limit", limit)
        if (before.isNotBlank()) payload.put("before", before)
        return clientCall(peerEndpointId, "phone_get_chat", payload, directAddr)
    }

    suspend fun phoneSendMessage(
        peerEndpointId: String,
        channelId: String,
        id: String,
        text: String,
        attachments: String = "[]",
        mentions: List<String> = emptyList(),
        mentionAll: Boolean = false,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_send_message",
        JSONObject()
            .put("channel_id", channelId)
            .put("id", id)
            .put("text", text)
            .put("attachments", org.json.JSONArray(attachments))
            .put("mentions", org.json.JSONArray(mentions))
            .put("mention_all", mentionAll),
        directAddr,
    )

    suspend fun phoneMarkRead(
        peerEndpointId: String,
        channelId: String,
        lastReadEventId: String,
        lastReadAt: Long,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_mark_read",
        JSONObject()
            .put("channel_id", channelId)
            .put("last_read_event_id", lastReadEventId)
            .put("last_read_at", lastReadAt),
        directAddr,
    )

    suspend fun phoneSetPolicy(
        peerEndpointId: String,
        channelId: String,
        policy: NotifyPolicy,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_set_policy",
        JSONObject()
            .put("channel_id", channelId)
            .put("policy", policy.wire),
        directAddr,
    )

    suspend fun phoneManageGroup(
        peerEndpointId: String,
        payload: JSONObject,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_manage_group",
        payload,
        directAddr,
    )

    suspend fun phoneListApprovals(
        peerEndpointId: String,
        characterId: String? = null,
        directAddr: String = "",
    ): Result<JSONObject> {
        val payload = JSONObject()
        if (!characterId.isNullOrBlank()) payload.put("character_id", characterId)
        return clientCall(peerEndpointId, "phone_list_approvals", payload, directAddr)
    }

    suspend fun phoneResolveApproval(
        peerEndpointId: String,
        requestId: String,
        approved: Boolean,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_resolve_approval",
        JSONObject()
            .put("request_id", requestId)
            .put("approved", approved),
        directAddr,
    )

    suspend fun phoneWaitUpdates(
        peerEndpointId: String,
        subscribe: Boolean,
        directAddr: String = "",
    ): Result<JSONObject> = clientCall(
        peerEndpointId,
        "phone_wait_updates",
        JSONObject().put("subscribe", subscribe),
        directAddr,
    )

    private fun unwrapOk(raw: String, defaultErr: String): JSONObject {
        val resp = JSONObject(raw)
        if (!resp.optBoolean("ok", false)) {
            error(resp.optString("error", defaultErr))
        }
        return resp.optJSONObject("data") ?: JSONObject()
    }
}
