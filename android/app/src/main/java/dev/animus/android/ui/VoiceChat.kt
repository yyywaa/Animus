package dev.animus.android.ui

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.speech.RecognitionListener
import android.speech.RecognizerIntent
import android.speech.SpeechRecognizer
import android.speech.tts.TextToSpeech
import android.speech.tts.UtteranceProgressListener
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.animus.android.AnimusUiState
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import java.util.Locale

private enum class Mode { OFF, DICTATE, TALK, WAKE }

@Composable
internal fun VoiceChat(state: AnimusUiState, character: String, draft: (String) -> Unit, send: (String) -> Boolean) {
    val context = LocalContext.current
    val owner = LocalLifecycleOwner.current
    val scope = rememberCoroutineScope()
    val prefs = remember { context.getSharedPreferences("voice", Context.MODE_PRIVATE) }
    val key = "${state.activeHostId}:$character"
    var voice by remember { mutableStateOf(prefs.getString(key, "").orEmpty()) }
    var phrase by remember { mutableStateOf(prefs.getString("wake:$key", "Animus").orEmpty()) }
    var expanded by remember { mutableStateOf(false) }
    var menu by remember { mutableStateOf(false) }
    var mode by remember { mutableStateOf(Mode.OFF) }
    var requested by remember { mutableStateOf(Mode.OFF) }
    var status by remember { mutableStateOf("") }
    var tts by remember { mutableStateOf<TextToSpeech?>(null) }
    var waiting by remember { mutableStateOf(false) }
    var speaking by remember { mutableStateOf(false) }
    var baseline by remember { mutableStateOf("") }
    var generation by remember { mutableIntStateOf(0) }
    var armed by remember { mutableStateOf(false) }
    val currentSend by rememberUpdatedState(send)
    val currentDraft by rememberUpdatedState(draft)
    val reply = state.messages.lastOrNull { it.role == "assistant" && !it.isStreaming && it.content.isNotBlank() }
    val currentReply by rememberUpdatedState(reply?.id.orEmpty())
    val busy = state.pendingRetry || state.isStreaming
    val local = remember { Build.VERSION.SDK_INT >= 31 && SpeechRecognizer.isOnDeviceRecognitionAvailable(context) }

    fun stop() {
        generation++
        mode = Mode.OFF
        waiting = false
        speaking = false
        armed = false
        tts?.stop()
        status = ""
    }
    fun speak(text: String) {
        val engine = tts ?: return
        engine.voices?.firstOrNull { it.name == voice }?.let { engine.voice = it }
        speaking = true
        status = "Speaking"
        val parts = text.chunked(3000)
        parts.forEachIndexed { i, part ->
            val last = i == parts.lastIndex
            if (engine.speak(part, if (i == 0) TextToSpeech.QUEUE_FLUSH else TextToSpeech.QUEUE_ADD,
                null, if (last) "last:$generation" else "part:$generation") == TextToSpeech.ERROR) {
                stop()
                status = "Voice output unavailable"
                return
            }
        }
    }
    DisposableEffect(owner, expanded) {
        val listener = LifecycleEventObserver { _, event ->
            if (event == Lifecycle.Event.ON_PAUSE) stop()
        }
        owner.lifecycle.addObserver(listener)
        var active = true
        var engine: TextToSpeech? = null
        if (expanded) {
            engine = TextToSpeech(context.applicationContext) { result ->
                scope.launch {
                    if (!active) return@launch
                    if (result != TextToSpeech.SUCCESS) { status = "No speech engine"; return@launch }
                    tts = engine
                    engine?.setOnUtteranceProgressListener(object : UtteranceProgressListener() {
                        override fun onStart(id: String?) {}
                        override fun onDone(id: String?) {
                            scope.launch {
                                if (active && id == "last:$generation") {
                                    status = ""
                                    speaking = false
                                    armed = false
                                }
                            }
                        }
                        @Deprecated("Platform callback")
                        override fun onError(id: String?) {
                            scope.launch { if (active && id?.endsWith(":$generation") == true) { stop(); status = "Speech failed" } }
                        }
                    })
                }
            }
        }
        onDispose {
            active = false
            owner.lifecycle.removeObserver(listener)
            stop()
            engine?.shutdown()
            tts = null
        }
    }
    val permission = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
        if (granted && expanded) mode = requested else status = "Microphone permission required"
    }
    fun begin(next: Mode) {
        stop()
        requested = next
        if (ContextCompat.checkSelfPermission(context, Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED)
            mode = next else permission.launch(Manifest.permission.RECORD_AUDIO)
    }
    LaunchedEffect(waiting, busy, reply?.id, state.errorBanner) {
        if (!waiting || busy) return@LaunchedEffect
        if (state.errorBanner != null) { stop(); status = "Reply failed"; return@LaunchedEffect }
        if (reply != null && reply.id != baseline) {
            waiting = false
            speak(reply.content)
        } else {
            delay(90000)
            stop()
            status = "Reply timed out"
        }
    }
    val listening = expanded && mode != Mode.OFF && !busy && !waiting && !speaking
    DisposableEffect(listening, generation, mode) {
        var detector: SpeechRecognizer? = null
        var active = true
        if (listening) {
            val turn = generation
            val session = mode
            val starter = scope.launch {
                delay(350)
                if (!active || generation != turn || !owner.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) return@launch
                try {
                    val recognizer = if (Build.VERSION.SDK_INT >= 31 && local)
                        SpeechRecognizer.createOnDeviceSpeechRecognizer(context)
                    else SpeechRecognizer.createSpeechRecognizer(context)
                    detector = recognizer
                    recognizer.setRecognitionListener(object : RecognitionListener {
                        private fun valid() = active && generation == turn && mode == session
                        override fun onReadyForSpeech(bundle: Bundle?) {
                            if (valid()) status = if (session == Mode.WAKE && !armed) "Listening for $phrase" else "Listening…"
                        }
                        override fun onError(code: Int) {
                            if (!valid()) return
                            if (session != Mode.DICTATE && code in listOf(SpeechRecognizer.ERROR_SPEECH_TIMEOUT, SpeechRecognizer.ERROR_NO_MATCH)) {
                                armed = false
                                generation++
                            } else { stop(); status = "Speech recognition stopped ($code)" }
                        }
                        override fun onResults(data: Bundle?) {
                            if (!valid()) return
                            var text = data?.getStringArrayList(SpeechRecognizer.RESULTS_RECOGNITION)?.firstOrNull()?.trim().orEmpty()
                            generation++
                            if (session == Mode.WAKE && !armed) {
                                if (!text.startsWith(phrase, ignoreCase = true)) return
                                text = text.drop(phrase.length).trimStart(' ', ',', '，', '。', ':')
                                if (text.isEmpty()) { armed = true; return }
                            }
                            armed = false
                            if (session == Mode.DICTATE) {
                                stop()
                                if (text.isNotEmpty()) currentDraft(text)
                            } else if (text.isNotBlank()) {
                                baseline = currentReply
                                if (currentSend(text)) { waiting = true; status = "Waiting for reply" }
                                else { stop(); currentDraft(text) }
                            }
                        }
                        override fun onBeginningOfSpeech() {}
                        override fun onEndOfSpeech() {}
                        override fun onRmsChanged(rms: Float) {}
                        override fun onBufferReceived(bytes: ByteArray?) {}
                        override fun onPartialResults(bundle: Bundle?) {}
                        override fun onEvent(type: Int, bundle: Bundle?) {}
                    })
                    recognizer.startListening(Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH)
                        .putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM)
                        .putExtra(RecognizerIntent.EXTRA_LANGUAGE, Locale.getDefault().toLanguageTag()))
                } catch (_: Exception) {
                    stop()
                    status = "Speech recognition unavailable"
                }
            }
            onDispose { active = false; starter.cancel(); detector?.destroy() }
        } else onDispose { active = false }
    }

    Column(Modifier.fillMaxWidth().padding(horizontal = 12.dp)) {
        Row(Modifier.horizontalScroll(rememberScrollState())) {
            TextButton(onClick = { stop(); expanded = !expanded }) { Text(if (expanded) "Close voice" else "Voice") }
            if (expanded) {
                TextButton(onClick = { begin(Mode.DICTATE) }, enabled = !busy) { Text("Dictate") }
                TextButton(onClick = { begin(Mode.TALK) }, enabled = !busy && tts != null) { Text("Talk") }
                TextButton(onClick = { begin(Mode.WAKE) }, enabled = !busy && tts != null && phrase.isNotBlank() && local) { Text("Wake word") }
                TextButton(onClick = { stop(); reply?.let { speak(it.content) } }, enabled = tts != null && reply != null) { Text("Read aloud") }
                TextButton(onClick = { stop() }) { Text("Stop") }
            }
        }
        if (expanded) {
            Text(if (status.isNotEmpty()) status else if (local) "Talk sends recognized speech. Wake word works only here." else "System recognition may use network. Talk sends recognized speech.",
                color = AnimusPalette.TextSecondary)
            if (mode == Mode.OFF && !speaking) {
                Row {
                    OutlinedTextField(phrase, { phrase = it.take(32); prefs.edit().putString("wake:$key",phrase).apply() },
                        label = { Text("Wake phrase") }, enabled = local, singleLine = true, modifier = Modifier.weight(1f))
                    Box(Modifier.weight(1f)) {
                        TextButton(onClick = { menu = true }) { Text(voice.ifBlank { "Choose voice" }) }
                        DropdownMenu(menu, onDismissRequest = { menu = false }, modifier = Modifier.heightIn(max = 300.dp)) {
                            tts?.voices?.sortedBy { it.name }?.forEach { value ->
                                DropdownMenuItem(text = { Text(value.name + if (value.isNetworkConnectionRequired) " · online" else "") },
                                    onClick = { voice=value.name; prefs.edit().putString(key, voice).apply(); menu=false })
                            }
                        }
                    }
                }
            }
        }
    }
}
