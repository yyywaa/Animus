package dev.animus.android.ui

import android.graphics.BitmapFactory
import android.net.Uri
import android.provider.OpenableColumns
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.Send
import androidx.compose.material.icons.automirrored.filled.InsertDriveFile
import androidx.compose.material.icons.filled.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.animus.android.PairedHost
import dev.animus.android.PeerTransfers
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray

@Composable
internal fun MessageComposer(
    host: PairedHost,
    draft: MutableState<String>,
    channel: String? = null,
    onMention: (() -> Unit)? = null,
    enabled: Boolean = true,
    placeholder: String = "发消息…",
    send: (String, JSONArray) -> Boolean,
) {
    var text by draft
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    var selected by rememberSaveable { mutableStateOf(arrayListOf<Uri>()) }
    var progress by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    val busy = progress != null
    val ready = enabled && !busy && (text.isNotBlank() || selected.isNotEmpty())
    fun add(uris: List<Uri>) {
        val combined = (selected + uris).distinct()
        if (channel != null && combined.size > 8) {
            error = "群聊每条消息最多 8 个附件，请重新选择"
            return
        }
        selected = ArrayList(combined)
        error = null
    }
    val files = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments(), ::add)
    val photos = rememberLauncherForActivityResult(ActivityResultContracts.PickMultipleVisualMedia(), ::add)

    fun submit() {
        if (!ready || progress != null) return
        scope.launch {
            error = null
            try {
                val uploads = JSONArray()
                val transfer = PeerTransfers(context.applicationContext, host)
                for ((index, uri) in selected.withIndex()) {
                    val label = "上传附件 ${index + 1}/${selected.size}"
                    progress = label
                    uploads.put(transfer.attach(uri, channel) { sent, size ->
                        scope.launch { if (progress != null) progress = "$label · ${sent * 100 / size}%" }
                    })
                }
                if (send(text, uploads)) {
                    text = ""
                    selected = arrayListOf()
                    error = null
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (e: Exception) {
                error = when {
                    e.message?.contains("file_receive") == true -> "请在接收节点为这台手机开启“发送文件”权限"
                    e.message?.contains("client_admin") == true -> "接收节点需要更新才能接收聊天附件"
                    else -> "附件未发送 · ${e.message}"
                }
            } finally {
                progress = null
            }
        }
    }

    Column(Modifier.fillMaxWidth().background(AnimusPalette.Surface).padding(6.dp)) {
        Row(Modifier.horizontalScroll(rememberScrollState())) {
            selected.forEach { uri ->
                key(uri) {
                    AttachmentChip(uri, !busy) {
                        selected = ArrayList(selected - uri)
                        error = null
                    }
                }
            }
        }
        (progress ?: error)?.let {
            Text(it, Modifier.padding(horizontal = 12.dp), fontSize = 12.sp,
                color = if (busy) AnimusPalette.Accent else AnimusPalette.Danger)
        }
        Row(verticalAlignment = Alignment.CenterVertically) {
            IconButton(enabled = !busy, onClick = { files.launch(arrayOf("*/*")) }) {
                Icon(Icons.Default.AttachFile, "添加文件")
            }
            IconButton(enabled = !busy, onClick = {
                photos.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
            }) { Icon(Icons.Default.PhotoLibrary, "选择照片") }
            BasicTextField(
                value = text, onValueChange = { text = it }, readOnly = busy, maxLines = 5,
                modifier = Modifier.weight(1f).background(AnimusPalette.Bg, RoundedCornerShape(22.dp))
                    .padding(horizontal = 14.dp, vertical = 10.dp),
                textStyle = MaterialTheme.typography.bodyLarge.copy(color = AnimusPalette.TextPrimary),
                cursorBrush = SolidColor(AnimusPalette.Accent),
                decorationBox = { field ->
                    Box {
                        if (text.isEmpty()) Text(placeholder, color = AnimusPalette.TextSecondary, maxLines = 1)
                        field()
                    }
                },
            )
            if (onMention != null) IconButton(enabled = !busy, onClick = onMention) {
                Icon(Icons.Default.AlternateEmail, "提及成员")
            }
            FilledIconButton(enabled = ready, onClick = ::submit) {
                Icon(Icons.AutoMirrored.Filled.Send, "发送", Modifier.size(20.dp))
            }
        }
    }
}

@Composable
private fun AttachmentChip(uri: Uri, enabled: Boolean, remove: () -> Unit) {
    val resolver = LocalContext.current.contentResolver
    val preview by produceState<Pair<String, android.graphics.Bitmap?>?>(null, uri) {
        value = withContext(Dispatchers.IO) {
            runCatching {
                val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                    ?.use { if (it.moveToFirst()) it.getString(0) else null } ?: "附件"
                val bitmap = if (resolver.getType(uri)?.startsWith("image/") == true) {
                    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                    resolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, options) }
                    options.inJustDecodeBounds = false
                    options.inSampleSize = (maxOf(options.outWidth, options.outHeight) / 180).coerceAtLeast(1)
                    resolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, options) }
                } else null
                name to bitmap
            }.getOrNull()
        }
    }
    Surface(Modifier.padding(4.dp), shape = RoundedCornerShape(14.dp), color = AnimusPalette.SurfaceElevated) {
        Row(Modifier.padding(start = 8.dp), verticalAlignment = Alignment.CenterVertically) {
            preview?.second?.let {
                Image(it.asImageBitmap(), null, Modifier.size(40.dp).clip(RoundedCornerShape(8.dp)), contentScale = ContentScale.Crop)
            } ?: Icon(Icons.AutoMirrored.Filled.InsertDriveFile, null, tint = AnimusPalette.Accent)
            Text(preview?.first ?: "附件", Modifier.widthIn(max = 140.dp).padding(start = 8.dp),
                maxLines = 1, overflow = TextOverflow.Ellipsis, fontSize = 13.sp)
            IconButton(enabled = enabled, onClick = remove) { Icon(Icons.Default.Close, "移除附件", Modifier.size(18.dp)) }
        }
    }
}
