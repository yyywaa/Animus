package dev.animus.android

import android.content.Context
import androidx.work.Constraints
import androidx.work.CoroutineWorker
import androidx.work.Data
import androidx.work.ExistingWorkPolicy
import androidx.work.NetworkType
import androidx.work.OneTimeWorkRequestBuilder
import androidx.work.WorkManager
import androidx.work.WorkerParameters
import kotlinx.coroutines.CancellationException
import org.json.JSONObject
import java.io.File
import java.util.concurrent.TimeUnit

class ChatDeliveryWorker(context: Context, params: WorkerParameters) : CoroutineWorker(context, params) {
    override suspend fun doWork(): Result {
        val id = inputData.getString("id") ?: return Result.failure()
        val prefs = NodePrefs(applicationContext)
        val (hostId, character) = prefs.pendingDestinations()[id] ?: return Result.success()
        val pending = prefs.pendingChat(hostId, character) ?: return Result.success()
        if (pending.id != id || prefs.accepted(id)) return Result.success()
        val host = prefs.loadHosts().find { it.endpointId == hostId } ?: return Result.success()
        val key = File(applicationContext.filesDir, "device.key")
        try {
            return IrohBridge.withEndpoint(applicationContext, key.absolutePath, host.relayUrl) {
                if (prefs.pendingChat(hostId, character)?.id != id || prefs.accepted(id)) {
                    return@withEndpoint Result.success()
                }
                val cachedUuid = ChatCache(applicationContext)
                    .loadCharacters(hostId)
                    .firstOrNull { it.characterId == character || it.characterUuid == character }
                    ?.characterUuid
                    ?.ifBlank { character }
                    ?: character
                val body = JSONObject()
                    .put("character_id", character)
                    .put("character_uuid", cachedUuid)
                    .put("request_id", id)
                    .put("content", pending.text)
                if (pending.experienceId.isNotBlank()) {
                    body.put("experience_id", pending.experienceId)
                }
                IrohBridge.clientCall(hostId, "accept_mobile_chat", body, host.directAddr).getOrThrow()
                if (prefs.pendingChat(hostId, character)?.id == id) prefs.markAccepted(id)
                Result.success()
            }
        } catch (cancel: CancellationException) {
            throw cancel
        } catch (err: Exception) {
            return Result.retry()
        }
    }

    companion object {
        fun schedule(context: Context, id: String) {
            val work = OneTimeWorkRequestBuilder<ChatDeliveryWorker>()
                .setInputData(Data.Builder().putString("id", id).build())
                .setConstraints(Constraints.Builder().setRequiredNetworkType(NetworkType.CONNECTED).build())
                .setInitialDelay(30, TimeUnit.SECONDS)
                .build()
            WorkManager.getInstance(context).enqueueUniqueWork("deliver:$id", ExistingWorkPolicy.KEEP, work)
        }
    }
}
