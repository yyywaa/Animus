package dev.animus.android.ui

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.filled.Add
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Hub
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.Settings
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Badge
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.OutlinedTextFieldDefaults
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.material3.TopAppBarDefaults
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.animus.android.AnimusUiState
import dev.animus.android.AnimusViewModel
import dev.animus.android.CharacterItem
import dev.animus.android.ChatMessage
import dev.animus.android.NotifyPolicy
import dev.animus.android.PhoneApprovalItem
import dev.animus.android.PhoneChatSummary
import dev.animus.android.PhoneTimelineItem
import dev.animus.android.ScreenRoute

@Composable
fun AnimusApp(viewModel: AnimusViewModel) {
    val state by viewModel.ui.collectAsState()

    val proactive = rememberProactiveMessages(state)
    AnimusTheme {
        Surface(modifier = Modifier.fillMaxSize(), color = AnimusPalette.Bg) {
            when (val route = state.route) {
                ScreenRoute.CharacterList -> CharacterListScreen(state, viewModel, proactive)
                is ScreenRoute.Chat -> ChatScreen(
                    proactive = proactive,
                    characterId = route.characterId,
                    state = state,
                    vm = viewModel,
                )
                is ScreenRoute.CharacterSettings -> CharacterSettingsScreen(
                    characterId = route.characterId,
                    state = state,
                    vm = viewModel,
                )
                is ScreenRoute.GroupChat -> GroupChatScreen(
                    channelId = route.channelId,
                    state = state,
                    vm = viewModel,
                )
                is ScreenRoute.GroupSettings -> GroupSettingsScreen(
                    channelId = route.channelId,
                    state = state,
                    vm = viewModel,
                )
            }

            if (state.showPairingSheet) {
                PairingSheet(state = state, vm = viewModel)
            }
            if (state.showCreateCharDialog) {
                CreateCharacterDialog(
                    onDismiss = { viewModel.setCreateCharDialog(false) },
                    onCreate = { id, name, instr -> viewModel.createCharacter(id, name, instr) },
                )
            }
            if (state.showCreateGroupDialog) {
                CreateGroupDialog(state = state, vm = viewModel)
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun CharacterListScreen(state: AnimusUiState, vm: AnimusViewModel, proactive: List<ProactiveMessage>) {
    val clipboard = LocalClipboardManager.current

    Scaffold(
        containerColor = AnimusPalette.Bg,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = AnimusPalette.Bg,
                    titleContentColor = AnimusPalette.TextPrimary,
                ),
                title = {
                    Column {
                        Text("Animus", fontWeight = FontWeight.SemiBold, fontSize = 19.sp)
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Box(
                                modifier = Modifier
                                    .size(7.dp)
                                    .clip(CircleShape)
                                    .background(
                                        if (state.hostOnline) AnimusPalette.Accent
                                        else AnimusPalette.TextSecondary.copy(alpha = 0.5f)
                                    )
                            )
                            Spacer(Modifier.width(6.dp))
                            Text(
                                text = when {
                                    state.loading && !state.hostOnline -> "Connecting…"
                                    state.hostOnline -> "P2P · ${state.remoteDeviceId.ifBlank { state.activeHost?.label.orEmpty() }}"
                                    state.activeHost != null -> "Offline · ${state.activeHost?.label}"
                                    state.irohReady -> "Iroh ready · Tap node icon to pair"
                                    else -> "Starting Iroh node..."
                                },
                                fontSize = 12.sp,
                                color = AnimusPalette.TextSecondary,
                            )
                        }
                    }
                },
                actions = {
                    IconButton(onClick = { vm.refreshHostAndCharacters() }) {
                        Icon(Icons.Default.Refresh, contentDescription = "Refresh", tint = AnimusPalette.TextSecondary)
                    }
                    IconButton(onClick = { vm.setPairingSheet(true) }) {
                        Icon(Icons.Default.Hub, contentDescription = "Nodes & Pairing", tint = AnimusPalette.Accent)
                    }
                    if (state.hostOnline && state.canCreateCharacter) {
                        IconButton(onClick = { vm.setCreateCharDialog(true) }) {
                            Icon(Icons.Default.Add, contentDescription = "New Character", tint = AnimusPalette.TextPrimary)
                        }
                    }
                },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .padding(horizontal = 16.dp),
        ) {
            StatusBanners(state = state, vm = vm)
            state.activeHost?.let { FileCenter(it) }

            if (state.activeHost != null) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .padding(top = 12.dp, bottom = 4.dp),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    FilterChip(
                        selected = state.mainTab == 0,
                        onClick = { vm.setMainTab(0) },
                        label = { Text("角色") },
                    )
                    FilterChip(
                        selected = state.mainTab == 1,
                        onClick = { vm.setMainTab(1) },
                        label = { Text("群聊") },
                    )
                    Spacer(Modifier.weight(1f))
                    if (state.mainTab == 1 && state.hostOnline) {
                        TextButton(onClick = { vm.setShowCreateGroupDialog(true) }) {
                            Text("+ 新建群聊")
                        }
                    }
                }
            }

            if (state.activeHost == null) {
                Spacer(Modifier.height(16.dp))
                Surface(
                    shape = RoundedCornerShape(14.dp),
                    color = AnimusPalette.Surface,
                    border = BorderStroke(1.dp, AnimusPalette.Border),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Column(modifier = Modifier.padding(18.dp), verticalArrangement = Arrangement.spacedBy(12.dp)) {
                        Text("Pair with an Animus Node", fontSize = 16.sp, fontWeight = FontWeight.SemiBold, color = AnimusPalette.TextPrimary)
                        Text(
                            "This phone runs an embedded Iroh P2P node. Copy this phone's Endpoint ID into your Mac/VPS Animus peer allowlist, then add your host node's Endpoint ID here.",
                            fontSize = 13.sp,
                            color = AnimusPalette.TextSecondary,
                            lineHeight = 19.sp,
                        )
                        if (state.localEndpointId.isNotEmpty()) {
                            Surface(
                                shape = RoundedCornerShape(10.dp),
                                color = AnimusPalette.Bg,
                                border = BorderStroke(1.dp, AnimusPalette.Border),
                                modifier = Modifier.fillMaxWidth(),
                            ) {
                                Row(
                                    modifier = Modifier.padding(horizontal = 12.dp, vertical = 10.dp),
                                    verticalAlignment = Alignment.CenterVertically,
                                ) {
                                    Text(
                                        text = state.localEndpointId,
                                        fontFamily = FontFamily.Monospace,
                                        fontSize = 11.sp,
                                        color = AnimusPalette.Accent,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                        modifier = Modifier.weight(1f),
                                    )
                                    IconButton(
                                        onClick = { clipboard.setText(AnnotatedString(state.localEndpointId)) },
                                        modifier = Modifier.size(28.dp),
                                    ) {
                                        Icon(Icons.Default.ContentCopy, contentDescription = "Copy ID", tint = AnimusPalette.TextSecondary, modifier = Modifier.size(16.dp))
                                    }
                                }
                            }
                        }
                        Button(
                            onClick = { vm.setPairingSheet(true) },
                            colors = ButtonDefaults.buttonColors(containerColor = AnimusPalette.Accent, contentColor = AnimusPalette.Bg),
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text("Connect Host Node", fontWeight = FontWeight.Medium)
                        }
                    }
                }
            } else if (state.mainTab == 1) {
                GroupListContent(state, vm)
            } else if (state.loading && state.characters.isEmpty()) {
                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(color = AnimusPalette.Accent, strokeWidth = 2.dp)
                }
            } else if (state.characters.isEmpty()) {
                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
                        val message = when {
                            !state.irohReady -> "Waiting for the phone connection…"
                            !state.hostOnline -> "Couldn’t reach this host. Check the connection or choose another node."
                            state.characterListFailed -> "Connected, but the character list couldn’t be loaded."
                            else -> "No characters visible on this host. On desktop, check hosting, sync and this phone’s chat permissions."
                        }
                        Text(message, color = AnimusPalette.TextSecondary, fontSize = 14.sp)
                        OutlinedButton(onClick = { vm.refreshHostAndCharacters() }) {
                            Text("Refresh", color = AnimusPalette.Accent)
                        }
                        TextButton(onClick = { vm.setPairingSheet(true) }) { Text("Choose host") }
                        if (state.hostOnline && state.canCreateCharacter && !state.characterListFailed) {
                            TextButton(onClick = { vm.setCreateCharDialog(true) }) { Text("Create character") }
                        }
                    }
                }
            } else {
                LazyColumn(
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                    contentPadding = PaddingValues(top = 8.dp, bottom = 24.dp),
                    modifier = Modifier.fillMaxSize(),
                ) {
                    items(state.characters, key = { it.characterId }) { ch ->
                        val unread = proactive.count { it.unread && it.uuid == ch.characterUuid }
                        CharacterCard(ch, unread) { vm.openCharacter(ch.characterId) }
                    }
                }
            }
        }
    }
}

@Composable
private fun CharacterCard(character: CharacterItem, unread: Int, onClick: () -> Unit) {
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = AnimusPalette.Surface,
        border = BorderStroke(1.dp, AnimusPalette.Border),
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
    ) {
        Row(
            modifier = Modifier.padding(14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(AnimusPalette.AccentMuted),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = character.displayName.take(1).uppercase(),
                    color = AnimusPalette.Accent,
                    fontWeight = FontWeight.Bold,
                    fontSize = 18.sp,
                )
            }
            if (unread > 0) Badge { Text(unread.toString()) }
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = character.displayName,
                        fontWeight = FontWeight.SemiBold,
                        fontSize = 16.sp,
                        color = AnimusPalette.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = character.model,
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        color = AnimusPalette.TextSecondary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                }
                Spacer(Modifier.height(3.dp))
                Text(
                    text = character.soulPreview.ifBlank { character.baseInstructions }.replace("\n", " "),
                    fontSize = 13.sp,
                    color = AnimusPalette.TextSecondary,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun ChatScreen(characterId: String, state: AnimusUiState, vm: AnimusViewModel, proactive: List<ProactiveMessage>) {
    val character = state.characterById(characterId)
    var input by remember { mutableStateOf("") }
    val listState = rememberLazyListState()

    val incoming = proactive.filter { it.uuid == character?.characterUuid }
    val approvals = state.phoneApprovals.filter { approval ->
        approval.status == "pending" &&
            (approval.characterUuid == character?.characterUuid || approval.characterId == characterId)
    }
    state.activeHost?.let { MarkVisibleRead(it, listState, incoming) }
    // Keep fetched messages separate from the history cursor and offline cache.
    val displayed = remember(state.messages, incoming) {
        val items = state.messages.toMutableList()
        val seen = items.mapTo(mutableSetOf()) { it.id }
        for ((_, msg) in incoming.asReversed()) {
            if (!seen.add(msg.id)) continue
            val index = items.indexOfFirst { it.occurredAt > msg.occurredAt }
            items.add(if (index == -1) items.size else index, msg)
        }
        items
    }
    val lastMsg = displayed.lastOrNull()
    LaunchedEffect(characterId, lastMsg?.id, lastMsg?.content?.length, approvals.size) {
        val total = displayed.size + approvals.size
        if (total > 0) {
            val leading = if (state.hasMoreMessages || state.loadingOlder) 1 else 0
            listState.animateScrollToItem(total - 1 + leading)
        }
    }

    LaunchedEffect(listState.firstVisibleItemIndex, state.hasMoreMessages, state.loadingOlder) {
        if (state.hasMoreMessages && !state.loadingOlder && state.messages.isNotEmpty() && listState.firstVisibleItemIndex == 0) {
            vm.loadOlderMessages(characterId)
        }
    }

    Scaffold(
        containerColor = AnimusPalette.Bg,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = AnimusPalette.Surface,
                    titleContentColor = AnimusPalette.TextPrimary,
                ),
                navigationIcon = {
                    IconButton(onClick = { vm.navigateBack() }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = AnimusPalette.TextPrimary)
                    }
                },
                title = {
                    Column {
                        Text(
                            text = character?.displayName ?: characterId,
                            fontSize = 17.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = if (state.isStreaming) "thinking..." else (character?.model ?: ""),
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = if (state.isStreaming) AnimusPalette.Accent else AnimusPalette.TextSecondary,
                        )
                    }
                },
                actions = {
                    if (state.hostOnline) IconButton(onClick = { vm.openCharacterSettings(characterId) }) {
                        Icon(Icons.Default.Settings, contentDescription = "Settings & Memory", tint = AnimusPalette.TextPrimary)
                    }
                },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .imePadding()
                .navigationBarsPadding(),
        ) {
            StatusBanners(state = state, vm = vm, modifier = Modifier.padding(horizontal = 12.dp, vertical = 4.dp))

            LazyColumn(
                state = listState,
                modifier = Modifier
                    .weight(1f)
                    .fillMaxWidth(),
                contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
                verticalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                if (state.hasMoreMessages || state.loadingOlder) {
                    item(key = "__load_older__") {
                        Box(
                            modifier = Modifier
                                .fillMaxWidth()
                                .padding(vertical = 4.dp),
                            contentAlignment = Alignment.Center,
                        ) {
                            if (state.loadingOlder) {
                                CircularProgressIndicator(
                                    modifier = Modifier.size(18.dp),
                                    strokeWidth = 2.dp,
                                    color = AnimusPalette.Accent,
                                )
                            } else {
                                TextButton(onClick = { vm.loadOlderMessages(characterId) }) {
                                    Text(
                                        text = "Load earlier messages",
                                        fontSize = 12.sp,
                                        color = AnimusPalette.TextSecondary,
                                    )
                                }
                            }
                        }
                    }
                }
                items(displayed, key = { it.id }) { msg ->
                    ChatBubble(msg)
                }
                items(approvals, key = { "approval-${it.requestId}" }) { approval ->
                    PhoneApprovalCard(approval, state.error, vm)
                }
            }

            if (character?.canSendMessage() != true) {
                Text("Read only · Direct chat is unavailable", color = AnimusPalette.TextSecondary,
                    modifier = Modifier.padding(16.dp))
                return@Column
            }
            if (state.pendingRetry) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                    TextButton(onClick = { vm.resumeChat() }) { Text("Retry sync") }
                    TextButton(onClick = { vm.forgetPending() }) { Text("Stop retrying") }
                }
            }
            HorizontalDivider(color = AnimusPalette.Border, thickness = 1.dp)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(AnimusPalette.Surface)
                    .padding(horizontal = 12.dp, vertical = 8.dp),
                verticalAlignment = Alignment.Bottom,
            ) {
                OutlinedTextField(
                    value = input,
                    onValueChange = { input = it },
                    placeholder = { Text("Message...", color = AnimusPalette.TextSecondary, fontSize = 14.sp) },
                    maxLines = 5,
                    modifier = Modifier.weight(1f),
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = AnimusPalette.Accent,
                        unfocusedBorderColor = AnimusPalette.Border,
                        focusedContainerColor = AnimusPalette.Bg,
                        unfocusedContainerColor = AnimusPalette.Bg,
                        focusedTextColor = AnimusPalette.TextPrimary,
                        unfocusedTextColor = AnimusPalette.TextPrimary,
                    ),
                )
                Spacer(Modifier.width(8.dp))
                IconButton(
                    onClick = {
                        val toSend = input.trim()
                        if (toSend.isNotEmpty() && vm.sendMessage(characterId, toSend)) {
                            input = ""
                        }
                    },
                    enabled = !state.isStreaming && !state.pendingRetry && input.isNotBlank(),
                    modifier = Modifier
                        .size(46.dp)
                        .clip(CircleShape)
                        .background(
                            if (!state.isStreaming && !state.pendingRetry && input.isNotBlank()) AnimusPalette.Accent
                            else AnimusPalette.SurfaceElevated
                        ),
                ) {
                    Icon(
                        Icons.AutoMirrored.Filled.Send,
                        contentDescription = "Send",
                        tint = if (!state.isStreaming && !state.pendingRetry && input.isNotBlank()) AnimusPalette.Bg else AnimusPalette.TextSecondary,
                    )
                }
            }
        }
    }
}

@Composable
private fun ChatBubble(message: ChatMessage) {
    val isUser = message.role == "user"
    var showReasoning by remember(message.id) { mutableStateOf(false) }

    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = if (isUser) Alignment.End else Alignment.Start,
    ) {
        if (!isUser && message.reasoning.isNotBlank()) {
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.SurfaceElevated.copy(alpha = 0.7f),
                border = BorderStroke(1.dp, AnimusPalette.Border),
                modifier = Modifier
                    .widthIn(max = 310.dp)
                    .padding(bottom = 4.dp)
                    .clickable { showReasoning = !showReasoning },
            ) {
                Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp)) {
                    Text(
                        text = if (showReasoning) "Hide reasoning" else "Reasoning (${message.reasoning.length} chars)",
                        fontSize = 11.sp,
                        fontFamily = FontFamily.Monospace,
                        color = AnimusPalette.TextSecondary,
                    )
                    AnimatedVisibility(visible = showReasoning) {
                        Text(
                            text = message.reasoning,
                            fontSize = 12.sp,
                            color = AnimusPalette.TextSecondary,
                            modifier = Modifier.padding(top = 4.dp),
                        )
                    }
                }
            }
        }

        if (!isUser && message.toolLogs.isNotEmpty()) {
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.SurfaceElevated.copy(alpha = 0.7f),
                border = BorderStroke(1.dp, AnimusPalette.Border),
                modifier = Modifier
                    .widthIn(max = 310.dp)
                    .padding(bottom = 4.dp),
            ) {
                Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    message.toolLogs.forEach { log ->
                        Text(
                            text = "⚙ $log",
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = AnimusPalette.Accent,
                        )
                    }
                }
            }
        }

        Surface(
            shape = RoundedCornerShape(
                topStart = 14.dp,
                topEnd = 14.dp,
                bottomStart = if (isUser) 14.dp else 4.dp,
                bottomEnd = if (isUser) 4.dp else 14.dp,
            ),
            color = if (isUser) AnimusPalette.UserBubble else AnimusPalette.Surface,
            border = BorderStroke(1.dp, if (isUser) AnimusPalette.Accent.copy(alpha = 0.35f) else AnimusPalette.Border),
            modifier = Modifier.widthIn(max = 320.dp),
        ) {
            if (message.content.isEmpty() && message.isStreaming) {
                Text(
                    text = "...",
                    color = AnimusPalette.TextPrimary,
                    fontSize = 15.sp,
                    lineHeight = 21.sp,
                    modifier = Modifier.padding(horizontal = 13.dp, vertical = 10.dp),
                )
            } else {
                MarkdownText(
                    markdown = message.content,
                    textColor = AnimusPalette.TextPrimary,
                    modifier = Modifier.padding(horizontal = 13.dp, vertical = 10.dp),
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun CharacterSettingsScreen(characterId: String, state: AnimusUiState, vm: AnimusViewModel) {
    val character = state.characterById(characterId)
    var displayName by remember(character) { mutableStateOf(character?.displayName ?: characterId) }
    var model by remember(character) { mutableStateOf(character?.model ?: "") }
    var reasoningEffort by remember(character) { mutableStateOf(character?.reasoningEffort ?: "") }
    var baseInstructions by remember(character) { mutableStateOf(character?.baseInstructions ?: "") }
    var soulText by remember(state.memory.soul.content) { mutableStateOf(state.memory.soul.content) }
    var confirmDelete by remember { mutableStateOf(false) }

    Scaffold(
        containerColor = AnimusPalette.Bg,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = AnimusPalette.Surface,
                    titleContentColor = AnimusPalette.TextPrimary,
                ),
                navigationIcon = {
                    IconButton(onClick = { vm.navigateBack() }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = AnimusPalette.TextPrimary)
                    }
                },
                title = { Text("Character Settings", fontSize = 17.sp, fontWeight = FontWeight.SemiBold) },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            StatusBanners(state = state, vm = vm)

            OutlinedTextField(
                value = displayName,
                onValueChange = { displayName = it },
                label = { Text("Display Name") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = model,
                onValueChange = { model = it },
                label = { Text("Model") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
                Text("Reasoning Effort", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    listOf("" to "Default", "low" to "low", "medium" to "medium", "high" to "high", "xhigh" to "xhigh", "max" to "max").forEach { (value, label) ->
                        FilterChip(
                            selected = reasoningEffort == value,
                            onClick = { reasoningEffort = value },
                            label = { Text(label, fontSize = 12.sp) },
                        )
                    }
                }
            }
            OutlinedTextField(
                value = baseInstructions,
                onValueChange = { baseInstructions = it },
                label = { Text("Global Instructions (Identity)") },
                minLines = 4,
                maxLines = 10,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = soulText,
                onValueChange = { soulText = it },
                label = { Text("Soul (r${state.memory.soul.revision})") },
                minLines = 4,
                maxLines = 10,
                modifier = Modifier.fillMaxWidth(),
            )

            val canManage = character?.canManage == true
            if (!canManage) {
                Text(
                    "当前手机未开启管理员权限，记忆与角色设定为只读查看模式。",
                    fontSize = 11.sp,
                    color = AnimusPalette.TextSecondary,
                )
            }
            if (canManage) {
                Button(
                    onClick = {
                        vm.saveCharacterSettings(
                            characterId = characterId,
                            displayName = displayName,
                            model = model,
                            baseInstructions = baseInstructions,
                            reasoningEffort = reasoningEffort,
                            soulContent = soulText,
                        )
                    },
                    colors = ButtonDefaults.buttonColors(containerColor = AnimusPalette.Accent, contentColor = AnimusPalette.Bg),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text("Save Changes", fontWeight = FontWeight.SemiBold)
                }

                Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    OutlinedButton(
                        onClick = { vm.triggerCompact(characterId) },
                        modifier = Modifier.weight(1f),
                    ) {
                        Text("Compact", color = AnimusPalette.TextPrimary)
                    }
                    OutlinedButton(
                        onClick = { vm.triggerDream(characterId) },
                        modifier = Modifier.weight(1f),
                    ) {
                        Text("Dream", color = AnimusPalette.Accent)
                    }
                }
            }

            Surface(
                shape = RoundedCornerShape(12.dp),
                color = AnimusPalette.Surface,
                border = BorderStroke(1.dp, AnimusPalette.Border),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text("Memory Layers", fontSize = 13.sp, fontWeight = FontWeight.SemiBold, color = AnimusPalette.TextPrimary)
                    Text(
                        "Long-Term (r${state.memory.userLongTerm.revision}): ${state.memory.userLongTerm.content.ifBlank { "(empty)" }}",
                        fontSize = 12.sp,
                        color = AnimusPalette.TextSecondary,
                    )
                    Text(
                        "Recent (r${state.memory.userRecent.revision}): ${state.memory.userRecent.content.ifBlank { "(empty)" }}",
                        fontSize = 12.sp,
                        color = AnimusPalette.TextSecondary,
                    )
                }
            }

            if (canManage) {
                Spacer(Modifier.height(6.dp))
                OutlinedButton(
                    onClick = { confirmDelete = true },
                    border = BorderStroke(1.dp, AnimusPalette.Danger),
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Icon(Icons.Default.Delete, contentDescription = null, tint = AnimusPalette.Danger, modifier = Modifier.size(16.dp))
                    Spacer(Modifier.width(6.dp))
                    Text("Delete Character", color = AnimusPalette.Danger)
                }
            }
        }
    }

    if (confirmDelete) {
        AlertDialog(
            onDismissRequest = { confirmDelete = false },
            containerColor = AnimusPalette.Surface,
            title = { Text("Delete character?", color = AnimusPalette.TextPrimary) },
            text = { Text("Remove `$displayName` ($characterId) from this host node?", color = AnimusPalette.TextSecondary) },
            confirmButton = {
                TextButton(onClick = {
                    confirmDelete = false
                    vm.deleteCharacter(characterId)
                }) {
                    Text("Delete", color = AnimusPalette.Danger)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmDelete = false }) {
                    Text("Cancel", color = AnimusPalette.TextSecondary)
                }
            },
        )
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun PairingSheet(state: AnimusUiState, vm: AnimusViewModel) {
    val clipboard = LocalClipboardManager.current
    val active = state.activeHost
    var label by remember(active?.endpointId) { mutableStateOf(active?.label.orEmpty()) }
    var endpointInput by remember(active?.endpointId) { mutableStateOf(active?.endpointId.orEmpty()) }
    var directAddrInput by remember(active?.endpointId) { mutableStateOf(active?.directAddr.orEmpty()) }
    var relayInput by remember(active?.endpointId) { mutableStateOf(active?.relayUrl.orEmpty()) }

    ModalBottomSheet(
        onDismissRequest = { vm.setPairingSheet(false) },
        containerColor = AnimusPalette.Surface,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 18.dp)
                .padding(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("节点配置与离线缓存", fontSize = 17.sp, fontWeight = FontWeight.SemiBold, color = AnimusPalette.TextPrimary)

            Row(horizontalArrangement = Arrangement.spacedBy(8.dp), modifier = Modifier.fillMaxWidth()) {
                OutlinedButton(
                    onClick = { vm.retryPendingGroupMessages() },
                    modifier = Modifier.weight(1f),
                ) {
                    Text(
                        if (state.pendingGroupCount > 0) "重试待发 (${state.pendingGroupCount})" else "检查待发消息",
                        fontSize = 12.sp,
                    )
                }
                OutlinedButton(
                    onClick = { vm.clearLocalCache() },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("清除本地缓存", fontSize = 12.sp)
                }
            }

            state.activeHost?.let { NotificationSettings(it, state.characters) }
            ScanInvitation(state.localEndpointId) { id, addresses ->
                vm.addOrSelectHost(label, id, addresses)
            }

            Text("This phone's Endpoint ID (add to Mac/VPS peers):", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.Bg,
                border = BorderStroke(1.dp, AnimusPalette.Border),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Row(modifier = Modifier.padding(10.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(
                        text = state.localEndpointId.ifBlank { "Starting..." },
                        fontFamily = FontFamily.Monospace,
                        fontSize = 11.sp,
                        color = AnimusPalette.Accent,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.weight(1f),
                    )
                    IconButton(
                        onClick = { clipboard.setText(AnnotatedString(state.localEndpointId)) },
                        modifier = Modifier.size(28.dp),
                    ) {
                        Icon(Icons.Default.ContentCopy, contentDescription = "Copy", tint = AnimusPalette.TextSecondary, modifier = Modifier.size(16.dp))
                    }
                }
            }

            if (state.hosts.isNotEmpty()) {
                Text("Saved Host Nodes", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                state.hosts.forEach { host ->
                    val active = host.endpointId == state.activeHost?.endpointId
                    Surface(
                        shape = RoundedCornerShape(10.dp),
                        color = if (active) AnimusPalette.AccentMuted else AnimusPalette.Bg,
                        border = BorderStroke(1.dp, if (active) AnimusPalette.Accent else AnimusPalette.Border),
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable { vm.selectHost(host.endpointId) },
                    ) {
                        Row(modifier = Modifier.padding(10.dp), verticalAlignment = Alignment.CenterVertically) {
                            Column(modifier = Modifier.weight(1f)) {
                                Text(host.label, fontSize = 14.sp, fontWeight = FontWeight.Medium, color = AnimusPalette.TextPrimary)
                                Text(host.endpointId.take(24) + "...", fontFamily = FontFamily.Monospace, fontSize = 11.sp, color = AnimusPalette.TextSecondary)
                            }
                            IconButton(onClick = { vm.removeHost(host.endpointId) }) {
                                Icon(Icons.Default.Delete, contentDescription = "Remove", tint = AnimusPalette.TextSecondary, modifier = Modifier.size(18.dp))
                            }
                        }
                    }
                }
            }

            HorizontalDivider(color = AnimusPalette.Border)
            Text("Add Host Node", fontSize = 13.sp, fontWeight = FontWeight.Medium, color = AnimusPalette.TextPrimary)
            OutlinedTextField(
                value = label,
                onValueChange = { label = it },
                label = { Text("Label (e.g. Mac, VPS)") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = endpointInput,
                onValueChange = { endpointInput = it },
                label = { Text("Host Endpoint ID (or full JSON)") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = directAddrInput,
                onValueChange = { directAddrInput = it },
                label = { Text("Direct IP:Port (optional, e.g. 192.168.x.x:port)") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = relayInput,
                onValueChange = { relayInput = it },
                label = { Text("Custom Relay URL (optional)") },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            Button(
                onClick = { vm.addOrSelectHost(label, endpointInput, directAddrInput, relayInput) },
                colors = ButtonDefaults.buttonColors(containerColor = AnimusPalette.Accent, contentColor = AnimusPalette.Bg),
                modifier = Modifier.fillMaxWidth(),
            ) {
                Text("Pair & Connect", fontWeight = FontWeight.SemiBold)
            }
        }
    }
}

@Composable
private fun CreateCharacterDialog(
    onDismiss: () -> Unit,
    onCreate: (id: String, name: String, baseInstructions: String) -> Unit,
) {
    var id by remember { mutableStateOf("") }
    var name by remember { mutableStateOf("") }
    var instructions by remember { mutableStateOf("") }

    AlertDialog(
        onDismissRequest = onDismiss,
        containerColor = AnimusPalette.Surface,
        title = { Text("New Character", color = AnimusPalette.TextPrimary) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(
                    value = id,
                    onValueChange = { id = it },
                    label = { Text("ID (e.g. endra)") },
                    singleLine = true,
                )
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("Display Name") },
                    singleLine = true,
                )
                OutlinedTextField(
                    value = instructions,
                    onValueChange = { instructions = it },
                    label = { Text("Global Instructions") },
                    minLines = 3,
                )
            }
        },
        confirmButton = {
            TextButton(
                enabled = id.isNotBlank(),
                onClick = { onCreate(id, name, instructions) },
            ) {
                Text("Create", color = AnimusPalette.Accent)
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text("Cancel", color = AnimusPalette.TextSecondary)
            }
        },
    )
}

@Composable
private fun StatusBanners(state: AnimusUiState, vm: AnimusViewModel, modifier: Modifier = Modifier) {
    Column(modifier = modifier, verticalArrangement = Arrangement.spacedBy(6.dp)) {
        state.errorBanner?.let { err ->
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.Danger.copy(alpha = 0.16f),
                border = BorderStroke(1.dp, AnimusPalette.Danger.copy(alpha = 0.6f)),
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { vm.dismissError() },
            ) {
                Text(err, color = AnimusPalette.Danger, fontSize = 12.sp, modifier = Modifier.padding(10.dp))
            }
        }
        state.statusBanner?.let { msg ->
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.AccentMuted,
                border = BorderStroke(1.dp, AnimusPalette.Accent.copy(alpha = 0.6f)),
                modifier = Modifier
                    .fillMaxWidth()
                    .clickable { vm.dismissStatus() },
            ) {
                Text(msg, color = AnimusPalette.Accent, fontSize = 12.sp, modifier = Modifier.padding(10.dp))
            }
        }
    }
}

private fun participantShort(participant: String): String {
    if (participant.startsWith("user:u1:") && participant.length > 20) return "你"
    return participant.removePrefix("character:").removePrefix("user:")
}

private fun memberDisplay(participant: String, characters: List<CharacterItem>): String {
    if (participant.startsWith("user:")) return "你"
    if (participant.startsWith("character:")) {
        val id = participant.removePrefix("character:")
        return characters.firstOrNull { it.characterId == id || it.characterUuid == id }?.displayName ?: id
    }
    return participant
}

@Composable
private fun GroupListContent(state: AnimusUiState, vm: AnimusViewModel) {
    if (state.phoneChats.isEmpty()) {
        Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
            Column(horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(10.dp)) {
                Text("暂无群聊", color = AnimusPalette.TextSecondary, fontSize = 14.sp)
                OutlinedButton(onClick = { vm.refreshPhoneChats() }) {
                    Text("刷新", color = AnimusPalette.Accent)
                }
            }
        }
        return
    }
    LazyColumn(
        verticalArrangement = Arrangement.spacedBy(10.dp),
        contentPadding = PaddingValues(top = 8.dp, bottom = 24.dp),
        modifier = Modifier.fillMaxSize(),
    ) {
        items(state.phoneChats, key = { it.channelId }) { chat ->
            GroupCard(chat, state.characters) { vm.openGroup(chat.channelId) }
        }
    }
}

@Composable
private fun GroupCard(chat: PhoneChatSummary, characters: List<CharacterItem>, onClick: () -> Unit) {
    Surface(
        shape = RoundedCornerShape(14.dp),
        color = AnimusPalette.Surface,
        border = BorderStroke(1.dp, AnimusPalette.Border),
        modifier = Modifier
            .fillMaxWidth()
            .clickable(onClick = onClick),
    ) {
        Row(
            modifier = Modifier.padding(14.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Box(
                modifier = Modifier
                    .size(44.dp)
                    .clip(CircleShape)
                    .background(AnimusPalette.AccentMuted),
                contentAlignment = Alignment.Center,
            ) {
                Text(
                    text = chat.name.take(1).uppercase(),
                    color = AnimusPalette.Accent,
                    fontWeight = FontWeight.Bold,
                    fontSize = 18.sp,
                )
            }
            if (chat.unreadCount > 0) Badge { Text(chat.unreadCount.toString()) }
            Spacer(Modifier.width(12.dp))
            Column(modifier = Modifier.weight(1f)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    Text(
                        text = chat.name,
                        fontWeight = FontWeight.SemiBold,
                        fontSize = 16.sp,
                        color = AnimusPalette.TextPrimary,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    if (chat.policy != NotifyPolicy.NORMAL) {
                        Text(
                            text = when (chat.policy) {
                                NotifyPolicy.SPECIAL_CARE -> "★"
                                NotifyPolicy.DO_NOT_DISTURB -> "🔕"
                                NotifyPolicy.MUTED -> "🔇"
                                NotifyPolicy.NORMAL -> ""
                            },
                            fontSize = 11.sp,
                            color = AnimusPalette.TextSecondary,
                        )
                    }
                }
                Spacer(Modifier.height(3.dp))
                Text(
                    text = if (chat.lastMessageText.isNotBlank()) {
                        "${memberDisplay(chat.lastMessageSender, characters)}: ${chat.lastMessageText}"
                    } else {
                        "暂无消息"
                    },
                    fontSize = 13.sp,
                    color = AnimusPalette.TextSecondary,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun CreateGroupDialog(state: AnimusUiState, vm: AnimusViewModel) {
    var name by remember { mutableStateOf("") }
    var selected by remember { mutableStateOf(setOf<String>()) }
    var acknowledged by remember { mutableStateOf(false) }

    AlertDialog(
        onDismissRequest = { vm.setShowCreateGroupDialog(false) },
        title = { Text("新建群聊") },
        text = {
            Column(
                modifier = Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                OutlinedTextField(
                    value = name,
                    onValueChange = { name = it },
                    label = { Text("群聊名称") },
                    singleLine = true,
                    modifier = Modifier.fillMaxWidth(),
                )
                Text("选择本机角色", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    state.characters.forEach { ch ->
                        val id = ch.characterId.ifBlank { ch.characterUuid }
                        FilterChip(
                            selected = selected.contains(id),
                            onClick = {
                                selected = if (selected.contains(id)) selected - id else selected + id
                                acknowledged = false
                            },
                            label = { Text(ch.displayName) },
                        )
                    }
                }
                Surface(
                    shape = RoundedCornerShape(10.dp),
                    color = AnimusPalette.AccentMuted,
                    border = BorderStroke(1.dp, AnimusPalette.Accent),
                ) {
                    Column(modifier = Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(
                            "隐私开放提示：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？",
                            fontSize = 12.sp,
                            color = AnimusPalette.TextPrimary,
                            lineHeight = 18.sp,
                        )
                        FilterChip(
                            selected = acknowledged,
                            onClick = { acknowledged = !acknowledged },
                            label = { Text("我已经确认群聊是开放上下文环境") },
                        )
                    }
                }
            }
        },
        confirmButton = {
            TextButton(
                enabled = name.isNotBlank() && selected.isNotEmpty() && acknowledged,
                onClick = { vm.createGroup(name, selected.toList()) },
            ) {
                Text("创建群聊")
            }
        },
        dismissButton = {
            TextButton(onClick = { vm.setShowCreateGroupDialog(false) }) {
                Text("取消")
            }
        },
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun GroupChatScreen(channelId: String, state: AnimusUiState, vm: AnimusViewModel) {
    val detail = state.activeGroupChat?.takeIf { it.channelId == channelId }
    var input by remember { mutableStateOf("") }
    var showMentions by remember { mutableStateOf(false) }
    val listState = rememberLazyListState()

    LaunchedEffect(channelId) { vm.loadGroupChat(channelId, silent = true) }
    val timelineCount = detail?.timeline?.size ?: 0
    LaunchedEffect(timelineCount) {
        if (timelineCount > 0) listState.animateScrollToItem(timelineCount - 1)
    }

    Scaffold(
        containerColor = AnimusPalette.Bg,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = AnimusPalette.Surface,
                    titleContentColor = AnimusPalette.TextPrimary,
                ),
                navigationIcon = {
                    IconButton(onClick = { vm.navigateBack() }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = AnimusPalette.TextPrimary)
                    }
                },
                title = {
                    Column {
                        Text(
                            text = detail?.name ?: "群聊",
                            fontSize = 17.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            text = "${detail?.members?.size ?: 0} 人",
                            fontSize = 11.sp,
                            color = AnimusPalette.TextSecondary,
                        )
                    }
                },
                actions = {
                    IconButton(onClick = { vm.openGroupSettings(channelId) }) {
                        Icon(Icons.Default.Settings, contentDescription = "Group settings", tint = AnimusPalette.TextPrimary)
                    }
                },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .imePadding()
                .navigationBarsPadding(),
        ) {
            StatusBanners(state = state, vm = vm, modifier = Modifier.padding(horizontal = 12.dp, vertical = 4.dp))

            if (state.groupLoading && detail == null) {
                Box(modifier = Modifier.weight(1f).fillMaxWidth(), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(color = AnimusPalette.Accent, strokeWidth = 2.dp)
                }
            } else {
                LazyColumn(
                    state = listState,
                    modifier = Modifier
                        .weight(1f)
                        .fillMaxWidth(),
                    contentPadding = PaddingValues(horizontal = 14.dp, vertical = 12.dp),
                    verticalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    items(detail?.timeline.orEmpty(), key = { it.eventId }) { item ->
                        GroupTimelineRow(item, state.characters)
                    }
                }
            }

            if (showMentions && detail != null) {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState())
                        .padding(horizontal = 12.dp, vertical = 4.dp),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    FilterChip(
                        selected = false,
                        onClick = {
                            input = "${input.trimEnd()} @所有人 "
                            showMentions = false
                        },
                        label = { Text("所有人") },
                    )
                    detail.members.filter { !it.startsWith("user:") }.forEach { member ->
                        val token = participantShort(member)
                        FilterChip(
                            selected = false,
                            onClick = {
                                input = "${input.trimEnd()} @$token "
                                showMentions = false
                            },
                            label = { Text(memberDisplay(member, state.characters)) },
                        )
                    }
                }
            }

            HorizontalDivider(color = AnimusPalette.Border, thickness = 1.dp)
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .background(AnimusPalette.Surface)
                    .padding(horizontal = 8.dp, vertical = 8.dp),
                verticalAlignment = Alignment.Bottom,
            ) {
                IconButton(
                    onClick = { showMentions = !showMentions },
                    modifier = Modifier.size(42.dp),
                ) {
                    Text("@", color = AnimusPalette.Accent, fontWeight = FontWeight.Bold, fontSize = 18.sp)
                }
                OutlinedTextField(
                    value = input,
                    onValueChange = { input = it },
                    placeholder = { Text("发消息…", color = AnimusPalette.TextSecondary, fontSize = 14.sp) },
                    maxLines = 5,
                    modifier = Modifier.weight(1f),
                    shape = RoundedCornerShape(14.dp),
                    colors = OutlinedTextFieldDefaults.colors(
                        focusedBorderColor = AnimusPalette.Accent,
                        unfocusedBorderColor = AnimusPalette.Border,
                        focusedContainerColor = AnimusPalette.Bg,
                        unfocusedContainerColor = AnimusPalette.Bg,
                        focusedTextColor = AnimusPalette.TextPrimary,
                        unfocusedTextColor = AnimusPalette.TextPrimary,
                    ),
                )
                Spacer(Modifier.width(6.dp))
                IconButton(
                    onClick = {
                        if (vm.sendGroupMessage(channelId, input)) input = ""
                    },
                    enabled = input.isNotBlank(),
                    modifier = Modifier
                        .size(46.dp)
                        .clip(CircleShape)
                        .background(
                            if (input.isNotBlank()) AnimusPalette.Accent else AnimusPalette.SurfaceElevated
                        ),
                ) {
                    Icon(
                        Icons.AutoMirrored.Filled.Send,
                        contentDescription = "Send",
                        tint = if (input.isNotBlank()) AnimusPalette.Bg else AnimusPalette.TextSecondary,
                    )
                }
            }
        }
    }
}

@Composable
private fun GroupTimelineRow(item: PhoneTimelineItem, characters: List<CharacterItem>) {
    if (item.type == "system") {
        Text(
            text = item.text,
            fontSize = 11.sp,
            color = AnimusPalette.TextSecondary,
            modifier = Modifier.fillMaxWidth().padding(vertical = 2.dp),
            textAlign = androidx.compose.ui.text.style.TextAlign.Center,
        )
        return
    }
    val own = item.sender.startsWith("user:")
    Column(
        modifier = Modifier.fillMaxWidth(),
        horizontalAlignment = if (own) Alignment.End else Alignment.Start,
    ) {
        Text(
            text = memberDisplay(item.sender, characters),
            fontSize = 10.sp,
            color = AnimusPalette.TextSecondary,
        )
        Spacer(Modifier.height(2.dp))
        if (!isUser && message.toolLogs.isNotEmpty()) {
            Surface(
                shape = RoundedCornerShape(10.dp),
                color = AnimusPalette.SurfaceElevated.copy(alpha = 0.7f),
                border = BorderStroke(1.dp, AnimusPalette.Border),
                modifier = Modifier
                    .widthIn(max = 310.dp)
                    .padding(bottom = 4.dp),
            ) {
                Column(modifier = Modifier.padding(horizontal = 10.dp, vertical = 6.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    message.toolLogs.forEach { log ->
                        Text(
                            text = "⚙ $log",
                            fontSize = 11.sp,
                            fontFamily = FontFamily.Monospace,
                            color = AnimusPalette.Accent,
                        )
                    }
                }
            }
        }

        Surface(
            shape = RoundedCornerShape(14.dp),
            color = if (own) AnimusPalette.UserBubble else AnimusPalette.Surface,
            border = BorderStroke(1.dp, if (own) AnimusPalette.Accent.copy(alpha = 0.35f) else AnimusPalette.Border),
            modifier = Modifier.widthIn(max = 320.dp),
        ) {
            MarkdownText(
                markdown = item.text,
                textColor = AnimusPalette.TextPrimary,
                modifier = Modifier.padding(horizontal = 13.dp, vertical = 10.dp),
            )
        }
    }
}

@Composable
private fun PhoneApprovalCard(approval: PhoneApprovalItem, errorMessage: String?, vm: AnimusViewModel) {
    var clicked by remember(approval.requestId) { mutableStateOf(false) }
    LaunchedEffect(errorMessage) {
        if (errorMessage != null && approval.status == "pending") {
            clicked = false
        }
    }
    Surface(
        shape = RoundedCornerShape(12.dp),
        color = AnimusPalette.AccentMuted,
        border = BorderStroke(2.dp, AnimusPalette.Accent),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(modifier = Modifier.padding(12.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
            Text(
                "隐私开放提示：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？",
                fontSize = 12.sp,
                color = AnimusPalette.TextPrimary,
                lineHeight = 18.sp,
            )
            Text(
                if (approval.action == "create_group") {
                    "请求创建群聊「${approval.groupName}」"
                } else {
                    "请求向群聊「${approval.groupName}」添加成员"
                },
                fontWeight = FontWeight.SemiBold,
                fontSize = 14.sp,
                color = AnimusPalette.TextPrimary,
            )
            Text(
                "拟添加成员：${approval.targetMembers.joinToString("、") { participantShort(it) }}",
                fontSize = 12.sp,
                color = AnimusPalette.TextSecondary,
            )
            if (!approval.reason.isNullOrBlank()) {
                Text("申请理由：${approval.reason}", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
            }
            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                Button(
                    enabled = !clicked,
                    onClick = {
                        clicked = true
                        vm.resolvePhoneApproval(approval.requestId, true)
                    },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = AnimusPalette.Accent,
                        contentColor = AnimusPalette.Bg,
                    ),
                ) { Text("确认添加") }
                OutlinedButton(
                    enabled = !clicked,
                    onClick = {
                        clicked = true
                        vm.resolvePhoneApproval(approval.requestId, false)
                    },
                ) { Text("拒绝") }
            }
        }
    }
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
private fun GroupSettingsScreen(channelId: String, state: AnimusUiState, vm: AnimusViewModel) {
    val detail = state.activeGroupChat?.takeIf { it.channelId == channelId }
    var newName by remember(detail?.channelId, detail?.name) { mutableStateOf(detail?.name.orEmpty()) }
    var addSelected by remember(detail?.channelId) { mutableStateOf(setOf<String>()) }
    var addAcknowledged by remember(detail?.channelId) { mutableStateOf(false) }
    var transferTarget by remember(detail?.channelId) { mutableStateOf("") }

    LaunchedEffect(channelId) {
        if (state.activeGroupChat?.channelId != channelId) vm.loadGroupChat(channelId, silent = true)
    }

    Scaffold(
        containerColor = AnimusPalette.Bg,
        topBar = {
            TopAppBar(
                colors = TopAppBarDefaults.topAppBarColors(
                    containerColor = AnimusPalette.Surface,
                    titleContentColor = AnimusPalette.TextPrimary,
                ),
                navigationIcon = {
                    IconButton(onClick = { vm.navigateBack() }) {
                        Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back", tint = AnimusPalette.TextPrimary)
                    }
                },
                title = { Text("群设置", fontSize = 17.sp, fontWeight = FontWeight.SemiBold) },
            )
        },
    ) { innerPadding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(innerPadding)
                .verticalScroll(rememberScrollState())
                .padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            StatusBanners(state = state, vm = vm)
            if (detail == null) {
                Text("正在加载群聊…", color = AnimusPalette.TextSecondary)
                return@Column
            }
            val human = detail.members.firstOrNull { it.startsWith("user:") }

            Text("推送策略", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
            Row(
                modifier = Modifier.horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp),
            ) {
                NotifyPolicy.values().forEach { policy ->
                    FilterChip(
                        selected = detail.policy == policy,
                        onClick = { vm.setGroupPolicy(channelId, policy) },
                        label = { Text(policy.label) },
                    )
                }
            }

            Text("成员（${detail.members.size}）", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
            detail.members.forEach { member ->
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                        Text(memberDisplay(member, state.characters), color = AnimusPalette.TextPrimary, fontSize = 14.sp)
                        if (member == detail.admin) {
                            Text("管理员", fontSize = 10.sp, color = AnimusPalette.Accent)
                        }
                        if (member == human) {
                            Text("你", fontSize = 10.sp, color = AnimusPalette.TextSecondary)
                        }
                    }
                    if (detail.isAdmin && !detail.dissolved && member != human) {
                        TextButton(onClick = { vm.removeGroupMember(channelId, member) }) {
                            Text("移出")
                        }
                    }
                }
            }

            if (!detail.isAdmin && !detail.dissolved) {
                OutlinedButton(
                    onClick = { vm.leaveGroup(channelId) },
                    modifier = Modifier.fillMaxWidth(),
                ) { Text("退出群聊") }
            }

            if (detail.isAdmin && !detail.dissolved) {
                Text("修改群名", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    OutlinedTextField(
                        value = newName,
                        onValueChange = { newName = it },
                        singleLine = true,
                        modifier = Modifier.weight(1f),
                    )
                    Button(
                        onClick = { vm.renameGroup(channelId, newName) },
                        colors = ButtonDefaults.buttonColors(
                            containerColor = AnimusPalette.Accent,
                            contentColor = AnimusPalette.Bg,
                        ),
                    ) { Text("保存") }
                }

                Text("添加本机角色", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                val addable = state.characters.filter { ch ->
                    val id = ch.characterId.ifBlank { ch.characterUuid }
                    !detail.members.contains("character:$id")
                }
                if (addable.isEmpty()) {
                    Text("没有可添加的本机角色", color = AnimusPalette.TextSecondary, fontSize = 13.sp)
                } else {
                    Row(
                        modifier = Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(6.dp),
                    ) {
                        addable.forEach { ch ->
                            val id = ch.characterId.ifBlank { ch.characterUuid }
                            FilterChip(
                                selected = addSelected.contains(id),
                                onClick = {
                                    addSelected = if (addSelected.contains(id)) addSelected - id else addSelected + id
                                    addAcknowledged = false
                                },
                                label = { Text(ch.displayName) },
                            )
                        }
                    }
                    if (addSelected.isNotEmpty()) {
                        Surface(
                            shape = RoundedCornerShape(10.dp),
                            color = AnimusPalette.AccentMuted,
                            border = BorderStroke(1.dp, AnimusPalette.Accent),
                        ) {
                            Column(modifier = Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
                                Text(
                                    "隐私开放提示：群聊属于开放上下文环境，角色会带着日常记忆与上下文参与对话，群内成员均可看到公开发言。确认将所选成员加入群聊？",
                                    fontSize = 12.sp,
                                    color = AnimusPalette.TextPrimary,
                                    lineHeight = 18.sp,
                                )
                                FilterChip(
                                    selected = addAcknowledged,
                                    onClick = { addAcknowledged = !addAcknowledged },
                                    label = { Text("我已经确认将所选成员加入该开放群聊") },
                                )
                            }
                        }
                    }
                    Button(
                        enabled = addSelected.isNotEmpty() && addAcknowledged,
                        onClick = {
                            addSelected.forEach { id -> vm.addGroupMember(channelId, id) }
                            addSelected = emptySet()
                            addAcknowledged = false
                        },
                        colors = ButtonDefaults.buttonColors(
                            containerColor = AnimusPalette.Accent,
                            contentColor = AnimusPalette.Bg,
                        ),
                    ) { Text("添加成员") }
                }

                Text("管理员", fontSize = 12.sp, color = AnimusPalette.TextSecondary)
                Row(
                    modifier = Modifier.horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(6.dp),
                ) {
                    detail.members.filter { it != human }.forEach { member ->
                        FilterChip(
                            selected = transferTarget == member,
                            onClick = { transferTarget = member },
                            label = { Text(memberDisplay(member, state.characters)) },
                        )
                    }
                }
                Button(
                    enabled = transferTarget.isNotBlank(),
                    onClick = { vm.transferGroupAdmin(channelId, transferTarget) },
                    colors = ButtonDefaults.buttonColors(
                        containerColor = AnimusPalette.Accent,
                        contentColor = AnimusPalette.Bg,
                    ),
                ) { Text("转让管理员") }

                OutlinedButton(
                    onClick = { vm.dissolveGroup(channelId) },
                    modifier = Modifier.fillMaxWidth(),
                ) { Text("解散群聊") }
            }

            if (detail.dissolved) {
                Text("群聊已解散", color = AnimusPalette.TextSecondary, fontSize = 13.sp)
            }
        }
    }
}
