package com.strata.remote

import android.content.Context
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit

object NetworkFingerprint {
    fun build(
        caps: NetworkCapabilities?,
        links: LinkProperties?,
    ): String {
        if (caps == null) return "none"
        val transport = when {
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "eth"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cell"
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN) -> "vpn"
            else -> "other"
        }
        val iface = links?.interfaceName.orEmpty()
        val addrs = links?.linkAddresses
            ?.mapNotNull { it.address.hostAddress?.substringBefore('%') }
            ?.filterNot { it.startsWith("fe80:") }
            ?.sorted()
            ?.joinToString(",")
            .orEmpty()
        return "$transport|$iface|$addrs"
    }
}

class NetworkChangeDebouncer(
    private val debounceMs: Long = 600L,
    private val onDebouncedChange: () -> Unit,
) {
    private val scheduler = Executors.newSingleThreadScheduledExecutor()
    private val lock = Any()
    private var lastBaseline: String? = null
    private var pendingTask: ScheduledFuture<*>? = null

    fun onSnapshot(fingerprint: String) {
        synchronized(lock) {
            if (lastBaseline == null) {
                lastBaseline = fingerprint
                return
            }
            if (lastBaseline == fingerprint) {
                return
            }
            lastBaseline = fingerprint
            pendingTask?.cancel(false)
            pendingTask = scheduler.schedule(
                { onDebouncedChange() },
                debounceMs,
                TimeUnit.MILLISECONDS,
            )
        }
    }

    fun reset() {
        synchronized(lock) {
            lastBaseline = null
            pendingTask?.cancel(false)
            pendingTask = null
        }
    }

    fun shutdown() {
        reset()
        scheduler.shutdownNow()
    }
}

class NetworkMonitor(
    context: Context,
    private val onPrimaryNetworkChanged: () -> Unit,
) {
    private val cm = context.getSystemService(ConnectivityManager::class.java)
    private val debouncer = NetworkChangeDebouncer(600L) {
        onPrimaryNetworkChanged()
    }
    private var registered = false

    private val callback = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) {
            publishCurrent()
        }

        override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
            publishCurrent()
        }

        override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
            publishCurrent()
        }

        override fun onLost(network: Network) {
            debouncer.onSnapshot("lost")
        }
    }

    private fun publishCurrent() {
        val active = cm.activeNetwork
        val fp = if (active == null) {
            "none"
        } else {
            NetworkFingerprint.build(
                cm.getNetworkCapabilities(active),
                cm.getLinkProperties(active),
            )
        }
        debouncer.onSnapshot(fp)
    }

    fun start() {
        if (registered) return
        registered = true
        publishCurrent()
        runCatching { cm.registerDefaultNetworkCallback(callback) }
    }

    fun stop() {
        if (!registered) return
        registered = false
        runCatching { cm.unregisterNetworkCallback(callback) }
        debouncer.shutdown()
    }
}
