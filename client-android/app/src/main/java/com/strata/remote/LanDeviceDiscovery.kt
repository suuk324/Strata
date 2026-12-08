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
    private val v5RecordsByService = LinkedHashMap<String, V5ServiceRecord>()
    private val legacyPeers = LinkedHashMap<String, LegacyLanAssistPeer>()

    private data class V5ServiceRecord(
        val deviceId: String,
        val deviceCode: String,
        val hostName: String,
        val os: String,
        val gpuName: String,
        val resolution: String,
        val macAddr: String,
        val ed25519Hex: String,
        val lanIps: List<String>,
        val ipv6Addrs: List<String>,
        val meshIps: List<String>,
        val mediaPort: Int,
        val isUsb: Boolean,
    )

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
                var mergedRemainingJson: String? = null
                var updatedLegacy: List<LegacyLanAssistPeer>? = null
                synchronized(lock) {
                    val lostDevId = serviceToDeviceId.remove(key)
                    v5RecordsByService.remove(key)
                    if (lostDevId != null) {
                        val remaining = v5RecordsByService.values.filter { it.deviceId == lostDevId }
                        if (remaining.isEmpty()) {
                            removedDeviceId = lostDevId
                        } else {
                            mergedRemainingJson = buildMergedV5Payload(lostDevId, remaining)
                        }
                    }
                    if (legacyPeers.remove(key) != null) {
                        updatedLegacy = legacyPeers.values.toList()
                    }
                }
                mergedRemainingJson?.let { onInjectV5PeerJson(it) }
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
        val hostName = attrs["host_name"].orEmpty()
            .ifEmpty { attrs["name"].orEmpty() }
            .ifEmpty { resolved.serviceName }
        val os = attrs["os"].orEmpty().ifEmpty { "Windows" }
        val gpuName = attrs["gpu"].orEmpty()
        val resolution = attrs["res"].orEmpty()
        val deviceCode = attrs["device_code"].orEmpty()
        val mac = attrs["mac"].orEmpty()
        val fp = attrs["id_fp"].orEmpty()
        val txtPort = attrs["media_port"]?.toIntOrNull()?.takeIf { it in 1..65535 } ?: port

        val lanIps = LinkedHashSet<String>()
        val ipv6Addrs = LinkedHashSet<String>()
        val meshIps = LinkedHashSet<String>()
        when (hostAddr) {
            is Inet4Address -> lanIps.add(ipRaw)
            is Inet6Address -> ipv6Addrs.add(ipRaw)
            else -> lanIps.add(ipRaw)
        }
        attrs["lan_ips"]?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }?.forEach { lanIps.add(it) }
        attrs["ipv6_addrs"]?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }?.forEach { ipv6Addrs.add(it) }
        attrs["mesh_ips"]?.split(',')?.map { it.trim() }?.filter { it.isNotEmpty() }?.forEach { meshIps.add(it) }
        val isUsb = lanIps.any { isUsbRndisIp(it) }

        val isV5Service = resolved.serviceType.contains("strata-remote", ignoreCase = true) ||
            ed25519Hex.isNotEmpty() ||
            attrs["v"] == "5" ||
            attrs.containsKey("device_id") ||
            attrs.containsKey("host_id") ||
            attrs.containsKey("lan_ips")

        if (isV5Service) {
            val rec = V5ServiceRecord(
                deviceId = devId,
                deviceCode = deviceCode,
                hostName = hostName,
                os = os,
                gpuName = gpuName,
                resolution = resolution,
                macAddr = mac,
                ed25519Hex = ed25519Hex,
                lanIps = lanIps.toList(),
                ipv6Addrs = ipv6Addrs.toList(),
                meshIps = meshIps.toList(),
                mediaPort = txtPort,
                isUsb = isUsb,
            )
            val mergedPayload = synchronized(lock) {
                serviceToDeviceId[key] = devId
                v5RecordsByService[key] = rec
                val matching = v5RecordsByService.values.filter { it.deviceId == devId }
                buildMergedV5Payload(devId, matching)
            }
            onInjectV5PeerJson(mergedPayload)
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

    private fun buildMergedV5Payload(deviceId: String, records: List<V5ServiceRecord>): String {
        val lanIps = LinkedHashSet<String>()
        val ipv6Addrs = LinkedHashSet<String>()
        val meshIps = LinkedHashSet<String>()
        var deviceCode = ""
        var hostName = ""
        var os = "Windows"
        var gpuName = ""
        var resolution = ""
        var macAddr = ""
        var ed25519Hex = ""
        var mediaPort = 47990
        var isUsb = false
        for (r in records) {
            lanIps.addAll(r.lanIps)
            ipv6Addrs.addAll(r.ipv6Addrs)
            meshIps.addAll(r.meshIps)
            if (deviceCode.isEmpty() && r.deviceCode.isNotEmpty()) deviceCode = r.deviceCode
            if (hostName.isEmpty() && r.hostName.isNotEmpty()) hostName = r.hostName
            if (r.os.isNotEmpty()) os = r.os
            if (gpuName.isEmpty() && r.gpuName.isNotEmpty()) gpuName = r.gpuName
            if (resolution.isEmpty() && r.resolution.isNotEmpty()) resolution = r.resolution
            if (macAddr.isEmpty() && r.macAddr.isNotEmpty()) macAddr = r.macAddr
            if (ed25519Hex.isEmpty() && r.ed25519Hex.isNotEmpty()) ed25519Hex = r.ed25519Hex
            if (r.mediaPort > 0) mediaPort = r.mediaPort
            if (r.isUsb) isUsb = true
        }
        return JSONObject().apply {
            put("device_id", deviceId)
            if (deviceCode.isNotEmpty()) put("device_code", deviceCode)
            put("host_name", hostName.ifEmpty { deviceId })
            put("os", os)
            if (gpuName.isNotEmpty()) put("gpu_name", gpuName)
            if (resolution.isNotEmpty()) put("resolution", resolution)
            if (macAddr.isNotEmpty()) put("mac_addr", macAddr)
            if (ed25519Hex.isNotEmpty()) put("ed25519_hex", ed25519Hex)
            put("lan_ips", JSONArray(lanIps.toList()))
            put("ipv6_addrs", JSONArray(ipv6Addrs.toList()))
            put("mesh_ips", JSONArray(meshIps.toList()))
            put("media_port", mediaPort)
            put("is_usb", isUsb)
        }.toString()
    }

    private fun serviceKey(info: NsdServiceInfo): String =
        "${info.serviceType}:${info.serviceName}"

    fun close() {
        val listeners = synchronized(lock) {
            started = false
            resolveQueue.clear()
            resolving = false
            serviceToDeviceId.clear()
            v5RecordsByService.clear()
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
