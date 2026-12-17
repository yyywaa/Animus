package dev.animus.android.ui

import android.Manifest
import android.content.Intent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import dev.animus.android.InboxService
import dev.animus.android.IrohBridge
import dev.animus.android.PairedHost
import org.json.JSONObject
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.foundation.lazy.LazyListState
import dev.animus.android.AnimusUiState
import dev.animus.android.CharacterItem
import dev.animus.android.ChatMessage

internal data class ProactiveMessage(val uuid: String, val message: ChatMessage, val unread: Boolean)

@Composable
internal fun rememberProactiveMessages(state: AnimusUiState): List<ProactiveMessage> {
    val host = state.activeHost ?: return emptyList()
    val focused = LocalWindowInfo.current.isWindowFocused
    val changes by InboxService.changes.collectAsState()
    var messages by remember(host.endpointId) { mutableStateOf(emptyList<ProactiveMessage>()) }
    LaunchedEffect(host, state.route, state.hostOnline, focused, changes) {
        if (!focused || !state.hostOnline) return@LaunchedEffect
        val rows = IrohBridge.clientCall(host.endpointId, "list_inbox", directAddr = host.directAddr)
            .getOrNull()?.optJSONArray("messages")
        messages = List(rows?.length() ?: 0) { i ->
            val row = rows!!.getJSONObject(i)
            ProactiveMessage(row.getString("character_uuid"),
                ChatMessage(row.getString("id"), "assistant", row.getString("text"), occurredAt = row.getLong("time")),
                !row.getBoolean("read"))
        }
    }
    return messages
}

@Composable
internal fun MarkVisibleRead(host: PairedHost, list: LazyListState, messages: List<ProactiveMessage>) {
    val focused = LocalWindowInfo.current.isWindowFocused
    LaunchedEffect(host, list, messages, focused) {
        if (!focused) return@LaunchedEffect
        val unread = messages.filter { it.unread }.map { it.message.id }.toMutableSet()
        if (unread.isEmpty()) return@LaunchedEffect
        snapshotFlow { list.layoutInfo.visibleItemsInfo.map { it.key } }.collect { visible ->
            for (id in visible.filterIsInstance<String>()) {
                if (id !in unread) continue
                val result = IrohBridge.clientCall(host.endpointId, "read_inbox",
                    JSONObject().put("id", id), host.directAddr)
                if (result.getOrNull()?.optBoolean("ok") == true) unread.remove(id)
            }
        }
    }
}

@Composable
internal fun NotificationSettings(host: PairedHost, characters: List<CharacterItem>) = key(host.endpointId) {
    var open by remember { mutableStateOf(false) }
    TextButton(onClick = { open = true }) { Text("Notifications · " + host.label) }
    if (open) NotificationDialog(host, characters) { open = false }
}

@Composable
private fun NotificationDialog(host: PairedHost, characters: List<CharacterItem>, dismiss: () -> Unit) {
    val context = LocalContext.current
    val id = host.endpointId
    val prefs = remember { InboxService.settings(context) }
    val active by InboxService.listening.collectAsState()
    var quiet by remember { mutableStateOf(prefs.getBoolean("quiet:$id", false)) }
    var priority by remember { mutableStateOf(prefs.getStringSet("priority:$id", emptySet()).orEmpty().toSet()) }
    var error by remember { mutableStateOf("") }
    var ready by remember { mutableStateOf(false) }

    fun start() {
        runCatching {
            ContextCompat.startForegroundService(context,
                Intent(context, InboxService::class.java).putExtra("host", id))
        }.onFailure { error = it.message.orEmpty() }
    }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        if (it) start() else error = "Allow notifications to start live alerts."
    }
    LaunchedEffect(id) {
        val result = IrohBridge.clientCall(id, "list_inbox", directAddr = host.directAddr)
        ready = result.getOrNull()?.has("messages") == true
        if (!ready) error = result.exceptionOrNull()?.message ?: "Notifications unavailable"
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Notifications · " + host.label) },
        confirmButton = { TextButton(onClick = dismiss) { Text("Close") } },
        text = {
            LazyColumn(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                item {
                    Row {
                        Switch(checked = active == id, enabled = ready || active == id, onCheckedChange = {
                            if (!it) context.stopService(Intent(context, InboxService::class.java))
                            else if (InboxService.allowed(context)) start()
                            else permission.launch(Manifest.permission.POST_NOTIFICATIONS)
                        })
                        Text("Live alerts", Modifier.padding(12.dp))
                    }
                    Row {
                        Switch(checked = quiet, onCheckedChange = {
                            quiet = it
                            prefs.edit().putBoolean("quiet:$id", it).apply()
                        })
                        Text("Quiet 22:00–08:00 except ★", Modifier.padding(12.dp))
                    }
                }
                if (error.isNotEmpty()) item { Text(error, color = MaterialTheme.colorScheme.error) }
                if (quiet) items(characters, key = { it.characterUuid }) { ch ->
                    val character = ch.characterId
                    TextButton(onClick = {
                        priority = if (character in priority) priority - character else priority + character
                        prefs.edit().putStringSet("priority:$id", priority).apply()
                    }) { Text((if (character in priority) "★ " else "☆ ") + ch.displayName) }
                }
            }
        }
    )
}
