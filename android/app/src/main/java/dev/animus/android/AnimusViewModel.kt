package dev.animus.android

import android.app.Application
import android.os.SystemClock
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Job
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.awaitCancellation
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.UUID

sealed interface ScreenRoute {
    data object CharacterList : ScreenRoute
    data class Chat(val characterId: String) : ScreenRoute
    data class CharacterSettings(val characterId: String) : ScreenRoute
    data class GroupChat(val channelId: String) : ScreenRoute
    data class GroupSettings(val channelId: String) : ScreenRoute
}

data class AnimusUiState(
    val route: ScreenRoute = ScreenRoute.CharacterList,
    val localEndpointId: String = "",
    val irohReady: Boolean = false,
    val hosts: List<PairedHost> = emptyList(),
    val activeHostId: String? = null,
    val remoteDeviceId: String = "",
    val hostOnline: Boolean = false,
    val canCreateCharacter: Boolean = false,
    val characterListFailed: Boolean = false,
    val loading: Boolean = false,
    val characters: List<CharacterItem> = emptyList(),
    val messages: List<ChatMessage> = emptyList(),
    val hasMoreMessages: Boolean = false,
    val loadingOlder: Boolean = false,
    val isStreaming: Boolean = false,
    val memory: MemorySnapshot = MemorySnapshot(),
    val pendingRetry: Boolean = false,
    val statusBanner: String? = null,
    val errorBanner: String? = null,
    val showPairingSheet: Boolean = false,
    val showCreateCharDialog: Boolean = false,
    val showCreateGroupDialog: Boolean = false,
    val mainTab: Int = 0,
    val phoneChats: List<PhoneChatSummary> = emptyList(),
    val activeGroupChat: PhoneChatDetail? = null,
    val phoneApprovals: List<PhoneApprovalItem> = emptyList(),
    val groupLoading: Boolean = false,
    val pendingGroupCount: Int = 0,
) {
    val activeHost: PairedHost?
        get() = hosts.firstOrNull { it.endpointId == activeHostId } ?: hosts.firstOrNull()

    internal fun switchHost(id: String?, cached: List<CharacterItem>) = AnimusUiState(
        localEndpointId = localEndpointId,
        irohReady = irohReady,
        hosts = hosts,
        activeHostId = id,
        characters = cached,
    )

    internal fun needsRecovery() = irohReady && activeHost != null &&
        (!hostOnline || characterListFailed)

    internal fun canFailOver() = route == ScreenRoute.CharacterList && mainTab == 0 &&
        !showPairingSheet && !showCreateCharDialog && !showCreateGroupDialog &&
        !isStreaming && !loading && !hostOnline && characters.isNotEmpty()

    fun characterById(id: String): CharacterItem? =
        characters.firstOrNull { it.characterId == id }
}

// The encrypted snapshot is also the checkpoint. Local outbox rows never enter it.
internal suspend fun catchUpGroup(
    channel: String,
    checkpoint: String?,
    fetch: suspend (String) -> PhoneChatDetail,
): PhoneChatDetail {
    val latest = fetch("")
    require(latest.channelId == channel)
    if (checkpoint.isNullOrBlank() || !latest.hasMore ||
        latest.timeline.any { it.eventId == checkpoint }) return latest
    val pages = ArrayDeque<List<PhoneTimelineItem>>()
    pages.addFirst(latest.timeline)
    val cursors = mutableSetOf<String>()
    var page = latest
    while (page.hasMore) {
        val before = page.timeline.firstOrNull()?.eventId.orEmpty()
        check(before.isNotBlank() && cursors.add(before)) { "Invalid group history cursor" }
        page = fetch(before)
        require(page.channelId == channel)
        pages.addFirst(page.timeline)
        if (page.timeline.any { it.eventId == checkpoint }) break
    }
    val history = pages.flatten().distinctBy { it.eventId }
    return latest.copy(timeline = history, hasMore = page.hasMore)
}

internal fun List<ChatMessage>.withLiveTurn(turn: List<ChatMessage>): List<ChatMessage> =
    filterNot { message -> turn.any { it.id == message.id } } + turn

internal fun List<ChatMessage>.updateReply(reply: ChatMessage): List<ChatMessage> =
    map { if (it.id == reply.id) reply else it }

internal fun List<ChatMessage>.injectInput(input: ChatMessage, reply: ChatMessage): List<ChatMessage> =
    filterNot { it.id == input.id }.flatMap { message ->
        if (message.id != reply.id) listOf(message)
        else buildList {
            if (reply.content.isNotBlank() || reply.reasoning.isNotBlank() || reply.toolLogs.isNotEmpty()) {
                add(reply.copy(id = "reply-before-${input.id}", isStreaming = false))
            }
            add(input)
            add(ChatMessage(reply.id, "assistant", "", isStreaming = true))
        }
    }

private fun groupText(text: String, attachments: JSONArray?): String = buildList {
    if (text.isNotBlank()) add(text)
    if (attachments != null) for (i in 0 until attachments.length()) {
        add("📎 " + attachments.getJSONObject(i).optString("filename"))
    }
}.joinToString("\n")

// Rank only when recovering. Do not probe healthy alternatives in the background.
internal class EntryHealth {
    private val latency = mutableMapOf<String, Long>()
    private val retryAfter = mutableMapOf<String, Long>()

    fun success(id: String, elapsed: Long) {
        latency[id] = latency[id]?.let { (3 * it + elapsed) / 4 } ?: elapsed
        retryAfter.remove(id)
    }

    fun failed(id: String, now: Long) {
        retryAfter[id] = now + 60_000L
    }

    fun clearCooldown(id: String) { retryAfter.remove(id) }

    fun choose(ids: Collection<String>, now: Long) = ids
        .filter { (retryAfter[it] ?: 0L) <= now }
        .minWithOrNull(compareBy<String> { latency[it] ?: Long.MAX_VALUE }.thenBy { it })
}

class AnimusViewModel(application: Application) : AndroidViewModel(application) {
    private val prefs = NodePrefs(application)
    private val cache = ChatCache(application)
    // Wait only for the previous input receipt, never for its whole reply.
    private val activeSends = mutableMapOf<Pair<String, String>, MutableList<CompletableDeferred<Unit>>>()
    private val groupSends = mutableSetOf<String>()
    private val groupReads = mutableMapOf<Pair<String, String>, Job>()
    private val streamReads = mutableMapOf<String, Job>()
    private val legacyHosts = mutableSetOf<String>()
    private fun showing(host: PairedHost, id: String) =
        _ui.value.activeHost?.endpointId == host.endpointId && _ui.value.route == ScreenRoute.Chat(id)
    private val keyFile = File(application.filesDir, "device.key")
    private val memoryStreams = mutableMapOf<String, CachedStream>()
    private var phoneUpdatesJob: Job? = null
    private var phoneUpdatesHost: Pair<String, Boolean>? = null
    private val lastMarkedGroups = mutableMapOf<String, String>()

    private val _ui = MutableStateFlow(
        run {
            val hosts = prefs.loadHosts()
            val activeId = prefs.loadActiveHostId()
            val activeHost = hosts.firstOrNull { it.endpointId == activeId } ?: hosts.firstOrNull()
            val cachedChars = activeHost?.let { cache.loadCharacters(it.endpointId) }.orEmpty()
            AnimusUiState(
                hosts = hosts,
                activeHostId = activeId,
                characters = cachedChars,
            )
        }
    )
    val ui: StateFlow<AnimusUiState> = _ui.asStateFlow()

    init {
        for (message in prefs.pendingChats()) {
            if (!prefs.accepted(message.id)) ChatDeliveryWorker.schedule(application, message.id)
        }
        startEmbeddedNode()
    }

    private fun startEmbeddedNode() {
        val relay = _ui.value.activeHost?.relayUrl.orEmpty()
        val appCtx = getApplication<Application>().applicationContext
        viewModelScope.launch {
            try {
                IrohBridge.withEndpoint(appCtx, keyFile.absolutePath, relay) { epId ->
                    _ui.update { it.copy(localEndpointId = epId, irohReady = true) }
                    if (_ui.value.activeHost != null) refreshHostAndCharacters()
                    awaitCancellation()
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (err: Exception) {
                _ui.update { it.copy(errorBanner = "Iroh start failed: ${err.message}") }
            }
        }
    }

    fun dismissError() = _ui.update { it.copy(errorBanner = null) }
    fun dismissStatus() = _ui.update { it.copy(statusBanner = null) }
    fun setPairingSheet(open: Boolean) = _ui.update { it.copy(showPairingSheet = open) }
    fun setCreateCharDialog(open: Boolean) = _ui.update { it.copy(showCreateCharDialog = open) }
    fun setShowCreateGroupDialog(open: Boolean) = _ui.update { it.copy(showCreateGroupDialog = open) }
    fun setMainTab(tab: Int) = _ui.update { it.copy(mainTab = tab) }

    fun addOrSelectHost(
        label: String,
        rawEndpointId: String,
        directAddr: String = "",
        relayUrl: String = "",
    ) {
        val cleaned = rawEndpointId.trim()
        if (cleaned.isEmpty()) {
            _ui.update { it.copy(errorBanner = "Please enter the host node's Endpoint ID") }
            return
        }
        val effectiveLabel = label.trim().ifEmpty { cleaned.take(10) }
        val updated = _ui.value.hosts
            .filterNot { it.endpointId == cleaned } +
            PairedHost(cleaned, effectiveLabel, directAddr.trim(), relayUrl.trim())
        prefs.saveHosts(updated)
        activateHost(cleaned, updated)
    }

    private var hostRefresh: Job? = null

    fun reconnectIfNeeded(force: Boolean = false) {
        val state = _ui.value
        if (!state.irohReady || state.activeHost == null) return
        if (hostRefresh?.isActive == true || (!force && !state.needsRecovery())) return
        refreshHostAndCharacters(silent = true)
    }

    private var refreshGeneration = 0L

    fun selectHost(endpointId: String) = activateHost(endpointId, _ui.value.hosts)

    private fun activateHost(id: String?, hosts: List<PairedHost>) {
        stopUpdates()
        prefs.saveActiveHostId(id)
        val cached = id?.let { cache.loadCharacters(it) }.orEmpty()
        _ui.update { it.copy(hosts = hosts).switchHost(id, cached) }
        refreshHostAndCharacters()
    }

    fun removeHost(endpointId: String) {
        val remaining = _ui.value.hosts.filterNot { it.endpointId == endpointId }
        prefs.saveHosts(remaining)
        if (_ui.value.activeHost?.endpointId == endpointId) {
            activateHost(remaining.firstOrNull()?.endpointId, remaining)
        } else {
            _ui.update { it.copy(hosts = remaining) }
        }
    }

    private val health = EntryHealth()
    private var foreground = false

    fun setForeground(visible: Boolean) {
        foreground = visible
        if (visible) {
            reconnectIfNeeded(force = true)
        } else {
            stopUpdates()
        }
    }

    private fun stopUpdates() {
        phoneUpdatesJob?.cancel()
        phoneUpdatesHost = null
        if (_ui.value.irohReady) IrohBridge.stopPhoneUpdates()
    }

    private suspend fun probe(id: String, address: String): Result<JSONObject> {
        val start = SystemClock.elapsedRealtime()
        return IrohBridge.clientCall(id, "get_node_info", directAddr = address)
            .onSuccess { health.success(id, SystemClock.elapsedRealtime() - start) }
            .onFailure { health.failed(id, SystemClock.elapsedRealtime()) }
    }

    private suspend fun tryOtherTerritory(host: PairedHost, generation: Long) {
        fun idle() = foreground && generation == refreshGeneration && _ui.value.activeHost == host &&
            _ui.value.canFailOver() && activeSends.isEmpty() && groupSends.isEmpty()
        if (!idle()) return
        val state = _ui.value
        val candidates = prefs.clusterPeers(host.endpointId).filter {
            it != host.endpointId && it != state.localEndpointId
        }
        val id = health.choose(candidates, SystemClock.elapsedRealtime()) ?: return
        val known = state.hosts.find { it.endpointId == id }
        val address = known?.directAddr.orEmpty()
        val info = probe(id, address).getOrNull() ?: return
        // Also cool down reachable nodes that fail the remaining eligibility checks.
        health.failed(id, SystemClock.elapsedRealtime())
        if (!idle() || !info.optBoolean("verified_own_territory") ||
            info.optString("endpoint_id") != id) return
        val visible = IrohBridge.clientCall(id, "list_characters", directAddr = address)
            .getOrNull()?.optJSONArray("characters") ?: return
        if (!idle()) return
        val uuids = (0 until visible.length()).mapNotNull {
            visible.optJSONObject(it)?.optString("character_uuid")
        }.toSet()
        if (!state.characters.all { it.characterUuid in uuids }) return
        health.clearCooldown(id)
        val hosts = if (known != null) state.hosts else
            state.hosts + PairedHost(id, info.optString("device_id", id.take(10)))
        prefs.saveHosts(hosts)
        activateHost(id, hosts)
        _ui.update { it.copy(statusBanner = "已切换至 ${id.take(10)}，原节点待发消息保留") }
    }

    fun refreshHostAndCharacters() = refreshHostAndCharacters(silent = false)

    private fun refreshHostAndCharacters(silent: Boolean) {
        hostRefresh?.cancel()
        val generation = ++refreshGeneration
        val host = _ui.value.activeHost ?: return
        if (!_ui.value.irohReady) return
        hostRefresh = viewModelScope.launch {
            if (!silent) _ui.update { it.copy(loading = true, errorBanner = null) }
            val infoRes = probe(host.endpointId, host.directAddr)
            if (generation != refreshGeneration) return@launch
            infoRes.onSuccess { info ->
                val peers = if (info.optBoolean("verified_own_territory"))
                    stringList(info.optJSONArray("cluster_peers")).toSet() else emptySet()
                prefs.saveClusterPeers(host.endpointId, peers)
                if (info.optBoolean("recoverable_chat")) legacyHosts.remove(host.endpointId)
                else legacyHosts.add(host.endpointId)
                _ui.update {
                    it.copy(
                        hostOnline = true,
                        canCreateCharacter = info.optBoolean("can_create_character"),
                        remoteDeviceId = info.optString("device_id", host.label),
                    )
                }
            }.onFailure { err ->
                _ui.update {
                    it.copy(
                        hostOnline = false,
                        canCreateCharacter = false,
                        loading = if (silent) it.loading else false,
                        errorBanner = if (silent) it.errorBanner else err.message,
                    )
                }
                val reason = err.message.orEmpty()
                if (silent && (reason.startsWith("connect ") || reason.startsWith("open_bi ") ||
                        reason.contains("timed out") || reason.startsWith("read frame"))) {
                    tryOtherTerritory(host, generation)
                }
                return@launch
            }

            val result = IrohBridge.clientCall(host.endpointId, "list_characters", directAddr = host.directAddr)
            if (generation != refreshGeneration) return@launch
            result
                .onSuccess { data ->
                    val arr = data.optJSONArray("characters")
                    val list = mutableListOf<CharacterItem>()
                    if (arr != null) {
                        for (i in 0 until arr.length()) {
                            val obj = arr.optJSONObject(i) ?: continue
                            val cid = obj.optString("character_id")
                            val cuuid = obj.optString("character_uuid").ifBlank { cid }
                            list.add(
                                CharacterItem(
                                    characterId = cid,
                                    displayName = obj.optString("display_name"),
                                    model = obj.optString("model"),
                                    baseInstructions = obj.optString("base_instructions"),
                                    soulPreview = obj.optString("soul_preview", ""),
                                    reasoningEffort = obj.optString("reasoning_effort", ""),
                                    characterUuid = cuuid,
                                    ownerUserId = obj.optString("owner_user_id", ""),
                                    canManage = obj.optBoolean("can_manage"),
                                    accessRole = CharacterAccessRole.parse(
                                        obj.optString("access_role", "chat")
                                    ),
                                )
                            )
                        }
                    }
                    cache.saveCharacters(host.endpointId, list)
                    _ui.update { it.copy(characters = list, loading = if (silent) it.loading else false, characterListFailed = false) }
                    refreshPhoneChats()
                    refreshPhoneApprovals()
                    if (silent) {
                        when (val route = _ui.value.route) {
                            is ScreenRoute.GroupChat -> loadGroupChat(route.channelId, silent = true)
                            is ScreenRoute.GroupSettings -> loadGroupChat(route.channelId, silent = true)
                            else -> Unit
                        }
                    }
                    startPhoneUpdates(host, infoRes.getOrNull()?.optBoolean("phone_subscription") == true)
                }
                .onFailure { err ->
                    _ui.update { it.copy(
                        loading = if (silent) it.loading else false,
                        characterListFailed = true,
                        errorBanner = if (silent) it.errorBanner else err.message,
                    ) }
                }
        }
    }

    private fun nullableString(obj: JSONObject, key: String): String? =
        if (!obj.has(key) || obj.isNull(key)) null else obj.optString(key)

    private fun stringList(arr: JSONArray?): List<String> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val value = arr.optString(i)
                if (value.isNotBlank()) add(value)
            }
        }
    }

    private fun parsePhoneChats(arr: JSONArray?): List<PhoneChatSummary> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                val last = obj.optJSONObject("last_message")
                add(
                    PhoneChatSummary(
                        channelId = obj.optString("channel_id"),
                        kind = obj.optString("kind", "group"),
                        name = obj.optString("name"),
                        members = stringList(obj.optJSONArray("members")),
                        admin = nullableString(obj, "admin"),
                        isAdmin = obj.optBoolean("is_admin"),
                        dissolved = obj.optBoolean("dissolved"),
                        policy = NotifyPolicy.fromWire(obj.optString("policy")),
                        unreadCount = obj.optInt("unread_count"),
                        lastMessageSender = last?.optString("sender").orEmpty(),
                        lastMessageText = last?.optString("text").orEmpty(),
                        lastMessageAt = last?.optLong("occurred_at") ?: 0L,
                        updatedAt = obj.optLong("updated_at"),
                    )
                )
            }
        }
    }

    private fun parsePhoneTimeline(arr: JSONArray?): List<PhoneTimelineItem> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                add(
                    PhoneTimelineItem(
                        type = obj.optString("type"),
                        eventId = obj.optString("event_id"),
                        occurredAt = obj.optLong("occurred_at"),
                        sender = obj.optString("sender"),
                        text = groupText(obj.optString("text"), obj.optJSONArray("attachments")),
                        mentions = stringList(obj.optJSONArray("mentions")),
                        mentionAll = obj.optBoolean("mention_all"),
                    )
                )
            }
        }
    }

    private fun parsePhoneChatDetail(obj: JSONObject): PhoneChatDetail = PhoneChatDetail(
        channelId = obj.optString("channel_id"),
        name = nullableString(obj, "name"),
        members = stringList(obj.optJSONArray("members")),
        admin = nullableString(obj, "admin"),
        isAdmin = obj.optBoolean("is_admin"),
        dissolved = obj.optBoolean("dissolved"),
        policy = NotifyPolicy.fromWire(obj.optString("policy")),
        timeline = parsePhoneTimeline(obj.optJSONArray("timeline")),
        hasMore = obj.optBoolean("has_more"),
    )

    private fun parsePhoneApprovals(arr: JSONArray?): List<PhoneApprovalItem> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                add(
                    PhoneApprovalItem(
                        requestId = obj.optString("request_id"),
                        characterUuid = obj.optString("character_uuid"),
                        characterId = obj.optString("character_id"),
                        action = obj.optString("action"),
                        channelId = nullableString(obj, "channel_id"),
                        groupName = obj.optString("group_name"),
                        targetMembers = stringList(obj.optJSONArray("target_members")),
                        reason = nullableString(obj, "reason"),
                        createdAt = obj.optLong("created_at"),
                        status = obj.optString("status"),
                        resolvedChannelId = nullableString(obj, "resolved_channel_id"),
                    )
                )
            }
        }
    }

    fun refreshPhoneChats() {
        val host = _ui.value.activeHost ?: return
        val cachedChats = cache.loadPhoneChats(host.endpointId)
        val pendingCount = cache.loadPendingGroupMessages(host.endpointId).size
        _ui.update { state ->
            state.copy(
                phoneChats = if (state.phoneChats.isEmpty()) cachedChats else state.phoneChats,
                pendingGroupCount = pendingCount,
            )
        }
        if (!_ui.value.hostOnline) return
        viewModelScope.launch {
            IrohBridge.phoneListChats(host.endpointId, host.directAddr)
                .onSuccess { data ->
                    if (_ui.value.activeHost != host) return@onSuccess
                    val chats = parsePhoneChats(data.optJSONArray("chats"))
                    cache.savePhoneChats(host.endpointId, chats)
                    _ui.update { it.copy(phoneChats = chats) }
                    if (cache.loadPendingGroupMessages(host.endpointId).isNotEmpty()) {
                        retryPendingGroupMessages(silent = true)
                    }
                }
        }
    }

    fun refreshPhoneApprovals() {
        val host = _ui.value.activeHost ?: return
        if (!_ui.value.hostOnline) return
        viewModelScope.launch {
            IrohBridge.phoneListApprovals(host.endpointId, directAddr = host.directAddr)
                .onSuccess { data ->
                    if (_ui.value.activeHost != host) return@onSuccess
                    val approvals = parsePhoneApprovals(data.optJSONArray("approvals"))
                    _ui.update { it.copy(phoneApprovals = approvals) }
                }
        }
    }

    private fun startPhoneUpdates(host: PairedHost, subscribe: Boolean) {
        if (!foreground) return
        if (phoneUpdatesHost == (host.endpointId to subscribe) && phoneUpdatesJob?.isActive == true) return
        phoneUpdatesJob?.cancel()
        phoneUpdatesHost = host.endpointId to subscribe
        phoneUpdatesJob = viewModelScope.launch {
            var backoff = 1000L
            while (true) {
                val current = _ui.value.activeHost
                if (current?.endpointId != host.endpointId || !_ui.value.irohReady) break
                val result = IrohBridge.phoneWaitUpdates(host.endpointId, subscribe, host.directAddr)
                coroutineContext.ensureActive()
                if (host != _ui.value.activeHost) break
                if (result.isSuccess) {
                    if (!_ui.value.hostOnline) reconnectIfNeeded()
                    backoff = 1000L
                    if (result.getOrNull()?.optBoolean("updated") == true) {
                        refreshPhoneChats()
                        refreshPhoneApprovals()
                        val route = _ui.value.route
                        val groupId = when (route) {
                            is ScreenRoute.GroupChat -> route.channelId
                            is ScreenRoute.GroupSettings -> route.channelId
                            else -> null
                        }
                        if (groupId != null) loadGroupChat(groupId, silent = true)
                    }
                } else {
                    _ui.update { it.copy(hostOnline = false) }
                    delay(backoff)
                    backoff = (backoff * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    private fun mergePendingIntoDetail(hostId: String, detail: PhoneChatDetail): PhoneChatDetail {
        val pending = cache.loadPendingGroupMessages(hostId).filter { it.channelId == detail.channelId }
        val confirmed = detail.timeline.filterNot { it.sender == "user:local" }
        val existingIds = confirmed.mapTo(mutableSetOf()) { it.eventId }
        val extra = pending
            .filter { !existingIds.contains(it.id) }
            .map { item ->
                PhoneTimelineItem(
                    type = "message",
                    eventId = item.id,
                    occurredAt = item.createdAt,
                    sender = "user:local",
                    text = "${groupText(item.text, JSONArray(item.attachments))}\n[待发送]",
                    mentions = emptyList(),
                    mentionAll = false,
                )
            }
        return detail.copy(timeline = confirmed + extra)
    }

    fun openGroup(groupId: String) {
        val host = _ui.value.activeHost
        val cached = host?.let { cache.loadGroupChat(it.endpointId, groupId)?.let { d -> mergePendingIntoDetail(it.endpointId, d) } }
        _ui.update {
            it.copy(
                route = ScreenRoute.GroupChat(groupId),
                statusBanner = null,
                activeGroupChat = cached,
                groupLoading = cached == null,
                mainTab = 1,
                errorBanner = null,
            )
        }
    }

    fun openGroupSettings(groupId: String) {
        _ui.update { it.copy(route = ScreenRoute.GroupSettings(groupId)) }
        if (_ui.value.activeGroupChat?.channelId != groupId) loadGroupChat(groupId)
    }

    fun loadGroupChat(groupId: String, silent: Boolean = false) {
        val host = _ui.value.activeHost ?: return
        val key = host.endpointId to groupId
        groupReads[key]?.cancel()
        groupReads[key] = viewModelScope.launch {
            if (!silent) _ui.update { it.copy(groupLoading = true) }
            val checkpoint = cache.loadGroupChat(host.endpointId, groupId)
                ?.timeline?.lastOrNull()?.eventId
            runCatching {
                catchUpGroup(groupId, checkpoint) { before ->
                    val data = IrohBridge.phoneGetChat(
                        host.endpointId, groupId, before = before, directAddr = host.directAddr,
                    ).getOrThrow()
                    parsePhoneChatDetail(data)
                }
            }
                .onSuccess { detail ->
                    coroutineContext.ensureActive()
                    if (_ui.value.activeHost != host) return@onSuccess
                    cache.saveGroupChat(host.endpointId, detail)
                    val merged = mergePendingIntoDetail(host.endpointId, detail)
                    val activeId = when (val route = _ui.value.route) {
                        is ScreenRoute.GroupChat -> route.channelId
                        is ScreenRoute.GroupSettings -> route.channelId
                        else -> null
                    }
                    if (activeId == groupId && _ui.value.activeHost == host) {
                        _ui.update {
                            it.copy(
                                activeGroupChat = merged,
                                groupLoading = false,
                                errorBanner = null,
                            )
                        }
                        detail.timeline.lastOrNull { it.type == "message" }?.let { last ->
                            markGroupRead(groupId, last)
                        }
                    }
                }
                .onFailure { err ->
                    coroutineContext.ensureActive()
                    if (_ui.value.activeHost != host) return@onFailure
                    _ui.update { it.copy(groupLoading = false, errorBanner = err.message) }
                }
        }
    }

    private fun markGroupRead(groupId: String, message: PhoneTimelineItem) {
        if (lastMarkedGroups[groupId] == message.eventId) return
        val host = _ui.value.activeHost ?: return
        lastMarkedGroups[groupId] = message.eventId
        viewModelScope.launch {
            IrohBridge.phoneMarkRead(
                host.endpointId,
                groupId,
                message.eventId,
                message.occurredAt,
                host.directAddr,
            ).onFailure {
                if (lastMarkedGroups[groupId] == message.eventId) lastMarkedGroups.remove(groupId)
            }
            refreshPhoneChats()
        }
    }

    fun sendGroupMessage(groupId: String, rawText: String, attachments: JSONArray): Boolean {
        val text = rawText.trim()
        if (text.isEmpty() && attachments.length() == 0) return false
        val host = _ui.value.activeHost ?: return false
        val msgId = UUID.randomUUID().toString()
        val now = System.currentTimeMillis()
        val item = PendingGroupMessage(id = msgId, channelId = groupId, text = text, createdAt = now, attachments = attachments.toString())
        val queue = cache.loadPendingGroupMessages(host.endpointId) + item
        if (!cache.savePendingGroupMessages(host.endpointId, queue)) {
            _ui.update { it.copy(errorBanner = "无法保存待发消息，请检查手机存储") }
            return false
        }
        _ui.update { state ->
            val updatedDetail = state.activeGroupChat?.takeIf { it.channelId == groupId }?.let {
                mergePendingIntoDetail(host.endpointId, it)
            }
            state.copy(
                activeGroupChat = updatedDetail ?: state.activeGroupChat,
                pendingGroupCount = queue.size,
                errorBanner = null,
            )
        }
        sendQueued(host, listOf(item), silent = false)
        return true
    }

    fun retryPendingGroupMessages(silent: Boolean = false) {
        val host = _ui.value.activeHost ?: return
        val pending = cache.loadPendingGroupMessages(host.endpointId)
        if (pending.isEmpty()) {
            if (!silent) _ui.update { it.copy(statusBanner = "没有待重发的离线群消息") }
            return
        }
        sendQueued(host, pending, silent)
    }

    private fun sendQueued(host: PairedHost, pending: List<PendingGroupMessage>, silent: Boolean) {
        viewModelScope.launch {
            var delivered = false
            val outgoing = pending.filter { groupSends.add(it.id) }
            for (item in outgoing) {
                val result = IrohBridge.phoneSendMessage(
                    host.endpointId, item.channelId, item.id, item.text, item.attachments,
                    directAddr = host.directAddr,
                )
                groupSends.remove(item.id)
                if (result.isSuccess) {
                    val count = cache.acknowledgeGroupMessage(host.endpointId, item.id)
                    delivered = true
                    if (_ui.value.activeHost == host) _ui.update { it.copy(pendingGroupCount = count) }
                } else if (!silent && _ui.value.activeHost == host) {
                    _ui.update { it.copy(errorBanner = "群消息已暂存，等待重试 · ${result.exceptionOrNull()?.message}") }
                }
            }
            if (delivered && _ui.value.activeHost == host) {
                refreshPhoneChats()
                val route = _ui.value.route
                if (route is ScreenRoute.GroupChat) loadGroupChat(route.channelId, silent = true)
            }
        }
    }

    fun clearLocalCache() {
        cache.clearAll()
        _ui.update {
            it.copy(
                statusBanner = "已清除本地加密缓存",
            )
        }
    }

    fun setGroupPolicy(groupId: String, policy: NotifyPolicy) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            IrohBridge.phoneSetPolicy(host.endpointId, groupId, policy, host.directAddr)
                .onSuccess {
                    loadGroupChat(groupId, silent = true)
                    refreshPhoneChats()
                }
                .onFailure { err -> _ui.update { it.copy(errorBanner = err.message) } }
        }
    }

    fun createGroup(name: String, characterIds: List<String>) {
        val trimmed = name.trim()
        if (trimmed.isEmpty() || characterIds.isEmpty()) return
        val host = _ui.value.activeHost ?: return
        val members = characterIds.map { "character:$it" }
        viewModelScope.launch {
            IrohBridge.phoneCreateGroup(host.endpointId, trimmed, members, host.directAddr)
                .onSuccess { data ->
                    _ui.update {
                        it.copy(
                            showCreateGroupDialog = false,
                            mainTab = 1,
                            route = ScreenRoute.CharacterList,
                            errorBanner = null,
                        )
                    }
                    refreshPhoneChats()
                    val channelId = data.optString("channel_id")
                    if (channelId.isNotBlank()) openGroup(channelId)
                }
                .onFailure { err -> _ui.update { it.copy(errorBanner = err.message) } }
        }
    }

    private fun manageGroup(groupId: String, payload: JSONObject, routeAway: Boolean = false) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            IrohBridge.phoneManageGroup(host.endpointId, payload, host.directAddr)
                .onSuccess {
                    refreshPhoneChats()
                    if (routeAway) {
                        _ui.update {
                            it.copy(
                                route = ScreenRoute.CharacterList,
                                activeGroupChat = null,
                                groupLoading = false,
                            )
                        }
                    } else {
                        loadGroupChat(groupId, silent = true)
                    }
                }
                .onFailure { err -> _ui.update { it.copy(errorBanner = err.message) } }
        }
    }

    fun addGroupMember(groupId: String, characterId: String) {
        manageGroup(
            groupId,
            JSONObject()
                .put("action", "add_member")
                .put("channel_id", groupId)
                .put("member", "character:$characterId"),
        )
    }

    fun removeGroupMember(groupId: String, participantId: String) {
        manageGroup(
            groupId,
            JSONObject()
                .put("action", "remove_member")
                .put("channel_id", groupId)
                .put("member", participantId),
        )
    }

    fun transferGroupAdmin(groupId: String, participantId: String) {
        manageGroup(
            groupId,
            JSONObject()
                .put("action", "transfer_admin")
                .put("channel_id", groupId)
                .put("new_admin", participantId),
        )
    }

    fun renameGroup(groupId: String, name: String) {
        val trimmed = name.trim()
        if (trimmed.isEmpty()) return
        manageGroup(
            groupId,
            JSONObject()
                .put("action", "rename")
                .put("channel_id", groupId)
                .put("name", trimmed),
        )
    }

    fun dissolveGroup(groupId: String) {
        manageGroup(
            groupId,
            JSONObject()
                .put("action", "dissolve")
                .put("channel_id", groupId),
            routeAway = true,
        )
    }

    fun leaveGroup(groupId: String, nextAdmin: String? = null) {
        val payload = JSONObject()
            .put("action", "leave")
            .put("channel_id", groupId)
        if (!nextAdmin.isNullOrBlank()) payload.put("next_admin", nextAdmin)
        manageGroup(groupId, payload, routeAway = true)
    }

    fun resolvePhoneApproval(requestId: String, approved: Boolean) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            IrohBridge.phoneResolveApproval(host.endpointId, requestId, approved, host.directAddr)
                .onSuccess {
                    refreshPhoneApprovals()
                    refreshPhoneChats()
                    _ui.value.activeGroupChat?.channelId?.let { loadGroupChat(it, silent = true) }
                }
                .onFailure { err -> _ui.update { it.copy(errorBanner = err.message) } }
        }
    }

    private fun streamCacheKey(hostId: String, characterId: String): String = "$hostId::$characterId"

    fun lastMessage(characterId: String): ChatMessage? {
        val host = _ui.value.activeHost ?: return null
        val key = streamCacheKey(host.endpointId, characterId)
        return memoryStreams[key]?.messages?.lastOrNull { it.content.isNotBlank() }
    }

    private fun parseMessages(arr: org.json.JSONArray?): List<ChatMessage> {
        if (arr == null) return emptyList()
        return buildList {
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                add(
                    ChatMessage(
                        id = obj.optString("id", UUID.randomUUID().toString()),
                        role = obj.optString("role", "assistant"),
                        content = obj.optString("content", ""),
                        reasoning = obj.optString("reasoning", ""),
                        occurredAt = obj.optLong("occurred_at", 0L),
                    )
                )
            }
        }
    }

    fun openCharacter(characterId: String) {
        val host = _ui.value.activeHost
        val cached = if (host != null) {
            val key = streamCacheKey(host.endpointId, characterId)
            memoryStreams[key] ?: cache.loadStream(host.endpointId, characterId)?.also {
                memoryStreams[key] = it
            }
        } else {
            null
        }
        _ui.update {
            it.copy(
                route = ScreenRoute.Chat(characterId),
                statusBanner = null,
                pendingRetry = false,
                isStreaming = false,
                messages = cached?.messages.orEmpty(),
                hasMoreMessages = cached?.hasMore ?: false,
                loadingOlder = false,
                errorBanner = null,
            )
        }
        resumeChat(silentIfCached = cached != null && cached.messages.isNotEmpty())
    }

    fun resumeChat(silentIfCached: Boolean = false) {
        val state = _ui.value
        val id = (state.route as? ScreenRoute.Chat)?.characterId ?: return
        val host = state.activeHost ?: return
        if ((host.endpointId to id) in activeSends) {
            _ui.update { it.copy(isStreaming = true) }
            return
        }
        val pending = prefs.pendingChats(host.endpointId, id)
        if (pending.isEmpty()) {
            loadActiveStream(id, silent = silentIfCached)
        } else {
            pending.forEach { deliver(host, id, it, true) }
        }
    }

    fun forgetPending() {
        val state = _ui.value
        val id = (state.route as? ScreenRoute.Chat)?.characterId ?: return
        val host = state.activeHost ?: return
        if ((host.endpointId to id) in activeSends) return
        prefs.pendingChats(host.endpointId, id).forEach { prefs.clearPending(host.endpointId, id, it.id) }
        _ui.update { it.copy(pendingRetry = false) }
        loadActiveStream(id)
    }

    fun openCharacterSettings(characterId: String) {
        _ui.update { it.copy(route = ScreenRoute.CharacterSettings(characterId), errorBanner = null) }
        loadMemory(characterId)
    }

    fun navigateBack() {
        val previous = _ui.value.route
        if (previous is ScreenRoute.CharacterSettings) {
            openCharacter(previous.characterId)
            return
        }
        _ui.update { state ->
            when (val r = state.route) {
                is ScreenRoute.CharacterSettings -> state
                is ScreenRoute.Chat -> state.copy(route = ScreenRoute.CharacterList, isStreaming = false)
                is ScreenRoute.GroupSettings -> state.copy(route = ScreenRoute.GroupChat(r.channelId))
                is ScreenRoute.GroupChat -> state.copy(
                    route = ScreenRoute.CharacterList,
                    activeGroupChat = null,
                    groupLoading = false,
                )
                ScreenRoute.CharacterList -> state
            }
        }
    }

    fun loadActiveStream(
        characterId: String,
        experienceId: String? = null,
        recoveredId: String? = null,
        silent: Boolean = false,
    ) {
        val host = _ui.value.activeHost ?: return
        val key = streamCacheKey(host.endpointId, characterId)
        if ((host.endpointId to characterId) in activeSends) return
        streamReads[key]?.cancel()
        val existing = memoryStreams[key]?.messages.orEmpty()
        val lastServerId = if (recoveredId == null) {
            existing.lastOrNull {
                !it.id.startsWith("local-") && !it.id.startsWith("reply-") && !it.isStreaming
            }?.id
        } else {
            null
        }

        streamReads[key] = viewModelScope.launch {
            if (!silent) {
                _ui.update { it.copy(loading = true) }
            }
            val payload = JSONObject()
                .put("character_id", characterId)
                .put("limit", 40)
            if (experienceId != null) {
                payload.put("experience_id", experienceId)
            }
            if (lastServerId != null) {
                payload.put("after_id", lastServerId)
            }
            IrohBridge.clientCall(
                host.endpointId,
                "get_active_stream",
                payload,
                directAddr = host.directAddr,
            ).onSuccess { data ->
                val incoming = parseMessages(data.optJSONArray("messages"))
                val incremental = data.optBoolean("incremental", false)
                val serverHasMore = data.optBoolean("has_more", false)

                val removed = data.optJSONArray("revoked_event_ids")?.let { ids ->
                    (0 until ids.length()).mapTo(mutableSetOf()) { ids.getString(it) }
                }.orEmpty()
                val baseMessages = memoryStreams[key]?.messages.orEmpty()
                    .filterNot { it.id in removed || it.id.startsWith("local-") || it.id.startsWith("reply-") }
                val merged: List<ChatMessage>
                val nextHasMore: Boolean
                if (incremental) {
                    val seen = baseMessages.mapTo(HashSet()) { it.id }
                    merged = baseMessages + incoming.filter { seen.add(it.id) }
                    nextHasMore = memoryStreams[key]?.hasMore ?: false
                } else {
                    merged = incoming
                    nextHasMore = serverHasMore
                }

                val snap = CachedStream(merged, nextHasMore)
                memoryStreams[key] = snap
                cache.saveStream(host.endpointId, characterId, merged, nextHasMore)

                if (recoveredId != null) {
                    prefs.clearPending(host.endpointId, characterId, recoveredId)
                }
                if (showing(host, characterId) && (host.endpointId to characterId) !in activeSends) {
                    _ui.update { state ->
                        state.copy(
                            messages = merged,
                            hasMoreMessages = nextHasMore,
                            loading = false,
                            pendingRetry = false,
                        )
                    }
                } else {
                    _ui.update { it.copy(loading = false) }
                }
            }.onFailure { err ->
                if (showing(host, characterId)) {
                    _ui.update {
                        it.copy(
                            loading = false,
                            errorBanner = if (silent && recoveredId == null) it.errorBanner else err.message,
                            pendingRetry = recoveredId != null || it.pendingRetry,
                        )
                    }
                } else {
                    _ui.update { it.copy(loading = false) }
                }
            }
        }
    }

    fun loadOlderMessages(characterId: String) {
        val state = _ui.value
        if (state.loadingOlder || !state.hasMoreMessages || state.isStreaming) return
        val host = state.activeHost ?: return
        val oldestId = state.messages.firstOrNull {
            !it.id.startsWith("local-") && !it.id.startsWith("reply-")
        }?.id ?: return
        val key = streamCacheKey(host.endpointId, characterId)

        _ui.update { it.copy(loadingOlder = true) }
        viewModelScope.launch {
            val payload = JSONObject()
                .put("character_id", characterId)
                .put("limit", 40)
                .put("before_id", oldestId)
            IrohBridge.clientCall(
                host.endpointId,
                "get_active_stream",
                payload,
                directAddr = host.directAddr,
            ).onSuccess { data ->
                val older = parseMessages(data.optJSONArray("messages"))
                val hasMore = data.optBoolean("has_more", false)
                _ui.update { cur ->
                    val onSameChat = showing(host, characterId) && !cur.isStreaming
                    if (!onSameChat) {
                        cur.copy(loadingOlder = false)
                    } else {
                        val existingIds = cur.messages.mapTo(HashSet()) { it.id }
                        val prefix = older.filter { existingIds.add(it.id) }
                        val combined = prefix + cur.messages
                        val snap = CachedStream(combined, hasMore)
                        memoryStreams[key] = snap
                        cache.saveStream(host.endpointId, characterId, combined, hasMore)
                        cur.copy(messages = combined, hasMoreMessages = hasMore, loadingOlder = false)
                    }
                }
            }.onFailure { err ->
                _ui.update { it.copy(loadingOlder = false, errorBanner = err.message) }
            }
        }
    }

    fun sendMessage(characterId: String, rawText: String): Boolean {
        val text = rawText.trim()
        val host = _ui.value.activeHost ?: return false
        if (_ui.value.characterById(characterId)?.canSendMessage() != true) return false
        if (text.isEmpty()) return false
        val pending = PendingChat(UUID.randomUUID().toString(), text, host.endpointId, characterId)
        val durable = host.endpointId !in legacyHosts
        if (durable && !prefs.savePending(pending)) {
            _ui.update { it.copy(errorBanner = "Could not save outgoing message") }
            return false
        }
        if (durable) ChatDeliveryWorker.schedule(getApplication(), pending.id)
        deliver(host, characterId, pending, durable)
        return true
    }

    private fun deliver(host: PairedHost, characterId: String, pending: PendingChat, durable: Boolean) {
        val scope = host.endpointId to characterId
        val sends = activeSends.getOrPut(scope) { mutableListOf() }
        val previous = sends.lastOrNull()
        val received = CompletableDeferred<Unit>()
        sends.add(received)
        val key = streamCacheKey(host.endpointId, characterId)
        streamReads.remove(key)?.cancel()
        val userMsgId = "local-${pending.id}"
        val text = pending.text
        val assistantMsgId = "reply-${pending.id}"
        val now = System.currentTimeMillis()
        val input = ChatMessage(userMsgId, "user", text, occurredAt = now)
        var reply = ChatMessage(assistantMsgId, "assistant", "", occurredAt = now, isStreaming = true)
        fun messages() = memoryStreams[key]?.messages.orEmpty()
        fun publish(items: List<ChatMessage>) {
            memoryStreams[key] = CachedStream(items, memoryStreams[key]?.hasMore ?: false)
            if (showing(host, characterId)) _ui.update { it.copy(messages = items) }
        }
        publish(messages().withLiveTurn(listOf(input, reply)))
        _ui.update {
            it.copy(isStreaming = true, loading = false, pendingRetry = false,
                statusBanner = null, errorBanner = null)
        }

        viewModelScope.launch {
            var completed = false
            var accepted = false
            var failure: String? = null
            var queued = false
            var replay: String? = null
            var experience: String? = null
            val targetUuid = _ui.value
                .characterById(characterId)
                ?.characterUuid
                ?.ifBlank { characterId }
                ?: characterId
            previous?.await()
            val result = IrohBridge.chatStream(host.endpointId, targetUuid, text,
                directAddr = host.directAddr, requestId = if (durable) pending.id else "") { ev ->
                when (ev.optString("type")) {
                    "input_already_recorded" -> replay = ev.optString("experience_id").ifBlank { null }
                    "input_queued" -> {
                        queued = true
                        received.complete(Unit)
                        publish(messages().filterNot { it.id == assistantMsgId })
                        if (showing(host, characterId)) _ui.update { it.copy(statusBanner = "已排队，当前步骤结束后会读到") }
                        return@chatStream
                    }
                    "input_injected" -> {
                        val id = ev.getString("event_id")
                        val injected = ChatMessage("local-$id", "user", ev.getString("text"))
                        if (durable && prefs.pendingChats().any { it.id == id }) prefs.markAccepted(id)
                        val items = messages().injectInput(injected, reply)
                        reply = items.first { it.id == assistantMsgId }
                        publish(items)
                        if (showing(host, characterId)) _ui.update { it.copy(statusBanner = null) }
                        return@chatStream
                    }
                    "turn_started" -> {
                        if (messages().none { it.id == assistantMsgId }) publish(messages() + reply)
                        received.complete(Unit)
                        accepted = true
                        experience = ev.optString("experience_id").ifBlank { null }
                        if (durable) prefs.markAccepted(pending.id)
                    }
                    "delta" -> {
                        val delta = ev.optString("delta")
                        reply = when (ev.optString("field")) {
                            "reasoning_summary" -> reply.copy(reasoning = reply.reasoning + delta)
                            "message" -> reply.copy(content = reply.content + delta)
                            else -> reply
                        }
                    }
                    "tool_started" -> reply = reply.copy(
                        toolLogs = reply.toolLogs + "正在运行 ${ev.optString("tool_name", "工具")}"
                    )
                    "tool_finished" -> {
                        val status = if (ev.optBoolean("is_error")) "失败" else "完成"
                        val logs = reply.toolLogs
                        if (logs.isNotEmpty()) reply = reply.copy(
                            toolLogs = logs.dropLast(1) + logs.last().replaceFirst("正在运行", status)
                        )
                    }
                    "turn_completed" -> {
                        completed = true
                        if (!ev.isNull("final_message")) {
                            reply = reply.copy(content = ev.optString("final_message").ifBlank { reply.content })
                        }
                    }
                    "turn_cancelled" -> failure = "回复已取消"
                    "error" -> failure = ev.optString("message", "回复中断")
                }
                publish(messages().updateReply(reply))
            }

            received.complete(Unit)
            sends.remove(received)
            if (sends.isEmpty()) activeSends.remove(scope)
            val reconcile = replay != null && sends.isEmpty() && !queued
            val acknowledged = completed || (accepted && failure != null) || (replay != null && !reconcile)
            val error = failure ?: result.exceptionOrNull()?.message
            reply = reply.copy(isStreaming = false)
            val items = if (reply.content.isBlank() && reply.reasoning.isBlank()) {
                messages().filterNot { it.id == assistantMsgId }
            } else messages().updateReply(reply)
            publish(items)
            if (completed || (queued && replay != null)) {
                cache.saveStream(host.endpointId, characterId, items, memoryStreams[key]?.hasMore ?: false)
            }
            if (durable && acknowledged) prefs.clearPending(host.endpointId, characterId, pending.id)
            if (!showing(host, characterId)) return@launch
            val pendingRetry = sends.isEmpty() && prefs.pendingChats(host.endpointId, characterId)
                .any { !reconcile || it.id != pending.id }
            _ui.update { it.copy(
                isStreaming = sends.isNotEmpty(), pendingRetry = pendingRetry,
                statusBanner = if (sends.isEmpty()) null else it.statusBanner,
                errorBanner = error ?: it.errorBanner,
            ) }
            if (sends.isEmpty() && !pendingRetry && (completed || replay != null)) {
                loadActiveStream(
                    characterId, replay ?: experience,
                    recoveredId = if (reconcile) pending.id else null,
                    silent = completed || queued,
                )
            }
        }
    }

    fun loadMemory(characterId: String) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            IrohBridge.clientCall(
                host.endpointId,
                "get_memory",
                JSONObject().put("character_id", characterId),
                directAddr = host.directAddr,
            ).onSuccess { data ->
                fun parseLayer(key: String): MemoryLayerState {
                    val obj = data.optJSONObject(key) ?: return MemoryLayerState()
                    return MemoryLayerState(
                        content = obj.optString("content", ""),
                        revision = obj.optInt("revision", 0),
                    )
                }
                _ui.update {
                    it.copy(
                        memory = MemorySnapshot(
                            soul = parseLayer("soul"),
                            userLongTerm = parseLayer("user_long_term"),
                            userRecent = parseLayer("user_recent"),
                        )
                    )
                }
            }.onFailure { err ->
                _ui.update { it.copy(errorBanner = err.message) }
            }
        }
    }

    fun createCharacter(id: String, displayName: String, baseInstructions: String) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            IrohBridge.clientCall(
                host.endpointId,
                "create_character",
                JSONObject()
                    .put("character_id", id.trim())
                    .put("display_name", displayName.trim().ifEmpty { id.trim() })
                    .put("base_instructions", baseInstructions.trim().ifEmpty { "Be direct, logical, and concise." }),
                directAddr = host.directAddr,
            ).onSuccess {
                _ui.update { it.copy(showCreateCharDialog = false, statusBanner = "Character created") }
                refreshHostAndCharacters()
            }.onFailure { err ->
                _ui.update { it.copy(errorBanner = err.message) }
            }
        }
    }

    fun saveCharacterSettings(
        characterId: String,
        displayName: String,
        model: String,
        baseInstructions: String,
        reasoningEffort: String,
        soulContent: String?,
    ) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            _ui.update { it.copy(loading = true, errorBanner = null) }
            val patchRes = IrohBridge.clientCall(
                host.endpointId,
                "patch_character",
                JSONObject()
                    .put("character_id", characterId)
                    .put("display_name", displayName)
                    .put("model", model)
                    .put("base_instructions", baseInstructions)
                    .put("reasoning_effort", reasoningEffort),
                directAddr = host.directAddr,
            )
            if (patchRes.isFailure) {
                _ui.update { it.copy(loading = false, errorBanner = patchRes.exceptionOrNull()?.message) }
                return@launch
            }
            if (soulContent != null && soulContent != _ui.value.memory.soul.content) {
                val memRes = IrohBridge.clientCall(
                    host.endpointId,
                    "put_memory",
                    JSONObject()
                        .put("character_id", characterId)
                        .put("layer", "soul")
                        .put("content", soulContent),
                    directAddr = host.directAddr,
                )
                if (memRes.isFailure) {
                    _ui.update { it.copy(loading = false, errorBanner = memRes.exceptionOrNull()?.message) }
                    return@launch
                }
            }
            _ui.update { it.copy(loading = false, statusBanner = "Saved") }
            refreshHostAndCharacters()
            loadMemory(characterId)
        }
    }

    fun triggerCompact(characterId: String) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            _ui.update { it.copy(loading = true) }
            IrohBridge.clientCall(
                host.endpointId,
                "trigger_compact",
                JSONObject().put("character_id", characterId),
                directAddr = host.directAddr,
            ).onSuccess {
                _ui.update { it.copy(loading = false, statusBanner = "Compacted") }
            }.onFailure { err ->
                _ui.update { it.copy(loading = false, errorBanner = err.message) }
            }
        }
    }

    fun triggerDream(characterId: String) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            _ui.update { it.copy(loading = true) }
            IrohBridge.clientCall(
                host.endpointId,
                "trigger_dream",
                JSONObject().put("character_id", characterId),
                directAddr = host.directAddr,
            ).onSuccess {
                _ui.update { it.copy(loading = false, statusBanner = "Dreaming complete") }
                loadMemory(characterId)
            }.onFailure { err ->
                _ui.update { it.copy(loading = false, errorBanner = err.message) }
            }
        }
    }

    fun deleteCharacter(characterId: String) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            _ui.update { it.copy(loading = true) }
            IrohBridge.clientCall(
                host.endpointId,
                "delete_character",
                JSONObject().put("character_id", characterId),
                directAddr = host.directAddr,
            ).onSuccess {
                _ui.update {
                    it.copy(
                        loading = false,
                        route = ScreenRoute.CharacterList,
                        messages = emptyList(),
                        statusBanner = "Character removed",
                    )
                }
                refreshHostAndCharacters()
            }.onFailure { err ->
                _ui.update { it.copy(loading = false, errorBanner = err.message) }
            }
        }
    }

}
