package com.strata.remote

import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.MediaScannerConnection
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Base64
import android.view.PixelCopy
import android.view.Surface
import android.view.View
import androidx.annotation.Keep
import androidx.core.content.FileProvider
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
import java.lang.ref.WeakReference
import java.security.MessageDigest
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.function.BooleanSupplier
import java.util.function.Consumer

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
    val paused: Boolean = false,
    val error: String? = null,
    val savedLocalPath: String? = null,
)

data class StreamStatsSnapshot(
    val telemetry: HostTelemetry = HostTelemetry(),
    val decodedFps: Double = 0.0,
    val decodeLatencyMs: Double = 0.0,
)

data class SessionUiSnapshot(
    val target: ActiveConnectionTarget? = null,
    val active: Boolean = false,
    val phase: ConnectionPhase = ConnectionPhase.IDLE,
    val phaseDetail: String = "",
    val peerName: String = "",
    val routeLabel: String = "",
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
    val noticeBanner: String? = null,
    val errorDetail: String? = null,
    val requiresPin: Boolean = false,
    // Control-truth-source mirrors for Compose binding
    val viewOnly: Boolean = false,
    val hostAllowInputControl: Boolean = true,
    val isForegroundActive: Boolean = true,
    val inPipMode: Boolean = false,
    val canControl: Boolean = false,
    // File transfer
    val remotePath: String = "",
    val hostFileSaveDir: String = "",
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
    private val mainHandler = Handler(Looper.getMainLooper())
    private val prefsStore = SecurePrefsStore(appContext)
    private val clipboardManager = appContext.getSystemService(ClipboardManager::class.java)

    private val _settings = MutableStateFlow(prefsStore.load())
    val settings: StateFlow<PersistedSettings> = _settings.asStateFlow()

    private val _devices = MutableStateFlow<List<MergedDeviceView>>(emptyList())
    val devices: StateFlow<List<MergedDeviceView>> = _devices.asStateFlow()

    private val _legacyLanAssistPeers = MutableStateFlow<List<LegacyLanAssistPeer>>(emptyList())
    val legacyLanAssistPeers: StateFlow<List<LegacyLanAssistPeer>> = _legacyLanAssistPeers.asStateFlow()

    private val _hubStatus = MutableStateFlow<HubStatus?>(null)
    val hubStatus: StateFlow<HubStatus?> = _hubStatus.asStateFlow()

    private val _isTestingWorker = MutableStateFlow(false)
    val isTestingWorker: StateFlow<Boolean> = _isTestingWorker.asStateFlow()

    private val _workerTestResult = MutableStateFlow<WorkerTestResult?>(null)
    val workerTestResult: StateFlow<WorkerTestResult?> = _workerTestResult.asStateFlow()

    private val _diagRunning = MutableStateFlow(false)
    val diagRunning: StateFlow<Boolean> = _diagRunning.asStateFlow()

    private val _diagReport = MutableStateFlow<V5DiagReport?>(null)
    val diagReport: StateFlow<V5DiagReport?> = _diagReport.asStateFlow()

    private val _session = MutableStateFlow(SessionUiSnapshot())
    val session: StateFlow<SessionUiSnapshot> = _session.asStateFlow()

    private val _streamStats = MutableStateFlow(StreamStatsSnapshot())
    val streamStats: StateFlow<StreamStatsSnapshot> = _streamStats.asStateFlow()

    private val _micLevel = MutableStateFlow(0f)
    val micLevel: StateFlow<Float> = _micLevel.asStateFlow()

    val appUpdater = AppUpdater(appContext)
    private val gamepadHaptics = GamepadHapticsController()

    private val _viewOnly = MutableStateFlow(false)
    val viewOnly: StateFlow<Boolean> = _viewOnly.asStateFlow()

    private val _canControl = MutableStateFlow(false)
    val canControl: StateFlow<Boolean> = _canControl.asStateFlow()

    private val _pinPromptRequest = MutableStateFlow<PinPromptRequest?>(null)
    val pinPromptRequest: StateFlow<PinPromptRequest?> = _pinPromptRequest.asStateFlow()

    private val _orientationState = MutableStateFlow(
        StreamOrientationState(
            mode = _settings.value.streamOrientationMode,
            isLandscape = _settings.value.streamOrientationMode != StreamOrientationMode.PORTRAIT,
        ),
    )
    val orientationState: StateFlow<StreamOrientationState> = _orientationState.asStateFlow()

    private val _videoTransform = MutableStateFlow(Triple(1f, 0f, 0f))
    val videoTransform: StateFlow<Triple<Float, Float, Float>> = _videoTransform.asStateFlow()

    private val _assistView = MutableStateFlow(AssistCaptureService.state)
    internal val assistView: StateFlow<AssistCaptureService.AssistView> = _assistView.asStateFlow()

    private val _assistAccessibilityEnabled = MutableStateFlow(AssistGestureService.active != null)
    val assistAccessibilityEnabled: StateFlow<Boolean> = _assistAccessibilityEnabled.asStateFlow()

    private val _toastMessage = MutableStateFlow<String?>(null)
    val toastMessage: StateFlow<String?> = _toastMessage.asStateFlow()

    private val handleLock = Any()

    @Volatile
    private var groupHandle: Long = 0L

    @Volatile
    private var rtcHandle: Long = 0L

    @Volatile
    private var disconnectingRtcHandle: Long = 0L

    @Volatile
    private var disconnectingGen: Long = 0L

    private val groupGeneration = AtomicLong(0L)
    private val sessionGeneration = AtomicLong(0L)
    private val workerTestGeneration = AtomicLong(0L)

    private var disconnectTimeoutJob: Job? = null
    private var disconnectCompletion: ((SessionExitOutcome) -> Unit)? = null
    private var workerTestTimeoutJob: Job? = null

    @Volatile
    private var userRequestedDisconnect = false

    @Volatile
    private var wasReconnecting = false

    @Volatile
    private var hostAllowInputControl = true

    @Volatile
    private var isForegroundActive = true

    @Volatile
    private var inPipMode = false

    private var lanDiscovery: LanDeviceDiscovery? = null
    private var networkMonitor: NetworkMonitor? = null
    private var activeTextureViewRef: WeakReference<StreamTextureView>? = null
    private var activeInputViewRef: WeakReference<View>? = null
    private var activeSurfaceRef: WeakReference<Surface>? = null

    private val imageReassembler = ImageClipboardReassembler()
    private val downloadStates = LinkedHashMap<String, ResumablePartDownload>()
    private val uploadStates = LinkedHashMap<String, ActiveUploadSession>()
    private var lastClipEchoText: String? = null

    @Volatile
    private var remoteTakenOverReason: String? = null
    private var micGenCounter = AtomicInteger(1)
    private var currentTermId = 1
    private var activeOpenTermId: Int? = null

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
            _streamStats.update { it.copy(decodedFps = fps, decodeLatencyMs = decodeMs) }
        },
        onNeedKeyframe = {
            val h = synchronized(handleLock) { rtcHandle }
            if (h != 0L) {
                StrataNative.nativeRtcRequestKeyframe(h, 0L, true)
            } else if (_session.value.isLegacyAndroidAssist) {
                runCatching { NativeClient.resetDecoder() }
            }
        },
        onYuv444Fallback = {
            handleDecoderYuv444Fallback()
        },
    )

    private var audioPlayer: PcmViewerAudio? = null
    private var micEngine: MicUplinkEngine? = null

    var onKeyboardToggleRequested: (() -> Unit)? = null
    var onControlCenterToggleRequested: (() -> Unit)? = null

    val touchController = TouchAndPeripheralController(
        sendBinaryInput = { batch ->
            val h = synchronized(handleLock) { rtcHandle }
            if (h != 0L) {
                StrataNative.nativeRtcSendInputBin(h, batch)
            } else if (_session.value.isLegacyAndroidAssist && _session.value.legacyInputAllowed) {
                sendLegacyInputFromBinaryBatch(batch)
            }
        },
        onToggleKeyboard = { onKeyboardToggleRequested?.invoke() },
        onToggleControlCenter = { onControlCenterToggleRequested?.invoke() },
        onTransformChanged = { z, px, py ->
            _videoTransform.value = Triple(z, px, py)
            updateCursorTransform()
        },
        sendReliableInput = { items -> sendReliableInput(items) },
    )

    private var assistPollJob: Job? = null

    private data class ActiveUploadSession(
        val tracker: ResumableUploadTracker,
        val uri: Uri,
        var job: Job? = null,
    )

    init {
        touchController.onExternalMouseChanged = { updateCursorTransform() }
        applySettingsToEngines(_settings.value)
        restartGroupEngine()
        startLanDiscovery()
        startNetworkMonitor()
        startAssistStatePoller()
        appUpdater.checkOnStartupOnce()
    }

    private fun applySettingsToEngines(s: PersistedSettings) {
        touchController.touchMode = s.touchMode
        touchController.aspectMode = s.aspectMode
        touchController.pinchZoomEnabled = s.pinchZoomEnabled
        touchController.cmdMapsToWin = s.cmdMapsToWin
        touchController.fnMapsToEsc = s.fnMapsToEsc
        touchController.naturalScrolling = s.naturalScrolling
        touchController.trackpadSensitivity = s.trackpadSensitivity
        touchController.gameMouseSensitivity = s.gameMouseSensitivity
        videoDecoder.framePacingMode = s.framePacingMode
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
                val gh = synchronized(handleLock) { groupHandle }
                if (gh != 0L) StrataNative.nativeGroupInjectLanPeer(gh, json)
            },
            onRemoveV5Peer = { devId ->
                val gh = synchronized(handleLock) { groupHandle }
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
            val h = synchronized(handleLock) { rtcHandle }
            if (h != 0L && !userRequestedDisconnect) {
                StrataNative.nativeRtcNetworkChanged(h)
            }
        }.also { it.start() }
    }

    private fun createGroupCallback(gen: Long): StrataCallback = object : StrataCallback {
        @Keep
        override fun onEvent(kind: Int, data: ByteArray) {
            if (kind == StrataProtocolConstants.EVENT_DIAG) {
                handleNativeEvent(kind, data)
                return
            }
            if (gen != groupGeneration.get()) return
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
        ) = Unit

        @Keep
        override fun onAudioPcm(samples: ShortArray) = Unit
    }

    private fun createRtcCallback(gen: Long): StrataCallback = object : StrataCallback {
        @Keep
        override fun onEvent(kind: Int, data: ByteArray) {
            val activeGen = sessionGeneration.get()
            if (gen != activeGen && !(userRequestedDisconnect && gen == disconnectingGen)) {
                return
            }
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
            if (gen != sessionGeneration.get() || userRequestedDisconnect) return
            videoDecoder.submitFrame(data, flags, codec, ptsUs, width, height)
        }

        @Keep
        override fun onAudioPcm(samples: ShortArray) {
            if (gen != sessionGeneration.get() || userRequestedDisconnect) return
            audioPlayer?.writeShorts(samples)
        }
    }

    fun restartGroupEngine() {
        val gen = groupGeneration.incrementAndGet()
        val old = synchronized(handleLock) {
            val prev = groupHandle
            groupHandle = 0L
            prev
        }
        if (old != 0L) {
            StrataNative.nativeGroupDestroy(old)
        }
        val s = _settings.value
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(s.workerUrl)
        if (s.groupCode.isNotBlank()) {
            _hubStatus.value = HubStatus(
                state = HubConnectionState.CONNECTING,
                mode = if (cleanWorker.isEmpty()) "emqx_default" else "custom_worker",
                worker = cleanWorker,
                detail = null,
            )
        } else {
            _hubStatus.value = null
        }
        val cfg = JSONObject().apply {
            put("group_code", s.groupCode)
            put("worker", cleanWorker)
            put("mqtt", s.mqttUrl)
            put("device_id", s.localDeviceId)
            put("name", android.os.Build.MODEL ?: "Android")
            put("os", "Android")
            put("ed25519_seed_b64", s.ed25519SeedB64)
        }.toString()
        val started = StrataNative.nativeGroupStart(cfg, createGroupCallback(gen))
        synchronized(handleLock) {
            if (gen == groupGeneration.get()) {
                groupHandle = started
            } else if (started != 0L) {
                StrataNative.nativeGroupDestroy(started)
            }
        }
        lanDiscovery?.close()
        startLanDiscovery()
    }

    fun testWorkerConnectivity(url: String) {
        val cleanUrl = StrataProtocolConstants.sanitizeWorkerUrl(url)
        val gen = workerTestGeneration.incrementAndGet()
        workerTestTimeoutJob?.cancel()
        _isTestingWorker.value = true
        _workerTestResult.value = null

        val testCallback = object : StrataCallback {
            @Keep
            override fun onEvent(kind: Int, data: ByteArray) {
                if (kind != StrataProtocolConstants.EVENT_WORKER_TEST) return
                if (gen != workerTestGeneration.get()) return
                val parsed = WorkerTestResult.parse(String(data, Charsets.UTF_8))
                workerTestTimeoutJob?.cancel()
                _workerTestResult.value = parsed ?: WorkerTestResult(
                    ok = false,
                    mode = if (cleanUrl.isEmpty()) "emqx_default" else "custom_worker",
                    worker = cleanUrl,
                    rttMs = null,
                    message = "测速返回格式异常",
                )
                _isTestingWorker.value = false
            }

            @Keep
            override fun onVideoFrame(
                data: ByteArray,
                flags: Int,
                codec: Int,
                ptsUs: Long,
                width: Int,
                height: Int,
            ) = Unit

            @Keep
            override fun onAudioPcm(samples: ShortArray) = Unit
        }

        val dispatched = runCatching {
            StrataNative.nativeTestWorker(cleanUrl, testCallback)
        }.getOrDefault(false)

        if (!dispatched) {
            _isTestingWorker.value = false
            _workerTestResult.value = WorkerTestResult(
                ok = false,
                mode = if (cleanUrl.isEmpty()) "emqx_default" else "custom_worker",
                worker = cleanUrl,
                rttMs = null,
                message = "无法启动 Worker 连通性探测（请确认原生引擎已就绪）",
            )
            return
        }

        workerTestTimeoutJob = scope.launch {
            delay(7_500L)
            if (gen == workerTestGeneration.get() && _isTestingWorker.value) {
                _isTestingWorker.value = false
                _workerTestResult.value = WorkerTestResult(
                    ok = false,
                    mode = if (cleanUrl.isEmpty()) "emqx_default" else "custom_worker",
                    worker = cleanUrl,
                    rttMs = null,
                    message = if (cleanUrl.endsWith(".workers.dev", ignoreCase = true)) {
                        "Worker 探测超时；国内直连 *.workers.dev 容易被阻断，建议在 Cloudflare 绑定自定义域名"
                    } else {
                        "信令连通性探测超时，请检查网络或地址配置"
                    },
                )
            }
        }
    }

    fun clearWorkerTestResult() {
        _workerTestResult.value = null
    }

    fun updateSettings(transform: (PersistedSettings) -> PersistedSettings, restartGroup: Boolean = false) {
        val updated = transform(_settings.value)
        _settings.value = updated
        prefsStore.save(updated)
        applySettingsToEngines(updated)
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
            showToast("已替换当前设备空间")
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
        val gh = synchronized(handleLock) { groupHandle }
        val ok = gh != 0L && StrataNative.nativeGroupRemoveCard(gh, deviceId)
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
        val gh = synchronized(handleLock) { groupHandle }
        val ok = if (gh != 0L) {
            StrataNative.nativeGroupDiagnoseNetwork(gh, turnJson)
        } else {
            StrataNative.nativeDiagRun(turnJson, createGroupCallback(groupGeneration.get()))
        }
        if (!ok) {
            _diagRunning.value = false
            showToast("网络诊断启动失败")
        }
    }

    fun connectGroupDevice(
        device: MergedDeviceView,
        headless: Boolean = false,
        pin: String? = null,
    ) = connectDevice(device, headless, pin)

    fun connectDevice(
        device: MergedDeviceView,
        headless: Boolean = false,
        pin: String? = null,
    ) {
        if (!device.allowDirect) {
            showToast("该设备为仅控制端，不支持被远程控制")
            return
        }
        if (!device.canConnect) {
            showToast("设备当前离线且未在局域网在线")
            return
        }
        val curSettings = _settings.value
        val unpairedLocal = curSettings.groupCode.isBlank() || !device.source.hasGroup
        val cleanPin = pin?.trim()
        if (unpairedLocal && cleanPin == null) {
            _pinPromptRequest.value = PinPromptRequest(device = device, headless = headless)
            return
        }

        _pinPromptRequest.value = null
        disconnectSession(silent = true)
        val gen = sessionGeneration.incrementAndGet()
        networkMonitor?.resetBaseline()

        val mode = when {
            curSettings.groupCode.isNotEmpty() && device.source.hasGroup -> "auto"
            device.usbReachable -> "usb"
            device.lanReachable -> "lan"
            else -> "auto"
        }
        val preferredCodec = if (_session.value.supportsHevc) "hevc" else "h264"
        val use444 = !headless && curSettings.trueColor444
        val cleanWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val opts = JSONObject().apply {
            put("mode", mode)
            put("stream_mode", if (headless) "headless" else "stream")
            put("scene_preset", if (use444) ScenePreset.OFFICE_444.id else "balanced")
            put("yuv444", use444)
            put("peer_id", device.deviceId)
            if (device.deviceCode.isNotEmpty()) put("device_code", device.deviceCode)
            if (!cleanPin.isNullOrEmpty()) put("pin", cleanPin)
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
            target = ActiveConnectionTarget.GroupDevice(device, headless, cleanPin),
            peerName = device.hostName.ifEmpty { device.deviceId },
            initialPhase = if (mode == "lan" || mode == "usb") ConnectionPhase.CONNECTING_LAN else ConnectionPhase.CONNECTING_P2P,
            initialYuv444 = use444,
        )
        val gh = synchronized(handleLock) { groupHandle }
        val cb = createRtcCallback(gen)
        val h = if (headless) {
            StrataNative.nativeRtcConnectHeadless(gh, opts, cb)
        } else {
            StrataNative.nativeRtcConnectV5(gh, opts, cb)
        }
        handleConnectResult(h, gen)
    }

    fun submitPinPrompt(pin: String) {
        val req = _pinPromptRequest.value ?: return
        val cleanPin = pin.trim()
        if (cleanPin.isEmpty()) {
            _pinPromptRequest.value = req.copy(errorMessage = "请输入被控端 6 位 PIN 或固定密码")
            return
        }
        _pinPromptRequest.value = null
        connectDevice(req.device, req.headless, cleanPin)
    }

    fun dismissPinPrompt() {
        _pinPromptRequest.value = null
    }

    fun retryWithPin(pin: String) {
        val cleanPin = pin.trim()
        if (cleanPin.isEmpty()) {
            showToast("请输入 PIN 或固定密码")
            return
        }
        when (val t = _session.value.target) {
            is ActiveConnectionTarget.GroupDevice -> connectDevice(t.device, t.headless, cleanPin)
            is ActiveConnectionTarget.ManualHost -> connectManualHost(t.host, t.port, cleanPin, t.ed25519Hex, t.headless, false)
            is ActiveConnectionTarget.PinAssist -> connectPinAssist(t.code, cleanPin, t.highQuality)
            else -> Unit
        }
    }

    fun connectPinAssist(code: String, pin: String, highQuality: Boolean = true) {
        val cleanCode = code.filter { it.isDigit() }
        val cleanPin = pin.trim()
        if (cleanCode.length != 9 || cleanPin.isEmpty()) {
            showToast("请输入 9 位协助码与一次性 PIN")
            return
        }
        disconnectSession(silent = true)
        val gen = sessionGeneration.incrementAndGet()
        networkMonitor?.resetBaseline()

        val curSettings = _settings.value
        val cleanGroupWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val cleanAssistWorker = resolveAssistWorkerUrl(curSettings)
        val use444 = highQuality && curSettings.trueColor444
        val opts = JSONObject().apply {
            put("mode", "assist")
            put("stream_mode", "stream")
            put("scene_preset", if (highQuality) (if (use444) ScenePreset.OFFICE_444.id else "balanced") else ScenePreset.CELLULAR_5G.id)
            if (highQuality) put("yuv444", use444)
            put("device_code", cleanCode)
            put("pin", cleanPin)
            put("worker_url", cleanGroupWorker)
            put("assist_worker_url", cleanAssistWorker)
            put("mqtt_url", curSettings.mqttUrl)
            put("assist_mqtt_url", curSettings.mqttUrl)
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", if (highQuality && _session.value.supportsHevc) "hevc" else "h264")
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.PinAssist(cleanCode, cleanPin, highQuality),
            peerName = "协助码 $cleanCode",
            initialPhase = ConnectionPhase.PUNCHING_5G,
            initialYuv444 = use444,
        )
        val h = StrataNative.nativeRtcConnectAssist(opts, createRtcCallback(gen))
        handleConnectResult(h, gen)
    }

    fun connectTemporaryAssistQr(qr: QrJoinPayload.TemporaryHostAssist) {
        val cleanCode = qr.deviceCode.filter { it.isDigit() }
        val cleanPin = qr.pin.trim()
        if (cleanPin.isEmpty() || (cleanCode.length != 9 && qr.ips.isEmpty())) {
            showToast("临时协助二维码缺少连接凭证")
            return
        }
        disconnectSession(silent = true)
        val gen = sessionGeneration.incrementAndGet()
        networkMonitor?.resetBaseline()

        val curSettings = _settings.value
        val cleanGroupWorker = StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl)
        val cleanAssistWorker = resolveAssistWorkerUrl(curSettings)
        val edHex = decodePubKeyB64ToHex(qr.identityPubB64)
        val opts = JSONObject().apply {
            put("mode", "assist")
            put("stream_mode", "stream")
            put("scene_preset", "balanced")
            if (cleanCode.length == 9) put("device_code", cleanCode)
            put("pin", cleanPin)
            if (qr.hostId.isNotEmpty()) put("peer_id", qr.hostId)
            if (!edHex.isNullOrEmpty()) put("ed25519_hex", edHex)
            put("worker_url", cleanGroupWorker)
            put("assist_worker_url", cleanAssistWorker)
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
        val h = StrataNative.nativeRtcConnectAssist(opts, createRtcCallback(gen))
        handleConnectResult(h, gen)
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
        ed25519Hex: String = "",
        headless: Boolean = false,
        savePreset: Boolean = true,
    ) {
        val cleanHost = host.trim()
        if (cleanHost.isEmpty() || port !in 1..65535) {
            showToast("请填写有效地址与端口")
            return
        }
        val curSettings = _settings.value
        val rawKeyInput = ed25519Hex.trim()
        val lowerKey = rawKeyInput.lowercase()

        val matchedByIp = _devices.value.firstOrNull { dev ->
            cleanHost in dev.lanIps || cleanHost in dev.ipv6Addrs || cleanHost in dev.meshIps
        }
        val matchedByFp = if (lowerKey.length >= 8) {
            _devices.value.firstOrNull { dev ->
                val devHex = dev.ed25519Hex.lowercase().ifEmpty {
                    decodePubKeyB64ToHex(dev.identityPubB64).orEmpty()
                }
                devHex.isNotEmpty() && (devHex == lowerKey || devHex.startsWith(lowerKey) || dev.deviceId.equals(rawKeyInput, true))
            }
        } else {
            null
        }
        val matchedDevice = matchedByFp ?: matchedByIp
        val savedPresetHex = curSettings.manualHistory.firstOrNull {
            it.host.equals(cleanHost, ignoreCase = true) && it.port == port && it.ed25519Hex.length == 64
        }?.ed25519Hex.orEmpty()

        val resolvedHex = when {
            lowerKey.length == 64 && lowerKey.all { it in '0'..'9' || it in 'a'..'f' } -> lowerKey
            decodePubKeyB64ToHex(rawKeyInput) != null -> decodePubKeyB64ToHex(rawKeyInput)!!
            matchedDevice != null && matchedDevice.ed25519Hex.length == 64 -> matchedDevice.ed25519Hex.lowercase()
            matchedDevice != null && decodePubKeyB64ToHex(matchedDevice.identityPubB64) != null ->
                decodePubKeyB64ToHex(matchedDevice.identityPubB64)!!
            savedPresetHex.length == 64 -> savedPresetHex.lowercase()
            else -> ""
        }

        if (rawKeyInput.isNotEmpty() && resolvedHex.isEmpty()) {
            showToast("请输入有效的 64 位主机 Ed25519 公钥（或已知设备 8 位以上指纹）")
            return
        }

        disconnectSession(silent = true)
        val gen = sessionGeneration.incrementAndGet()
        networkMonitor?.resetBaseline()

        if (savePreset) {
            val preset = ManualHostPreset(
                id = "$cleanHost:$port",
                label = cleanHost,
                host = cleanHost,
                port = port,
                ed25519Hex = resolvedHex,
            )
            updateSettings({ s ->
                val filtered = s.manualHistory.filterNot { it.id == preset.id }
                s.copy(manualHistory = listOf(preset) + filtered)
            })
        }

        val formattedEndpoint = if (cleanHost.contains(':') && !cleanHost.startsWith("[")) {
            "[$cleanHost]:$port"
        } else {
            "$cleanHost:$port"
        }
        val use444 = !headless && curSettings.trueColor444
        val opts = JSONObject().apply {
            put("mode", "manual_ip")
            put("stream_mode", if (headless) "headless" else "stream")
            put("scene_preset", if (use444) ScenePreset.OFFICE_444.id else "balanced")
            put("yuv444", use444)
            put("manual_endpoint", formattedEndpoint)
            put("pin", pin.trim())
            if (resolvedHex.isNotEmpty()) put("ed25519_hex", resolvedHex)
            if (matchedDevice != null) {
                if (matchedDevice.deviceId.isNotEmpty()) put("peer_id", matchedDevice.deviceId)
                if (matchedDevice.deviceCode.isNotEmpty()) put("device_code", matchedDevice.deviceCode)
            }
            put("group_code", curSettings.groupCode)
            put("worker_url", StrataProtocolConstants.sanitizeWorkerUrl(curSettings.workerUrl))
            put("local_device_id", curSettings.localDeviceId)
            put("ed25519_seed_b64", curSettings.ed25519SeedB64)
            put("codec", if (_session.value.supportsHevc) "hevc" else "h264")
            curSettings.customTurn.toTurnNodeJson()?.let { put("custom_turn", it) }
        }.toString()
        pendingAutoMuteOnConnect = !headless && curSettings.autoMuteHost

        prepareNewSessionUi(
            target = ActiveConnectionTarget.ManualHost(cleanHost, port, pin, resolvedHex, headless),
            peerName = "$cleanHost:$port",
            initialPhase = ConnectionPhase.CONNECTING_LAN,
            initialYuv444 = use444,
        )
        val gh = synchronized(handleLock) { groupHandle }
        val h = StrataNative.nativeRtcConnectManual(gh, opts, createRtcCallback(gen))
        handleConnectResult(h, gen)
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
                recomputeCanControl()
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
                    recomputeCanControl()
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
                recomputeCanControl()
            }
            "input" -> _session.update { it.copy(legacyInputAllowed = obj.optBoolean("enabled", true)) }
            "closed", "error" -> {
                _session.update {
                    it.copy(
                        phase = if (obj.optString("type") == "closed") ConnectionPhase.CLOSED else ConnectionPhase.ERROR,
                        errorDetail = obj.optString("message", "协助已结束"),
                    )
                }
                recomputeCanControl()
            }
        }
    }

    private fun prepareNewSessionUi(
        target: ActiveConnectionTarget,
        peerName: String,
        initialPhase: ConnectionPhase,
        isLegacy: Boolean = false,
        initialYuv444: Boolean = false,
    ) {
        userRequestedDisconnect = false
        wasReconnecting = false
        hostAllowInputControl = true
        _viewOnly.value = false
        videoDecoder.resetForRecovery()
        audioPlayer?.close()
        val isHeadless = (target as? ActiveConnectionTarget.GroupDevice)?.headless == true ||
            (target as? ActiveConnectionTarget.ManualHost)?.headless == true
        audioPlayer = if (isHeadless) null else PcmViewerAudio(48_000, 2)
        cursorView.clear()
        touchController.resetZoomAndPan()
        remoteTakenOverReason = null
        activeOpenTermId = null
        _streamStats.value = StreamStatsSnapshot()
        _micLevel.value = 0f
        if (!isHeadless) {
            enterStreamOrientation()
        }
        _session.value = SessionUiSnapshot(
            target = target,
            active = true,
            phase = initialPhase,
            peerName = peerName,
            supportsHevc = VideoDecoderCapabilities.supportsHevcHardware(),
            supportsHdr10 = VideoDecoderCapabilities.supportsHdr10Hardware(),
            yuv444 = initialYuv444,
            activePresetId = if (initialYuv444) ScenePreset.OFFICE_444.id else "balanced",
            isLegacyAndroidAssist = isLegacy,
            hostAllowInputControl = true,
            isForegroundActive = isForegroundActive,
            inPipMode = inPipMode,
            viewOnly = false,
            canControl = false,
        )
        recomputeCanControl()
    }

    private fun handleConnectResult(handle: Long, gen: Long) {
        if (handle == 0L) {
            audioPlayer?.close()
            audioPlayer = null
            _session.update {
                it.copy(
                    phase = ConnectionPhase.ERROR,
                    errorDetail = "未能建立串流句柄，请检查网络或配置后重试",
                )
            }
            recomputeCanControl()
            return
        }
        synchronized(handleLock) {
            if (gen != sessionGeneration.get()) {
                StrataNative.nativeRtcDisconnect(handle)
                StrataNative.nativeRtcDestroy(handle)
                return
            }
            rtcHandle = handle
        }
        runCatching { clipboardManager?.addPrimaryClipChangedListener(clipboardListener) }
    }

    fun retryActiveConnection() {
        when (val t = _session.value.target) {
            is ActiveConnectionTarget.GroupDevice -> connectDevice(t.device, t.headless, t.pin)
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
            is ActiveConnectionTarget.ManualHost -> connectManualHost(t.host, t.port, t.pin, t.ed25519Hex, t.headless, false)
            is ActiveConnectionTarget.LegacyAndroidAssist ->
                connectLegacyAndroidAssist(t.host, t.port, t.fingerprint, t.pin)
            null -> Unit
        }
    }

    fun disconnectSession(
        silent: Boolean = false,
        onComplete: ((SessionExitOutcome) -> Unit)? = null,
    ) {
        pendingAutoMuteOnConnect = false
        releaseAllInputs()
        val hadActiveMic = micEngine != null ||
            _session.value.micState == MicUplinkState.ACTIVE ||
            _session.value.micState == MicUplinkState.STARTING
        micEngine?.stop()
        micEngine = null
        _micLevel.value = 0f
        gamepadHaptics.stopAll()
        runCatching { clipboardManager?.removePrimaryClipChangedListener(clipboardListener) }
        legacyStopFlag.set(true)
        runCatching { legacyWorkerThread?.interrupt() }
        legacyWorkerThread = null

        if (silent) {
            userRequestedDisconnect = true
            disconnectTimeoutJob?.cancel()
            disconnectTimeoutJob = null
            val pendingCb = disconnectCompletion
            disconnectCompletion = null
            val activeH: Long
            val discH: Long
            synchronized(handleLock) {
                activeH = rtcHandle
                rtcHandle = 0L
                discH = disconnectingRtcHandle
                disconnectingRtcHandle = 0L
                disconnectingGen = 0L
            }
            if (activeH != 0L) {
                if (hadActiveMic) {
                    val gen = micGenCounter.incrementAndGet()
                    sendControl(JSONObject().put("type", "mic_stop").put("generation", gen), handleOverride = activeH)
                }
                sendControl(JSONObject().put("type", "disconnect"), handleOverride = activeH)
                StrataNative.nativeRtcDisconnect(activeH)
                StrataNative.nativeRtcDestroy(activeH)
            }
            if (discH != 0L) {
                StrataNative.nativeRtcDisconnect(discH)
                StrataNative.nativeRtcDestroy(discH)
            }
            cleanupSessionMediaAndTransfers(keepPartFiles = false)
            _session.update { it.copy(active = false, canControl = false) }
            recomputeCanControl()
            pendingCb?.invoke(SessionExitOutcome.NO_SESSION)
            onComplete?.invoke(SessionExitOutcome.NO_SESSION)
            return
        }

        val currentActiveH: Long
        val alreadyDisconnecting: Boolean
        synchronized(handleLock) {
            alreadyDisconnecting = disconnectingRtcHandle != 0L
            if (alreadyDisconnecting) {
                val prev = disconnectCompletion
                if (onComplete != null) {
                    disconnectCompletion = { outcome ->
                        prev?.invoke(outcome)
                        onComplete(outcome)
                    }
                }
                return
            }
            currentActiveH = rtcHandle
            rtcHandle = 0L
            if (currentActiveH != 0L) {
                disconnectingRtcHandle = currentActiveH
                disconnectingGen = sessionGeneration.get()
            }
        }

        if (currentActiveH == 0L) {
            cleanupSessionMediaAndTransfers(keepPartFiles = false)
            _session.value = SessionUiSnapshot()
            recomputeCanControl()
            exitStreamOrientation()
            onComplete?.invoke(SessionExitOutcome.NO_SESSION)
            return
        }

        userRequestedDisconnect = true
        disconnectCompletion = onComplete
        _session.update { it.copy(phase = ConnectionPhase.DISCONNECTING, canControl = false) }
        recomputeCanControl()

        if (hadActiveMic) {
            val gen = micGenCounter.incrementAndGet()
            sendControl(JSONObject().put("type", "mic_stop").put("generation", gen), handleOverride = currentActiveH)
        }
        sendControl(JSONObject().put("type", "disconnect"), handleOverride = currentActiveH)

        disconnectTimeoutJob?.cancel()
        disconnectTimeoutJob = scope.launch {
            delay(450L)
            finishDisconnect(SessionExitOutcome.UNCONFIRMED)
        }
    }

    private fun finishDisconnect(outcome: SessionExitOutcome) {
        val h: Long
        val cb: ((SessionExitOutcome) -> Unit)?
        synchronized(handleLock) {
            h = disconnectingRtcHandle
            if (h == 0L) return
            disconnectingRtcHandle = 0L
            disconnectingGen = 0L
            cb = disconnectCompletion
            disconnectCompletion = null
        }
        disconnectTimeoutJob?.cancel()
        disconnectTimeoutJob = null

        StrataNative.nativeRtcDisconnect(h)
        StrataNative.nativeRtcDestroy(h)
        cleanupSessionMediaAndTransfers(keepPartFiles = false)

        _session.value = SessionUiSnapshot()
        recomputeCanControl()
        exitStreamOrientation()

        if (outcome == SessionExitOutcome.AUDIO_RESTORE_FAILED) {
            outcome.warningNotice?.let { showToast(it) }
        }
        mainHandler.post { cb?.invoke(outcome) }
    }

    private fun cleanupSessionMediaAndTransfers(keepPartFiles: Boolean) {
        audioPlayer?.close()
        audioPlayer = null
        gamepadHaptics.stopAll()
        activeOpenTermId = null
        _streamStats.value = StreamStatsSnapshot()
        _micLevel.value = 0f
        cursorView.clear()
        synchronized(downloadStates) {
            downloadStates.values.forEach {
                if (keepPartFiles) it.closeQuietly() else it.abortAndDelete()
            }
            downloadStates.clear()
        }
        synchronized(uploadStates) {
            uploadStates.values.forEach { it.job?.cancel() }
            uploadStates.clear()
        }
    }

    // Unified Control Truth Source (`!viewOnly && hostAllowInputControl && isForegroundActive && !inPipMode && phase == CONNECTED`)

    fun setViewOnly(enabled: Boolean) {
        if (_viewOnly.value == enabled) return
        _viewOnly.value = enabled
        _session.update { it.copy(viewOnly = enabled) }
        recomputeCanControl()
    }

    fun setForegroundActive(active: Boolean) {
        isForegroundActive = active
        _session.update { it.copy(isForegroundActive = active) }
        recomputeCanControl()
    }

    fun setInPipMode(inPip: Boolean) {
        inPipMode = inPip
        if (inPip) {
            touchController.resetZoomAndPan()
        } else {
            touchController.onViewportSizeChanged(touchController.viewWidth, touchController.viewHeight)
        }
        _session.update { it.copy(inPipMode = inPip) }
        recomputeCanControl()
    }

    fun registerInputView(view: View) {
        activeInputViewRef = WeakReference(view)
        mainHandler.post { syncPointerCapture() }
    }

    fun setOverlaysOpen(open: Boolean) {
        if (touchController.overlaysOpen != open) {
            touchController.overlaysOpen = open
            if (open) {
                releaseAllInputs()
            }
            mainHandler.post { syncPointerCapture() }
        }
    }

    fun syncPointerCapture() {
        val view = activeInputViewRef?.get() ?: return
        touchController.attachPointerCaptureIfNeeded(view)
    }

    fun releaseAllInputs() {
        touchController.releaseAllInputs()
    }

    private fun recomputeCanControl() {
        val snap = _session.value
        val next = ControlPermissionInput(
            viewOnly = _viewOnly.value,
            hostAllowInputControl = hostAllowInputControl,
            isForegroundActive = isForegroundActive,
            inPipMode = inPipMode,
            connectionPhase = snap.phase,
        ).canControl
        val prev = _canControl.value
        touchController.canControl = next
        if (prev && !next) {
            releaseAllInputs()
        }
        if (prev != next || snap.canControl != next) {
            _canControl.value = next
            _session.update {
                it.copy(
                    viewOnly = _viewOnly.value,
                    hostAllowInputControl = hostAllowInputControl,
                    isForegroundActive = isForegroundActive,
                    inPipMode = inPipMode,
                    canControl = next,
                )
            }
        }
        mainHandler.post { syncPointerCapture() }
    }

    // Orientation Management (aligned with iOS OrientationManager)

    fun enterStreamOrientation() {
        val mode = _settings.value.streamOrientationMode
        _orientationState.value = StreamOrientationState(
            mode = mode,
            isLocked = mode != StreamOrientationMode.FOLLOW_GRAVITY,
            isLandscape = mode != StreamOrientationMode.PORTRAIT,
            landscapeFlipped180 = false,
        )
    }

    fun exitStreamOrientation() {
        val mode = _settings.value.streamOrientationMode
        _orientationState.value = StreamOrientationState(
            mode = mode,
            isLocked = false,
            isLandscape = false,
            landscapeFlipped180 = false,
        )
    }

    fun setStreamOrientationMode(mode: StreamOrientationMode) {
        updateSettings({ it.copy(streamOrientationMode = mode) })
        _orientationState.value = StreamOrientationState(
            mode = mode,
            isLocked = mode != StreamOrientationMode.FOLLOW_GRAVITY,
            isLandscape = mode != StreamOrientationMode.PORTRAIT,
            landscapeFlipped180 = false,
        )
    }

    fun toggleOrientationLandscapePortrait() {
        val cur = _orientationState.value
        val nextLandscape = !cur.isLandscape
        _orientationState.value = cur.copy(
            isLandscape = nextLandscape,
            isLocked = true,
            landscapeFlipped180 = if (!nextLandscape) false else cur.landscapeFlipped180,
        )
    }

    fun flipLandscape180() {
        val cur = _orientationState.value
        _orientationState.value = cur.copy(
            isLandscape = true,
            isLocked = true,
            landscapeFlipped180 = !cur.landscapeFlipped180,
        )
    }

    fun toggleOrientationLock(): Boolean {
        val cur = _orientationState.value
        val nextLocked = !cur.isLocked
        _orientationState.value = cur.copy(isLocked = nextLocked)
        return nextLocked
    }

    // Video Surface & Lossless Screenshot

    fun attachVideoTextureView(view: StreamTextureView?) {
        activeTextureViewRef = view?.let { WeakReference(it) }
    }

    fun attachVideoSurface(surface: Surface) {
        activeSurfaceRef = WeakReference(surface)
        videoDecoder.attachSurface(surface)
        updateCursorTransform()
    }

    fun detachVideoSurface() {
        activeSurfaceRef = null
        videoDecoder.detachSurface()
    }

    fun captureLosslessScreenshot(onResult: (Result<String>) -> Unit) {
        mainHandler.post {
            val textureView = activeTextureViewRef?.get()
            val directBitmap = textureView?.captureNativeBitmap()
            if (directBitmap != null) {
                saveScreenshotBitmapAsync(directBitmap, onResult)
                return@post
            }
            val surface = activeSurfaceRef?.get()?.takeIf { it.isValid }
            val snap = _session.value
            val w = snap.videoWidth.coerceAtLeast(1)
            val h = snap.videoHeight.coerceAtLeast(1)
            if (surface != null && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                val bmp = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
                runCatching {
                    PixelCopy.request(
                        surface,
                        bmp,
                        { copyResult ->
                            if (copyResult == PixelCopy.SUCCESS) {
                                saveScreenshotBitmapAsync(bmp, onResult)
                            } else {
                                bmp.recycle()
                                mainHandler.post { onResult(Result.failure(IllegalStateException("PixelCopy 截图失败 ($copyResult)"))) }
                            }
                        },
                        mainHandler,
                    )
                }.onFailure { err ->
                    bmp.recycle()
                    onResult(Result.failure(err))
                }
            } else {
                onResult(Result.failure(IllegalStateException("当前暂无有效远程画面")))
            }
        }
    }

    private fun saveScreenshotBitmapAsync(bitmap: Bitmap, onResult: (Result<String>) -> Unit) {
        scope.launch {
            val result = runCatching {
                val stamp = SimpleDateFormat("yyyyMMdd_HHmmss", Locale.US).format(Date())
                val fileName = "Strata_$stamp.png"
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    val values = ContentValues().apply {
                        put(MediaStore.Images.Media.DISPLAY_NAME, fileName)
                        put(MediaStore.Images.Media.MIME_TYPE, "image/png")
                        put(MediaStore.Images.Media.RELATIVE_PATH, "${Environment.DIRECTORY_PICTURES}/StrataRemote")
                        put(MediaStore.Images.Media.IS_PENDING, 1)
                    }
                    val resolver = appContext.contentResolver
                    val uri = resolver.insert(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, values)
                        ?: error("无法创建相册图片条目")
                    resolver.openOutputStream(uri)?.use { out ->
                        if (!bitmap.compress(Bitmap.CompressFormat.PNG, 100, out)) {
                            error("PNG 无损编码失败")
                        }
                    } ?: error("无法写入相册图片流")
                    values.clear()
                    values.put(MediaStore.Images.Media.IS_PENDING, 0)
                    resolver.update(uri, values, null, null)
                    uri.toString()
                } else {
                    @Suppress("DEPRECATION")
                    val publicDir = File(
                        Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_PICTURES),
                        "StrataRemote",
                    )
                    val targetDir = if (publicDir.exists() || publicDir.mkdirs()) {
                        publicDir
                    } else {
                        File(appContext.getExternalFilesDir(Environment.DIRECTORY_PICTURES), "StrataRemote").apply { mkdirs() }
                    }
                    val outFile = File(targetDir, fileName)
                    FileOutputStream(outFile).use { out ->
                        if (!bitmap.compress(Bitmap.CompressFormat.PNG, 100, out)) {
                            error("PNG 无损编码失败")
                        }
                    }
                    MediaScannerConnection.scanFile(appContext, arrayOf(outFile.absolutePath), arrayOf("image/png"), null)
                    outFile.absolutePath
                }
            }
            bitmap.recycle()
            mainHandler.post {
                if (result.isSuccess) {
                    showToast("无损远程桌面截图已保存到相册 Pictures/StrataRemote")
                } else {
                    showToast("保存截图失败：${result.exceptionOrNull()?.message ?: "未知错误"}")
                }
                onResult(result)
            }
        }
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
            shouldDisplayCursor = s.touchMode.showsRemoteCursor || touchController.externalMouseActive,
        )
    }

    fun setFramePacingMode(mode: FramePacingMode) {
        updateSettings({ it.copy(framePacingMode = mode) })
    }

    fun requestKeyframe(forceIdr: Boolean = true) {
        val h = synchronized(handleLock) { rtcHandle }
        if (h != 0L) StrataNative.nativeRtcRequestKeyframe(h, 0L, forceIdr)
    }

    fun sendReliableInput(items: List<BinaryInputItem>): Boolean {
        if (items.isEmpty()) return true
        val payload = encodeReliableInputEventsJson(items)
        return sendControl(payload, stream = StrataProtocolConstants.STREAM_INTERACTIVE)
    }

    private fun handleDecoderYuv444Fallback() {
        val snap = _session.value
        val settingsHad444 = _settings.value.trueColor444
        val sessionHad444 = snap.yuv444
        if (sessionHad444) {
            _session.update {
                it.copy(
                    yuv444 = false,
                    activePresetId = if (it.activePresetId == ScenePreset.OFFICE_444.id) "balanced" else it.activePresetId,
                    noticeBanner = "当前设备硬件不支持 YUV 4:4:4，已自动降级为 4:2:0",
                )
            }
            sendQualityUpdate()
        }
        if (settingsHad444) {
            updateSettings({ it.copy(trueColor444 = false) })
        }
        if (sessionHad444 || settingsHad444) {
            showToast("当前设备硬件不支持 YUV 4:4:4，已自动关闭并降级为 4:2:0")
        }
    }

    // Control Center Actions

    fun applyScenePreset(preset: ScenePreset?, allowToggle: Boolean = true) {
        val current = _session.value
        val shouldTurnOff = preset == null || (allowToggle && current.activePresetId == preset.id)
        if (shouldTurnOff) {
            val defaultCodec = if (current.supportsHevc) "hevc" else "h264"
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
            sendQualityUpdate(widthOverride = 0, heightOverride = 0)
            return
        }
        val targetPreset = preset!!
        val actualCodec = if (targetPreset.codec == "hevc" && !current.supportsHevc) "h264" else targetPreset.codec
        val actualHdr = targetPreset.hdr10 && current.supportsHdr10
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
            widthOverride = targetPreset.width ?: 0,
            heightOverride = targetPreset.height ?: 0,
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
        val validYuv444 = if (validHdr) false else yuv444
        _session.update {
            it.copy(
                activePresetId = "balanced",
                fps = fps,
                bitrateKbps = bitrateKbps,
                codec = validCodec,
                yuv444 = validYuv444,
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
                if (widthOverride != null && widthOverride >= 0) put("width", widthOverride)
                if (heightOverride != null && heightOverride >= 0) put("height", heightOverride)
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
        if (current != null &&
            (current.state == MicUplinkState.ACTIVE || current.state == MicUplinkState.STARTING)
        ) {
            current.stop()
            micEngine = null
            _micLevel.value = 0f
            val gen = micGenCounter.incrementAndGet()
            sendControl(JSONObject().put("type", "mic_stop").put("generation", gen))
            _session.update { it.copy(micState = MicUplinkState.OFF) }
            return false
        }
        current?.stop()
        micEngine = null
        _micLevel.value = 0f
        if (!hasPermission) {
            _session.update { it.copy(micState = MicUplinkState.PERMISSION_REQUIRED) }
            return false
        }
        val engine = MicUplinkEngine(
            sendPcmFrame = { pcm, samples ->
                val h = synchronized(handleLock) { rtcHandle }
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
                _micLevel.value = lvl
            },
        )
        // Start AudioRecord BEFORE sending `mic_start` so failed capture never leaves Host waiting.
        if (!engine.start()) {
            engine.stop()
            micEngine = null
            _micLevel.value = 0f
            return false
        }
        micEngine = engine
        val gen = micGenCounter.incrementAndGet()
        sendControl(JSONObject().put("type", "mic_start").put("generation", gen))
        return true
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
            if (bmp == null) {
                showToast("不支持该图片格式，仅支持可解码图片")
                return@launch
            }
            val finalBytes = try {
                val out = ByteArrayOutputStream()
                val encoded = bmp.compress(Bitmap.CompressFormat.PNG, 95, out)
                if (!encoded) {
                    showToast("图片 PNG 转码失败")
                    return@launch
                }
                out.toByteArray()
            } finally {
                runCatching { bmp.recycle() }
            }
            val id = UUID.randomUUID().toString().take(8)
            val chunks = ImageClipboardProtocol.splitChunks(id, finalBytes)
            chunks.forEach { msg ->
                val h = synchronized(handleLock) { rtcHandle }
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

    // Resumable File Transfer (Stream 2, aligned with iOS StreamSession.swift:714-728)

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
        val hasOngoing = synchronized(downloadStates) { downloadStates.isNotEmpty() } ||
            synchronized(uploadStates) { uploadStates.isNotEmpty() }
        if (hasOngoing) {
            showToast("已有传输任务正在进行，请等待完成或先取消")
            return
        }
        val tid = UUID.randomUUID().toString().replace("-", "").take(12)
        val safeName = FilePathGuard.sanitizeFileName(entry.name)
        val targetDir = appContext.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: appContext.filesDir
        val stagingDir = File(targetDir, ".strata-transfers")
        val dl = ResumablePartDownload.openOrResume(
            transferId = tid,
            stagingDir = stagingDir,
            targetDir = targetDir,
            remotePath = entry.path,
            fileName = safeName,
            totalBytes = entry.sizeBytes.coerceAtLeast(0L),
        ) ?: run {
            showToast("无法创建本地下载文件")
            return
        }

        synchronized(downloadStates) {
            downloadStates[tid] = dl
        }
        _session.update {
            it.copy(
                activeTransfer = FileTransferProgress(
                    id = tid,
                    name = dl.fileName,
                    isUpload = false,
                    doneBytes = dl.receivedBytes,
                    totalBytes = entry.sizeBytes.coerceAtLeast(0L),
                    savedLocalPath = dl.targetFile.absolutePath,
                ),
            )
        }
        if (dl.receivedBytes > 0L) {
            showToast("检测到断点缓存，从 ${FilePathGuard.formatBytes(dl.receivedBytes)} 处继续下载")
        }
        sendControl(dl.buildDownloadReqJson(tid), stream = StrataProtocolConstants.STREAM_BULK)
    }

    fun uploadUriToRemote(uri: Uri) {
        val hasOngoing = synchronized(downloadStates) { downloadStates.isNotEmpty() } ||
            synchronized(uploadStates) { uploadStates.isNotEmpty() }
        if (hasOngoing) {
            showToast("已有传输任务正在进行，请等待完成或先取消")
            return
        }
        val meta = resolveUriMetadata(uri)
        val safeName = FilePathGuard.sanitizeFileName(meta.first)
        val size = meta.second.coerceAtLeast(0L)
        val tid = UUID.randomUUID().toString().replace("-", "").take(12)
        // Always omit target_dir (empty) so host saves uploads straight into its default receive directory.
        val tracker = ResumableUploadTracker(
            transferId = tid,
            fileName = safeName,
            remoteDir = "",
            totalSize = size,
        )
        val uploadSession = ActiveUploadSession(tracker = tracker, uri = uri)
        synchronized(uploadStates) {
            uploadStates[tid] = uploadSession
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
        startOrResumeUploadJob(uploadSession)
    }

    fun pauseActiveUpload() {
        val active = synchronized(uploadStates) { uploadStates.values.firstOrNull() } ?: return
        active.tracker.paused = true
        _session.update { snap ->
            snap.copy(activeTransfer = snap.activeTransfer?.copy(paused = true))
        }
    }

    fun resumeActiveUpload() {
        val active = synchronized(uploadStates) { uploadStates.values.firstOrNull() } ?: return
        if (!active.tracker.paused) return
        active.tracker.paused = false
        active.tracker.needsResume = true
        _session.update { snap ->
            snap.copy(activeTransfer = snap.activeTransfer?.copy(paused = false))
        }
        startOrResumeUploadJob(active)
    }

    fun cancelActiveTransfer() {
        synchronized(downloadStates) {
            val entries = downloadStates.entries.toList()
            downloadStates.clear()
            for ((tid, dl) in entries) {
                cancelTransferOnHost(tid)
                dl.abortAndDelete()
            }
        }
        synchronized(uploadStates) {
            val entries = uploadStates.entries.toList()
            uploadStates.clear()
            for ((tid, up) in entries) {
                up.tracker.cancelled = true
                up.job?.cancel()
                cancelTransferOnHost(tid)
            }
        }
        _session.update { it.copy(activeTransfer = null) }
    }

    private fun startOrResumeUploadJob(session: ActiveUploadSession) {
        session.job?.cancel()
        session.job = scope.launch {
            val tracker = session.tracker
            val chunkBuf = ByteArray(48 * 1024)
            runCatching {
                if (tracker.needsResume) {
                    sendControl(tracker.buildInitJson(), stream = StrataProtocolConstants.STREAM_BULK)
                    // Wait briefly for init ACK (`offset == ackedBytes`) before pumping chunks
                    var waitMs = 0L
                    while (tracker.waitingForInit && !tracker.cancelled && !tracker.paused && waitMs < 4000L) {
                        delay(20L)
                        waitMs += 20L
                    }
                    if (tracker.cancelled || tracker.paused) return@launch
                }

                val sha = MessageDigest.getInstance("SHA-256")
                val resumeFrom = tracker.ackedBytes
                appContext.contentResolver.openInputStream(session.uri)?.use { input ->
                    // Hash prefix up to resumeFrom so final SHA-256 matches full file
                    var skipped = 0L
                    while (skipped < resumeFrom) {
                        val toRead = minOf(chunkBuf.size.toLong(), resumeFrom - skipped).toInt()
                        val r = input.read(chunkBuf, 0, toRead)
                        if (r <= 0) break
                        sha.update(chunkBuf, 0, r)
                        skipped += r
                    }
                    var sent = skipped
                    tracker.sentBytes = sent
                    while (!tracker.cancelled && !tracker.paused) {
                        val read = input.read(chunkBuf)
                        if (read <= 0) break
                        while (tracker.pendingAckOffsets.size >= 4 && !tracker.cancelled && !tracker.paused) {
                            delay(8L)
                        }
                        if (tracker.cancelled || tracker.paused) return@launch
                        sha.update(chunkBuf, 0, read)
                        val b64 = Base64.encodeToString(chunkBuf, 0, read, Base64.NO_WRAP)
                        tracker.onChunkSent(sent, read)
                        val ok = sendControl(
                            JSONObject().apply {
                                put("type", "file_chunk")
                                put("transfer_id", tracker.transferId)
                                put("offset", sent)
                                put("data_b64", b64)
                            },
                            stream = StrataProtocolConstants.STREAM_BULK,
                        )
                        if (!ok) error("发送文件分片失败")
                        sent += read
                        tracker.sentBytes = sent
                        _session.update { snap ->
                            if (snap.activeTransfer?.id == tracker.transferId) {
                                snap.copy(
                                    activeTransfer = snap.activeTransfer.copy(
                                        doneBytes = maxOf(snap.activeTransfer.doneBytes, tracker.ackedBytes),
                                        totalBytes = maxOf(tracker.totalSize, sent),
                                    ),
                                )
                            } else {
                                snap
                            }
                        }
                        if (sent % (256 * 1024) < chunkBuf.size) {
                            delay(8L)
                        }
                    }
                    if (tracker.cancelled || tracker.paused) return@launch
                    var waitAckMs = 0L
                    while (tracker.pendingAckOffsets.isNotEmpty() && !tracker.cancelled && !tracker.paused && waitAckMs < 4000L) {
                        delay(15L)
                        waitAckMs += 15L
                    }
                    if (tracker.cancelled || tracker.paused) return@launch
                    val hashHex = sha.digest().joinToString("") { "%02x".format(it) }
                    sendControl(
                        JSONObject().apply {
                            put("type", "file_complete")
                            put("transfer_id", tracker.transferId)
                            put("total_size", sent)
                            put("sha256_hex", hashHex)
                            put("ok", true)
                        },
                        stream = StrataProtocolConstants.STREAM_BULK,
                    )
                }
            }.onFailure { err ->
                if (!tracker.cancelled && !tracker.paused) {
                    _session.update { snap ->
                        snap.copy(
                            activeTransfer = snap.activeTransfer?.copy(error = err.message ?: "上传中断"),
                        )
                    }
                }
            }
        }
    }

    private fun resumeActiveTransfersOnReconnect() {
        val downloads = synchronized(downloadStates) { downloadStates.entries.toList() }
        if (downloads.isNotEmpty()) {
            for ((tid, dl) in downloads) {
                _session.update { snap ->
                    snap.copy(
                        activeTransfer = FileTransferProgress(
                            id = tid,
                            name = dl.fileName,
                            isUpload = false,
                            doneBytes = dl.receivedBytes,
                            totalBytes = dl.totalBytes,
                            savedLocalPath = dl.targetFile.absolutePath,
                        ),
                    )
                }
                sendControl(dl.buildDownloadReqJson(tid), stream = StrataProtocolConstants.STREAM_BULK)
                showToast("正在从断点续传「${dl.fileName}」")
            }
        }

        val uploads = synchronized(uploadStates) { uploadStates.entries.toList() }
        if (uploads.isNotEmpty()) {
            for ((tid, up) in uploads) {
                // Reuse existing transfer_id without cancelling `.part` on Host so resume stays intact!
                up.tracker.prepareReconnectResume(tid)
                _session.update { snap ->
                    snap.copy(
                        activeTransfer = FileTransferProgress(
                            id = tid,
                            name = up.tracker.fileName,
                            isUpload = true,
                            doneBytes = up.tracker.ackedBytes,
                            totalBytes = up.tracker.totalSize,
                            paused = up.tracker.paused,
                        ),
                    )
                }
                if (!up.tracker.paused) {
                    startOrResumeUploadJob(up)
                }
            }
        }
    }

    private fun cancelTransferOnHost(transferId: String) {
        sendControl(
            JSONObject().apply {
                put("type", "file_complete")
                put("transfer_id", transferId)
                put("total_size", 0L)
                put("sha256_hex", "")
                put("ok", false)
                put("error", "cancelled")
            },
            stream = StrataProtocolConstants.STREAM_BULK,
        )
    }

    // Remote Terminal (PTY Stream 1)

    fun openTerminal(shell: String = _session.value.terminalShell, cols: Int = 90, rows: Int = 28) {
        val prevId = activeOpenTermId
        if (prevId != null) {
            sendControl(JSONObject().put("type", "terminal_close").put("term_id", prevId))
            activeOpenTermId = null
        }
        currentTermId++
        activeOpenTermId = currentTermId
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
        val idToClose = activeOpenTermId ?: currentTermId
        activeOpenTermId = null
        sendControl(JSONObject().put("type", "terminal_close").put("term_id", idToClose))
        _session.update { it.copy(terminalState = TerminalUiState.IDLE) }
    }

    fun clearTerminalOutput() {
        _session.update { it.copy(terminalLines = emptyList()) }
    }

    private fun sendControl(
        json: JSONObject,
        stream: Int = StrataProtocolConstants.STREAM_INTERACTIVE,
        handleOverride: Long = 0L,
    ): Boolean {
        val h = if (handleOverride != 0L) handleOverride else synchronized(handleLock) { rtcHandle }
        if (h == 0L) return false
        return StrataNative.nativeRtcSendControlStream(h, stream, json.toString())
    }

    private val clipboardListener = ClipboardManager.OnPrimaryClipChangedListener {
        val clip = clipboardManager?.primaryClip ?: return@OnPrimaryClipChangedListener
        val item = if (clip.itemCount > 0) clip.getItemAt(0) else return@OnPrimaryClipChangedListener
        val uri = item.uri
        if (uri != null && uri.authority == "${appContext.packageName}.fileprovider") {
            return@OnPrimaryClipChangedListener
        }
        val text = item.coerceToText(appContext)?.toString()
        val h = synchronized(handleLock) { rtcHandle }
        if (!text.isNullOrEmpty() && text != lastClipEchoText && h != 0L && !userRequestedDisconnect) {
            sendControl(JSONObject().put("type", "set_clipboard").put("text", text), handleOverride = h)
        }
    }

    private fun handleNativeEvent(kind: Int, data: ByteArray) {
        when (kind) {
            StrataProtocolConstants.EVENT_DEVICES -> {
                val parsed = MergedDeviceView.parseList(String(data, Charsets.UTF_8))
                _devices.value = parsed
            }
            StrataProtocolConstants.EVENT_HUB_STATUS -> {
                val status = HubStatus.parse(String(data, Charsets.UTF_8)) ?: return
                _hubStatus.value = status
            }
            StrataProtocolConstants.EVENT_WORKER_TEST -> {
                val res = WorkerTestResult.parse(String(data, Charsets.UTF_8)) ?: return
                _workerTestResult.value = res
                _isTestingWorker.value = false
            }
            StrataProtocolConstants.EVENT_STATE -> {
                val st = SessionStateEvent.parse(String(data, Charsets.UTF_8)) ?: return
                if (userRequestedDisconnect) return

                val takenReason = remoteTakenOverReason ?: st.detail.takeIf { it.contains("接管") }
                if ((st.phase == ConnectionPhase.CLOSED || st.phase == ConnectionPhase.ERROR) && takenReason != null) {
                    remoteTakenOverReason = null
                    showToast(takenReason)
                    disconnectSession(silent = true)
                    exitStreamOrientation()
                    return
                }
                if (st.phase == ConnectionPhase.RECONNECTING) {
                    wasReconnecting = true
                    releaseAllInputs()
                    gamepadHaptics.stopAll()
                }
                val isPinRejection = (st.phase == ConnectionPhase.ERROR || st.phase == ConnectionPhase.CLOSED) &&
                    (
                        st.detail.contains("PIN", ignoreCase = true) ||
                            st.detail.contains("密码") ||
                            st.detail.contains("rejected", ignoreCase = true) ||
                            st.detail.contains("拒绝")
                        )
                val nextRoute = routeDisplayLabel(st.route)
                val routeLower = st.route.lowercase()
                if (routeLower.isNotEmpty()) {
                    val wanOrRelay = routeLower.contains("wan") ||
                        routeLower.contains("relay") ||
                        routeLower.contains("turn") ||
                        routeLower.contains("p2p")
                    audioPlayer?.setAdaptiveTargets(wanOrRelay)
                }
                _session.update { snap ->
                    val nextPhase = st.phase
                    val err = if (nextPhase == ConnectionPhase.ERROR || (nextPhase == ConnectionPhase.CLOSED && st.detail.isNotEmpty())) {
                        st.detail.ifEmpty { "连接中断" }
                    } else {
                        null
                    }
                    snap.copy(
                        phase = nextPhase,
                        phaseDetail = st.detail,
                        routeLabel = nextRoute.ifEmpty { snap.routeLabel },
                        errorDetail = err,
                        requiresPin = if (isPinRejection) true else snap.requiresPin,
                        videoWidth = if (st.width > 0) st.width else snap.videoWidth,
                        videoHeight = if (st.height > 0) st.height else snap.videoHeight,
                    )
                }
                recomputeCanControl()

                if (st.phase == ConnectionPhase.CONNECTED) {
                    val reconnected = wasReconnecting
                    wasReconnecting = false
                    if (reconnected) {
                        val h = synchronized(handleLock) { rtcHandle }
                        if (h != 0L) {
                            StrataNative.nativeRtcResetAudioDecoder(h)
                        }
                        videoDecoder.resetForRecovery()
                        requestKeyframe(true)
                        resumeActiveTransfersOnReconnect()
                    }
                    if (!st.isHeadless) {
                        requestSourcesAndApps()
                        pullClipboardFromHost()
                        if (pendingAutoMuteOnConnect) {
                            pendingAutoMuteOnConnect = false
                            sendControl(JSONObject().put("type", "host_mute").put("mute", true))
                            _session.update { it.copy(hostMuted = true) }
                        }
                    }
                }
            }
            StrataProtocolConstants.EVENT_TELEMETRY -> {
                if (userRequestedDisconnect) return
                val tel = HostTelemetry.parse(String(data, Charsets.UTF_8)) ?: return
                val telRouteRaw = tel.routeKind.ifEmpty { tel.route }
                val telRoute = routeDisplayLabel(telRouteRaw)
                val routeLower = telRouteRaw.lowercase()
                if (routeLower.isNotEmpty()) {
                    val wanOrRelay = routeLower.contains("wan") ||
                        routeLower.contains("relay") ||
                        routeLower.contains("turn") ||
                        routeLower.contains("p2p")
                    audioPlayer?.setAdaptiveTargets(wanOrRelay)
                }
                _streamStats.update { it.copy(telemetry = tel) }
                if (telRoute.isNotEmpty()) {
                    val curRoute = _session.value.routeLabel
                    if (curRoute.isEmpty() || !telRouteRaw.equals("wan", ignoreCase = true)) {
                        _session.update { snap ->
                            if (snap.routeLabel == telRoute) snap else snap.copy(routeLabel = telRoute)
                        }
                    }
                }
            }
            StrataProtocolConstants.EVENT_GAMEPAD_HAPTICS -> {
                if (userRequestedDisconnect) return
                val haptics = GamepadHapticsEvent.parse(String(data, Charsets.UTF_8)) ?: return
                gamepadHaptics.applyHaptics(haptics)
            }
            StrataProtocolConstants.EVENT_CURSOR -> {
                if (userRequestedDisconnect) return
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
        val msgType = obj.optString("type")
        if (msgType == "disconnected_ack") {
            val audioRestored = obj.optBoolean("audio_restored", true)
            finishDisconnect(
                if (audioRestored) SessionExitOutcome.CONFIRMED else SessionExitOutcome.AUDIO_RESTORE_FAILED,
            )
            return
        }
        if (userRequestedDisconnect) return

        when (msgType) {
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
                val allowInput = if (obj.has("allow_input_control")) {
                    obj.optBoolean("allow_input_control", true)
                } else {
                    hostAllowInputControl
                }
                hostAllowInputControl = allowInput
                val saveDir = obj.optString("file_save_dir", obj.optString("save_dir", ""))
                _session.update {
                    it.copy(
                        privacyMode = obj.optString("privacy_mode", obj.optString("privacy", it.privacyMode)),
                        hostMuted = obj.optBoolean("host_mute_enabled", obj.optBoolean("host_mute", it.hostMuted)),
                        gameImeEnglish = obj.optBoolean("game_ime_english", it.gameImeEnglish),
                        activeDisplayIndex = obj.optInt("display", it.activeDisplayIndex),
                        hostFileSaveDir = saveDir.ifEmpty { it.hostFileSaveDir },
                        hostAllowInputControl = allowInput,
                    )
                }
                recomputeCanControl()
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
                                processName = w.optString("process_name", w.optString("process", "")),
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
                val micStatus = MicStatusEvent.parse(obj)
                if (micStatus.isFailure) {
                    micEngine?.stop()
                    micEngine = null
                    _micLevel.value = 0f
                    _session.update {
                        it.copy(
                            micState = MicUplinkState.ERROR,
                            noticeBanner = micStatus.displayMessage,
                        )
                    }
                    showToast(micStatus.displayMessage)
                } else {
                    _session.update {
                        it.copy(
                            micState = micStatus.uiState,
                            noticeBanner = if (micStatus.isPaused) micStatus.displayMessage else it.noticeBanner,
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
                disconnectSession(silent = true)
                exitStreamOrientation()
            }
            "clipboard" -> {
                val txt = obj.optString("text", "")
                if (txt.isNotEmpty() && txt != lastClipEchoText) {
                    lastClipEchoText = txt
                    runCatching { clipboardManager?.setPrimaryClip(ClipData.newPlainText("Strata", txt)) }
                    _session.update { it.copy(clipboardNotice = "已同步电脑剪贴板") }
                }
            }
            "image_clipboard" -> {
                val id = obj.optString("id", "img")
                val idx = obj.optInt("index", 0)
                val total = obj.optInt("total", 1)
                val b64 = obj.optString("data_b64", "")
                val rawBytes = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val full = imageReassembler.feed(id, idx, total, rawBytes) ?: return
                val bmp = BitmapFactory.decodeByteArray(full, 0, full.size) ?: return
                runCatching {
                    val clipDir = File(appContext.cacheDir, "clipboard").apply { mkdirs() }
                    clipDir.listFiles()?.sortedByDescending { it.lastModified() }?.drop(4)?.forEach {
                        runCatching { it.delete() }
                    }
                    val clipFile = File(clipDir, "clip_${System.currentTimeMillis()}.png")
                    FileOutputStream(clipFile).use { fos ->
                        bmp.compress(Bitmap.CompressFormat.PNG, 100, fos)
                        fos.flush()
                    }
                    val contentUri = FileProvider.getUriForFile(
                        appContext,
                        "${appContext.packageName}.fileprovider",
                        clipFile,
                    )
                    clipboardManager?.setPrimaryClip(
                        ClipData.newUri(appContext.contentResolver, "Strata Image", contentUri),
                    )
                }
                _session.update {
                    it.copy(
                        receivedClipboardImage = bmp,
                        clipboardNotice = "已接收电脑图片并写入剪贴板",
                    )
                }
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
                                SimpleDateFormat("MM-dd HH:mm", Locale.getDefault())
                                    .format(Date(modUnix * 1000L))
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
                val offset = obj.optLong("offset", -1L)
                val b64 = obj.optString("data_b64", "")
                val rawBytes = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val dl = synchronized(downloadStates) { downloadStates[tid] } ?: return
                val effectiveOffset = if (offset >= 0L) offset else dl.receivedBytes
                if (!dl.appendChunk(effectiveOffset, rawBytes)) return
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
                val up = synchronized(uploadStates) { uploadStates[tid] }
                if (up != null) {
                    up.tracker.onHostChunkAck(offset)
                    val ackedDone = up.tracker.ackedBytes
                    _session.update { snap ->
                        if (snap.activeTransfer?.id == tid) {
                            snap.copy(activeTransfer = snap.activeTransfer.copy(doneBytes = maxOf(snap.activeTransfer.doneBytes, ackedDone)))
                        } else {
                            snap
                        }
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
                    val (published, publishResult) = dl.finishAndPublish(ok, expectedSha)
                    _session.update { snap ->
                        snap.copy(
                            activeTransfer = FileTransferProgress(
                                id = tid,
                                name = dl.fileName,
                                isUpload = false,
                                doneBytes = dl.receivedBytes,
                                totalBytes = dl.receivedBytes,
                                completed = published,
                                error = err ?: if (!published) (publishResult ?: "文件下载失败") else null,
                                savedLocalPath = if (published) publishResult else null,
                            ),
                        )
                    }
                } else {
                    val up = synchronized(uploadStates) { uploadStates.remove(tid) }
                    up?.job?.cancel()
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
                val rawBytes = runCatching { Base64.decode(b64, Base64.DEFAULT) }.getOrNull() ?: return
                val text = String(rawBytes, Charsets.UTF_8)
                appendTerminalText(text)
            }
        }
    }

    private fun appendTerminalText(rawChunk: String) {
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
        workerTestTimeoutJob?.cancel()
        disconnectSession(silent = true)
        networkMonitor?.stop()
        lanDiscovery?.close()
        videoDecoder.release()
        val gh = synchronized(handleLock) {
            val prev = groupHandle
            groupHandle = 0L
            prev
        }
        if (gh != 0L) StrataNative.nativeGroupDestroy(gh)
    }

    companion object {
        fun resolveAssistWorkerUrl(settings: PersistedSettings): String {
            val assist = StrataProtocolConstants.sanitizeWorkerUrl(settings.assistWorkerUrl)
            if (assist.isNotEmpty()) return assist
            return StrataProtocolConstants.sanitizeWorkerUrl(settings.workerUrl)
        }
    }
}
