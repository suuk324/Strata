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
    const val UNAVAILABLE = "unsatisfied"

    fun isTransientUnavailable(fingerprint: String): Boolean {
        val trimmed = fingerprint.trim()
        return trimmed.isEmpty() ||
            trimmed.equals("lost", ignoreCase = true) ||
            trimmed.equals("none", ignoreCase = true) ||
            trimmed.equals(UNAVAILABLE, ignoreCase = true)
    }

    fun isUsableNetwork(
        hasInternet: Boolean,
        isValidated: Boolean,
        isWifiOrEthernet: Boolean,
    ): Boolean = hasInternet && (isValidated || isWifiOrEthernet)

    fun isUsableCapabilities(caps: NetworkCapabilities?): Boolean {
        if (caps == null) return false
        val hasInternet = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
        val isValidated = caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED)
        val isLocalLan = caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET)
        return isUsableNetwork(
            hasInternet = hasInternet,
            isValidated = isValidated,
            isWifiOrEthernet = isLocalLan,
        )
    }

    fun build(
        caps: NetworkCapabilities?,
        links: LinkProperties?,
    ): String {
        if (caps == null || !isUsableCapabilities(caps)) return UNAVAILABLE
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
            ?.filterNot {
                it.startsWith("fe80:") ||
                    it.startsWith("192.0.0.") ||
                    it == "127.0.0.1" ||
                    it == "::1"
            }
            ?.sorted()
            ?.joinToString(",")
            .orEmpty()
        return "$transport|$iface|$addrs"
    }
}

class NetworkChangeDebouncer(
    private val debounceMs: Long = 450L,
    private val onDebouncedChange: () -> Unit,
) {
    private val scheduler = Executors.newSingleThreadScheduledExecutor()
    private val lock = Any()
    private var lastBaseline: String? = null
    private var pendingFingerprint: String? = null
    private var pendingTask: ScheduledFuture<*>? = null

    fun currentBaseline(): String? = synchronized(lock) { lastBaseline }

    fun cancelPending() {
        synchronized(lock) {
            pendingFingerprint = null
            pendingTask?.cancel(false)
            pendingTask = null
        }
    }

    fun onSnapshot(fingerprint: String) {
        synchronized(lock) {
            // Never record "lost"/"none"/"unsatisfied" as a committed baseline or trigger reconnect!
            if (NetworkFingerprint.isTransientUnavailable(fingerprint)) {
                pendingFingerprint = null
                pendingTask?.cancel(false)
                pendingTask = null
                return
            }
            if (lastBaseline == null) {
                lastBaseline = fingerprint
                return
            }
            val effectiveCurrent = pendingFingerprint ?: lastBaseline
            if (fingerprint == effectiveCurrent) {
                return
            }
            if (fingerprint == lastBaseline) {
                // Network bounced back to baseline within debounce window: cancel pending switch!
                pendingFingerprint = null
                pendingTask?.cancel(false)
                pendingTask = null
                return
            }
            pendingFingerprint = fingerprint
            pendingTask?.cancel(false)
            pendingTask = scheduler.schedule(
                {
                    val shouldFire = synchronized(lock) {
                        val target = pendingFingerprint
                        pendingFingerprint = null
                        pendingTask = null
                        if (target != null && target != lastBaseline) {
                            lastBaseline = target
                            true
                        } else {
                            false
                        }
                    }
                    if (shouldFire) {
                        onDebouncedChange()
                    }
                },
                debounceMs,
                TimeUnit.MILLISECONDS,
            )
        }
    }

    fun reset() {
        synchronized(lock) {
            lastBaseline = null
            pendingFingerprint = null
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
    private val debouncer = NetworkChangeDebouncer(450L) {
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
            // Cancel any pending debounce on transient link loss and return immediately without
            // overwriting the committed baseline or notifying the Rust engine of a dead state.
            debouncer.cancelPending()
        }
    }

    private fun publishCurrent() {
        val active = cm?.activeNetwork
        if (active == null) {
            debouncer.cancelPending()
            return
        }
        val caps = runCatching { cm.getNetworkCapabilities(active) }.getOrNull()
        val links = runCatching { cm.getLinkProperties(active) }.getOrNull()
        val fp = NetworkFingerprint.build(caps, links)
        debouncer.onSnapshot(fp)
    }

    fun resetBaseline() {
        debouncer.reset()
        publishCurrent()
    }

    fun start() {
        if (registered) return
        registered = true
        publishCurrent()
        runCatching { cm?.registerDefaultNetworkCallback(callback) }
    }

    fun stop() {
        if (!registered) return
        registered = false
        runCatching { cm?.unregisterNetworkCallback(callback) }
        debouncer.shutdown()
    }
}
