package dev.animus.android

import android.net.ConnectivityManager
import android.net.Network
import android.os.Bundle
import kotlinx.coroutines.channels.Channel
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.withTimeoutOrNull
import kotlinx.coroutines.launch
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import dev.animus.android.ui.AnimusApp

class MainActivity : ComponentActivity() {
    private val viewModel: AnimusViewModel by viewModels()

    override fun onResume() {
        super.onResume()
        viewModel.resumeChat()
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT),
        )
        lifecycleScope.launch {
            repeatOnLifecycle(Lifecycle.State.RESUMED) {
                val networks = getSystemService(ConnectivityManager::class.java)!!
                val changes = Channel<Unit>(Channel.CONFLATED)
                val callback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        changes.trySend(Unit)
                    }
                }
                networks.registerDefaultNetworkCallback(callback)
                try {
                    // onAvailable also reports the initial default network.
                    var previous = networks.activeNetwork
                    viewModel.setForeground(true)
                    while (true) {
                        val changed = withTimeoutOrNull(15_000L) { changes.receive() } != null
                        val current = networks.activeNetwork
                        if (!changed || current != previous) {
                            viewModel.reconnectIfNeeded(force = changed)
                        }
                        previous = current
                    }
                } finally {
                    viewModel.setForeground(false)
                    networks.unregisterNetworkCallback(callback)
                    changes.close()
                }
            }
        }
        setContent {
            AnimusApp(viewModel = viewModel)
        }
    }
}
