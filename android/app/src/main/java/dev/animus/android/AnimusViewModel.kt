package dev.animus.android

import android.app.Application
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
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

    fun characterById(id: String): CharacterItem? =
        characters.firstOrNull { it.characterId == id }
}

class AnimusViewModel(application: Application) : AndroidViewModel(application) {
    private val prefs = NodePrefs(application)
    private val cache = ChatCache(application)
    private val activeSends = mutableSetOf<Pair<String, String>>()
    private val legacyHosts = mutableSetOf<String>()
    private fun showing(host: PairedHost, id: String) =
        _ui.value.activeHost?.endpointId == host.endpointId && _ui.value.route == ScreenRoute.Chat(id)
    private val keyFile = File(application.filesDir, "device.key")
    private val memoryStreams = mutableMapOf<String, CachedStream>()
    private var phoneUpdatesJob: Job? = null
    private var phoneUpdatesHost: String? = null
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
        for (id in prefs.pendingDestinations().keys) {
            if (!prefs.accepted(id)) ChatDeliveryWorker.schedule(application, id)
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

    fun reconnectIfNeeded() {
        val state = _ui.value
        if (state.irohReady && state.activeHost != null && !state.hostOnline && !state.loading) {
            refreshHostAndCharacters()
        }
    }

    private var refreshGeneration = 0L

    fun selectHost(endpointId: String) = activateHost(endpointId, _ui.value.hosts)

    private fun activateHost(id: String?, hosts: List<PairedHost>) {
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

    fun refreshHostAndCharacters() {
        val generation = ++refreshGeneration
        val host = _ui.value.activeHost ?: return
        if (!_ui.value.irohReady) return
        viewModelScope.launch {
            _ui.update { it.copy(loading = true, errorBanner = null) }
            val infoRes = IrohBridge.clientCall(host.endpointId, "get_node_info", directAddr = host.directAddr)
            if (generation != refreshGeneration) return@launch
            infoRes.onSuccess { info ->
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
                        loading = false,
                        errorBanner = err.message,
                    )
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
                    _ui.update { it.copy(characters = list, loading = false, characterListFailed = false) }
                    refreshPhoneChats()
                    refreshPhoneApprovals()
                    startPhoneUpdates(host)
                }
                .onFailure { err ->
                    _ui.update { it.copy(loading = false, characterListFailed = true, errorBanner = err.message) }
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
                        text = obj.optString("text"),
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
                    val approvals = parsePhoneApprovals(data.optJSONArray("approvals"))
                    _ui.update { it.copy(phoneApprovals = approvals) }
                }
        }
    }

    private fun startPhoneUpdates(host: PairedHost) {
        if (phoneUpdatesHost == host.endpointId && phoneUpdatesJob?.isActive == true) return
        phoneUpdatesJob?.cancel()
        phoneUpdatesHost = host.endpointId
        phoneUpdatesJob = viewModelScope.launch {
            var backoff = 1000L
            while (true) {
                val current = _ui.value.activeHost
                if (current?.endpointId != host.endpointId || !_ui.value.irohReady) break
                val result = IrohBridge.phoneWaitUpdates(host.endpointId, host.directAddr)
                if (result.isSuccess) {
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
                    delay(backoff)
                    backoff = (backoff * 2).coerceAtMost(15_000L)
                }
            }
        }
    }

    private fun mergePendingIntoDetail(hostId: String, detail: PhoneChatDetail): PhoneChatDetail {
        val pending = cache.loadPendingGroupMessages(hostId).filter { it.channelId == detail.channelId }
        if (pending.isEmpty()) return detail
        val existingIds = detail.timeline.mapTo(mutableSetOf()) { it.eventId }
        val extra = pending
            .filter { !existingIds.contains(it.id) }
            .map { item ->
                PhoneTimelineItem(
                    type = "message",
                    eventId = item.id,
                    occurredAt = item.createdAt,
                    sender = "user:local",
                    text = "${item.text}\n[待发送 · 点击主机设置重试]",
                    mentions = emptyList(),
                    mentionAll = false,
                )
            }
        return if (extra.isEmpty()) detail else detail.copy(timeline = detail.timeline + extra)
    }

    fun openGroup(groupId: String) {
        val host = _ui.value.activeHost
        val cached = host?.let { cache.loadGroupChat(it.endpointId, groupId)?.let { d -> mergePendingIntoDetail(it.endpointId, d) } }
        _ui.update {
            it.copy(
                route = ScreenRoute.GroupChat(groupId),
                activeGroupChat = cached,
                groupLoading = cached == null,
                mainTab = 1,
                errorBanner = null,
            )
        }
        loadGroupChat(groupId, silent = cached != null)
    }

    fun openGroupSettings(groupId: String) {
        _ui.update { it.copy(route = ScreenRoute.GroupSettings(groupId)) }
        if (_ui.value.activeGroupChat?.channelId != groupId) loadGroupChat(groupId)
    }

    fun loadGroupChat(groupId: String, silent: Boolean = false) {
        val host = _ui.value.activeHost ?: return
        viewModelScope.launch {
            if (!silent) _ui.update { it.copy(groupLoading = true) }
            IrohBridge.phoneGetChat(host.endpointId, groupId, directAddr = host.directAddr)
                .onSuccess { data ->
                    val detail = parsePhoneChatDetail(data)
                    cache.saveGroupChat(host.endpointId, detail)
                    val merged = mergePendingIntoDetail(host.endpointId, detail)
                    val activeId = when (val route = _ui.value.route) {
                        is ScreenRoute.GroupChat -> route.channelId
                        is ScreenRoute.GroupSettings -> route.channelId
                        else -> null
                    }
                    if (activeId == groupId) {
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

    fun sendGroupMessage(groupId: String, rawText: String): Boolean {
        val text = rawText.trim()
        if (text.isEmpty()) return false
        val host = _ui.value.activeHost ?: return false
        val msgId = UUID.randomUUID().toString()
        val now = System.currentTimeMillis()
        val item = PendingGroupMessage(id = msgId, channelId = groupId, text = text, createdAt = now)
        val queue = cache.loadPendingGroupMessages(host.endpointId) + item
        cache.savePendingGroupMessages(host.endpointId, queue)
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
        viewModelScope.launch {
            IrohBridge.phoneSendMessage(
                host.endpointId,
                groupId,
                msgId,
                text,
                directAddr = host.directAddr,
            ).onSuccess {
                val remaining = cache.loadPendingGroupMessages(host.endpointId).filterNot { it.id == msgId }
                cache.savePendingGroupMessages(host.endpointId, remaining)
                _ui.update { it.copy(pendingGroupCount = remaining.size) }
                loadGroupChat(groupId, silent = true)
                refreshPhoneChats()
            }.onFailure { err ->
                _ui.update {
                    it.copy(
                        errorBanner = "发送暂存本地，待网络恢复自动重试：${err.message ?: "offline"}",
                    )
                }
            }
        }
        return true
    }

    fun retryPendingGroupMessages(silent: Boolean = false) {
        val host = _ui.value.activeHost ?: return
        val pending = cache.loadPendingGroupMessages(host.endpointId)
        if (pending.isEmpty()) {
            if (!silent) _ui.update { it.copy(statusBanner = "没有待重发的离线群消息") }
            return
        }
        viewModelScope.launch {
            var remaining = pending.toMutableList()
            var delivered = 0
            for (item in pending) {
                val res = IrohBridge.phoneSendMessage(
                    host.endpointId,
                    item.channelId,
                    item.id,
                    item.text,
                    directAddr = host.directAddr,
                )
                if (res.isSuccess) {
                    remaining = remaining.filterNot { it.id == item.id }.toMutableList()
                    cache.savePendingGroupMessages(host.endpointId, remaining)
                    delivered++
                }
            }
            _ui.update {
                it.copy(
                    pendingGroupCount = remaining.size,
                    statusBanner = if (!silent && delivered > 0) "已补发 $delivered 条离线消息" else it.statusBanner,
                )
            }
            if (delivered > 0) {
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
                pendingGroupCount = 0,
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
        val pending = prefs.pendingChat(host.endpointId, id)
        if (pending == null) {
            loadActiveStream(id, silent = silentIfCached)
        } else {
            deliver(host, id, pending, true)
        }
    }

    fun forgetPending() {
        val state = _ui.value
        val id = (state.route as? ScreenRoute.Chat)?.characterId ?: return
        val host = state.activeHost ?: return
        if ((host.endpointId to id) in activeSends) return
        prefs.pendingChat(host.endpointId, id)?.let { prefs.clearPending(host.endpointId, id, it.id) }
        _ui.update { it.copy(pendingRetry = false) }
        loadActiveStream(id)
    }

    fun openCharacterSettings(characterId: String) {
        _ui.update { it.copy(route = ScreenRoute.CharacterSettings(characterId), errorBanner = null) }
        loadMemory(characterId)
    }

    fun navigateBack() {
        _ui.update { state ->
            when (val r = state.route) {
                is ScreenRoute.CharacterSettings -> state.copy(route = ScreenRoute.Chat(r.characterId))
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
        val existing = memoryStreams[key]?.messages ?: _ui.value.messages
        val lastServerId = if (experienceId == null) {
            existing.lastOrNull {
                !it.id.startsWith("local-") && !it.id.startsWith("reply-") && !it.isStreaming
            }?.id
        } else {
            null
        }

        viewModelScope.launch {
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

                val currentState = _ui.value
                val removed = data.optJSONArray("revoked_event_ids")?.let { ids ->
                    (0 until ids.length()).mapTo(mutableSetOf()) { ids.getString(it) }
                }.orEmpty()
                val baseMessages = (memoryStreams[key]?.messages ?: currentState.messages)
                    .filterNot { it.id in removed || it.id.startsWith("local-") || it.id.startsWith("reply-") }
                val merged: List<ChatMessage>
                val nextHasMore: Boolean
                if (incremental) {
                    val seen = baseMessages.mapTo(HashSet()) { it.id }
                    merged = baseMessages + incoming.filter { seen.add(it.id) }
                    nextHasMore = memoryStreams[key]?.hasMore ?: currentState.hasMoreMessages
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
                    val onSameChat = (cur.route as? ScreenRoute.Chat)?.characterId == characterId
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
        if (text.isEmpty() || (host.endpointId to characterId) in activeSends) return false
        if (prefs.pendingChat(host.endpointId, characterId) != null) {
            _ui.update { it.copy(pendingRetry = true) }
            return false
        }
        val pending = PendingChat(UUID.randomUUID().toString(), text)
        val durable = host.endpointId !in legacyHosts
        if (durable && !prefs.savePending(host.endpointId, characterId, pending)) {
            _ui.update { it.copy(errorBanner = "Could not save outgoing message") }
            return false
        }
        if (durable) ChatDeliveryWorker.schedule(getApplication(), pending.id)
        deliver(host, characterId, pending, durable)
        return true
    }

    private fun deliver(host: PairedHost, characterId: String, pending: PendingChat, durable: Boolean) {
        val scope = host.endpointId to characterId
        if (!activeSends.add(scope)) return
        val userMsgId = pending.id
        val text = pending.text
        val assistantMsgId = "reply-$userMsgId"
        val now = System.currentTimeMillis()
        _ui.update {
            it.copy(
                isStreaming = true,
                statusBanner = if (durable && !prefs.accepted(userMsgId)) "Saved on phone · sending to host" else null,
                errorBanner = null,
                pendingRetry = false,
                messages = it.messages.filterNot { m -> m.id == userMsgId || m.id == assistantMsgId } +
                    ChatMessage(id = userMsgId, role = "user", content = text, occurredAt = now) +
                    ChatMessage(
                        id = assistantMsgId,
                        role = "assistant",
                        content = "",
                        reasoning = "",
                        occurredAt = now,
                        isStreaming = true,
                    ),
            )
        }

        viewModelScope.launch {
            var completed = false
            var accepted = false
            var failed = false
            var replay: String? = null
            val targetUuid = _ui.value
                .characterById(characterId)
                ?.characterUuid
                ?.ifBlank { characterId }
                ?: characterId
            val result = IrohBridge.chatStream(host.endpointId, targetUuid, text,
                directAddr = host.directAddr, requestId = if (durable) pending.id else "") { ev ->
                when (ev.optString("type")) {
                    "input_already_recorded" -> replay = ev.getString("experience_id")
                    "turn_started" -> {
                        accepted = true
                        if (durable) prefs.markAccepted(pending.id)
                    }
                    "turn_completed" -> completed = true
                    "error" -> failed = true
                }
                if (!showing(host, characterId)) return@chatStream
                when (ev.optString("type")) {
                    "turn_started" -> _ui.update { it.copy(statusBanner = "Received by host") }
                    "delta" -> {
                        val field = ev.optString("field")
                        val delta = ev.optString("delta")
                        _ui.update { state ->
                            val updated = state.messages.map { msg ->
                                if (msg.id != assistantMsgId) {
                                    msg
                                } else if (field == "reasoning_summary") {
                                    msg.copy(reasoning = msg.reasoning + delta)
                                } else if (field == "message") {
                                    msg.copy(content = msg.content + delta)
                                } else {
                                    msg
                                }
                            }
                            state.copy(messages = updated)
                        }
                    }
                    "tool_started" -> {
                        val toolName = ev.optString("tool_name", "tool")
                        _ui.update { state ->
                            val updated = state.messages.map { msg ->
                                if (msg.id != assistantMsgId) msg
                                else msg.copy(toolLogs = msg.toolLogs + "running $toolName…")
                            }
                            state.copy(messages = updated)
                        }
                    }
                    "tool_finished" -> {
                        val isError = ev.optBoolean("is_error", false)
                        _ui.update { state ->
                            val updated = state.messages.map { msg ->
                                if (msg.id != assistantMsgId || msg.toolLogs.isEmpty()) msg
                                else {
                                    val last = msg.toolLogs.last()
                                    val replaced = if (last.startsWith("running ")) {
                                        val name = last.removePrefix("running ").removeSuffix("…")
                                        if (isError) "failed $name" else "done $name"
                                    } else {
                                        last
                                    }
                                    msg.copy(toolLogs = msg.toolLogs.dropLast(1) + replaced)
                                }
                            }
                            state.copy(messages = updated)
                        }
                    }
                    "turn_completed" -> {
                        val finalMsg = ev.optString("final_message", "")
                        _ui.update { state ->
                            val updated = state.messages.map { msg ->
                                if (msg.id != assistantMsgId) {
                                    msg
                                } else {
                                    msg.copy(
                                        content = if (msg.content.isBlank()) finalMsg else msg.content,
                                        isStreaming = false,
                                    )
                                }
                            }
                            state.copy(messages = updated, isStreaming = false)
                        }
                    }
                    "error" -> {
                        val errMsg = ev.optString("message", "Stream error")
                        _ui.update { state ->
                            state.copy(
                                isStreaming = false,
                                errorBanner = errMsg,
                                messages = state.messages.map {
                                    if (it.id == assistantMsgId) it.copy(isStreaming = false) else it
                                },
                            )
                        }
                    }
                }
            }

            activeSends.remove(scope)
            if (durable && (completed || (accepted && failed))) {
                prefs.clearPending(host.endpointId, characterId, pending.id)
            }
            if (!showing(host, characterId)) return@launch
            val retry = durable && !completed && !(accepted && failed)
            _ui.update { state -> state.copy(
                isStreaming = false, pendingRetry = retry,
                errorBanner = result.exceptionOrNull()?.message ?: state.errorBanner,
                messages = state.messages.map {
                    if (it.id == assistantMsgId) it.copy(isStreaming = false) else it
                },
            ) }
            if (replay != null) {
                loadActiveStream(characterId, replay, pending.id)
            } else if (completed) {
                // Reconcile optimistic reply-* placeholder with authoritative server event IDs and persist cache.
                loadActiveStream(characterId, silent = true)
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
