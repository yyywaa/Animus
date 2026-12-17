package dev.animus.android

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.MutableStateFlow
import org.json.JSONObject
import java.io.File
import java.util.Calendar

/** Direct, opt-in notifications. The foreground connection has a visible Stop
 * control, and never carries message bodies in the background. */
class InboxService : Service() {
    companion object {
        val changes = MutableStateFlow(0L)
        val listening = MutableStateFlow<String?>(null)
        private const val CHANNEL = "animus-inbox"
        private const val CONNECTION = "animus-inbox-connection"
        private const val STOP = "dev.animus.android.STOP_INBOX"
        private const val SERVICE_ID = 110
        private const val MESSAGE_ID = 111

        fun settings(context: Context) = context.getSharedPreferences("inbox", Context.MODE_PRIVATE)
        fun allowed(context: Context) = Build.VERSION.SDK_INT < 33 ||
            ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) ==
            PackageManager.PERMISSION_GRANTED
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    private var watcher: Job? = null
    private val manager by lazy { getSystemService(NotificationManager::class.java) }

    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == STOP || !allowed(this)) {
            stopSelf()
            return START_NOT_STICKY
        }
        val host = NodePrefs(this).loadHosts().find { it.endpointId == intent?.getStringExtra("host") }
        if (host == null) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (Build.VERSION.SDK_INT >= 26) {
            manager.createNotificationChannel(NotificationChannel(CONNECTION, "Notification connection", NotificationManager.IMPORTANCE_LOW))
            manager.createNotificationChannel(NotificationChannel(CHANNEL, "Proactive messages", NotificationManager.IMPORTANCE_DEFAULT))
        }
        val stop = PendingIntent.getService(this, 0, Intent(this, InboxService::class.java).setAction(STOP),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
        val status = NotificationCompat.Builder(this, CONNECTION)
            .setSmallIcon(android.R.drawable.stat_notify_chat)
            .setContentTitle("Animus · Live alerts")
            .setContentText("Listening for messages")
            .setOngoing(true)
            .addAction(0, "Stop", stop)
            .build()
        startForeground(SERVICE_ID, status)
        watcher?.cancel()
        listening.value = host.endpointId
        watcher = scope.launch {
            try {
                IrohBridge.withEndpoint(applicationContext, File(filesDir, "device.key").absolutePath, host.relayUrl) {
                    watch(host)
                }
            } catch (cancel: CancellationException) {
                throw cancel
            } catch (_: Exception) {
                // Do not expose remote errors or device addresses on the lock screen.
            } finally {
                stopSelf(startId)
            }
        }
        return START_NOT_STICKY
    }

    private suspend fun watch(host: PairedHost) {
        val prefs = NodePrefs(this)
        val id = host.endpointId
        var latest = ""
        var previous: Set<String>? = null
        var retry = 2000L
        while (currentCoroutineContext().isActive && allowed(this) && prefs.loadActiveHostId() == id) {
            val result = IrohBridge.clientCall(id, "wait_inbox", JSONObject().put("latest", latest), host.directAddr)
            currentCoroutineContext().ensureActive()
            if (prefs.loadActiveHostId() != id || !allowed(this)) return
            val rows = result.getOrNull()?.optJSONArray("messages")
            if (rows == null) {
                val error = result.exceptionOrNull()?.message.orEmpty()
                if (error.startsWith("forbidden") || error.startsWith("unauthorized")) return
                delay(retry)
                retry = (retry * 2).coerceAtMost(60000)
                continue
            }
            retry = 2000L
            latest = rows.optJSONObject(0)?.optString("id").orEmpty()
            val settings = settings(this)
            val quiet = settings.getBoolean("quiet:$id", false) &&
                Calendar.getInstance().get(Calendar.HOUR_OF_DAY) !in 8..21
            val priority = settings.getStringSet("priority:$id", emptySet()).orEmpty()
            val current = mutableSetOf<String>()
            val seen = previous
            var alert = false
            var unread = false
            for (i in 0 until rows.length()) {
                val row = rows.getJSONObject(i)
                val key = row.getString("id")
                current.add(key)
                if (row.getBoolean("read")) continue
                unread = true
                if (seen != null && !seen.contains(key) &&
                    (!quiet || row.getString("character") in priority)) alert = true
            }
            if (seen != current) changes.value++
            previous = current
            if (!unread) manager.cancel(MESSAGE_ID)
            if (alert) {
                val open = PendingIntent.getActivity(this, 1, Intent(this, MainActivity::class.java)
                    .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP),
                    PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT)
                manager.notify(MESSAGE_ID, NotificationCompat.Builder(this, CHANNEL)
                    .setSmallIcon(android.R.drawable.stat_notify_chat)
                    .setContentTitle("Animus")
                    .setContentText("New proactive message")
                    .setContentIntent(open)
                    .setAutoCancel(true)
                    .build())
            }
            delay(600)
        }
    }

    override fun onDestroy() {
        scope.cancel()
        listening.value = null
        manager.cancel(MESSAGE_ID)
        super.onDestroy()
    }
}
