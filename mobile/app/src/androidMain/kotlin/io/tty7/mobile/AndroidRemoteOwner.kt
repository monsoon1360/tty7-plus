package io.tty7.mobile

import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch
import kotlinx.coroutines.flow.collect

/** One authenticated connection per process; never retains an Activity or a Compose scope. */
internal class AndroidRemoteOwner private constructor(context: Context) {
    private val app = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
    val platform = AndroidPlatform(app)
    val controller = RemoteController(platform, scope)
    private val preferences = app.getSharedPreferences("agent_monitor", Context.MODE_PRIVATE)
    private val handler = Handler(Looper.getMainLooper())
    private val connectivity = app.getSystemService(ConnectivityManager::class.java)
    private val power = app.getSystemService(PowerManager::class.java)
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var idleReceiver: BroadcastReceiver? = null
    private var defaultNetwork: Network? = null
    private var networkHasInternet = false
    private var networkBlocked = false
    private var networkAvailable = true
    private var lastMonitorText: String? = null
    private var lastBackgroundAccess: Boolean? = null
    private var activities = 0
    private var foreground = false
    private var serviceRunning = false
    private var serviceRequested = false
    private var wasActive = false

    init {
        if (!preferences.getBoolean("automatic_connection", true)) controller.disconnect()
        scope.launch {
            controller.state.collect { state ->
                // Transport errors briefly publish Disconnected before retrying; they
                // must not stop the service that owns that retry in the background.
                val active = state.connectionRequested
                if (active != wasActive) {
                    if (active || foreground || serviceRunning) preferences.edit().putBoolean("automatic_connection", active).apply()
                    wasActive = active
                }
                updateService(active)
                updateMonitor()
            }
        }
    }

    fun attachActivity() { activities++ }

    private fun updateService(active: Boolean) {
        if (active && foreground && !serviceRunning && !serviceRequested) {
            serviceRequested = true
            try {
                app.startForegroundService(Intent(app, AgentMonitorService::class.java))
                // Bridge Activity.onStop until Service.onCreate can assume ownership.
                controller.setBackgroundMonitoring(true)
            }
            catch (_: IllegalStateException) { serviceRequested = false }
            catch (_: SecurityException) { serviceRequested = false }
        } else if (!active && (serviceRunning || serviceRequested)) {
            app.stopService(Intent(app, AgentMonitorService::class.java))
            serviceRequested = false
            controller.setBackgroundMonitoring(false)
        }
    }

    fun setForeground(value: Boolean) {
        foreground = value
        val networkRestarted = if (value) {
            monitorNetwork()
            val active = connectivity.activeNetwork
            val hasInternet = connectivity.getNetworkCapabilities(active)
                ?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true
            updateNetwork(active, hasInternet)
        } else false
        controller.setForeground(value, networkRefreshed = networkRestarted)
        // A previous start may have been rejected while Android was pausing us.
        // Retry on foreground entry even if the controller state hasn't changed.
        if (value) updateService(controller.state.value.connectionRequested)
        if (!value && !serviceRunning && !serviceRequested) stopNetwork()
    }

    fun detachActivity(changingConfiguration: Boolean) {
        activities--
        if (!changingConfiguration) releaseIfUnused()
    }

    fun serviceStarted() {
        serviceRequested = false
        serviceRunning = true
        monitorNetwork()
        controller.setBackgroundMonitoring(true)
        updateMonitor()
    }

    fun serviceStopped() {
        serviceRunning = false
        serviceRequested = false
        lastMonitorText = null
        lastBackgroundAccess = null
        controller.setBackgroundMonitoring(false)
        if (!foreground) stopNetwork()
        releaseIfUnused()
    }

    private fun releaseIfUnused() {
        if (activities != 0 || serviceRunning || serviceRequested) return
        stopNetwork()
        // Owner disposal is not an explicit disconnect: retain notification
        // checkpoints so a sticky service restart can reconcile missed updates.
        scope.cancel()
        if (instance === this) instance = null
    }

    private fun updateNetwork(network: Network?, available: Boolean, blocked: Boolean = if (network == defaultNetwork) networkBlocked else false): Boolean {
        val routeChanged = defaultNetwork != network
        defaultNetwork = network
        networkHasInternet = available
        networkBlocked = blocked
        return refreshNetworkAccess(routeChanged)
    }

    private fun isIdleRestricted(): Boolean {
        if (BackgroundNetworkAccess.allowed(app)) return false
        if (power.isDeviceIdleMode) return true
        return Build.VERSION.SDK_INT >= 33 && power.isDeviceLightIdleMode
    }

    fun refreshNetworkAccess(routeChanged: Boolean = false): Boolean {
        // INTERNET remains set when Doze or the per-UID firewall blocks this app.
        // Retire the stale socket and restore the agent watch when access returns.
        val idleRestricted = isIdleRestricted()
        val available = networkHasInternet && !networkBlocked && !idleRestricted
        val changed = networkAvailable != available || routeChanged
        if (changed) {
            networkAvailable = available
            controller.networkChanged(available)
        }
        updateMonitor()
        return changed && available
    }

    fun monitorText(): String {
        val capabilities = defaultNetwork?.let(connectivity::getNetworkCapabilities)
        val networkName = when {
            !networkHasInternet -> null
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_VPN) == true -> "VPN"
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) == true -> "Wi-Fi"
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) == true -> "移动网络"
            capabilities?.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) == true -> "以太网"
            else -> "网络"
        }
        return monitorConnectionText(controller.state.value, networkName, networkBlocked, isIdleRestricted())
    }

    private fun updateMonitor() {
        if (!serviceRunning || !controller.state.value.connectionRequested) return
        val status = monitorText()
        val backgroundAccess = BackgroundNetworkAccess.allowed(app)
        if (status == lastMonitorText && backgroundAccess == lastBackgroundAccess) return
        AgentNotifications.updateMonitor(app, status)
        lastMonitorText = status
        lastBackgroundAccess = backgroundAccess
    }

    private fun monitorNetwork() {
        if (networkCallback != null) return
        val active = connectivity.activeNetwork
        updateNetwork(active, connectivity.getNetworkCapabilities(active)?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true)
        val callback = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                handler.post {
                    if (networkCallback === this) updateNetwork(network, connectivity.getNetworkCapabilities(network)?.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) == true)
                }
            }
            override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
                handler.post {
                    if (networkCallback === this && defaultNetwork == network) updateNetwork(network, capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET))
                }
            }
            override fun onLost(network: Network) {
                handler.post { if (networkCallback === this && defaultNetwork == network) updateNetwork(null, false) }
            }
            override fun onBlockedStatusChanged(network: Network, blocked: Boolean) {
                handler.post {
                    if (networkCallback === this && defaultNetwork == network) updateNetwork(network, networkHasInternet, blocked)
                }
            }
        }
        networkCallback = callback
        connectivity.registerDefaultNetworkCallback(callback)
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context?, intent: Intent?) {
                refreshNetworkAccess()
                if (intent?.action == Intent.ACTION_SCREEN_ON) controller.wakeReconnect()
            }
        }
        idleReceiver = receiver
        val filter = IntentFilter(PowerManager.ACTION_DEVICE_IDLE_MODE_CHANGED).apply {
            if (Build.VERSION.SDK_INT >= 33) addAction(PowerManager.ACTION_DEVICE_LIGHT_IDLE_MODE_CHANGED)
            addAction(Intent.ACTION_SCREEN_ON)
        }
        if (Build.VERSION.SDK_INT >= 33) app.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        else app.registerReceiver(receiver, filter)
    }

    private fun stopNetwork() {
        networkCallback?.let { connectivity.unregisterNetworkCallback(it) }
        networkCallback = null
        idleReceiver?.let(app::unregisterReceiver)
        idleReceiver = null
    }

    companion object {
        private var instance: AndroidRemoteOwner? = null
        fun get(context: Context): AndroidRemoteOwner = instance ?: AndroidRemoteOwner(context).also { instance = it }
    }
}

class AgentMonitorService : Service() {
    private lateinit var owner: AndroidRemoteOwner
    private var wakeLock: PowerManager.WakeLock? = null

    // Monitoring is continuous until disconnect; onDestroy releases the lock,
    // and Android releases it if the service process is killed.
    @android.annotation.SuppressLint("WakelockTimeout")
    override fun onCreate() {
        super.onCreate()
        owner = AndroidRemoteOwner.get(applicationContext)
        val notification = AgentNotifications.monitor(this, owner.monitorText())
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(AgentNotifications.MONITOR_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE)
        } else startForeground(AgentNotifications.MONITOR_ID, notification)
        // A foreground service keeps the process important, but does not keep the
        // CPU awake to read the notification WebSocket when the screen turns off.
        wakeLock = getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "tty7:agent-monitor")
            .apply { acquire() }
        owner.serviceStarted()
    }

    // The process may be reclaimed after the app leaves the foreground. Let Android
    // recreate the service so serviceStarted() can restore the saved connection and
    // resume Agent alerts without waiting for the Activity to be opened again.
    // stopService(), force-stop and Android's foreground-service Stop control still
    // remain authoritative for an explicit disconnect.
    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int = START_STICKY
    override fun onBind(intent: Intent?): IBinder? = null
    override fun onDestroy() {
        wakeLock?.let { if (it.isHeld) it.release() }
        wakeLock = null
        owner.serviceStopped()
        stopForeground(STOP_FOREGROUND_REMOVE)
        super.onDestroy()
    }
}
