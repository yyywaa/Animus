package dev.animus.android.ui

import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.compose.foundation.layout.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.journeyapps.barcodescanner.ScanContract
import com.journeyapps.barcodescanner.ScanOptions
import dev.animus.android.IrohBridge
import kotlinx.coroutines.delay
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONObject
import java.util.UUID

private data class Invitation(
    val host: String,
    val token: String,
    val addresses: String,
    val ownerUserId: String,
)

private fun decodeInvitation(raw: String): Invitation {
    require(raw.length <= 3000)
    val value = JSONObject(raw)
    require(value.getInt("animus") == 2)
    val token = UUID.fromString(value.getString("token")).toString()
    val host = value.getString("endpoint_id")
    require(host.matches(Regex("[a-f0-9]{64}")))
    val ownerUserId = value.getString("owner_user_id")
    require(ownerUserId.isNotBlank())
    val addr = value.getJSONObject("endpoint_addr")
    require(addr.getString("id") == host)
    val endpoints = addr.getJSONArray("addrs")
    val addresses = buildList {
        for (i in 0 until endpoints.length()) {
            val endpoint = endpoints.optJSONObject(i) ?: continue
            if (endpoint.has("Ip")) add(endpoint.getString("Ip"))
            if (endpoint.has("Relay")) {
                val url = endpoint.getString("Relay")
                require(url.startsWith("https://"))
                add(url)
            }
        }
    }.joinToString(",")
    return Invitation(host, token, addresses, ownerUserId)
}

@Composable
internal fun ScanInvitation(localId: String, connected: (String, String) -> Unit) {
    var rawInvite by rememberSaveable { mutableStateOf<String?>(null) }
    var sending by rememberSaveable { mutableStateOf(false) }
    var message by rememberSaveable { mutableStateOf("") }
    val invite = remember(rawInvite) { rawInvite?.let { runCatching { decodeInvitation(it) }.getOrNull() } }
    val callback by rememberUpdatedState(connected)
    val scan = rememberLauncherForActivityResult(ScanContract()) { result ->
        val raw = result.contents ?: return@rememberLauncherForActivityResult
        runCatching { decodeInvitation(raw) }
            .onSuccess {
                rawInvite = raw
                sending = true
                message = "Requesting pairing..."
            }
            .onFailure {
                rawInvite = null
                sending = false
                message = "Invalid Animus v2 PQC pairing code"
            }
    }
    LaunchedEffect(rawInvite, sending) {
        val code = invite ?: return@LaunchedEffect
        if (!sending) return@LaunchedEffect
        val deviceLabel = Build.MODEL?.takeIf { it.isNotBlank() } ?: "Android"
        val claimRes = IrohBridge.pairClaim(
            code.host,
            code.addresses,
            code.token,
            deviceLabel,
            code.ownerUserId,
        )
        if (claimRes.getOrNull()?.optString("status") != "pending") {
            sending = false
            message = claimRes.exceptionOrNull()?.message ?: "Unable to request pairing"
            return@LaunchedEffect
        }
        message = "Confirm this phone on the desktop: " + localId.take(8) + "…" + localId.takeLast(8)
        val accepted = withTimeoutOrNull(120_000) {
            while (true) {
                delay(1500)
                val poll = IrohBridge.pairPoll(code.host, code.addresses, code.token, code.ownerUserId)
                val status = poll.getOrNull()?.optString("status")
                if (status == "confirmed") return@withTimeoutOrNull true
                if (poll.isFailure) {
                    message = poll.exceptionOrNull()?.message ?: "Pairing rejected or expired"
                    return@withTimeoutOrNull false
                }
            }
            false
        }
        if (accepted == true) callback(code.host, code.addresses)
        else if (message.startsWith("Confirm")) message = "Invitation expired. Scan a new code."
        sending = false
        rawInvite = null
    }
    Column(verticalArrangement = Arrangement.spacedBy(6.dp)) {
        OutlinedButton(
            enabled = !sending && localId.isNotBlank(),
            onClick = {
                scan.launch(
                    ScanOptions()
                        .setDesiredBarcodeFormats(ScanOptions.QR_CODE)
                        .setOrientationLocked(false)
                        .setPrompt("Scan the Animus desktop PQC pairing code")
                        .setBeepEnabled(false),
                )
            },
            modifier = Modifier.fillMaxWidth(),
        ) { Text("Scan desktop QR code") }
        invite?.let { code ->
            Text(code.host, color = AnimusPalette.TextPrimary)
            if (!sending) Button(onClick = { sending = true; message = "Requesting pairing..." }) { Text("Request pairing") }
        }
        if (message.isNotEmpty()) Text(message, color = AnimusPalette.TextSecondary)
    }
}
