package com.strata.remote

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet4Address
import java.net.Inet6Address
import java.util.ArrayDeque
import java.util.concurrent.Executors

data class LegacyLanAssistPeer(
    val serviceName: String,
    val name: String,
    val host: String,
    val port: Int,
    val fingerprint: String,
)

class LanDeviceDiscovery(
    context: Context,
    private val onInjectV5PeerJson: (peerJson: String) -> Unit,
    private val onRemoveV5Peer: (deviceId: String) -> Unit,
    private val onLegacyPeersChanged: (List<LegacyLanAssistPeer>) -> Unit,
) {
    companion object {
        const val SERVICE_TYPE_V5 = "_strata-remote._udp."
        const val SERVICE_TYPE_LEGACY = "_lumadesk._udp."

        fun isUsbRndisIp(ip: String): Boolean {
            return ip.startsWith("169.254.") ||
                ip.startsWith("172.20.10.") ||
                ip.startsWith("192.168.42.")
        }
    }

    private val nsd = context.getSystemService(NsdManager::class.java)
    private val wifiManager = context.applicationContext.getSystemService(WifiManager::class.java)
    private var multicastLock: WifiManager.MulticastLock? = null

    private val lock = Any()
    private val executor = Executors.newSingleThreadExecutor()
    private val resolveQueue = ArrayDeque<NsdServiceInfo>()
    private var resolving = false

    private val serviceToDeviceId = LinkedHashMap<String, String>()
    private val legacyPeers = LinkedHashMap<String, LegacyLanAssistPeer>()

    private val activeListeners = mutableListOf<NsdManager.DiscoveryListener>()
    private var started = false

    fun start() {
        synchronized(lock) {
            if (started) return
            started = true
        }
        runCatching {
            val mLock = wifiManager?.createMulticastLock("strata-mdns")
            mLock?.setReferenceCounted(false)
            mLock?.acquire()
            multicastLock = mLock
        }
        startDiscoveryFor(SERVICE_TYPE_V5)
        startDiscoveryFor(SERVICE_TYPE_LEGACY)
    }

    private fun startDiscoveryFor(serviceType: String) {
        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) {}
            override fun onDiscoveryStopped(serviceType: String) {}
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) {
                synchronized(lock) { activeListeners.remove(this) }
            }

            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) {
                synchronized(lock) { activeListeners.remove(this) }
            }

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                enqueueResolve(serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                val key = serviceKey(serviceInfo)
                var removedDeviceId: String? = null
                var updatedLegacy: List<LegacyLanAssistPeer>? = null
                synchronized(lock) {
                    removedDeviceId = serviceToDeviceId.remove(key)
                    if (legacyPeers.remove(key) != null) {
                        updatedLegacy = legacyPeers.values.toList()
                    }
                }
                removedDeviceId?.let { onRemoveV5Peer(it) }
                updatedLegacy?.let { onLegacyPeersChanged(it) }
            }
        }
        synchronized(lock) { activeListeners.add(listener) }
        runCatching {
            nsd.discoverServices(serviceType, NsdManager.PROTOCOL_DNS_SD, listener)
        }
    }

    private fun enqueueResolve(info: NsdServiceInfo) {
        synchronized(lock) {
            if (!started) return
            resolveQueue.addLast(info)
            if (resolving) return
            resolving = true
        }
        pumpNextResolve()
    }

    @Suppress("DEPRECATION")
    private fun pumpNextResolve() {
        val next = synchronized(lock) {
            if (!started || resolveQueue.isEmpty()) {
                resolving = false
                return
            }
            resolveQueue.removeFirst()
        }
        executor.execute {
            val doneSignal = Object()
            var finished = false
            runCatching {
                nsd.resolveService(
                    next,
                    object : NsdManager.ResolveListener {
                        override fun onResolveFailed(serviceInfo: NsdServiceInfo, errorCode: Int) {
                            synchronized(doneSignal) {
                                finished = true
                                doneSignal.notifyAll()
                            }
                        }

                        override fun onServiceResolved(resolved: NsdServiceInfo) {
                            handleResolved(resolved)
                            synchronized(doneSignal) {
                                finished = true
                                doneSignal.notifyAll()
                            }
                        }
                    },
                )
            }.onFailure {
                synchronized(doneSignal) {
                    finished = true
                    doneSignal.notifyAll()
                }
            }
            synchronized(doneSignal) {
                if (!finished) {
                    runCatching { doneSignal.wait(2500L) }
                }
            }
            pumpNextResolve()
        }
    }

    private fun handleResolved(resolved: NsdServiceInfo) {
        val hostAddr = resolved.host ?: return
        val ipRaw = hostAddr.hostAddress?.substringBefore('%') ?: return
        val port = resolved.port
        if (port <= 0) return

        val attrs = resolved.attributes.mapValues { (_, v) ->
            v?.toString(Charsets.UTF_8).orEmpty()
        }
        val key = serviceKey(resolved)
        val ed25519Hex = attrs["ed25519"].orEmpty()
        val devId = attrs["device_id"].orEmpty()
            .ifEmpty { attrs["host_id"].orEmpty() }
            .ifEmpty { attrs["id_fp"].orEmpty() }
            .ifEmpty { resolved.serviceName }
        val hostName = attrs["name"].orEmpty().ifEmpty { resolved.serviceName }
        val os = attrs["os"].orEmpty().ifEmpty { "Windows" }
        val mac = attrs["mac"].orEmpty()
        val fp = attrs["id_fp"].orEmpty()

        val lanIps = mutableListOf<String>()
        val ipv6Addrs = mutableListOf<String>()
        when (hostAddr) {
            is Inet4Address -> lanIps.add(ipRaw)
            is Inet6Address -> ipv6Addrs.add(ipRaw)
            else -> lanIps.add(ipRaw)
        }
        val usbReachable = lanIps.any { isUsbRndisIp(it) }

        val isV5Service = resolved.serviceType.contains("strata-remote", ignoreCase = true) ||
            ed25519Hex.isNotEmpty() ||
            attrs["v"] == "5" ||
            attrs.containsKey("device_id")

        if (isV5Service) {
            val payload = JSONObject().apply {
                put("device_id", devId)
                put("host_name", hostName)
                put("os", os)
                put("mac_addr", mac)
                put("ed25519_hex", ed25519Hex)
                put("lan_ips", JSONArray(lanIps))
                put("ipv6_addrs", JSONArray(ipv6Addrs))
                put("media_port", port)
                put("usb_reachable", usbReachable)
            }.toString()
            synchronized(lock) {
                serviceToDeviceId[key] = devId
            }
            onInjectV5PeerJson(payload)
        } else if (fp.length >= 8) {
            val legacy = LegacyLanAssistPeer(
                serviceName = resolved.serviceName,
                name = hostName,
                host = ipRaw,
                port = port,
                fingerprint = fp,
            )
            val snapshot = synchronized(lock) {
                legacyPeers[key] = legacy
                legacyPeers.values.toList()
            }
            onLegacyPeersChanged(snapshot)
        }
    }

    private fun serviceKey(info: NsdServiceInfo): String =
        "${info.serviceType}:${info.serviceName}"

    fun close() {
        val listeners = synchronized(lock) {
            started = false
            resolveQueue.clear()
            resolving = false
            activeListeners.toList().also { activeListeners.clear() }
        }
        listeners.forEach { listener ->
            runCatching { nsd.stopServiceDiscovery(listener) }
        }
        runCatching { multicastLock?.takeIf { it.isHeld }?.release() }
        multicastLock = null
        executor.shutdownNow()
    }
}
