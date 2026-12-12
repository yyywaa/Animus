package dev.animus.android.ui

import android.Manifest
import android.content.Intent
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Inbox
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import dev.animus.android.InboxService
import dev.animus.android.IrohBridge
import dev.animus.android.PairedHost
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONObject
import java.text.DateFormat
import java.util.Date

@Composable
internal fun InboxButton(host: PairedHost) = key(host.endpointId) {
    var open by remember { mutableStateOf(false) }
    IconButton(onClick = { open = true }) {
        Icon(Icons.Default.Inbox, contentDescription = "Inbox", tint = AnimusPalette.Accent)
    }
    if (open) InboxDialog(host) { open = false }
}

@Composable
private fun InboxDialog(host: PairedHost, dismiss: () -> Unit) {
    val context = LocalContext.current
    val id = host.endpointId
    val prefs = remember { InboxService.settings(context) }
    val scope = rememberCoroutineScope()
    val active by InboxService.listening.collectAsState()
    var quiet by remember { mutableStateOf(prefs.getBoolean("quiet:$id", false)) }
    var priority by remember { mutableStateOf(prefs.getStringSet("priority:$id", emptySet()).orEmpty().toSet()) }
    var rows by remember { mutableStateOf(emptyList<JSONObject>()) }
    var error by remember { mutableStateOf("") }
    var revision by remember { mutableIntStateOf(0) }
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
    LaunchedEffect(revision) {
        while (true) {
            val result = IrohBridge.clientCall(id, "list_inbox", directAddr = host.directAddr)
            val arr = result.getOrNull()?.optJSONArray("messages")
            if (arr == null) {
                error = result.exceptionOrNull()?.message ?: "Inbox permission required"
                ready = false
                rows = emptyList()
                break
            }
            rows = List(arr.length()) { arr.getJSONObject(it) }
            ready = true
            delay(5000)
        }
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Inbox · " + host.label) },
        confirmButton = { TextButton(onClick = dismiss) { Text("Close") } },
        dismissButton = { TextButton(onClick = { error = ""; revision++ }) { Text("Refresh") } },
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
                if (rows.isEmpty() && ready) item { Text("No proactive messages") }
                items(rows, key = { it.getString("id") }) { row ->
                    val character = row.getString("character")
                    val message = row.getString("id")
                    Column {
                        HorizontalDivider()
                        TextButton(onClick = {
                            priority = if (character in priority) priority - character else priority + character
                            prefs.edit().putStringSet("priority:$id", priority).apply()
                        }) { Text((if (character in priority) "★ " else "☆ ") + character) }
                        Text(DateFormat.getDateTimeInstance().format(Date(row.getLong("time"))),
                            style = MaterialTheme.typography.labelSmall)
                        Text(row.getString("text"))
                        if (!row.getBoolean("read")) TextButton(onClick = {
                            scope.launch {
                                val result = IrohBridge.clientCall(id, "read_inbox",
                                    JSONObject().put("id", message), host.directAddr)
                                error = result.exceptionOrNull()?.message.orEmpty()
                                revision++
                            }
                        }) { Text("Mark read") }
                    }
                }
            }
        }
    )
}
