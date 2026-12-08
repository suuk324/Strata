package com.strata.remote

import org.json.JSONArray
import org.json.JSONObject

object StrataProtocolConstants {
    const val EVENT_DEVICES = 1
    const val EVENT_STATE = 2
    const val EVENT_CONTROL = 3
    const val EVENT_TELEMETRY = 4
    const val EVENT_CURSOR = 5
    const val EVENT_DIAG = 6

    const val VIDEO_FLAG_KEYFRAME = 1
    const val VIDEO_FLAG_FULL_RANGE = 2
    const val VIDEO_FLAG_HDR10 = 4
    const val VIDEO_FLAG_YUV444 = 8

    const val VIDEO_CODEC_H264 = 1
    const val VIDEO_CODEC_HEVC = 2

    const val STREAM_INTERACTIVE = 1
    const val STREAM_BULK = 2

    const val DEFAULT_WORKER_URL = "https://signal.strata.example"
}

enum class DeviceSource(val wire: String) {
    GROUP_AND_LAN("group+lan"),
    GROUP("group"),
    LAN("lan");

    val hasGroup: Boolean get() = this == GROUP_AND_LAN || this == GROUP
    val hasLan: Boolean get() = this == GROUP_AND_LAN || this == LAN

    companion object {
        fun fromWire(value: String): DeviceSource = when (value.lowercase()) {
            "group+lan" -> GROUP_AND_LAN
            "group" -> GROUP
            else -> LAN
        }
    }
}

data class MergedDeviceView(
    val deviceId: String,
    val deviceCode: String = "",
    val hostName: String = "",
    val os: String = "Windows",
    val gpuName: String = "",
    val resolution: String = "",
    val macAddr: String = "",
    val identityPubB64: String = "",
    val ed25519Hex: String = "",
    val online: Boolean = false,
    val allowDirect: Boolean = true,
    val lanReachable: Boolean = false,
    val usbReachable: Boolean = false,
    val wolCapable: Boolean = false,
    val source: DeviceSource = DeviceSource.LAN,
    val lanIps: List<String> = emptyList(),
    val ipv6Addrs: List<String> = emptyList(),
    val meshIps: List<String> = emptyList(),
    val mediaPort: Int = 55000,
    val updatedAt: Long = 0L,
) {
    val id: String get() = deviceId
    val canConnect: Boolean get() = online || lanReachable || usbReachable
    val isUsbDirect: Boolean get() = usbReachable
    val preferredAddressLabel: String?
        get() = lanIps.firstOrNull() ?: ipv6Addrs.firstOrNull() ?: meshIps.firstOrNull()

    val isDesktopHost: Boolean
        get() {
            val lower = os.lowercase()
            return lower.contains("win") || lower.contains("mac") || lower.contains("linux")
        }

    val routeBadgeLabel: String?
        get() = when {
            usbReachable -> "USB 直连"
            lanReachable -> "局域网直连"
            online -> "云端在线"
            else -> null
        }

    companion object {
        fun parseList(rawJson: String): List<MergedDeviceView> {
            val arr = runCatching { JSONArray(rawJson) }.getOrNull() ?: return emptyList()
            val list = ArrayList<MergedDeviceView>(arr.length())
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                list.add(fromJson(obj))
            }
            return list
        }

        fun fromJson(obj: JSONObject): MergedDeviceView = MergedDeviceView(
            deviceId = obj.optString("device_id", ""),
            deviceCode = obj.optString("device_code", ""),
            hostName = obj.optString("host_name", ""),
            os = obj.optString("os", "Windows"),
            gpuName = obj.optString("gpu_name", ""),
            resolution = obj.optString("resolution", ""),
            macAddr = obj.optString("mac_addr", ""),
            identityPubB64 = obj.optString("identity_pub_b64", ""),
            ed25519Hex = obj.optString("ed25519_hex", ""),
            online = obj.optBoolean("online", false),
            allowDirect = obj.optBoolean("allow_direct", true),
            lanReachable = obj.optBoolean("lan_reachable", false),
            usbReachable = obj.optBoolean("usb_reachable", false),
            wolCapable = obj.optBoolean("wol_capable", false),
            source = DeviceSource.fromWire(obj.optString("source", "lan")),
            lanIps = obj.optStringList("lan_ips"),
            ipv6Addrs = obj.optStringList("ipv6_addrs"),
            meshIps = obj.optStringList("mesh_ips"),
            mediaPort = obj.optInt("media_port", 55000),
            updatedAt = obj.optLong("updated_at", 0L),
        )
    }
}

enum class ConnectionPhase {
    IDLE,
    CONNECTING_LAN,
    CONNECTING_P2P,
    PUNCHING_5G,
    RELAY,
    CONNECTED,
    RECONNECTING,
    ERROR,
    CLOSED;

    companion object {
        fun fromWire(value: String): ConnectionPhase = when (value.lowercase()) {
            "connecting_lan" -> CONNECTING_LAN
            "connecting_p2p" -> CONNECTING_P2P
            "punching_5g" -> PUNCHING_5G
            "relay", "connecting_relay" -> RELAY
            "connected" -> CONNECTED
            "reconnecting" -> RECONNECTING
            "error", "failed" -> ERROR
            "closed", "disconnected" -> CLOSED
            else -> IDLE
        }
    }

    val stageIndex: Int
        get() = when (this) {
            IDLE -> 0
            CONNECTING_LAN -> 1
            CONNECTING_P2P -> 2
            PUNCHING_5G -> 3
            RELAY, RECONNECTING -> 4
            CONNECTED -> 5
            ERROR, CLOSED -> 0
        }

    val displayTitle: String
        get() = when (this) {
            IDLE -> "等待发起连接"
            CONNECTING_LAN -> "正在尝试局域网直连…"
            CONNECTING_P2P -> "正在尝试点对点直连…"
            PUNCHING_5G -> "正在尝试 5G / 移动网络穿透…"
            RELAY -> "正在启用中转通道并持续尝试直连提升…"
            CONNECTED -> "已连接"
            RECONNECTING -> "网络波动，正在恢复连接…"
            ERROR -> "连接未成功"
            CLOSED -> "会话已结束"
        }
}

data class SessionStateEvent(
    val phase: ConnectionPhase,
    val route: String = "",
    val detail: String = "",
    val sessionId: String = "",
    val peerId: String = "",
    val mode: String = "stream",
    val width: Int = 0,
    val height: Int = 0,
    val fps: Int = 0,
    val codec: String = "",
) {
    val isHeadless: Boolean get() = mode.equals("headless", ignoreCase = true)

    companion object {
        fun parse(rawJson: String): SessionStateEvent? {
            val obj = runCatching { JSONObject(rawJson) }.getOrNull() ?: return null
            return SessionStateEvent(
                phase = ConnectionPhase.fromWire(obj.optString("state", "idle")),
                route = obj.optString("route", ""),
                detail = obj.optString("detail", ""),
                sessionId = obj.optString("session_id", ""),
                peerId = obj.optString("peer_id", ""),
                mode = obj.optString("mode", "stream"),
                width = obj.optInt("width", 0),
                height = obj.optInt("height", 0),
                fps = obj.optInt("fps", 0),
                codec = obj.optString("codec", ""),
            )
        }
    }
}

data class HostTelemetry(
    val route: String = "",
    val routeKind: String = "",
    val routeRaw: String = "",
    val rttMs: Int = 0,
    val jitterMs: Double = 0.0,
    val fps: Double = 0.0,
    val bitrateKbps: Int = 0,
    val lossPct: Double = 0.0,
    val fecRecovered: Long = 0L,
    val nackRetransmits: Long = 0L,
    val rfiSent: Long = 0L,
    val codec: String = "",
    val resolution: String = "",
    val upgrading: Boolean = false,
) {
    companion object {
        fun parse(rawJson: String): HostTelemetry? {
            val obj = runCatching { JSONObject(rawJson) }.getOrNull() ?: return null
            return HostTelemetry(
                route = obj.optString("route", ""),
                routeKind = obj.optString("route_kind", ""),
                routeRaw = obj.optString("route_raw", ""),
                rttMs = obj.optInt("rtt_ms", 0),
                jitterMs = obj.optDouble("jitter_ms", 0.0),
                fps = obj.optDouble("fps", 0.0),
                bitrateKbps = obj.optInt("bitrate_kbps", 0),
                lossPct = obj.optDouble("loss_pct", 0.0),
                fecRecovered = obj.optLong("fec_recovered", 0L),
                nackRetransmits = obj.optLong("nack_retransmits", 0L),
                rfiSent = obj.optLong("rfi_sent", 0L),
                codec = obj.optString("codec", ""),
                resolution = obj.optString("resolution", ""),
                upgrading = obj.optBoolean("upgrading", false),
            )
        }
    }
}

data class DiagCheckItem(
    val name: String,
    val ok: Boolean,
    val summary: String,
    val advice: String,
)

data class V5DiagReport(
    val summary: String,
    val natLabel: String,
    val ipv6Available: Boolean,
    val lanDiscoveryOk: Boolean,
    val p2pEstimatedRate: String,
    val advice: String,
    val checks: List<DiagCheckItem>,
    val updatedAtMs: Long = System.currentTimeMillis(),
) {
    companion object {
        fun parse(rawJson: String): V5DiagReport? {
            val obj = runCatching { JSONObject(rawJson) }.getOrNull() ?: return null
            val checksArr = obj.optJSONArray("checks")
            val items = mutableListOf<DiagCheckItem>()
            if (checksArr != null) {
                for (i in 0 until checksArr.length()) {
                    val c = checksArr.optJSONObject(i) ?: continue
                    items.add(
                        DiagCheckItem(
                            name = c.optString("name", ""),
                            ok = c.optBoolean("ok", false),
                            summary = c.optString("summary", ""),
                            advice = c.optString("advice", ""),
                        ),
                    )
                }
            }
            return V5DiagReport(
                summary = obj.optString("summary", "网络诊断完成"),
                natLabel = obj.optString("nat_label", obj.optString("nat_type", "未知")),
                ipv6Available = obj.optBoolean("ipv6_available", false),
                lanDiscoveryOk = obj.optBoolean("lan_discovery_ok", true),
                p2pEstimatedRate = obj.optString("p2p_estimated_rate", "—"),
                advice = obj.optString("advice", ""),
                checks = items,
            )
        }
    }
}

data class HostCapabilities(
    val vdd: Boolean = false,
    val hdr: Boolean = false,
    val yuv444: Boolean = false,
    val hevc: Boolean = true,
    val av1: Boolean = false,
    val privacy: Boolean = false,
    val windowCapture: Boolean = false,
    val fileTransfer: Boolean = true,
    val terminal: Boolean = true,
    val micUplink: Boolean = true,
    val gameIme: Boolean = false,
) {
    companion object {
        fun parse(obj: JSONObject): HostCapabilities = HostCapabilities(
            vdd = obj.optBoolean("vdd", false),
            hdr = obj.optBoolean("hdr", false),
            yuv444 = obj.optBoolean("yuv444", false),
            hevc = obj.optBoolean("hevc", true),
            av1 = obj.optBoolean("av1", false),
            privacy = obj.optBoolean("privacy", false),
            windowCapture = obj.optBoolean("window_capture", false),
            fileTransfer = obj.optBoolean("file_transfer", true),
            terminal = obj.optBoolean("terminal", true),
            micUplink = obj.optBoolean("mic_uplink", true),
            gameIme = obj.optBoolean("game_ime", false),
        )
    }
}

data class DisplayInfo(
    val index: Int,
    val name: String,
    val width: Int,
    val height: Int,
    val isPrimary: Boolean,
    val isVirtual: Boolean,
)

data class WindowItem(
    val hwnd: String,
    val title: String,
    val processName: String = "",
    val thumbnailB64: String? = null,
)

data class HostAppItem(
    val id: String,
    val name: String,
    val path: String = "",
)

data class FileEntryItem(
    val name: String,
    val path: String,
    val isDir: Boolean,
    val sizeBytes: Long,
    val modifiedAt: String = "",
)

data class CustomTurnConfig(
    val enabled: Boolean = false,
    val urls: List<String> = emptyList(),
    val username: String = "",
    val credential: String = "",
) {
    fun toTurnJson(): String? {
        if (!enabled || urls.isEmpty()) return null
        return JSONObject().apply {
            put("urls", JSONArray(urls))
            put("username", username)
            put("credential", credential)
        }.toString()
    }
}

enum class ScenePreset(
    val id: String,
    val title: String,
    val subtitle: String,
    val fps: Int,
    val bitrateKbps: Int,
    val codec: String,
    val yuv444: Boolean,
    val hdr10: Boolean,
) {
    OFFICE_444("office_444", "办公 4:4:4", "无损色彩文字清晰 · 60fps", 60, 20_000, "hevc", true, false),
    GAME_120("game_120", "游戏 120Hz", "极速低延迟 · 40Mbps", 120, 40_000, "hevc", false, false),
    CELLULAR_5G("cellular_5g", "5G 省流", "稳定流畅 · 4Mbps 720p", 30, 4_000, "hevc", false, false),
    HDR_CINEMA("hdr_cinema", "HDR 观影", "10-bit BT.2020 · 25Mbps", 60, 25_000, "hevc", false, true);
}

enum class TouchControlMode(val id: String, val label: String) {
    TRACKPAD("trackpad", "触控板指针"),
    DIRECT_TOUCH("direct_touch", "触屏直点"),
    TABLET_MULTI("tablet_multi", "多点触控"),
    GAME_MOUSE("game_mouse", "相对视角");

    val showsRemoteCursor: Boolean
        get() = this == TRACKPAD || this == GAME_MOUSE
}

enum class AspectScaleMode(val id: String, val label: String) {
    FIT("fit", "自适应黑边"),
    FILL("fill", "铺满屏幕");
}

enum class ThemePreference(val id: String, val label: String) {
    SYSTEM("system", "跟随系统"),
    DARK("dark", "深色质感"),
    LIGHT("light", "浅色纯净");
}

sealed class ActiveConnectionTarget {
    data class GroupDevice(
        val device: MergedDeviceView,
        val headless: Boolean = false,
    ) : ActiveConnectionTarget()

    data class PinAssist(
        val code: String,
        val pin: String,
        val highQuality: Boolean = true,
    ) : ActiveConnectionTarget()

    data class ManualHost(
        val host: String,
        val port: Int,
        val pin: String,
        val token: String = "",
        val headless: Boolean = false,
    ) : ActiveConnectionTarget()

    data class LegacyAndroidAssist(
        val host: String,
        val port: Int,
        val fingerprint: String,
        val pin: String,
        val clientId: String,
    ) : ActiveConnectionTarget()
}

private fun JSONObject.optStringList(key: String): List<String> {
    val arr = optJSONArray(key) ?: return emptyList()
    val result = ArrayList<String>(arr.length())
    for (i in 0 until arr.length()) {
        val v = arr.optString(i, "")
        if (v.isNotEmpty()) result.add(v)
    }
    return result
}
