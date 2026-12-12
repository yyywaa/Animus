package dev.animus.android

import android.content.Context
import android.util.Log
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import org.json.JSONObject

fun interface StreamCallback {
    fun onEvent(eventJson: String)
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
    private external fun nativeClientCall(
        peerEndpointId: String,
        directAddr: String,
        action: String,
        payloadJson: String,
    ): String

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
            Log.i("AnimusIroh", "call($action) -> ${raw.take(400)}")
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
    ): Result<Unit> = withContext(Dispatchers.IO) {
        runCatching {
            val raw = nativeChatStream(
                peerEndpointId,
                directAddr,
                characterUuid,
                experienceId,
                content,
                requestId,
            ) { line ->
                runCatching { JSONObject(line) }.getOrNull()?.let(onEvent)
            }
            unwrapOk(raw, "Chat stream failed")
            Unit
        }
    }

    private fun unwrapOk(raw: String, defaultErr: String): JSONObject {
        val resp = JSONObject(raw)
        if (!resp.optBoolean("ok", false)) {
            error(resp.optString("error", defaultErr))
        }
        return resp.optJSONObject("data") ?: JSONObject()
    }
}
