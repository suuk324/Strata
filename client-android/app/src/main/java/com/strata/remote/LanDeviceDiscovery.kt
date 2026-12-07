package com.strata.remote

import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.os.Handler
import android.os.Looper

internal data class LanHost(
    val name: String,
    val address: String,
    val fingerprint: String,
    val code: String?,
    val mac: String?,
)

@Suppress("DEPRECATION")
internal class LanDeviceDiscovery(
    private val manager: NsdManager,
    private val onChanged: (List<LanHost>) -> Unit,
) {
    private val main = Handler(Looper.getMainLooper())
    private var session: Discovery? = null

    fun start() {
        if (session != null) return
        val discovery = Discovery()
        session = discovery
        runCatching { manager.discoverServices("_lumadesk._udp.", NsdManager.PROTOCOL_DNS_SD, discovery) }
            .onFailure { session = null }
    }

    fun stop() {
        val current = session ?: return
        session = null
        runCatching { manager.stopServiceDiscovery(current) }
    }

    private inner class Discovery : NsdManager.DiscoveryListener {
        private val waiting = ArrayDeque<NsdServiceInfo>()
        private val visible = mutableSetOf<String>()
        private val hosts = linkedMapOf<String, LanHost>()
        private var resolving = false

        override fun onDiscoveryStarted(type: String) = Unit
        override fun onDiscoveryStopped(type: String) = Unit
        override fun onStopDiscoveryFailed(type: String, error: Int) = Unit

        override fun onStartDiscoveryFailed(type: String, error: Int) {
            main.post { if (session === this) stop() }
        }

        override fun onServiceFound(service: NsdServiceInfo) {
            main.post {
                if (session === this && visible.add(service.serviceName)) {
                    waiting.addLast(service)
                    resolveNext()
                }
            }
        }

        override fun onServiceLost(service: NsdServiceInfo) {
            main.post {
                if (session !== this) return@post
                visible.remove(service.serviceName)
                waiting.removeAll { it.serviceName == service.serviceName }
                if (hosts.remove(service.serviceName) != null) onChanged(hosts.values.toList())
            }
        }

        private fun resolveNext() {
            if (session !== this || resolving) return
            val next = waiting.removeFirstOrNull() ?: return
            resolving = true
            val listener = object : NsdManager.ResolveListener {
                override fun onResolveFailed(service: NsdServiceInfo, error: Int) = finish(null)
                override fun onServiceResolved(service: NsdServiceInfo) = finish(service)

                private fun finish(service: NsdServiceInfo?) {
                    main.post {
                        if (session !== this@Discovery) return@post
                        resolving = false
                        if (service != null && next.serviceName in visible) {
                            service.toHost()?.let {
                                hosts[next.serviceName] = it
                                onChanged(hosts.values.toList())
                            }
                        }
                        resolveNext()
                    }
                }
            }
            runCatching { manager.resolveService(next, listener) }.onFailure { listener.onResolveFailed(next, 0) }
        }
    }

    private fun NsdServiceInfo.toHost(): LanHost? {
        fun txt(key: String) = attributes[key]?.decodeToString()?.takeIf(String::isNotBlank)
        val fingerprint = txt("id_fp")?.uppercase()?.takeIf { Regex("[0-9A-F]{16}").matches(it) } ?: return null
        val ip = host?.takeUnless { it.isLinkLocalAddress }?.hostAddress
            ?: txt("lan_ips")?.substringBefore(',')
            ?: return null
        if (port !in 1..65535 || ip.isBlank()) return null
        return LanHost(txt("host_name") ?: serviceName, endpoint(ip, port), fingerprint, txt("device_code"), txt("mac"))
    }
}
