package com.strata.remote

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Environment
import android.provider.OpenableColumns
import android.util.Base64
import android.view.Surface
import androidx.annotation.Keep
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.io.FileOutputStream
import java.security.MessageDigest
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.function.BooleanSupplier
import java.util.function.Consumer
import kotlin.math.roundToInt

enum class TerminalUiState {
    IDLE, OPENING, READY, UNAVAILABLE
}

data class FileTransferProgress(
    val id: String,
    val name: String,
    val isUpload: Boolean,
    val doneBytes: Long,
    val totalBytes: Long,
    val completed: Boolean = false,
    val error: String? = null,
    val savedLocalPath: String? = null,
)

data class SessionUiSnapshot(
    val target: ActiveConnectionTarget? = null,
    val active: Boolean = false,
    val phase: ConnectionPhase = ConnectionPhase.IDLE,
    val phaseDetail: String = "",
    val peerName: String = "",
    val routeLabel: String = "",
    val telemetry: HostTelemetry = HostTelemetry(),
    val decodedFps: Double = 0.0,
    val decodeLatencyMs: Double = 0.0,
    val videoWidth: Int = 1920,
    val videoHeight: Int = 1080,
    val videoHdr10: Boolean = false,
    val videoIsHevc: Boolean = true,
    val supportsHevc: Boolean = VideoDecoderCapabilities.supportsHevcHardware(),
    val supportsHdr10: Boolean = VideoDecoderCapabilities.supportsHdr10Hardware(),
    val capabilities: HostCapabilities = HostCapabilities(),
    val displays: List<DisplayInfo> = emptyList(),
    val activeDisplayIndex: Int = 0,
    val windows: List<WindowItem> = emptyList(),
    val activeWindowHwnd: String? = null,
    val hostApps: List<HostAppItem> = emptyList(),
    val privacyMode: String = "off",
    val hostMuted: Boolean = false,
    val gameImeEnglish: Boolean = false,
    val activePresetId: String? = "balanced",
    val fps: Int = 60,
    val bitrateKbps: Int = 15_000,
    val codec: String = "hevc",
    val yuv444: Boolean = false,
    val fullRange: Boolean = true,
    val hdr10: Boolean = false,
    val micState: MicUplinkState = MicUplinkState.OFF,
    val micLevel: Float = 0f,
    val noticeBanner: String? = null,
    val errorDetail: String? = null,
    // File transfer
    val remotePath: String = "",
    val remoteFiles: List<FileEntryItem> = emptyList(),
    val fileListLoading: Boolean = false,
    val fileError: String? = null,
    val activeTransfer: FileTransferProgress? = null,
    // Remote terminal
    val terminalState: TerminalUiState = TerminalUiState.IDLE,
    val terminalShell: String = "cmd",
    val terminalLines: List<String> = emptyList(),
    val terminalError: String? = null,
    // Image clipboard received preview
    val receivedClipboardImage: Bitmap? = null,
    val clipboardNotice: String? = null,
    // Legacy Android Assist session info
    val isLegacyAndroidAssist: Boolean = false,
    val legacyInputAllowed: Boolean = true,
)

class StrataSessionManager(context: Context) {
    private val appContext = context.applicationContext
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private val prefsStore = SecurePrefsStore(appContext)
    private val clipboardManager = appContext.getSystemService(ClipboardManager::class.java)

    private val _settings = MutableStateFlow(prefsStore.load())
    val settings: StateFlow<PersistedSettings> = _settings.asStateFlow()

    private val _devices = MutableStateFlow<List<MergedDeviceView>>(emptyList())
    val devices: StateFlow<List<MergedDeviceView>> = _devices.asStateFlow()

    private val _legacyLanAssistPeers = MutableStateFlow<List<LegacyLanAssistPeer>>(emptyList())
    val legacyLanAssistPeers: StateFlow<List<LegacyLanAssistPeer>> = _legacyLanAssistPeers.asStateFlow()

    private val _diagRunning = MutableStateFlow(false)
    val diagRunning: StateFlow<Boolean> = _diagRunning.asStateFlow()

    private val _diagReport = MutableStateFlow<V5DiagReport?>(null)
    val diagReport: StateFlow<V5DiagReport?> = _diagReport.asStateFlow()

    private val _session = MutableStateFlow(SessionUiSnapshot())
    val session: StateFlow<SessionUiSnapshot> = _session.asStateFlow()

    private val _assistView = MutableStateFlow(AssistCaptureService.state)
    internal val assistView: StateFlow<AssistCaptureService.AssistView> = _assistView.asStateFlow()

    private val _assistAccessibilityEnabled = MutableStateFlow(AssistGestureService.active != null)
    val assistAccessibilityEnabled: StateFlow<Boolean> = _assistAccessibilityEnabled.asStateFlow()

    private val _toastMessage = MutableStateFlow<String?>(null)
    val toastMessage: StateFlow<String?> = _toastMessage.asStateFlow()

    private var groupHandle: Long = 0L
    private var rtcHandle: Long = 0L
    private var lanDiscovery: LanDeviceDiscovery? = null
    private var networkMonitor: NetworkMonitor? = null

    private val imageReassembler = ImageClipboardReassembler()
    private val downloadStates = LinkedHashMap<String, ActiveDownload>()
    private val uploadStates = LinkedHashMap<String, ActiveUpload>()
    private var lastClipEchoText: String? = null
    @Volatile
    private var remoteTakenOverReason: String? = null
    private var micGenCounter = AtomicInteger(1)
    private var currentTermId = 1
    @Volatile
    private var pendingAutoMuteOnConnect = false

    private var legacyWorkerThread: Thread? = null
    private val legacyStopFlag = AtomicBoolean(false)

    val cursorView = HardwareCursorView(appContext)

    val videoDecoder = LowLatencyVideoDecoder(
        onSizeChanged = { w, h, hdr10, isHevc ->
            _session.update {
                it.copy(videoWidth = w, videoHeight = h, videoHdr10 = hdr10, videoIsHevc = isHevc)
            }
            touchController.videoWidth = w
            touchController.videoHeight = h
            updateCursorTransform()
        },
        onStatsSample = { fps, decodeMs ->
            _session.update { it.copy(decodedFps = fps, decodeLatencyMs = decodeMs) }
        },
        onNeedKeyframe = {
            val h = rtcHandle
            if (h != 0L) {
                StrataNative.nativeRtcRequestKeyframe(h, 0L, true)
            } else if (_session.value.isLegacyAndroidAssist) {
                runCatching { NativeClient.resetDecoder() }
            }
        },
    )

    private var audioPlayer: PcmViewerAudio? = null

    private var micEngine: MicUplinkEngine? = null

    var onKeyboardToggleRequested: (() -> Unit)? = null
    var onControlCenterToggleRequested: (() -> Unit)? = null

    val touchController = TouchAndPeripheralController(
        sendBinaryInput = { batch ->
            val h = rtcHandle
            if (h != 0L) {
                StrataNative.nativeRtcSendInputBin(h, batch)
            } else if (_session.value.isLegacyAndroidAssist) {
                sendLegacyInputFromBinaryBatch(batch)
            }
        },
        onToggleKeyboard = { onKeyboardToggleRequested?.invoke() },
        onToggleControlCenter = { onControlCenterToggleRequested?.invoke() },
        onTransformChanged = { _, _, _ -> updateCursorTransform() },
    )

    private var assistPollJob: Job? = null

    private data class ActiveDownload(
        val id: String,
        val fileName: String,
        val tempFile: File,
        val out: FileOutputStream,
        val digest: MessageDigest,
        var receivedBytes: Long,
        var totalBytes: Long,
    )

    private data class ActiveUpload(
        val id: String,
        val fileName: String,
        val uri: Uri,
        val totalSize: Long,
        var sentBytes: Long = 0L,
    )

    private val groupCallback = object : StrataCallback {
        @Keep
        override fun onEvent(kind: Int, data: ByteArray) {
            handleNativeEvent(kind, data)
        }

        @Keep
        override fun onVideoFrame(
            data: ByteArray,
            flags: Int,
            codec: Int,
            ptsUs: Long,
            width: Int,
            height: Int,
        ) {
            // Group channel does not emit video frames
        }

        @Keep
        override fun onAudioPcm(samples: ShortArray) {}
    }

    private val rtcCallback = object : StrataCallback {
        @Keep
        override fun onEvent(kind: Int, data: ByteArray) {
            handleNativeEvent(kind, data)
        }

        @Keep
        override fun onVideoFrame(
            data: ByteArray,
            flags: Int,
            codec: Int,
            ptsUs: Long,
            width: Int,
            height: Int,
        ) {
            videoDecoder.submitFrame(data, flags, codec, ptsUs, width, height)
        }

        @Keep
        override fun onAudioPcm(samples: ShortArray) {
            audioPlayer?.writeShorts(samples)
        }
    }

    init {
        touchController.touchMode = _settings.value.touchMode
        touchController.aspectMode = _settings.value.aspectMode
        touchController.pinchZoomEnabled = _settings.value.pinchZoomEnabled
        restartGroupEngine()
        startLanDiscovery()
        startNetworkMonitor()
        startAssistStatePoller()
    }

    private fun startAssistStatePoller() {
        assistPollJob = scope.launch {
            while (isActive) {
                val st = AssistCaptureService.state
                if (st != _assistView.value) {
                    _assistView.value = st
                }
                val a11y = AssistGestureService.active != null
                if (a11y != _assistAccessibilityEnabled.value) {
                    _assistAccessibilityEnabled.value = a11y
                }
                delay(250L)
            }
        }
    }

    private fun startLanDiscovery() {
        lanDiscovery?.close()
        lanDiscovery = LanDeviceDiscovery(
            appContext,
            onInjectV5PeerJson = { json ->
                val gh = groupHandle
                if (gh != 0L) StrataNative.nativeGroupInjectLanPeer(gh, json)
            },
            onRemoveV5Peer = { devId ->
                val gh = groupHandle
                if (gh != 0L) StrataNative.nativeGroupRemoveLanPeer(gh, devId)
            },
            onLegacyPeersChanged = { list ->
                _legacyLanAssistPeers.value = list
            },
        ).also { it.start() }
    }

    private fun startNetworkMonitor() {
        networkMonitor?.stop()
        networkMonitor = NetworkMonitor(appContext) {
            val rh = rtcHandle
            if (rh != 0L) {
                StrataNative.nativeRtcNetworkChanged(rh)
            }
        }.also { it.start() }
    }

    fun restartGroupEngine() {
        val old = groupHandle
        groupHandle = 0L
        if (old != 0L) {
            StrataNative.nativeGroupDestroy(old)
        }
        val s = _settings.value
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(s.workerUrl)
        val cfg = JSONObject().apply {
            put("group_code", s.groupCode)
            put("worker", cleanWorker)
            put("mqtt", s.mqttUrl)
            put("device_id", s.localDeviceId)
            put("name", android.os.Build.MODEL ?: "Android")
            put("os", "Android")
            put("ed25519_seed_b64", s.ed25519SeedB64)
        }.toString()
        groupHandle = StrataNative.nativeGroupStart(cfg, groupCallback)
        lanDiscovery?.close()
        startLanDiscovery()
    }

    fun updateSettings(transform: (PersistedSettings) -> PersistedSettings, restartGroup: Boolean = false) {
        val updated = transform(_settings.value)
        _settings.value = updated
        prefsStore.save(updated)
        touchController.touchMode = updated.touchMode
        touchController.aspectMode = updated.aspectMode
        touchController.pinchZoomEnabled = updated.pinchZoomEnabled
        updateCursorTransform()
        if (restartGroup) {
            restartGroupEngine()
        }
    }

    fun createNewGroupSpace(): String {
        val code = StrataNative.nativeGenerateCode()
        if (code.isNotBlank()) {
            updateSettings({ it.copy(groupCode = code) }, restartGroup = true)
            showToast("已创建新设备空间")
        }
        return code
    }

    fun validateGroupCode(code: String): Boolean = StrataNative.nativeValidateCode(code.trim())

    fun joinGroupSpace(code: String, workerUrl: String? = null, mqttUrl: String? = null, mergeDevices: Boolean = false) {
        val parsed = RecoveryQrParser.parse(code)
        val cleanCode = if (parsed is QrJoinPayload.GroupSpace) parsed.code else code.trim()
        val rawWorker = workerUrl ?: (parsed as? QrJoinPayload.GroupSpace)?.workerUrl
        val cleanWorker = rawWorker?.let { StrataProtocolConstants.sanitizeWorkerUrl(it) }
        val cleanMqtt = mqttUrl ?: (parsed as? QrJoinPayload.GroupSpace)?.mqttUrl
        if (!validateGroupCode(cleanCode)) {
            showToast("同步码格式不正确")
            return
        }
        if (mergeDevices) {
            // Keep custom turn/worker settings while switching active group credential seamlessly
            updateSettings(
                {
                    it.copy(
                        groupCode = cleanCode,
                        workerUrl = cleanWorker?.ifBlank { it.workerUrl } ?: it.workerUrl,
                        mqttUrl = cleanMqtt ?: it.mqttUrl,
                    )
                },
                restartGroup = true,
            )
            showToast("已加入设备空间并与本地发现设备合并")
        } else {
            updateSettings(
                {
                    it.copy(
                        groupCode = cleanCode,
                        workerUrl = cleanWorker ?: "",
                        mqttUrl = cleanMqtt ?: "",
                    )
                },
                restartGroup = true,
            )
            showToast("已切换至目标设备空间")
        }
    }

    fun leaveGroupSpace() {
        updateSettings({ it.copy(groupCode = "") }, restartGroup = true)
        showToast("已退出云端设备空间（仍保留离线局域网发现）")
    }

    fun resetIdentityKey() {
        val updated = prefsStore.resetIdentitySeed(_settings.value)
        _settings.value = updated
        restartGroupEngine()
        showToast("已重置本机密钥对")
    }

    fun removeGroupCard(deviceId: String): Boolean {
        val ok = groupHandle != 0L && StrataNative.nativeGroupRemoveCard(groupHandle, deviceId)
        showToast(if (ok) "已踢出设备并撤销信任" else "未能移除设备卡片")
        return ok
    }

    fun buildRecoveryUri(): String {
        val s = _settings.value
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(s.workerUrl)
        return if (cleanWorker.isNotEmpty()) {
            "strata://join?code=${Uri.encode(s.groupCode)}&worker=${Uri.encode(cleanWorker)}"
        } else {
            "strata://join?code=${Uri.encode(s.groupCode)}"
        }
    }

    fun sendWol(device: MergedDeviceView) {
        if (!device.allowDirect || !device.isDesktopHost) {
            showToast("移动设备或仅控制端不支持远程唤醒开机")
            return
        }
        if (device.canConnect) {
            showToast("设备当前在线，无需发送唤醒包")
            return
        }
        if (!device.wolCapable || device.macAddr.isBlank() || device.lanIps.isEmpty()) {
            showToast("仅支持有线网卡且曾同局域网记录 MAC 的离线桌面主机")
            return
        }
        scope.launch {
            val ok = WolMagicPacket.sendMagicPacket(device.macAddr, device.lanIps)
            showToast(if (ok) "已发送局域网唤醒信号至 ${device.hostName}" else "发送唤醒包失败")
        }
    }

    fun runDiagnostics() {
        if (_diagRunning.value) return
        _diagRunning.value = true
        val turnJson = _settings.value.customTurn.toTurnJson()
        val gh = groupHandle
        val ok = if (gh != 0L) {
            StrataNative.nativeGroupDiagnoseNetwork(gh, turnJson)
        } else {
            StrataNative.nativeDiagRun(turnJson, groupCallback)
        }
        if (!ok) {
            _diagRunning.value = false
            showToast("网络诊断启动失败")
        }
    }

    fun connectGroupDevice(device: MergedDeviceView, headless: Boolean = false) {
        if (!device.allowDirect) {
            showToast("该设备为仅控制端，不支持被远程控制")
            return
        }
        if (!device.canConnect) {
            showToast("设备当前离线且未在局域网在线")
            return
        }
        disconnectSession(silent = true)
        val curSettings = _settings.value
        val mode = when {
            curSettings.groupCode.isNotEmpty() -> "auto"
            device.usbReachable -> "usb"
            device.lanReachable -> "lan"
            else -> "auto"
        }
        val preferredCodec = if (_session.value.supportsHevc) "hevc" else "h264"
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val opts = JSONObject().apply {
            put("mode", mode)
            put("stream_mode", if (headless) "headless" else "stream")
            put("scene_preset", "balanced")
            put("yuv444", false)
            put("peer_id", device.deviceId)
            if (device.deviceCode.isNotEmpty()) put("device_code", device.deviceCode)
            if (device.ed25519Hex.isNotEmpty()) put("ed25519_hex", device.ed25519Hex)
            put("group_code", curSettings.groupCode)
            put("worker_url", cleanWorker)
            put("mqtt_url", curSettings.mqttUrl)
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", preferredCodec)
            if (device.lanIps.isNotEmpty() || device.ipv6Addrs.isNotEmpty() || device.meshIps.isNotEmpty()) {
                put(
                    "lan_peer",
                    JSONObject().apply {
                        put("device_id", device.deviceId)
                        if (device.deviceCode.isNotEmpty()) put("device_code", device.deviceCode)
                        put("host_name", device.hostName)
                        put("lan_ips", JSONArray(device.lanIps))
                        put("ipv6_addrs", JSONArray(device.ipv6Addrs))
                        put("mesh_ips", JSONArray(device.meshIps))
                        put("media_port", device.mediaPort)
                        if (device.ed25519Hex.isNotEmpty()) put("ed25519_hex", device.ed25519Hex)
                        put("is_usb", device.usbReachable)
                    },
                )
            }
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = !headless && curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.GroupDevice(device, headless),
            peerName = device.hostName.ifEmpty { device.deviceId },
            initialPhase = if (mode == "lan" || mode == "usb") ConnectionPhase.CONNECTING_LAN else ConnectionPhase.CONNECTING_P2P,
        )
        val h = if (headless) {
            StrataNative.nativeRtcConnectHeadless(groupHandle, opts, rtcCallback)
        } else {
            StrataNative.nativeRtcConnectV5(groupHandle, opts, rtcCallback)
        }
        handleConnectResult(h)
    }

    fun connectPinAssist(code: String, pin: String, highQuality: Boolean = true) {
        val cleanCode = code.filter { it.isDigit() }
        val cleanPin = pin.trim()
        if (cleanCode.length != 9 || cleanPin.isEmpty()) {
            showToast("请输入 9 位协助码与一次性 PIN")
            return
        }
        disconnectSession(silent = true)
        val curSettings = _settings.value
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val opts = JSONObject().apply {
            put("mode", "assist")
            put("stream_mode", "stream")
            put("scene_preset", if (highQuality) "balanced" else "cellular_5g")
            put("device_code", cleanCode)
            put("pin", cleanPin)
            put("worker_url", cleanWorker)
            put("assist_worker_url", cleanWorker)
            put("mqtt_url", curSettings.mqttUrl)
            put("assist_mqtt_url", curSettings.mqttUrl)
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", if (_session.value.supportsHevc) "hevc" else "h264")
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.PinAssist(cleanCode, cleanPin, highQuality),
            peerName = "协助码 $cleanCode",
            initialPhase = ConnectionPhase.PUNCHING_5G,
        )
        val h = StrataNative.nativeRtcConnectAssist(opts, rtcCallback)
        handleConnectResult(h)
    }

    fun connectTemporaryAssistQr(qr: QrJoinPayload.TemporaryHostAssist) {
        val cleanCode = qr.deviceCode.filter { it.isDigit() }
        val cleanPin = qr.pin.trim()
        if (cleanPin.isEmpty() || (cleanCode.length != 9 && qr.ips.isEmpty())) {
            showToast("临时协助二维码缺少连接凭证")
            return
        }
        disconnectSession(silent = true)
        val curSettings = _settings.value
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val edHex = decodePubKeyB64ToHex(qr.identityPubB64)
        val opts = JSONObject().apply {
            put("mode", "assist")
            put("stream_mode", "stream")
            put("scene_preset", "balanced")
            if (cleanCode.length == 9) put("device_code", cleanCode)
            put("pin", cleanPin)
            if (qr.hostId.isNotEmpty()) put("peer_id", qr.hostId)
            if (!edHex.isNullOrEmpty()) put("ed25519_hex", edHex)
            put("worker_url", cleanWorker)
            put("assist_worker_url", cleanWorker)
            put("mqtt_url", curSettings.mqttUrl)
            put("assist_mqtt_url", curSettings.mqttUrl)
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", if (_session.value.supportsHevc) "hevc" else "h264")
            if (qr.ips.isNotEmpty() && !edHex.isNullOrEmpty()) {
                put(
                    "lan_peer",
                    JSONObject().apply {
                        put("device_id", qr.hostId.ifEmpty { "assist-${cleanCode.ifEmpty { "lan" }}" })
                        if (cleanCode.length == 9) put("device_code", cleanCode)
                        put("host_name", qr.name.ifEmpty { "临时协助主机" })
                        put("lan_ips", JSONArray(qr.ips))
                        put("media_port", qr.port)
                        put("ed25519_hex", edHex)
                    },
                )
            }
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.TempAssistQr(
                hostId = qr.hostId,
                deviceCode = cleanCode,
                hostName = qr.name,
                ips = qr.ips,
                port = qr.port,
                pin = cleanPin,
                identityPubB64 = qr.identityPubB64,
            ),
            peerName = qr.name.ifEmpty { "临时协助 ${cleanCode.ifEmpty { qr.ips.firstOrNull().orEmpty() }}" },
            initialPhase = if (qr.ips.isNotEmpty()) ConnectionPhase.CONNECTING_LAN else ConnectionPhase.PUNCHING_5G,
        )
        // Intentionally use stateless nativeRtcConnectAssist — NEVER mutate Device Space groupHandle!
        val h = StrataNative.nativeRtcConnectAssist(opts, rtcCallback)
        handleConnectResult(h)
    }

    private fun decodePubKeyB64ToHex(b64: String): String? {
        if (b64.isBlank()) return null
        val bytes = runCatching { Base64.decode(b64.trim(), Base64.DEFAULT) }.getOrNull() ?: return null
        if (bytes.size != 32) return null
        return bytes.joinToString("") { "%02x".format(it) }
    }

    fun connectManualHost(
        host: String,
        port: Int,
        pin: String,
        token: String = "",
        headless: Boolean = false,
        savePreset: Boolean = true,
    ) {
        val cleanHost = host.trim()
        if (cleanHost.isEmpty() || port !in 1..65535) {
            showToast("请填写有效地址与端口")
            return
        }
        disconnectSession(silent = true)
        if (savePreset) {
            val preset = ManualHostPreset(
                id = "$cleanHost:$port",
                label = cleanHost,
                host = cleanHost,
                port = port,
                token = token,
            )
            updateSettings({ s ->
                val filtered = s.manualHistory.filterNot { it.id == preset.id }
                s.copy(manualHistory = listOf(preset) + filtered)
            })
        }
        val curSettings = _settings.value
        val formattedEndpoint = if (cleanHost.contains(':') && !cleanHost.startsWith("[")) {
            "[$cleanHost]:$port"
        } else {
            "$cleanHost:$port"
        }
        val matchedLan = _devices.value.firstOrNull { dev ->
            cleanHost in dev.lanIps || cleanHost in dev.ipv6Addrs || cleanHost in dev.meshIps
        }
        val opts = JSONObject().apply {
            put("mode", "manual_ip")
            put("stream_mode", if (headless) "headless" else "stream")
            put("scene_preset", "balanced")
            put("yuv444", false)
            put("manual_endpoint", formattedEndpoint)
            put("pin", pin.trim())
            if (token.trim().isNotEmpty()) put("token", token.trim())
            if (matchedLan != null) {
                if (matchedLan.deviceId.isNotEmpty()) put("peer_id", matchedLan.deviceId)
                if (matchedLan.deviceCode.isNotEmpty()) put("device_code", matchedLan.deviceCode)
                if (matchedLan.ed25519Hex.isNotEmpty()) put("ed25519_hex", matchedLan.ed25519Hex)
            }
            put("group_code", curSettings.groupCode)
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", if (_session.value.supportsHevc) "hevc" else "h264")
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = !headless && curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.ManualHost(cleanHost, port, pin, token, headless),
            peerName = "$cleanHost:$port",
            initialPhase = ConnectionPhase.CONNECTING_LAN,
        )
        val h = StrataNative.nativeRtcConnectManual(groupHandle, opts, rtcCallback)
        handleConnectResult(h)
    }

    fun connectLegacyAndroidAssist(host: String, port: Int, fingerprint: String, pin: String) {
        val cleanHost = host.trim()
        val cleanFp = fingerprint.trim().lowercase()
        val cleanPin = pin.trim()
        if (cleanHost.isEmpty() || cleanFp.length < 8 || cleanPin.isEmpty()) {
            showToast("请填写完整的安卓手机协助地址、指纹与 PIN")
            return
        }
        disconnectSession(silent = true)
        val addr = if (cleanHost.contains(":")) cleanHost else "$cleanHost:$port"
        val clientId = _settings.value.localDeviceId
        val target = ActiveConnectionTarget.LegacyAndroidAssist(cleanHost, port, cleanFp, cleanPin, clientId)
        prepareNewSessionUi(
            target = target,
            peerName = "安卓协助 ${cleanFp.take(6)}",
            initialPhase = ConnectionPhase.CONNECTING_LAN,
            isLegacy = true,
        )
        startLegacyAndroidWorker(addr, cleanFp, cleanPin, clientId)
    }

    private fun startLegacyAndroidWorker(address: String, fingerprint: String, pin: String, clientId: String) {
        legacyStopFlag.set(false)
        val reqJson = JSONObject().apply {
            put("address", address)
            put("fingerprint", fingerprint)
            put("client_id", clientId)
            put("pin", pin)
            put("use_relay", false)
            put("high_quality", true)
        }.toString()

        legacyWorkerThread = Thread({
            try {
                NativeClient.connect(
                    reqJson,
                    BooleanSupplier { legacyStopFlag.get() },
                    Consumer { msg ->
                        _session.update { it.copy(phaseDetail = msg) }
                    },
                )
                _session.update {
                    it.copy(phase = ConnectionPhase.CONNECTED, routeLabel = "安卓直连", noticeBanner = null)
                }
                while (!legacyStopFlag.get()) {
                    val events = runCatching { NativeClient.poll() }.getOrNull() ?: break
                    var off = 0
                    while (off + 5 <= events.size) {
                        val kind = events[off].toInt() and 0xFF
                        val len = ((events[off + 1].toInt() and 0xFF)) or
                            ((events[off + 2].toInt() and 0xFF) shl 8) or
                            ((events[off + 3].toInt() and 0xFF) shl 16) or
                            ((events[off + 4].toInt() and 0xFF) shl 24)
                        off += 5
                        if (len < 0 || off + len > events.size) break
                        when (kind) {
                            1 -> {
                                if (len >= 9) {
                                    var pts = 0L
                                    for (b in 0 until 8) {
                                        pts = pts or ((events[off + b].toLong() and 0xFFL) shl (8 * b))
                                    }
                                    val key = events[off + 8].toInt() != 0
                                    val h264 = events.copyOfRange(off + 9, off + len)
                                    val flags = if (key) StrataProtocolConstants.VIDEO_FLAG_KEYFRAME else 0
                                    videoDecoder.submitFrame(
                                        h264,
                                        flags,
                                        StrataProtocolConstants.VIDEO_CODEC_H264,
                                        pts,
                                        0,
                                        0,
                                    )
                                }
                            }
                            2 -> {
                                val pcm = events.copyOfRange(off, off + len)
                                audioPlayer?.write(pcm)
                            }
                            0 -> {
                                val txt = String(events, off, len, Charsets.UTF_8)
                                handleLegacyAssistJson(txt)
                            }
                        }
                        off += len
                    }
                    Thread.sleep(6)
                }
            } catch (t: Throwable) {
                if (!legacyStopFlag.get()) {
                    _session.update {
                        it.copy(
                            phase = ConnectionPhase.ERROR,
                            errorDetail = t.message ?: "连接安卓被控端失败",
                        )
                    }
                }
            } finally {
                runCatching { NativeClient.close(true) }
            }
        }, "StrataLegacyAssist").apply { start() }
    }

    private fun handleLegacyAssistJson(raw: String) {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return
        when (obj.optString("type")) {
            "started" -> {
                val w = obj.optInt("width", 720)
                val h = obj.optInt("height", 1280)
                _session.update {
                    it.copy(
                        phase = ConnectionPhase.CONNECTED,
                        videoWidth = w,
                        videoHeight = h,
                        routeLabel = "手机直连",
                    )
                }
            }
            "input" -> _session.update { it.copy(legacyInputAllowed = obj.optBoolean("enabled", true)) }
            "closed", "error" -> _session.update {
                it.copy(
                    phase = if (obj.optString("type") == "closed") ConnectionPhase.CLOSED else ConnectionPhase.ERROR,
                    errorDetail = obj.optString("message", "协助已结束"),
                )
            }
        }
    }

    private fun prepareNewSessionUi(
        target: ActiveConnectionTarget,
        peerName: String,
        initialPhase: ConnectionPhase,
        isLegacy: Boolean = false,
    ) {
        videoDecoder.resetForRecovery()
        audioPlayer?.close()
        audioPlayer = PcmViewerAudio(48_000, 2)
        cursorView.clear()
        touchController.resetZoomAndPan()
        remoteTakenOverReason = null
        _session.value = SessionUiSnapshot(
            target = target,
            active = true,
            phase = initialPhase,
            peerName = peerName,
            supportsHevc = VideoDecoderCapabilities.supportsHevcHardware(),
            supportsHdr10 = VideoDecoderCapabilities.supportsHdr10Hardware(),
            isLegacyAndroidAssist = isLegacy,
        )
    }

    private fun handleConnectResult(handle: Long) {
        if (handle == 0L) {
            audioPlayer?.close()
            audioPlayer = null
            _session.update {
                it.copy(
                    phase = ConnectionPhase.ERROR,
                    errorDetail = "未能建立串流句柄，请检查网络或配置后重试",
                )
            }
            return
        }
        rtcHandle = handle
        clipboardManager?.addPrimaryClipChangedListener(clipboardListener)
    }

    fun retryActiveConnection() {
        when (val t = _session.value.target) {
            is ActiveConnectionTarget.GroupDevice -> connectGroupDevice(t.device, t.headless)
            is ActiveConnectionTarget.PinAssist -> connectPinAssist(t.code, t.pin, t.highQuality)
            is ActiveConnectionTarget.TempAssistQr -> connectTemporaryAssistQr(
                QrJoinPayload.TemporaryHostAssist(
                    hostId = t.hostId,
                    deviceCode = t.deviceCode,
                    name = t.hostName,
                    ips = t.ips,
                    port = t.port,
                    pin = t.pin,
                    identityPubB64 = t.identityPubB64,
                ),
            )
            is ActiveConnectionTarget.ManualHost -> connectManualHost(t.host, t.port, t.pin, t.token, t.headless, false)
            is ActiveConnectionTarget.LegacyAndroidAssist ->
                connectLegacyAndroidAssist(t.host, t.port, t.fingerprint, t.pin)
            null -> Unit
        }
    }

    fun disconnectSession(silent: Boolean = false) {
        pendingAutoMuteOnConnect = false
        micEngine?.stop()
        micEngine = null
        clipboardManager?.removePrimaryClipChangedListener(clipboardListener)
        legacyStopFlag.set(true)
        runCatching { legacyWorkerThread?.interrupt() }
        legacyWorkerThread = null

        val h = rtcHandle
        rtcHandle = 0L
        if (h != 0L) {
            sendControl(JSONObject().put("type", "disconnect"), handleOverride = h)
            StrataNative.nativeRtcDisconnect(h)
            StrataNative.nativeRtcDestroy(h)
        }
        audioPlayer?.close()
        audioPlayer = null
        cursorView.clear()
        synchronized(downloadStates) {
            downloadStates.values.forEach { runCatching { it.out.close() } }
            downloadStates.clear()
        }
        synchronized(uploadStates) { uploadStates.clear() }
        if (silent) {
            _session.update { it.copy(active = false) }
        } else {
            _session.value = SessionUiSnapshot()
        }
    }

    fun attachVideoSurface(surface: Surface) {
        videoDecoder.attachSurface(surface)
        updateCursorTransform()
    }

    fun detachVideoSurface() {
        videoDecoder.detachSurface()
    }

    fun updateCursorTransform() {
        val snap = _session.value
        val s = _settings.value
        cursorView.setRenderTransform(
            videoWidth = snap.videoWidth,
            videoHeight = snap.videoHeight,
            scaleMode = s.aspectMode,
            zoom = touchController.zoom,
            panOffsetX = touchController.panX,
            panOffsetY = touchController.panY,
            shouldDisplayCursor = s.touchMode.showsRemoteCursor,
        )
    }

    fun requestKeyframe(forceIdr: Boolean = true) {
        val h = rtcHandle
        if (h != 0L) StrataNative.nativeRtcRequestKeyframe(h, 0L, forceIdr)
    }

    // Control Center Actions
    fun applyScenePreset(preset: ScenePreset?, allowToggle: Boolean = true) {
        val current = _session.value
        val shouldTurnOff = preset == null || (allowToggle && current.activePresetId == preset.id)
        if (shouldTurnOff) {
            val defaultCodec = if (current.supportsHevc) "hevc" else "h264"
            val restore1080 = current.activePresetId == ScenePreset.CELLULAR_5G.id ||
                (current.videoWidth in 1..1280)
            _session.update {
                it.copy(
                    activePresetId = "balanced",
                    fps = 60,
                    bitrateKbps = 15_000,
                    codec = defaultCodec,
                    yuv444 = false,
                    fullRange = true,
                    hdr10 = false,
                )
            }
            sendQualityUpdate(
                widthOverride = if (restore1080) 1920 else null,
                heightOverride = if (restore1080) 1080 else null,
            )
            return
        }
        val targetPreset = preset!!
        val actualCodec = if (targetPreset.codec == "hevc" && !current.supportsHevc) "h264" else targetPreset.codec
        val actualHdr = targetPreset.hdr10 && current.supportsHdr10
        val restore1080 = targetPreset.width == null &&
            (current.activePresetId == ScenePreset.CELLULAR_5G.id || current.videoWidth in 1..1280)
        _session.update {
            it.copy(
                activePresetId = targetPreset.id,
                fps = targetPreset.fps,
                bitrateKbps = targetPreset.bitrateKbps,
                codec = actualCodec,
                yuv444 = targetPreset.yuv444,
                fullRange = true,
                hdr10 = actualHdr,
            )
        }
        sendQualityUpdate(
            widthOverride = targetPreset.width ?: if (restore1080) 1920 else null,
            heightOverride = targetPreset.height ?: if (restore1080) 1080 else null,
        )
    }

    fun updateVideoQuality(
        fps: Int = _session.value.fps,
        bitrateKbps: Int = _session.value.bitrateKbps,
        codec: String = _session.value.codec,
        yuv444: Boolean = _session.value.yuv444,
        fullRange: Boolean = _session.value.fullRange,
        hdr10: Boolean = _session.value.hdr10,
    ) {
        val validCodec = if (codec == "hevc" && !_session.value.supportsHevc) "h264" else codec
        val validHdr = hdr10 && _session.value.supportsHdr10 && validCodec == "hevc"
        _session.update {
            it.copy(
                activePresetId = "balanced",
                fps = fps,
                bitrateKbps = bitrateKbps,
                codec = validCodec,
                yuv444 = yuv444,
                fullRange = fullRange,
                hdr10 = validHdr,
            )
        }
        sendQualityUpdate()
    }

    private fun sendQualityUpdate(widthOverride: Int? = null, heightOverride: Int? = null) {
        val s = _session.value
        sendControl(
            JSONObject().apply {
                put("type", "quality")
                if (widthOverride != null && widthOverride > 0) put("width", widthOverride)
                if (heightOverride != null && heightOverride > 0) put("height", heightOverride)
                put("fps", s.fps)
                put("bitrate_kbps", s.bitrateKbps)
                put("codec", s.codec)
                put("yuv444", s.yuv444)
                put("full_range", s.fullRange)
                put("hdr10", s.hdr10)
            },
        )
        requestKeyframe(true)
    }

    fun requestSourcesAndApps() {
        sendControl(JSONObject().put("type", "sources"))
        sendControl(JSONObject().put("type", "app_list_req"))
    }

    fun requestWindowThumbnails(hwnds: List<String>) {
        hwnds.take(8).forEach { hwnd ->
            sendControl(
                JSONObject().apply {
                    put("type", "thumbnail_req")
                    put("hwnd", hwnd)
                    put("max_width", 360)
                },
                stream = StrataProtocolConstants.STREAM_BULK,
            )
        }
    }

    fun switchDisplay(index: Int) {
        _session.update { it.copy(activeDisplayIndex = index, activeWindowHwnd = null) }
        sendControl(JSONObject().put("type", "display").put("index", index))
    }

    fun switchToVirtualDisplay120Hz() {
        val vdd = _session.value.displays.firstOrNull { it.isVirtual }
        if (vdd != null) {
            switchDisplay(vdd.index)
            applyScenePreset(ScenePreset.GAME_120, allowToggle = false)
            showToast("已切换至 120Hz 虚拟扩展副屏")
        } else {
            showToast("宿主机未检测到虚拟副屏驱动，请先切换显示器列表")
        }
    }

    fun selectWindow(hwnd: String?) {
        _session.update { it.copy(activeWindowHwnd = hwnd) }
        sendControl(JSONObject().put("type", "window").put("hwnd", hwnd ?: "0"))
    }

    fun launchHostApp(app: HostAppItem) {
        sendControl(
            JSONObject().apply {
                put("type", "launch_app_req")
                put("id", app.id)
                put("path", app.path)
            },
        )
    }

    fun setPrivacyMode(mode: String) {
        _session.update { it.copy(privacyMode = mode) }
        sendControl(JSONObject().put("type", "privacy").put("mode", mode))
    }

    fun toggleHostMute() {
        val next = !_session.value.hostMuted
        _session.update { it.copy(hostMuted = next) }
        sendControl(JSONObject().put("type", "host_mute").put("mute", next))
    }

    fun toggleLocalAudioMute(muted: Boolean) {
        audioPlayer?.muted = muted
    }

    fun toggleGameImeEnglish() {
        val next = !_session.value.gameImeEnglish
        _session.update { it.copy(gameImeEnglish = next) }
        sendControl(JSONObject().put("type", "game_ime_english").put("enabled", next))
    }

    fun sendCtrlAltDel() {
        sendControl(JSONObject().put("type", "send_ctrl_alt_del"))
    }

    fun lockRemotePc() {
        sendControl(JSONObject().put("type", "lock"))
    }

    fun sendPowerAction(action: String) {
        sendControl(JSONObject().put("type", "power_action").put("action", action))
    }

    fun toggleMicUplink(hasPermission: Boolean): Boolean {
        val current = micEngine
        if (current != null && current.state == MicUplinkState.ACTIVE) {
            current.stop()
            micEngine = null
            val gen = micGenCounter.incrementAndGet()
            sendControl(JSONObject().put("type", "mic_stop").put("generation", gen))
            _session.update { it.copy(micState = MicUplinkState.OFF, micLevel = 0f) }
            return false
        }
        if (!hasPermission) {
            _session.update { it.copy(micState = MicUplinkState.PERMISSION_REQUIRED) }
            return false
        }
        val gen = micGenCounter.incrementAndGet()
        sendControl(JSONObject().put("type", "mic_start").put("generation", gen))
        val engine = MicUplinkEngine(
            sendPcmFrame = { pcm, samples ->
                val h = rtcHandle
                h != 0L && StrataNative.nativeRtcSendMicPcm(h, pcm, samples)
            },
            onStateChanged = { st, err ->
                _session.update {
                    it.copy(
                        micState = st,
                        noticeBanner = err ?: it.noticeBanner,
                    )
                }
            },
            onLevelChanged = { lvl ->
                _session.update { it.copy(micLevel = lvl) }
            },
        )
        micEngine = engine
        return engine.start()
    }

    // Clipboard text & image
    fun pushClipboardTextToHost(text: String) {
        if (text.isEmpty()) return
        sendControl(JSONObject().put("type", "set_clipboard").put("text", text))
        showToast("已同步文本剪贴板到电脑")
    }

    fun pullClipboardFromHost() {
        sendControl(JSONObject().put("type", "get_clipboard"))
    }

    fun sendClipboardImageUri(uri: Uri) {
        scope.launch {
            val raw = runCatching {
                appContext.contentResolver.openInputStream(uri)?.use { it.readBytes() }
            }.getOrNull() ?: run {
                showToast("读取图片失败")
                return@launch
            }
            val bmp = BitmapFactory.decodeByteArray(raw, 0, raw.size)
            val finalBytes = if (bmp != null) {
                val out = ByteArrayOutputStream()
                bmp.compress(Bitmap.CompressFormat.PNG, 92, out)
                out.toByteArray()
            } else {
                raw
            }
            val id = UUID.randomUUID().toString().take(8)
            val chunks = ImageClipboardProtocol.splitChunks(id, finalBytes)
            chunks.forEach { msg ->
                val h = rtcHandle
                if (h != 0L) {
                    StrataNative.nativeRtcSendControlStream(h, StrataProtocolConstants.STREAM_BULK, msg)
                }
            }
            showToast("已发送图片剪贴板（${chunks.size} 个分片）")
        }
    }

    fun dismissReceivedClipboardImage() {
        _session.update { it.copy(receivedClipboardImage = null) }
    }

    // File Transfer (Stream 2)
    fun browseRemotePath(path: String) {
        if (!FilePathGuard.isSafeRelativePath(path)) return
        _session.update { it.copy(fileListLoading = true, fileError = null) }
        sendControl(
            JSONObject().put("type", "file_list_req").put("path", path),
            stream = StrataProtocolConstants.STREAM_BULK,
        )
    }

    fun downloadRemoteFile(entry: FileEntryItem) {
        if (entry.isDir) {
            browseRemotePath(entry.path)
            return
        }
        val tid = UUID.randomUUID().toString().replace("-", "").take(12)
        val safeName = FilePathGuard.sanitizeFileName(entry.name)
        val dir = appContext.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: appContext.filesDir
        val targetFile = File(dir, safeName)
        val tempFile = File(dir, "$safeName.part.$tid")
        val out = runCatching { FileOutputStream(tempFile) }.getOrNull() ?: run {
            showToast("无法创建本地下载文件")
            return
        }
        val dl = ActiveDownload(
            id = tid,
            fileName = safeName,
            tempFile = tempFile,
            out = out,
            digest = MessageDigest.getInstance("SHA-256"),
            receivedBytes = 0L,
            totalBytes = entry.sizeBytes.coerceAtLeast(1L),
        )
        synchronized(downloadStates) {
            downloadStates[tid] = dl
        }
        _session.update {
            it.copy(
                activeTransfer = FileTransferProgress(
                    id = tid,
                    name = safeName,
                    isUpload = false,
                    doneBytes = 0L,
                    totalBytes = entry.sizeBytes,
                    savedLocalPath = targetFile.absolutePath,
                ),
            )
        }
        sendControl(
            JSONObject().apply {
                put("type", "file_download_req")
                put("transfer_id", tid)
                put("remote_path", entry.path)
                put("offset", 0L)
            },
            stream = StrataProtocolConstants.STREAM_BULK,
        )
    }

    fun uploadUriToRemote(uri: Uri) {
        scope.launch {
            val meta = resolveUriMetadata(uri)
            val safeName = FilePathGuard.sanitizeFileName(meta.first)
            val size = meta.second
            val tid = UUID.randomUUID().toString().replace("-", "").take(12)
            synchronized(uploadStates) {
                uploadStates[tid] = ActiveUpload(tid, safeName, uri, size)
            }
            _session.update {
                it.copy(
                    activeTransfer = FileTransferProgress(
                        id = tid,
                        name = safeName,
                        isUpload = true,
                        doneBytes = 0L,
                        totalBytes = size,
                    ),
                )
            }
            val remoteDir = _session.value.remotePath
            sendControl(
                JSONObject().apply {
                    put("type", "file_upload_init")
                    put("transfer_id", tid)
                    put("file_name", safeName)
                    if (remoteDir.isNotBlank()) {
                        put("target_dir", remoteDir)
                    }
                    put("total_size", size)
                    put("offset", 0L)
                },
                stream = StrataProtocolConstants.STREAM_BULK,
            )

            val sha = MessageDigest.getInstance("SHA-256")
            var sent = 0L
            val chunkBuf = ByteArray(48 * 1024)
            runCatching {
                appContext.contentResolver.openInputStream(uri)?.use { input ->
                    while (true) {
                        val read = input.read(chunkBuf)
                        if (read <= 0) break
                        sha.update(chunkBuf, 0, read)
                        val b64 = Base64.encodeToString(chunkBuf, 0, read, Base64.NO_WRAP)
                        sendControl(
                            JSONObject().apply {
                                put("type", "file_chunk")
                                put("transfer_id", tid)
                                put("offset", sent)
                                put("data_b64", b64)
                            },
                            stream = StrataProtocolConstants.STREAM_BULK,
                        )
                        sent += read
                        _session.update { snap ->
                            if (snap.activeTransfer?.id == tid) {
                                snap.copy(
                                    activeTransfer = snap.activeTransfer.copy(
                                        doneBytes = sent,
                                        totalBytes = maxOf(size, sent),
                                    ),
                                )
                            } else {
                                snap
                            }
                        }
                        if (sent % (256 * 1024) < chunkBuf.size) {
                            delay(8)
                        }
                    }
                }
                val hashHex = sha.digest().joinToString("") { "%02x".format(it) }
                sendControl(
                    JSONObject().apply {
                        put("type", "file_complete")
                        put("transfer_id", tid)
                        put("total_size", sent)
                        put("sha256_hex", hashHex)
                        put("ok", true)
                    },
                    stream = StrataProtocolConstants.STREAM_BULK,
                )
            }.onFailure { err ->
                _session.update { snap ->
                    snap.copy(
                        activeTransfer = snap.activeTransfer?.copy(error = err.message ?: "上传中断"),
                    )
                }
            }
        }
    }

    // Remote Terminal (PTY Stream 1)
    fun openTerminal(shell: String = _session.value.terminalShell, cols: Int = 90, rows: Int = 28) {
        currentTermId++
        _session.update {
            it.copy(
                terminalState = TerminalUiState.OPENING,
                terminalShell = shell,
                terminalError = null,
            )
        }
        sendControl(
            JSONObject().apply {
                put("type", "terminal_open")
                put("term_id", currentTermId)
                put("cols", cols)
                put("rows", rows)
                put("shell", shell)
            },
        )
    }

    fun sendTerminalInput(text: String) {
        if (text.isEmpty()) return
        val b64 = Base64.encodeToString(text.toByteArray(Charsets.UTF_8), Base64.NO_WRAP)
        sendControl(
            JSONObject().apply {
                put("type", "terminal_data")
                put("term_id", currentTermId)
                put("data_b64", b64)
            },
        )
    }

    fun resizeTerminal(cols: Int, rows: Int) {
        sendControl(
            JSONObject().apply {
                put("type", "terminal_resize")
                put("term_id", currentTermId)
                put("cols", cols)
                put("rows", rows)
            },
        )
    }

    fun closeTerminal() {
        sendControl(JSONObject().put("type", "terminal_close").put("term_id", currentTermId))
        _session.update { it.copy(terminalState = TerminalUiState.IDLE) }
    }

    fun clearTerminalOutput() {
        _session.update { it.copy(terminalLines = emptyList()) }
    }

    private fun sendControl(
        json: JSONObject,
        stream: Int = StrataProtocolConstants.STREAM_INTERACTIVE,
        handleOverride: Long = rtcHandle,
    ): Boolean {
        if (handleOverride == 0L) return false
        return StrataNative.nativeRtcSendControlStream(handleOverride, stream, json.toString())
    }

    private val clipboardListener = ClipboardManager.OnPrimaryClipChangedListener {
        val clip = clipboardManager?.primaryClip ?: return@OnPrimaryClipChangedListener
        val text = if (clip.itemCount > 0) clip.getItemAt(0).coerceToText(appContext)?.toString() else null
        if (!text.isNullOrEmpty() && text != lastClipEchoText && rtcHandle != 0L) {
            sendControl(JSONObject().put("type", "set_clipboard").put("text", text))
        }
    }

    private fun handleNativeEvent(kind: Int, data: ByteArray) {
        when (kind) {
            StrataProtocolConstants.EVENT_DEVICES -> {
                val parsed = MergedDeviceView.parseList(String(data, Charsets.UTF_8))
                _devices.value = parsed
            }
            StrataProtocolConstants.EVENT_STATE -> {
                val st = SessionStateEvent.parse(String(data, Charsets.UTF_8)) ?: return
                val takenReason = remoteTakenOverReason ?: st.detail.takeIf { it.contains("接管") }
                if ((st.phase == ConnectionPhase.CLOSED || st.phase == ConnectionPhase.ERROR) && takenReason != null) {
                    remoteTakenOverReason = null
                    showToast(takenReason)
                    disconnectSession(silent = false)
                    return
                }
                val nextRoute = routeDisplayLabel(st.route)
                _session.update { snap ->
                    val nextPhase = st.phase
                    val err = if (nextPhase == ConnectionPhase.ERROR) st.detail.ifEmpty { "连接中断" } else null
                    snap.copy(
                        phase = nextPhase,
                        phaseDetail = st.detail,
                        routeLabel = nextRoute.ifEmpty { snap.routeLabel },
                        errorDetail = err,
                        videoWidth = if (st.width > 0) st.width else snap.videoWidth,
                        videoHeight = if (st.height > 0) st.height else snap.videoHeight,
                    )
                }
                if (st.phase == ConnectionPhase.CONNECTED && !st.isHeadless) {
                    requestSourcesAndApps()
                    pullClipboardFromHost()
                    if (pendingAutoMuteOnConnect) {
                        pendingAutoMuteOnConnect = false
                        sendControl(JSONObject().put("type", "host_mute").put("mute", true))
                        _session.update { it.copy(hostMuted = true) }
                    }
                }
            }
            StrataProtocolConstants.EVENT_TELEMETRY -> {
                val tel = HostTelemetry.parse(String(data, Charsets.UTF_8)) ?: return
                val telRouteRaw = tel.routeKind.ifEmpty { tel.route }
                val telRoute = routeDisplayLabel(telRouteRaw)
                _session.update { snap ->
                    val nextRoute = if (telRoute.isNotEmpty() &&
                        (snap.routeLabel.isEmpty() || !telRouteRaw.equals("wan", ignoreCase = true))
                    ) {
                        telRoute
                    } else {
                        snap.routeLabel
                    }
                    snap.copy(
                        telemetry = tel,
                        routeLabel = nextRoute,
                    )
                }
            }
            StrataProtocolConstants.EVENT_CURSOR -> {
                val pkt = CursorPacketParser.parse(data) ?: return
                cursorView.applyCursorPacket(pkt)
            }
            StrataProtocolConstants.EVENT_DIAG -> {
                val rep = V5DiagReport.parse(String(data, Charsets.UTF_8))
                _diagReport.value = rep
                _diagRunning.value = false
            }
            StrataProtocolConstants.EVENT_CONTROL -> {
                handleControlJson(String(data, Charsets.UTF_8))
            }
        }
    }

    private fun handleControlJson(raw: String) {
        val obj = runCatching { JSONObject(raw) }.getOrNull() ?: return
        when (obj.optString("type")) {
            "stream_started", "format" -> {
                val w = obj.optInt("width", 0)
                val h = obj.optInt("height", 0)
                val fps = obj.optInt("fps", 0)
                val kbps = obj.optInt("bitrate_kbps", 0)
                val codec = obj.optString("codec", "").lowercase()
                _session.update { snap ->
                    val nextCodec = if (codec == "hevc" || codec == "h264") codec else snap.codec
                    snap.copy(
                        videoWidth = if (w > 0) w else snap.videoWidth,
                        videoHeight = if (h > 0) h else snap.videoHeight,
                        fps = if (fps > 0) fps else snap.fps,
                        bitrateKbps = if (kbps > 0) kbps else snap.bitrateKbps,
                        codec = nextCodec,
                        videoIsHevc = nextCodec == "hevc",
                        yuv444 = if (obj.has("yuv444")) obj.optBoolean("yuv444", snap.yuv444) else snap.yuv444,
                        fullRange = if (obj.has("full_range")) obj.optBoolean("full_range", snap.fullRange) else snap.fullRange,
                        hdr10 = if (obj.has("hdr10")) obj.optBoolean("hdr10", snap.hdr10) else snap.hdr10,
                        videoHdr10 = if (obj.has("hdr10")) obj.optBoolean("hdr10", snap.videoHdr10) else snap.videoHdr10,
                    )
                }
            }
            "capabilities" -> {
                val caps = HostCapabilities.parse(obj)
                _session.update { it.copy(capabilities = caps) }
            }
            "host_state" -> {
                _session.update {
                    it.copy(
                        privacyMode = obj.optString("privacy_mode", obj.optString("privacy", it.privacyMode)),
                        hostMuted = obj.optBoolean("host_mute_enabled", obj.optBoolean("host_mute", it.hostMuted)),
                        gameImeEnglish = obj.optBoolean("game_ime_english", it.gameImeEnglish),
                        activeDisplayIndex = obj.optInt("display", it.activeDisplayIndex),
                    )
                }
            }
            "sources" -> {
                val dArr = obj.optJSONArray("displays")
                val displays = mutableListOf<DisplayInfo>()
                if (dArr != null) {
                    for (i in 0 until dArr.length()) {
                        val d = dArr.optJSONObject(i) ?: continue
                        val name = d.optString("name", "显示器 ${i + 1}")
                        val lower = name.lowercase()
                        displays.add(
                            DisplayInfo(
                                index = d.optInt("index", i),
                                name = name,
                                width = d.optInt("width", 1920),
                                height = d.optInt("height", 1080),
                                isPrimary = d.optBoolean("primary", i == 0),
                                isVirtual = lower.contains("virtual") || lower.contains("vdd") || name.contains("虚拟") || lower.contains("idd"),
                            ),
                        )
                    }
                }
                val wArr = obj.optJSONArray("windows")
                val windows = mutableListOf<WindowItem>()
                if (wArr != null) {
                    for (i in 0 until wArr.length()) {
                        val w = wArr.optJSONObject(i) ?: continue
                        windows.add(
                            WindowItem(
                                hwnd = w.opt("hwnd")?.toString().orEmpty(),
                                title = w.optString("title", "窗口"),
                                processName = w.optString("process", ""),
                            ),
                        )
                    }
                }
                _session.update { it.copy(displays = displays, windows = windows) }
            }
            "thumbnail_resp" -> {
                val hwnd = obj.opt("hwnd")?.toString().orEmpty()
                val b64 = obj.optString("jpeg_b64", obj.optString("data_b64", ""))
                if (hwnd.isNotEmpty() && b64.isNotEmpty()) {
                    _session.update { snap ->
                        snap.copy(
                            windows = snap.windows.map {
                                if (it.hwnd == hwnd) it.copy(thumbnailB64 = b64) else it
                            },
                        )
                    }
                }
            }
            "app_list_resp" -> {
                val arr = obj.optJSONArray("apps") ?: return
                val apps = mutableListOf<HostAppItem>()
                for (i in 0 until arr.length()) {
                    val a = arr.optJSONObject(i) ?: continue
                    apps.add(
                        HostAppItem(
                            id = a.optString("id", "$i"),
                            name = a.optString("name", "应用"),
                            path = a.optString("path", ""),
                        ),
                    )
                }
                _session.update { it.copy(hostApps = apps) }
            }
            "privacy" -> _session.update { it.copy(privacyMode = obj.optString("mode", "off")) }
            "host_mute" -> _session.update {
                it.copy(hostMuted = obj.optBoolean("muted", obj.optBoolean("mute", false)))
            }
            "mic_status" -> {
                val active = obj.optBoolean("active", false)
                val reason = obj.optString("reason", obj.optString("message", ""))
                if (!active && reason.isNotEmpty()) {
                    _session.update {
                        it.copy(
                            micState = MicUplinkState.ERROR,
                            noticeBanner = reason,
                        )
                    }
                }
            }
            "notice" -> {
                val msg = obj.optString("message", obj.optString("text", ""))
                if (msg.isNotEmpty()) _session.update { it.copy(noticeBanner = msg) }
            }
            "route_drain" -> {
                _session.update { it.copy(noticeBanner = "已无感升级为直连通道") }
            }
            "session_taken_over" -> {
                val reason = obj.optString("reason", "连接已被设备空间内其他设备接管")
                    .ifEmpty { "连接已被设备空间内其他设备接管" }
                remoteTakenOverReason = reason
                showToast(reason)
                disconnectSession(silent = false)
            }
            "clipboard" -> {
                val txt = obj.optString("text", "")
                if (txt.isNotEmpty() && txt != lastClipEchoText) {
                    lastClipEchoText = txt
                    clipboardManager?.setPrimaryClip(ClipData.newPlainText("Strata", txt))
                    _session.update { it.copy(clipboardNotice = "已同步电脑剪贴板") }
                }
            }
            "image_clipboard" -> {
                val id = obj.optString("id", "img")
                val idx = obj.optInt("index", 0)
                val total = obj.optInt("total", 1)
                val b64 = obj.optString("data_b64", "")
                val raw = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val full = imageReassembler.feed(id, idx, total, raw) ?: return
                val bmp = BitmapFactory.decodeByteArray(full, 0, full.size) ?: return
                _session.update { it.copy(receivedClipboardImage = bmp) }
            }
            "file_list_resp" -> {
                val path = obj.optString("path", "")
                val err = obj.optString("error", "").ifEmpty { null }
                val arr = obj.optJSONArray("entries")
                val items = mutableListOf<FileEntryItem>()
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val e = arr.optJSONObject(i) ?: continue
                        val modUnix = e.optLong("modified_unix", 0L)
                        val modStr = e.optString("modified", "").ifEmpty {
                            if (modUnix > 0L) {
                                java.text.SimpleDateFormat("MM-dd HH:mm", java.util.Locale.getDefault())
                                    .format(java.util.Date(modUnix * 1000L))
                            } else {
                                ""
                            }
                        }
                        items.add(
                            FileEntryItem(
                                name = e.optString("name", ""),
                                path = e.optString("path", ""),
                                isDir = e.optBoolean("is_dir", false),
                                sizeBytes = e.optLong("size", 0L),
                                modifiedAt = modStr,
                            ),
                        )
                    }
                }
                _session.update {
                    it.copy(
                        remotePath = path,
                        remoteFiles = items,
                        fileListLoading = false,
                        fileError = err,
                    )
                }
            }
            "file_chunk" -> {
                val tid = obj.optString("transfer_id", "")
                val b64 = obj.optString("data_b64", "")
                val raw = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val dl = synchronized(downloadStates) { downloadStates[tid] } ?: return
                runCatching {
                    dl.out.write(raw)
                    dl.digest.update(raw)
                    dl.receivedBytes += raw.size
                }
                _session.update { snap ->
                    if (snap.activeTransfer?.id == tid) {
                        snap.copy(
                            activeTransfer = snap.activeTransfer.copy(doneBytes = dl.receivedBytes),
                        )
                    } else {
                        snap
                    }
                }
            }
            "file_chunk_ack" -> {
                val tid = obj.optString("transfer_id", "")
                val offset = obj.optLong("offset", 0L)
                _session.update { snap ->
                    if (snap.activeTransfer?.id == tid) {
                        snap.copy(activeTransfer = snap.activeTransfer.copy(doneBytes = offset))
                    } else {
                        snap
                    }
                }
            }
            "file_complete" -> {
                val tid = obj.optString("transfer_id", "")
                val ok = obj.optBoolean("ok", false)
                val err = obj.optString("error", "").ifEmpty { null }
                val expectedSha = obj.optString("sha256_hex", "")
                val dl = synchronized(downloadStates) { downloadStates.remove(tid) }
                if (dl != null) {
                    runCatching { dl.out.close() }
                    val actualSha = dl.digest.digest().joinToString("") { "%02x".format(it) }
                    val shaMatch = expectedSha.isEmpty() || expectedSha.equals(actualSha, ignoreCase = true)
                    val finalPath = dl.tempFile.name.substringBefore(".part.")
                    val finalFile = File(dl.tempFile.parentFile, finalPath)
                    if (ok && shaMatch) {
                        dl.tempFile.renameTo(finalFile)
                    } else {
                        dl.tempFile.delete()
                    }
                    _session.update { snap ->
                        snap.copy(
                            activeTransfer = FileTransferProgress(
                                id = tid,
                                name = dl.fileName,
                                isUpload = false,
                                doneBytes = dl.receivedBytes,
                                totalBytes = dl.receivedBytes,
                                completed = ok && shaMatch,
                                error = err ?: if (!shaMatch) "SHA-256 校验未通过" else null,
                                savedLocalPath = if (ok && shaMatch) finalFile.absolutePath else null,
                            ),
                        )
                    }
                } else {
                    synchronized(uploadStates) { uploadStates.remove(tid) }
                    _session.update { snap ->
                        if (snap.activeTransfer?.id == tid) {
                            snap.copy(
                                activeTransfer = snap.activeTransfer.copy(
                                    completed = ok,
                                    error = err,
                                ),
                            )
                        } else {
                            snap
                        }
                    }
                }
            }
            "terminal_status" -> {
                val st = obj.optString("state", "")
                val err = obj.optString("message", obj.optString("error", "")).ifEmpty { null }
                _session.update {
                    it.copy(
                        terminalState = when (st) {
                            "ready" -> TerminalUiState.READY
                            "rejected", "closed", "error", "unavailable" -> TerminalUiState.UNAVAILABLE
                            else -> it.terminalState
                        },
                        terminalError = if (st == "ready") null else err,
                    )
                }
            }
            "terminal_opened" -> _session.update { it.copy(terminalState = TerminalUiState.READY) }
            "terminal_error" -> _session.update {
                it.copy(
                    terminalState = TerminalUiState.UNAVAILABLE,
                    terminalError = obj.optString("error", "终端启动失败"),
                )
            }
            "terminal_data" -> {
                val b64 = obj.optString("data_b64", "")
                val raw = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val text = String(raw, Charsets.UTF_8)
                appendTerminalText(text)
            }
        }
    }

    private fun appendTerminalText(rawChunk: String) {
        // Strip ANSI CSI sequences cleanly so output is legible in monospace Compose LazyColumn
        val cleaned = rawChunk.replace(Regex("\u001B\\[[;?0-9]*[ -/]*[@-~]"), "")
            .replace("\r\n", "\n")
            .replace("\r", "\n")
        _session.update { snap ->
            val current = snap.terminalLines.toMutableList()
            val lines = cleaned.split('\n')
            if (current.isEmpty()) {
                current.addAll(lines)
            } else {
                current[current.lastIndex] = current.last() + lines.first()
                if (lines.size > 1) {
                    current.addAll(lines.drop(1))
                }
            }
            val trimmed = if (current.size > 800) current.takeLast(800) else current
            snap.copy(terminalLines = trimmed)
        }
    }

    private fun sendLegacyInputFromBinaryBatch(batch: ByteArray) {
        if (batch.isEmpty()) return
        val count = batch[0].toInt() and 0xFF
        var pos = 1
        val outArr = JSONArray()
        for (i in 0 until count) {
            if (pos >= batch.size) break
            val kind = batch[pos++].toInt() and 0xFF
            when (kind) {
                1 -> {
                    if (pos + 4 > batch.size) break
                    val x = (batch[pos].toInt() and 0xFF) or ((batch[pos + 1].toInt() and 0xFF) shl 8)
                    val y = (batch[pos + 2].toInt() and 0xFF) or ((batch[pos + 3].toInt() and 0xFF) shl 8)
                    pos += 4
                    runCatching { NativeClient.movePointer(x, y) }
                }
                3 -> {
                    if (pos + 2 > batch.size) break
                    val btn = batch[pos].toInt() and 0xFF
                    val down = batch[pos + 1].toInt() != 0
                    pos += 2
                    outArr.put(JSONObject().put("type", "mouse_button").put("button", btn).put("down", down))
                }
                else -> break
            }
        }
        if (outArr.length() > 0) {
            runCatching {
                NativeClient.sendInput(outArr.toString().toByteArray(Charsets.UTF_8))
            }
        }
    }

    private fun resolveUriMetadata(uri: Uri): Pair<String, Long> {
        var name = uri.lastPathSegment ?: "upload.bin"
        var size = 0L
        runCatching {
            appContext.contentResolver.query(uri, null, null, null, null)?.use { c ->
                val nameCol = c.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                val sizeCol = c.getColumnIndex(OpenableColumns.SIZE)
                if (c.moveToFirst()) {
                    if (nameCol >= 0) name = c.getString(nameCol) ?: name
                    if (sizeCol >= 0) size = c.getLong(sizeCol)
                }
            }
        }
        return name to size
    }

    fun clearNoticeBanner() {
        _session.update { it.copy(noticeBanner = null) }
    }

    fun showToast(msg: String) {
        _toastMessage.value = msg
    }

    fun consumeToast() {
        _toastMessage.value = null
    }

    fun shutdown() {
        assistPollJob?.cancel()
        disconnectSession(silent = true)
        networkMonitor?.stop()
        lanDiscovery?.close()
        videoDecoder.release()
        val gh = groupHandle
        groupHandle = 0L
        if (gh != 0L) StrataNative.nativeGroupDestroy(gh)
    }
}
