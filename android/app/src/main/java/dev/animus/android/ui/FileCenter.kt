package dev.animus.android.ui

import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import dev.animus.android.OfferedFile
import dev.animus.android.PairedHost
import dev.animus.android.PeerTransfers
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.launch

@Composable
internal fun FileCenter(host: PairedHost) = key(host.endpointId) {
    var open by remember { mutableStateOf(false) }
    IconButton(onClick = { open = true }) { Icon(Icons.Default.FolderOpen, "文件中心") }
    if (open) FilesDialog(host) { open = false }
}

@Composable
private fun FilesDialog(host: PairedHost, dismiss: () -> Unit) {
    val context = LocalContext.current.applicationContext
    val transfer = remember(host) { PeerTransfers(context, host) }
    val scope = rememberCoroutineScope()
    var rows by remember { mutableStateOf(emptyList<OfferedFile>()) }
    var selected by remember { mutableStateOf<OfferedFile?>(null) }
    var message by remember { mutableStateOf("") }
    var busy by remember { mutableStateOf(false) }
    var version by remember { mutableIntStateOf(0) }
    fun progress(sent: Long, size: Long) {
        scope.launch { message = ((100 * sent) / size.coerceAtLeast(1)).toString() + "%" }
    }
    fun run(action: suspend () -> Unit) {
        if (busy) return
        busy = true
        message = "Preparing…"
        scope.launch {
            try {
                action()
                message = "Transfer complete"
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (e: Exception) {
                message = e.message ?: "Transfer interrupted. Select the file to resume."
            } finally {
                busy = false
            }
        }
    }
    val upload = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) run { transfer.send(uri, ::progress) }
    }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        val item = selected
        selected = null
        if (uri != null && item != null) run { transfer.save(item, uri, ::progress) }
    }
    LaunchedEffect(version) {
        runCatching { transfer.list() }.onSuccess { rows = it }
            .onFailure { if (!busy) message = it.message.orEmpty() }
    }
    AlertDialog(
        onDismissRequest = dismiss,
        title = { Text("Files · " + host.label) },
        confirmButton = { TextButton(onClick = dismiss) { Text(if (busy) "Stop" else "Close") } },
        dismissButton = { TextButton(enabled = !busy, onClick = { message = ""; version++ }) { Text("Refresh") } },
        text = {
            LazyColumn(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                item {
                    Column {
                        Button(enabled = !busy, onClick = { upload.launch(arrayOf("*/*")) }) {
                            Text("Send file to host")
                        }
                        Text("128 MiB maximum · Select the same file to resume", style = MaterialTheme.typography.bodySmall)
                        if (message.isNotEmpty()) Text(message)
                    }
                }
                item { Text("Available for this phone", style = MaterialTheme.typography.titleSmall) }
                items(rows, key = { it.id }) { row ->
                    Column {
                        Text(row.name)
                        Text(row.size.toString() + " B", style = MaterialTheme.typography.bodySmall)
                        TextButton(enabled = !busy, onClick = {
                            selected = row
                            save.launch(row.name)
                        }) { Text("Save file") }
                    }
                }
            }
        },
    )
}
