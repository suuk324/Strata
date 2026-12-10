import AVFoundation
import Combine
import CryptoKit
import Darwin
import Foundation
import Network
import QuartzCore
import UIKit

enum SessionExitOutcome: Equatable {
    case noSession
    case confirmed
    case unconfirmed
    case audioRestoreFailed
    case takenOver(String)

    var warningNotice: String? {
        switch self {
        case .noSession, .confirmed: return nil
        case .unconfirmed: return "未能确认电脑已自动恢复，如遇声音或输入异常请稍候重试"
        case .audioRestoreFailed: return "电脑端可能未能恢复默认音频输出，请在电脑声音设置确认"
        case .takenOver(let reason): return reason
        }
    }
}

enum ConnectStage: Int, Equatable {
    case routeDiscovery = 0
    case handshake = 1
    case verifying = 2
    case startingStream = 3
    case waitingForFirstFrame = 4

    var title: String {
        switch self {
        case .routeDiscovery: return "正在探测最佳直连线路"
        case .handshake: return "正在建立端到端加密通道"
        case .verifying: return "正在校验主机安全指纹"
        case .startingStream: return "已授权，等待电脑启动串流"
        case .waitingForFirstFrame: return "正在等待首帧画面"
        }
    }
}

enum StreamConnectionState: Equatable {
    case idle
    case connecting(String)
    case streaming
    case reconnecting(Int, String)
    case disconnecting
    case failed(String)
}

struct FileTransferRecord: Identifiable, Equatable {
    enum Direction: String {
        case received = "已收"
        case sent = "已发"
    }

    let id = UUID()
    let name: String
    let sizeBytes: UInt64
    let direction: Direction
    let timestamp: Date
}

struct StreamStatsSnapshot {
    var rttMs: Double = 0
    var fps: Double = 0
    var bitrateMbps: Double = 0
    var lossPct: Double = 0
    var jitterMs: Double = 0
    var decodeMs: Double = 0
    var fecRecovered: UInt64 = 0
    var nackRetransmits: UInt64 = 0
    var routeKind: String = ""
    var upgrading: Bool = false
    var resolutionText: String = "--"
    var codecText: String = "--"
}

/// Manages a remote control, media, file-transfer, and terminal session entirely over `StrataCoreBridge` (v5 Rust core).
final class LumaStreamSession: ObservableObject {
    @Published var state: StreamConnectionState = .idle
    @Published var connectStage: ConnectStage = .routeDiscovery
    @Published private(set) var activeRouteLabel = "未连接"
    @Published var stats = StreamStatsSnapshot()
    @Published var displays: [DisplayInfo] = []
    @Published var hostCapabilities: HostCapabilities?
    @Published var activeDisplayIndex: UInt32 = 0
    @Published private(set) var captureWindows: [CaptureWindowInfo] = []
    @Published private(set) var activeCaptureWindow: UInt64?
    @Published private(set) var isLoadingCaptureWindows = false
    @Published private(set) var captureWindowListError: String?

    @Published var issuedAuthToken: String?
    @Published var verifiedIdentityPubB64: String?
    @Published var latestThumbnailB64: String?
    @Published var latestHostNotice: String?
    @Published var wanDiagnosticHint: String?
    @Published var routeProbeLog: [String] = []
    @Published var remoteFileEntries: [FileEntryInfo] = []
    @Published var isLoadingFileList: Bool = false
    @Published var fileTransferStatus: String?
    @Published var recentFileTransfers: [FileTransferRecord] = []
    @Published var quickApps: [QuickAppInfo] = []
    @Published private(set) var fileTransferConnectionGeneration: UInt64?
    @Published private(set) var canPauseFileTransfer = false
    @Published private(set) var canCancelFileTransfer = false
    @Published private(set) var fileTransferProgress: Double?
    @Published private(set) var fileTransferPaused = false

    @Published var terminalOutput: String = ""
    private var terminalCarriageReturnPending = false
    @Published var fileListError: String?
    @Published private(set) var terminalStatus: RemoteTerminalStatus = .idle
    @Published private(set) var terminalNotice: String?

    @Published private(set) var microphoneStatus: MicrophoneStatus = .off
    @Published private(set) var micInputLevel: Float = 0
    @Published private(set) var hostState: HostStateSync?
    @Published var hostFileSaveDir: String = ""
    @Published private(set) var sharedFormatRevision: UInt64 = 0
    @Published private(set) var authenticatedHostName: String?
    @Published private(set) var actualCodec: String?
    @Published private(set) var actualHdr10 = false
    @Published private(set) var actualFullRange = false
    @Published private(set) var hdrFallbackNoticeGeneration: UInt64 = 0
    @Published private(set) var hdrFallbackNotice: String = ""
    @Published private(set) var yuv444FallbackGeneration: UInt64 = 0
    @Published private(set) var actualYuv444 = false
    @Published private(set) var activeScenePreset: String? = nil
    @Published private(set) var activePrivacyMode: String = "off"
    @Published private(set) var activeHostMute: Bool = false
    @Published private(set) var takenOverReason: String? = nil

    let videoDecoder = HardwareVideoDecoder()
    let audioPlayer = LowLatencyAudioPlayer()

    var onCursorShape: ((UInt32, Int, Int, Int, Int, Data) -> Void)?
    var onCursorPos: ((UInt32, UInt16, UInt16) -> Void)?
    var onGamepadHaptics: ((UInt8, UInt8) -> Void)?
    var onStreamNativeSize: ((CGSize) -> Void)?

    private var bridge: StrataCoreBridge?
    private let netQueue = DispatchQueue(label: "com.strata.session", qos: .userInteractive)
    private let pathMonitor = NWPathMonitor()
    private var lastCommittedPathFingerprint: String?
    private var pendingPathFingerprint: String?
    private var pathDebounceWork: DispatchWorkItem?

    private let mediaStateLock = NSLock()
    private var currentConnectionGeneration: UInt64 = 0
    private var connectionGeneration: UInt64 {
        get {
            mediaStateLock.lock()
            defer { mediaStateLock.unlock() }
            return currentConnectionGeneration
        }
        set {
            mediaStateLock.lock()
            currentConnectionGeneration = newValue
            mediaStateLock.unlock()
        }
    }
    private var targetStreamReq: StartStreamRequest?
    private var isHeadlessSession = false
    private var connected = false
    private var userRequestedDisconnect = false
    private var disconnectWork: DispatchWorkItem?
    private var reconnectAttemptCount = 0
    private var recoveringVideo = false
    private var videoRecoveryHandler: (() -> Void)?
    var onVideoRecovery: (() -> Void)? {
        get {
            mediaStateLock.lock()
            defer { mediaStateLock.unlock() }
            return videoRecoveryHandler
        }
        set {
            mediaStateLock.lock()
            videoRecoveryHandler = newValue
            mediaStateLock.unlock()
        }
    }
    private var lastDecodeRecoveryRequest: CFTimeInterval = 0
    private var decodeRecoveryWork: DispatchWorkItem?
    private var disconnectCompletion: ((SessionExitOutcome) -> Void)?
    private var firstFramePresentedAt: CFTimeInterval?
    private var lastStreamNativeSize: CGSize = .zero
    private var lastStreamFormatRevision: UInt64 = 0
    private var heldInputReleases = Set<InputEvent>()
    private var foregroundInputAllowed = false
    private var canSendLocalInput: Bool { connected && foregroundInputAllowed }
    private var localAudioMuted = false

    private var groupImageClipboard = GroupImageClipboardAssembler()
    private var autoClipboardSync = true
    private var clipboardChangeCount: Int?
    private var clipboardPollTimer: DispatchSourceTimer?
    private var lastClipboardDigest: Data?
    private var appliesRemoteClipboard: Bool { !userRequestedDisconnect && connected && autoClipboardSync }

    private var incomingFile: IncomingFileTransfer?
    private var queuedDownloads: [FileEntryInfo] = []
    private var outgoingFile: OutgoingFileTransfer?
    private var pendingUploadAcks: Set<UInt64> = []
    private var waitingForUploadInit = false
    private var uploadDirectory: String?
    private var uploadNeedsResume = false
    private var currentFilePath = ""

    private var terminalUTF8Tail = Data()
    private var remoteTerminal: RemoteTerminalProgress?
    private var micProgress: MicrophoneProgress?
    private var activeMicRequest: UInt64?
    private var micPermissionRequest: UInt64 = 0
    private var lastMicLevelPublishedAt: CFTimeInterval = 0
    private var micWatchdogTimer: DispatchSourceTimer?
    private var keepaliveTimer: DispatchSourceTimer?
    private var waitFirstFrameWork: DispatchWorkItem?

    private let decodeMetricsLock = NSLock()
    private var lastDecodeMs: Double = 0

    init() {
        audioPlayer.onMicCaptureEvent = { [weak self] event in
            self?.netQueue.async {
                guard let self, let req = self.activeMicRequest else { return }
                self.handleMicrophoneCaptureEvent(event, request: req)
            }
        }
        audioPlayer.onMicAudioChunk = { [weak self] chunk, count, rms in
            self?.netQueue.async {
                guard let self, let req = self.activeMicRequest else { return }
                self.sendMicrophoneSample(chunk, count: count, rms: rms, request: req)
            }
        }
        videoDecoder.onDecodeError = { [weak self] in
            self?.netQueue.async { [weak self] in
                guard let self, self.connected, !self.userRequestedDisconnect else { return }
                self.scheduleDecodeRecovery()
            }
        }
        startDebouncedPathMonitor()
    }

    private func scheduleDecodeRecovery() {
        guard decodeRecoveryWork == nil else { return }
        let delay = max(0, 0.5 - (CACurrentMediaTime() - lastDecodeRecoveryRequest))
        let work = DispatchWorkItem { [weak self] in
            guard let self else { return }
            self.decodeRecoveryWork = nil
            guard self.connected, !self.userRequestedDisconnect else { return }
            self.lastDecodeRecoveryRequest = CACurrentMediaTime()
            self.bridge?.requestKeyframe(forceIDR: true)
        }
        decodeRecoveryWork = work
        netQueue.asyncAfter(deadline: .now() + delay, execute: work)
    }

    deinit {
        pathDebounceWork?.cancel()
        pathMonitor.cancel()
        stopTimers()
        bridge?.disconnect()
        bridge = nil
    }

    // MARK: - Unified v5 Connection Entry Points

    func connectV5(
        host: SavedHost,
        panel: LaunchPanel,
        appState: AppState,
        discoveredLan: DiscoveredHost?,
        streamConfig: StartStreamRequest
    ) {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.teardownTransportOnNetQueue()
            self.userRequestedDisconnect = false
            DispatchQueue.main.async { self.takenOverReason = nil }
            self.connectionGeneration &+= 1
            let gen = self.connectionGeneration
            let headless = (panel == .files || panel == .terminal)
            self.isHeadlessSession = headless
            self.targetStreamReq = streamConfig

            let groupConfig = appState.groupConfiguration
            let localId = appState.clientId
            let localName = appState.clientName
            guard let bridge = StrataCoreBridge(
                configuration: groupConfig,
                id: localId,
                deviceName: localName,
                queue: .main,
                mediaReceive: { [weak self] msg in
                    self?.handleMediaMessage(msg, generation: gen)
                },
                receive: { [weak self] msg in
                    self?.handleEventMessage(msg, generation: gen)
                }
            ) else {
                DispatchQueue.main.async { self.state = .failed("无法初始化原生传输引擎") }
                return
            }

            if let lan = discoveredLan {
                bridge.injectLanPeer(lan.toLanPeerDictionary())
            }
            self.bridge = bridge

            let prefs = appState.preferences
            let scenePreset = Self.scenePresetName(for: streamConfig)
            DispatchQueue.main.async {
                self.activeScenePreset = (scenePreset == "balanced") ? nil : scenePreset
                self.actualCodec = streamConfig.codec
                self.actualHdr10 = streamConfig.hdr10
                self.actualYuv444 = streamConfig.yuv444
                self.actualFullRange = streamConfig.fullRangeSdr
            }
            var options: [String: Any] = [
                "stream_mode": headless ? "headless" : "stream",
                "scene_preset": scenePreset,
                "local_device_id": localId,
                "codec": streamConfig.codec,
                "width": Int(streamConfig.width),
                "height": Int(streamConfig.height),
                "fps": Int(min(120, max(15, streamConfig.fps))),
                "bitrate_kbps": Int(min(50_000, max(500, streamConfig.bitrateKbps))),
                "yuv444": streamConfig.yuv444,
                "hdr10": streamConfig.hdr10,
                "full_range": streamConfig.fullRangeSdr,
                "audio_enabled": !headless && streamConfig.audioCodec != "none",
            ]
            if let turnDict = prefs.turnConfigDictionary() {
                if let c = turnDict["custom"] { options["custom_turn"] = c }
                if let cf = turnDict["cloudflare"] { options["cloudflare_turn"] = cf }
            }
            let sanitizedAssistWorker = StrataGroupQrParser.sanitizeWorkerUrl(prefs.assistWorkerUrl)
            if !sanitizedAssistWorker.isEmpty {
                options["assist_worker_url"] = sanitizedAssistWorker
            }
            if let groupConfig {
                options["group_code"] = groupConfig.code
                options["worker_url"] = groupConfig.worker
            }
            if let code = host.deviceCode, !code.isEmpty { options["device_code"] = code }
            if let pin = host.lastPin, !pin.isEmpty { options["pin"] = pin }
            if let saltHex = host.pinSaltHex, !saltHex.isEmpty { options["pin_salt_hex"] = saltHex }
            if let edHex = host.ed25519Hex ?? discoveredLan?.ed25519Hex, !edHex.isEmpty {
                options["ed25519_hex"] = edHex
            } else if let pubB64 = host.pinnedIdentityPubB64,
                      let pubData = Data(base64Encoded: pubB64),
                      pubData.count == 32 {
                options["ed25519_hex"] = pubData.map { String(format: "%02x", $0) }.joined()
            }

            let targetPeer = host.groupDeviceId ?? host.id
            options["peer_id"] = targetPeer

            if let lan = discoveredLan {
                options["lan_peer"] = lan.toLanPeerDictionary()
            } else if !host.allCandidateEndpoints.isEmpty && host.isManualDirect == false {
                var lanDict: [String: Any] = [
                    "device_id": targetPeer,
                    "host_name": host.name,
                    "os": host.osName ?? "Windows",
                    "lan_ips": host.allCandidateEndpoints.filter { !$0.contains(":") },
                    "ipv6_addrs": host.allCandidateEndpoints.filter { $0.contains(":") },
                    "media_port": host.mediaPort,
                ]
                if let edHex = options["ed25519_hex"] as? String { lanDict["ed25519_hex"] = edHex }
                if let code = host.deviceCode { lanDict["device_code"] = code }
                options["lan_peer"] = lanDict
            }

            if host.isManualDirect, let endpoint = host.manualEndpoint, !endpoint.isEmpty {
                options["mode"] = "manual_ip"
                options["manual_endpoint"] = endpoint
                bridge.connectManual(options: options)
            } else if host.groupDeviceId == nil, let code = host.deviceCode, code.count == 9, let pin = host.lastPin, !pin.isEmpty {
                options["mode"] = "assist"
                bridge.connectAssist(options: options)
            } else {
                if let lan = discoveredLan, lan.isUsb {
                    options["mode"] = groupConfig == nil ? "usb" : "auto"
                } else if groupConfig == nil {
                    options["mode"] = "lan"
                } else {
                    options["mode"] = "auto"
                }
                if headless {
                    bridge.connectHeadless(options: options)
                } else {
                    bridge.connectV5(options: options)
                }
            }

            self.startSessionTimers()
            DispatchQueue.main.async {
                self.authenticatedHostName = host.name
                self.activeRouteLabel = host.isManualDirect ? "正在直连" : "正在探测线路"
                self.stats.resolutionText = host.resolutionText ?? "--"
                self.state = .connecting(host.name)
                self.connectStage = .routeDiscovery
                self.routeProbeLog = ["v5 引擎启动：\(host.name) (\(headless ? "无画面" : "桌面串流"))"]
            }
        }
    }

    /// Backwards-compatible group connect adapter.
    func connectGroup(configuration: StrataGroupConfiguration, host: SavedHost, request: StartStreamRequest) {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.teardownTransportOnNetQueue()
            self.userRequestedDisconnect = false
            DispatchQueue.main.async { self.takenOverReason = nil }
            self.connectionGeneration &+= 1
            let gen = self.connectionGeneration
            self.isHeadlessSession = false
            self.targetStreamReq = request
            guard let bridge = StrataCoreBridge(
                configuration: configuration,
                id: host.groupDeviceId ?? UUID().uuidString,
                queue: .main,
                mediaReceive: { [weak self] msg in self?.handleMediaMessage(msg, generation: gen) },
                receive: { [weak self] msg in self?.handleEventMessage(msg, generation: gen) }
            ) else {
                DispatchQueue.main.async { self.state = .failed("无法启动设备组连接") }
                return
            }
            self.bridge = bridge
            var options: [String: Any] = [
                "mode": "auto",
                "stream_mode": "stream",
                "peer_id": host.groupDeviceId ?? host.id,
                "codec": request.codec,
                "width": Int(request.width),
                "height": Int(request.height),
                "fps": Int(min(120, max(15, request.fps))),
                "bitrate_kbps": Int(min(50_000, max(500, request.bitrateKbps))),
                "yuv444": request.yuv444,
                "hdr10": request.hdr10,
                "full_range": request.fullRangeSdr,
            ]
            if let key = host.ed25519Hex, !key.isEmpty {
                options["ed25519_hex"] = key
            } else if let key = host.pinnedIdentityPubB64, let raw = Data(base64Encoded: key), raw.count == 32 {
                options["ed25519_hex"] = raw.hexString
            }
            bridge.connectV5(options: options)
            self.startSessionTimers()
            DispatchQueue.main.async {
                self.authenticatedHostName = host.name
                self.activeRouteLabel = "正在探测线路"
                self.state = .connecting(host.name)
                self.connectStage = .handshake
            }
        }
    }

    /// Backwards-compatible LAN / Assist / Manual connect adapter.
    func connect(
        hostIp: String,
        port: UInt16,
        candidateIps: [String] = [],
        deviceCode: String?,
        clientId: String,
        clientName: String,
        platform: String,
        pin: String?,
        authToken: String?,
        pinnedIdentityPubB64: String? = nil,
        pinnedIdentityFingerprint: String? = nil,
        ed25519Hex: String? = nil,
        streamConfig: StartStreamRequest
    ) {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.teardownTransportOnNetQueue()
            self.userRequestedDisconnect = false
            DispatchQueue.main.async { self.takenOverReason = nil }
            self.connectionGeneration &+= 1
            let gen = self.connectionGeneration
            self.isHeadlessSession = false
            self.targetStreamReq = streamConfig
            guard let bridge = StrataCoreBridge(
                configuration: nil,
                id: clientId,
                deviceName: clientName,
                queue: .main,
                mediaReceive: { [weak self] msg in self?.handleMediaMessage(msg, generation: gen) },
                receive: { [weak self] msg in self?.handleEventMessage(msg, generation: gen) }
            ) else {
                DispatchQueue.main.async { self.state = .failed("无法初始化原生传输引擎") }
                return
            }
            self.bridge = bridge

            let allIps = ([hostIp] + candidateIps).filter { !$0.isEmpty }
            var options: [String: Any] = [
                "stream_mode": "stream",
                "local_device_id": clientId,
                "codec": streamConfig.codec,
                "width": Int(streamConfig.width),
                "height": Int(streamConfig.height),
                "fps": Int(min(120, max(15, streamConfig.fps))),
                "bitrate_kbps": Int(min(50_000, max(500, streamConfig.bitrateKbps))),
                "yuv444": streamConfig.yuv444,
                "hdr10": streamConfig.hdr10,
                "full_range": streamConfig.fullRangeSdr,
            ]
            if let code = deviceCode { options["device_code"] = code }
            if let pin { options["pin"] = pin }

            if allIps.isEmpty, let code = deviceCode, code.count == 9 {
                options["mode"] = "assist"
                bridge.connectAssist(options: options)
            } else {
                options["mode"] = "manual_ip"
                options["manual_endpoint"] = "\(hostIp):\(port)"
                if let ed25519Hex, ed25519Hex.utf8.count == 64 {
                    options["ed25519_hex"] = ed25519Hex
                } else if let edB64 = pinnedIdentityPubB64, let raw = Data(base64Encoded: edB64), raw.count == 32 {
                    options["ed25519_hex"] = raw.hexString
                } else if pinnedIdentityFingerprint != nil {
                    self.teardownTransportOnNetQueue()
                    DispatchQueue.main.async { self.state = .failed("无法匹配设备指纹，请提供 Ed25519 公钥") }
                    return
                }
                bridge.connectManual(options: options)
            }
            self.startSessionTimers()
            DispatchQueue.main.async {
                self.authenticatedHostName = hostIp
                self.activeRouteLabel = "正在建立连接"
                self.state = .connecting(hostIp)
                self.connectStage = .handshake
            }
        }
    }

    func disconnect(completion: ((SessionExitOutcome) -> Void)? = nil) {
        netQueue.async { [weak self] in
            guard let self else { return }
            if self.disconnectWork != nil {
                if let completion {
                    let previous = self.disconnectCompletion
                    self.disconnectCompletion = { outcome in
                        previous?(outcome)
                        completion(outcome)
                    }
                }
                return
            }
            guard let bridge = self.bridge else {
                DispatchQueue.main.async { completion?(.noSession) }
                return
            }
            self.userRequestedDisconnect = true
            self.disconnectCompletion = completion
            DispatchQueue.main.async { self.state = .disconnecting }
            self.stopMicrophone()
            self.queueHeldInputReleases()
            bridge.send(["type": "disconnect"], stream: 1, control: true)
            let work = DispatchWorkItem { [weak self] in
                self?.finishDisconnect(.unconfirmed)
            }
            self.disconnectWork = work
            self.netQueue.asyncAfter(deadline: .now() + .milliseconds(450), execute: work)
        }
    }

    private func finishDisconnect(_ outcome: SessionExitOutcome) {
        guard disconnectWork != nil else { return }
        let completion = disconnectCompletion
        teardownTransportOnNetQueue()
        DispatchQueue.main.async {
            self.state = .idle
            completion?(outcome)
        }
    }

    private func teardownTransportOnNetQueue() {
        stopTimers()
        disconnectWork?.cancel()
        disconnectWork = nil
        disconnectCompletion = nil
        reconnectAttemptCount = 0
        recoveringVideo = false
        lastDecodeRecoveryRequest = 0
        decodeRecoveryWork?.cancel()
        decodeRecoveryWork = nil
        waitFirstFrameWork?.cancel()
        waitFirstFrameWork = nil
        bridge?.disconnect()
        bridge = nil
        videoDecoder.invalidate()
        audioPlayer.resetForNewSession()
        audioPlayer.stop()
        connected = false
        firstFramePresentedAt = nil
        heldInputReleases.removeAll()
        incomingFile = nil
        outgoingFile = nil
        queuedDownloads.removeAll()
        pendingUploadAcks.removeAll()
        waitingForUploadInit = false
        remoteTerminal = nil
        terminalUTF8Tail.removeAll()
        micProgress = nil
        activeMicRequest = nil
        lastMicLevelPublishedAt = 0
        lastStreamNativeSize = .zero
        DispatchQueue.main.async {
            self.terminalStatus = .idle
            self.terminalNotice = nil
            self.microphoneStatus = .off
            self.micInputLevel = 0
            self.hostFileSaveDir = ""
            self.activeCaptureWindow = nil
            self.captureWindows = []
            self.displays = []
        }
    }

    // MARK: - Media & Event Dispatch

    private func handleMediaMessage(_ message: StrataCoreBridge.Message, generation: UInt64) {
        guard generation == connectionGeneration else { return }
        switch message {
        case .video(let data, let flags, let codec, _, _, _):
            guard !isHeadlessSession else { return }
            let vCodec: VideoCodecId = (codec == 1) ? .h264 : .hevc
            let isFullRange = (flags & 0x02) != 0
            let isHdr10 = (flags & 0x04) != 0
            let isYuv444 = (flags & 0x08) != 0
            videoDecoder.decodeAnnexB(
                data,
                codec: vCodec,
                isFullRange: isFullRange,
                isHdr10: isHdr10,
                isYuv444: isYuv444,
                connectionGeneration: generation
            )
            netQueue.async { [weak self] in
                guard let self, self.connectionGeneration == generation else { return }
                let changed = (self.actualHdr10 != isHdr10) || (self.actualYuv444 != isYuv444) || (self.actualFullRange != isFullRange)
                if changed {
                    DispatchQueue.main.async {
                        self.actualHdr10 = isHdr10
                        self.actualYuv444 = isYuv444
                        self.actualFullRange = isFullRange
                        self.actualCodec = vCodec == .h264 ? "h264" : "hevc"
                    }
                }
            }
        case .audio(let opusData):
            guard !isHeadlessSession else { return }
            audioPlayer.enqueueOpus(opusData)
        case .audioPlc:
            guard !isHeadlessSession else { return }
            audioPlayer.enqueueOpusPlc()
        case .cursorShape(let shapeId, let w, let h, let hx, let hy, let rgba):
            onCursorShape?(shapeId, w, h, hx, hy, rgba)
        case .cursorPos(let visible, let shapeId, let xNorm, let yNorm, _):
            let activeShape = visible ? shapeId : 0
            onCursorPos?(activeShape, xNorm, yNorm)
        default:
            break
        }
    }

    private func handleEventMessage(_ message: StrataCoreBridge.Message, generation: UInt64) {
        netQueue.async { [weak self] in
            guard let self, self.connectionGeneration == generation else { return }
            switch message {
            case .state(let st):
                self.handleV5StateEvent(st)
            case .telemetry(let snap):
                self.handleTelemetrySnapshot(snap)
            case .control(let data):
                self.handleControlJsonData(data)
            case .gamepadHaptics(let large, let small):
                let l = UInt8((min(1.0, max(0.0, large)) * 255.0).rounded())
                let r = UInt8((min(1.0, max(0.0, small)) * 255.0).rounded())
                let handler = self.onGamepadHaptics
                DispatchQueue.main.async {
                    handler?(l, r)
                }
            default:
                break
            }
        }
    }

    private func handleV5StateEvent(_ st: StrataSessionStateEvent) {
        let logEntry = "[\(st.state)] \(st.routeDisplayLabel)\(st.detail.map { " · \($0)" } ?? "")"
        DispatchQueue.main.async {
            if self.routeProbeLog.last != logEntry {
                self.routeProbeLog.append(logEntry)
                if self.routeProbeLog.count > 40 { self.routeProbeLog.removeFirst() }
            }
            if !st.route.isEmpty && st.route != "disconnected" {
                self.activeRouteLabel = st.routeDisplayLabel
                self.stats.routeKind = st.route
            }
        }

        switch st.state {
        case "connecting_lan":
            DispatchQueue.main.async { self.connectStage = .routeDiscovery }
        case "connecting_p2p":
            DispatchQueue.main.async { self.connectStage = .handshake }
        case "punching_5g":
            DispatchQueue.main.async {
                self.connectStage = .handshake
                self.wanDiagnosticHint = "正在尝试建立 P2P 直连，如长时间无响应可配置 TURN 中继"
            }
        case "connected_lan", "connected_p2p", "connected_relay":
            guard !userRequestedDisconnect else { return }
            let wasReconnecting = recoveringVideo
            recoveringVideo = false
            if wasReconnecting {
                resetVideoWatchdog()
                bridge?.requestKeyframe(forceIDR: true)
            }
            connected = true
            if wasReconnecting, let file = incomingFile, let previousId = file.id {
                cancelFileOnHost(previousId)
                do {
                    try requestDownload(file)
                    updateFileTransfer("正在续传「\(file.entry.name)」")
                } catch {
                    incomingFile = nil
                    updateFileTransfer("无法继续下载：\(error.localizedDescription)")
                    startNextQueuedDownloadIfNeeded()
                }
            }
            if wasReconnecting, outgoingFile != nil, pendingUploadAcks.isEmpty {
                uploadNeedsResume = true
                pumpUpload()
            }
            let modeIsHeadless = isHeadlessSession || st.mode == "headless"
            if !modeIsHeadless {
                if wasReconnecting {
                    audioPlayer.resetForNewSession()
                }
                audioPlayer.start()
                audioPlayer.setPlaybackMuted(localAudioMuted)
            }
            bridge?.send(["type": "sources"], stream: 1, control: true)
            DispatchQueue.main.async {
                self.clipboardChangeCount = UIPasteboard.general.changeCount
                self.wanDiagnosticHint = nil
                self.connectStage = modeIsHeadless ? .startingStream : .waitingForFirstFrame
                if modeIsHeadless {
                    self.state = .streaming
                }
            }
            if !modeIsHeadless && !wasReconnecting {
                scheduleWaitingFirstFrameFallback()
            }
        case "upgrading_direct":
            DispatchQueue.main.async {
                self.stats.upgrading = true
                self.latestHostNotice = "发现直连通道，正在无感热升级..."
            }
        case "reconnecting":
            guard !userRequestedDisconnect else { return }
            reconnectAttemptCount += 1
            recoveringVideo = true
            waitFirstFrameWork?.cancel()
            audioPlayer.resetForNewSession()
            let attempt = reconnectAttemptCount
            DispatchQueue.main.async {
                self.state = .reconnecting(attempt, "网络切换中，正在自动无缝恢复…")
            }
        case "disconnected":
            let detail = st.detail ?? "连接已断开"
            connected = false
            stopMicrophone()
            if !userRequestedDisconnect {
                DispatchQueue.main.async {
                    self.activeRouteLabel = "已断开"
                    if self.takenOverReason != nil || detail.contains("接管") {
                        self.takenOverReason = self.takenOverReason ?? detail
                        self.state = .idle
                    } else {
                        self.state = .failed(detail)
                    }
                    self.terminalStatus = .closed(detail)
                }
            }
        default:
            break
        }
    }

    private func resetVideoWatchdog() {
        guard !isHeadlessSession else { return }
        firstFramePresentedAt = nil
        videoDecoder.resetInlineForRecovery { [weak self] in
            self?.onVideoRecovery?()
        }
        scheduleWaitingFirstFrameFallback()
    }

    private func scheduleWaitingFirstFrameFallback() {
        waitFirstFrameWork?.cancel()
        let work = DispatchWorkItem { [weak self] in
            guard let self, self.connected, !self.userRequestedDisconnect, self.firstFramePresentedAt == nil else { return }
            self.bridge?.requestKeyframe(forceIDR: true)
        }
        waitFirstFrameWork = work
        netQueue.asyncAfter(deadline: .now() + 1.5, execute: work)
    }

    private func handleTelemetrySnapshot(_ snap: StrataV5TelemetrySnapshot) {
        audioPlayer.updateNetworkJitterMs(snap.jitterMs ?? 0)
        decodeMetricsLock.lock()
        let dec = lastDecodeMs
        decodeMetricsLock.unlock()

        DispatchQueue.main.async {
            self.activeRouteLabel = snap.route
            self.stats.routeKind = snap.routeKind
            self.stats.rttMs = snap.rttMs ?? 0
            self.stats.jitterMs = snap.jitterMs ?? 0
            self.stats.fps = snap.fps
            self.stats.bitrateMbps = snap.bitrateKbps / 1000.0
            self.stats.lossPct = snap.lossPct ?? 0
            self.stats.fecRecovered = snap.fecRecovered
            self.stats.nackRetransmits = snap.nackRetransmits ?? 0
            self.stats.upgrading = snap.upgrading
            self.stats.decodeMs = dec
            if !snap.resolution.isEmpty { self.stats.resolutionText = snap.resolution }
            if !snap.codec.isEmpty && snap.codec != "none" { self.stats.codecText = snap.codec }
        }
    }

    private func handleControlJsonData(_ data: Data) {
        guard String(data: data, encoding: .utf8) != nil else {
            NSLog("Strata: invalid UTF-8 in control message")
            return
        }
        guard let value = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let typeName = value["type"] as? String else { return }

        switch typeName {
        case "disconnected_ack":
            finishDisconnect(value["audio_restored"] as? Bool == false ? .audioRestoreFailed : .confirmed)
        case "stream_started":
            if let started = try? JSONDecoder().decode(StreamStartedResponse.self, from: data) {
                let parsedDisplays = (value["displays"].flatMap { try? JSONSerialization.data(withJSONObject: $0) })
                    .flatMap { try? JSONDecoder().decode([DisplayInfo].self, from: $0) }
                let nextBitrate = (value["bitrate_kbps"] as? NSNumber)?.uint32Value
                if let prev = self.targetStreamReq {
                    self.targetStreamReq = StartStreamRequest(
                        displayIndex: prev.displayIndex,
                        codec: started.codec,
                        width: started.width,
                        height: started.height,
                        fps: started.fps > 0 ? started.fps : prev.fps,
                        bitrateKbps: nextBitrate ?? prev.bitrateKbps,
                        audioCodec: prev.audioCodec,
                        fecEnabled: prev.fecEnabled,
                        fullRangeSdr: started.fullRange ?? prev.fullRangeSdr,
                        hdr10: started.hdr10 ?? prev.hdr10,
                        yuv444: started.yuv444 ?? prev.yuv444,
                        hardwareCursor: prev.hardwareCursor
                    )
                }
                DispatchQueue.main.async {
                    if let parsedDisplays, !parsedDisplays.isEmpty {
                        self.displays = parsedDisplays
                        if let d = parsedDisplays.first(where: \.primary) ?? parsedDisplays.first {
                            self.activeDisplayIndex = d.index
                        }
                    }
                    self.stats.resolutionText = "\(started.width)x\(started.height)"
                    self.actualCodec = started.codec
                    if let fullRange = started.fullRange { self.actualFullRange = fullRange }
                    if let hdr10 = started.hdr10 { self.actualHdr10 = hdr10 }
                    if let yuv444 = started.yuv444 { self.actualYuv444 = yuv444 }
                    self.state = .streaming
                }
            }
        case "capabilities":
            if let caps = try? JSONDecoder().decode(HostCapabilities.self, from: data) {
                DispatchQueue.main.async { self.hostCapabilities = caps }
            }
        case "host_state":
            let saveDir = (value["file_save_dir"] as? String)?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
            if let sync = try? JSONDecoder().decode(HostStateSync.self, from: data) {
                DispatchQueue.main.async {
                    self.hostState = sync
                    self.activePrivacyMode = sync.privacyMode
                    self.activeHostMute = sync.hostMuteEnabled
                    self.hostFileSaveDir = saveDir
                }
            } else if !saveDir.isEmpty {
                DispatchQueue.main.async {
                    self.hostFileSaveDir = saveDir
                }
            }
        case "sources":
            let parsedDisplays = (try? JSONSerialization.data(withJSONObject: value["displays"] ?? []))
                .flatMap { try? JSONDecoder().decode([DisplayInfo].self, from: $0) } ?? []
            let windows = (value["windows"] as? [[String: Any]] ?? []).compactMap { w -> CaptureWindowInfo? in
                guard let hwnd = (w["hwnd"] as? String).flatMap(UInt64.init) ?? (w["hwnd"] as? NSNumber)?.uint64Value,
                      let title = w["title"] as? String else { return nil }
                let width = (w["width"] as? NSNumber)?.uint32Value ?? 0
                let height = (w["height"] as? NSNumber)?.uint32Value ?? 0
                return CaptureWindowInfo(
                    hwnd: hwnd,
                    title: title,
                    processName: (w["process_name"] as? String) ?? "",
                    width: width,
                    height: height
                )
            }
            DispatchQueue.main.async {
                if !parsedDisplays.isEmpty { self.displays = parsedDisplays }
                self.captureWindows = windows
                self.isLoadingCaptureWindows = false
                self.captureWindowListError = nil
            }
        case "format":
            let fullRange = value["full_range"] as? Bool ?? actualFullRange
            let hdr10 = value["hdr10"] as? Bool ?? actualHdr10
            let yuv444 = value["yuv444"] as? Bool ?? actualYuv444
            let width = value["width"] as? Int
            let height = value["height"] as? Int
            let fps = (value["fps"] as? NSNumber)?.uint32Value
            let bitrate = (value["bitrate_kbps"] as? NSNumber)?.uint32Value
            let codec = value["codec"] as? String
            let wasHdrRequested = (targetStreamReq?.hdr10 == true) || actualHdr10
            if let prev = self.targetStreamReq {
                self.targetStreamReq = StartStreamRequest(
                    displayIndex: prev.displayIndex,
                    codec: codec ?? prev.codec,
                    width: width.map(UInt32.init) ?? prev.width,
                    height: height.map(UInt32.init) ?? prev.height,
                    fps: fps ?? prev.fps,
                    bitrateKbps: bitrate ?? prev.bitrateKbps,
                    audioCodec: prev.audioCodec,
                    fecEnabled: prev.fecEnabled,
                    fullRangeSdr: fullRange,
                    hdr10: hdr10,
                    yuv444: yuv444,
                    hardwareCursor: prev.hardwareCursor
                )
            }
            DispatchQueue.main.async {
                if wasHdrRequested && !hdr10 {
                    self.hdrFallbackNotice = (value["reason"] as? String) ?? "目标显示器不支持 HDR10，已自动切回 SDR"
                    self.hdrFallbackNoticeGeneration &+= 1
                }
                if let codec, !codec.isEmpty { self.actualCodec = codec }
                self.actualFullRange = fullRange
                self.actualHdr10 = hdr10
                self.actualYuv444 = yuv444
                if let width, let height { self.stats.resolutionText = "\(width)x\(height)" }
            }
        case "notice":
            if let msg = value["message"] as? String {
                let code = value["code"] as? String ?? ""
                if code == "ERR_MIC_DISABLED" || code == "ERR_MIC_UNAVAILABLE" || code == "ERR_MIC_NO_DRIVER" {
                    failMicrophone(msg)
                }
                DispatchQueue.main.async { self.latestHostNotice = msg }
            }
        case "host_mute":
            let muted = value["muted"] as? Bool ?? false
            DispatchQueue.main.async { self.activeHostMute = muted }
        case "privacy":
            let mode = value["mode"] as? String ?? "off"
            DispatchQueue.main.async { self.activePrivacyMode = mode }
        case "clipboard":
            if appliesRemoteClipboard, let text = value["text"] as? String {
                applyRemoteClipboard(text: text, imageData: nil)
            }
        case "image_clipboard":
            if appliesRemoteClipboard,
               let id = value["id"] as? String,
               let index = value["index"] as? Int,
               let total = value["total"] as? Int,
               let b64 = value["data_b64"] as? String,
               let png = groupImageClipboard.push(id: id, index: index, total: total, dataB64: b64) {
                applyRemoteClipboard(text: nil, imageData: png)
            }
        case "thumbnail_resp":
            if let thumb = try? JSONDecoder().decode(ThumbnailResponseMsg.self, from: data) {
                DispatchQueue.main.async { self.latestThumbnailB64 = thumb.jpegB64 }
            }
        case "app_list_resp":
            if let resp = try? JSONDecoder().decode(AppListResp.self, from: data) {
                DispatchQueue.main.async { self.quickApps = resp.apps }
            }
        case "file_list_resp":
            if let resp = try? JSONDecoder().decode(FileListRespMsg.self, from: data) {
                DispatchQueue.main.async {
                    self.fileListError = resp.error
                    if resp.error == nil {
                        self.currentFilePath = resp.path
                        self.remoteFileEntries = resp.entries
                    }
                    self.isLoadingFileList = false
                }
            }
        case "file_chunk":
            if let ch = try? JSONDecoder().decode(FileChunkMsg.self, from: data) {
                handleFileChunk(ch)
            }
        case "file_chunk_ack":
            if let transferId = value["transfer_id"] as? String,
               let offset = (value["offset"] as? NSNumber)?.uint64Value,
               let file = outgoingFile, file.id == transferId, pendingUploadAcks.remove(offset) != nil {
                waitingForUploadInit = false
                pumpUpload()
            }
        case "file_complete":
            if let done = try? JSONDecoder().decode(FileCompleteMsg.self, from: data) {
                handleFileComplete(done)
            }
        case "terminal_status":
            if let st = try? JSONDecoder().decode(TerminalStatusMsg.self, from: data) {
                handleTerminalStatus(st)
            }
        case "terminal_opened":
            DispatchQueue.main.async { self.terminalStatus = .ready }
        case "terminal_data":
            if let td = try? JSONDecoder().decode(TerminalDataMsg.self, from: data) {
                handleTerminalData(td)
            }
        case "terminal_error":
            let err = (value["error"] as? String) ?? "远程终端启动失败"
            DispatchQueue.main.async {
                self.terminalStatus = .unavailable(err)
                self.terminalNotice = err
            }
        case "mic_status":
            if let st = try? JSONDecoder().decode(MicUplinkStatus.self, from: data) {
                handleMicUplinkStatus(st)
            }
        case "session_taken_over":
            let reason = (value["reason"] as? String).flatMap { $0.isEmpty ? nil : $0 }
                ?? "连接已被设备空间内其他设备接管"
            userRequestedDisconnect = true
            stopMicrophone()
            stopTimers()
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.takenOverReason = reason
                self.state = .idle
            }
        default:
            break
        }
    }

    // MARK: - Presentation & Lifecycle Hooks

    func recordFirstPresentation(generation: UInt64, at presentedAt: CFTimeInterval) {
        netQueue.async { [weak self] in
            guard let self, self.connectionGeneration == generation, self.connected, !self.recoveringVideo, !self.userRequestedDisconnect, self.firstFramePresentedAt == nil else { return }
            self.firstFramePresentedAt = presentedAt
            self.waitFirstFrameWork?.cancel()
            DispatchQueue.main.async {
                self.state = .streaming
            }
        }
    }

    func recordDecodeLatency(_ ms: Double) {
        decodeMetricsLock.lock()
        lastDecodeMs = ms
        decodeMetricsLock.unlock()
    }

    func handleForegroundResume() {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.bridge?.requestKeyframe(forceIDR: true)
            self.audioPlayer.ensureRunningIfNeeded()
        }
    }

    // MARK: - Input & Keyframe

    func setLocalInputEnabled(_ enabled: Bool) {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.foregroundInputAllowed = enabled
            if !enabled {
                self.queueHeldInputReleases()
            }
        }
    }

    func sendInput(_ events: [InputEvent]) {
        guard !events.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            let allowed = self.canSendLocalInput ? events : events.filter(\.isRelease)
            guard !allowed.isEmpty else { return }
            self.trackHeldInputReleasesOnNetQueue(allowed)
            self.bridge?.sendInputBatch(allowed)
        }
    }

    func sendReliableReleases(_ events: [InputEvent]) {
        guard !events.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            for ev in events { self.heldInputReleases.remove(ev) }
            let releases = events.filter(\.isRelease)
            if !self.sendControlInputOnNetQueue(releases) {
                let touchReleases = releases.filter {
                    if case .touchContact = $0 { return true }
                    return false
                }
                guard !touchReleases.isEmpty else { return }
                let generation = self.connectionGeneration
                self.netQueue.asyncAfter(deadline: .now() + .milliseconds(30)) { [weak self] in
                    guard let self, self.connected, self.connectionGeneration == generation else { return }
                    self.sendControlInputOnNetQueue(touchReleases)
                }
            }
        }
    }

    func sendKeyboardInput(_ events: [InputEvent]) {
        guard !events.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            let allowed = self.canSendLocalInput ? events : events.filter(\.isRelease)
            guard !allowed.isEmpty else { return }
            self.trackHeldInputReleasesOnNetQueue(allowed)
            self.sendControlInputOnNetQueue(allowed)
        }
    }

    private func trackHeldInputReleasesOnNetQueue(_ events: [InputEvent]) {
        for event in events {
            if let release = event.trackedRelease {
                if event.isRelease {
                    heldInputReleases.remove(release)
                } else {
                    heldInputReleases.insert(release)
                }
            }
        }
    }

    @discardableResult
    private func sendControlInputOnNetQueue(_ events: [InputEvent]) -> Bool {
        let payloads = events.compactMap { event -> [String: Any]? in
            switch event {
            case let .touchContact(id, phase, x, y):
                return ["TouchContact": ["id": id, "phase": phase, "x_norm": x, "y_norm": y] as [String: Any]]
            case let .penContact(phase, x, y, pressure, tiltX, tiltY, buttons):
                return ["PenContact": ["phase": phase, "x_norm": x, "y_norm": y,
                                       "pressure": pressure, "tilt_x": tiltX, "tilt_y": tiltY, "buttons": buttons] as [String: Any]]
            case let .keyEvent(vk, scancode, down, extended):
                return ["KeyEvent": ["vk": vk, "scancode": scancode, "down": down, "extended": extended] as [String: Any]]
            case let .mouseButton(button, false):
                return ["MouseButton": ["button": button, "down": false] as [String: Any]]
            case let .unicodeText(text):
                return ["UnicodeText": ["text": text]]
            case .gamepadState(0, 0, 0, 0, 0, 0, 0):
                return ["GamepadState": ["buttons": 0, "lt": 0, "rt": 0, "lx": 0, "ly": 0, "rx": 0, "ry": 0]]
            default:
                return nil
            }
        }
        guard !payloads.isEmpty else { return true }
        return bridge?.send(["type": "input", "events": payloads], stream: 1, control: true) == true
    }

    private func queueHeldInputReleases() {
        guard !heldInputReleases.isEmpty else { return }
        let releases = Array(heldInputReleases)
        heldInputReleases.removeAll()
        bridge?.sendInputBatch(releases)
        sendControlInputOnNetQueue(releases)
    }

    func requestKeyframe() {
        netQueue.async { [weak self] in
            self?.bridge?.requestKeyframe(forceIDR: true)
        }
    }

    // MARK: - Stream Controls (Quality / Scene / Display / Window / Privacy / Apps)

    func toggleScenePreset(_ preset: String, completion: ((String?) -> Void)? = nil) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            let next = (self.activeScenePreset == preset && preset != "balanced") ? "balanced" : preset
            self.applyScenePresetLocked(next)
            let resolved: String? = (next == "balanced") ? nil : next
            if let completion {
                DispatchQueue.main.async { completion(resolved) }
            }
        }
    }

    func applyScenePreset(_ preset: String) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.applyScenePresetLocked(preset)
        }
    }

    private func applyScenePresetLocked(_ preset: String) {
        let updated: (codec: String, fps: UInt32, bps: UInt32, yuv444: Bool, hdr10: Bool, fullRange: Bool, w: UInt32, h: UInt32)
        switch preset {
        case "office_444":
            updated = ("hevc", 60, 20_000, true, false, true, 0, 0)
        case "game_120hz":
            updated = ("hevc", 120, 35_000, false, false, true, 0, 0)
        case "5g_saver":
            updated = ("h264", 30, 4_500, false, false, false, 1280, 720)
        default:
            updated = ("hevc", 60, 15_000, false, false, true, 0, 0)
        }
        self.sendQualityPayload(
            bitrateKbps: updated.bps,
            fullRange: updated.fullRange,
            hdr10: updated.hdr10,
            yuv444: updated.yuv444,
            width: updated.w,
            height: updated.h,
            fps: updated.fps,
            codec: updated.codec,
            scenePreset: (preset == "balanced") ? nil : preset
        )
        DispatchQueue.main.async {
            self.latestHostNotice = Self.sceneNotice(preset)
        }
    }

    func updateQuality(
        width: UInt32? = nil,
        height: UInt32? = nil,
        fps: UInt32? = nil,
        bitrateKbps: UInt32? = nil,
        codec: String? = nil
    ) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            let cur = self.targetStreamReq
            let nextBps = bitrateKbps ?? cur?.bitrateKbps ?? 15_000
            let nextFps = fps ?? cur?.fps ?? 60
            let nextCodec = codec ?? self.actualCodec ?? cur?.codec ?? "hevc"
            let nextW = width ?? cur?.width
            let nextH = height ?? cur?.height
            self.sendQualityPayload(
                bitrateKbps: nextBps,
                fullRange: self.actualFullRange,
                hdr10: self.actualHdr10,
                yuv444: self.actualYuv444,
                width: nextW,
                height: nextH,
                fps: nextFps,
                codec: nextCodec,
                scenePreset: nil
            )
        }
    }

    func handleDecoderYuv444Fallback() {
        netQueue.async { [weak self] in
            guard let self else { return }
            let reqHadYuv444 = (self.targetStreamReq?.yuv444 == true)
            if reqHadYuv444 && self.connected {
                self.applyColorModeOnNetQueue(hdr10: self.targetStreamReq?.hdr10 ?? false, yuv444: false)
            }
            DispatchQueue.main.async {
                if reqHadYuv444 || self.actualYuv444 {
                    if !reqHadYuv444 {
                        self.updateColorMode(hdr10: self.actualHdr10, yuv444: false)
                    }
                    self.actualYuv444 = false
                    self.yuv444FallbackGeneration &+= 1
                }
            }
        }
    }

    func updateColorMode(hdr10: Bool, yuv444: Bool) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.applyColorModeOnNetQueue(hdr10: hdr10, yuv444: yuv444)
        }
    }

    private func applyColorModeOnNetQueue(hdr10: Bool, yuv444: Bool) {
        let nextHdr = hdr10
        let nextYuv = nextHdr ? false : yuv444
        let fullRange = nextHdr ? true : (self.targetStreamReq?.fullRangeSdr ?? self.actualFullRange)
        self.sendQualityPayload(
            bitrateKbps: self.targetStreamReq?.bitrateKbps ?? 15_000,
            fullRange: fullRange,
            hdr10: nextHdr,
            yuv444: nextYuv,
            width: self.targetStreamReq?.width,
            height: self.targetStreamReq?.height,
            fps: self.targetStreamReq?.fps,
            codec: "hevc",
            scenePreset: nil
        )
    }

    func updateFullRangeSdr(_ fullRange: Bool) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.sendQualityPayload(
                bitrateKbps: self.targetStreamReq?.bitrateKbps ?? 15_000,
                fullRange: fullRange,
                hdr10: false,
                yuv444: self.actualYuv444,
                width: self.targetStreamReq?.width,
                height: self.targetStreamReq?.height,
                fps: self.targetStreamReq?.fps,
                codec: self.actualCodec ?? self.targetStreamReq?.codec,
                scenePreset: nil
            )
        }
    }

    private func sendQualityPayload(
        bitrateKbps: UInt32,
        fullRange: Bool,
        hdr10: Bool,
        yuv444: Bool,
        width: UInt32?,
        height: UInt32?,
        fps: UInt32?,
        codec: String?,
        scenePreset: String?
    ) {
        let prev = self.targetStreamReq
        let resolvedW = width ?? prev?.width ?? 0
        let resolvedH = height ?? prev?.height ?? 0
        let resolvedFps = min(120, max(15, fps ?? prev?.fps ?? 60))
        let resolvedBitrate = min(50_000, max(500, bitrateKbps))
        let resolvedCodec = (codec?.isEmpty == false ? codec! : (prev?.codec ?? "hevc"))
        let resolvedYuv = hdr10 ? false : yuv444

        self.targetStreamReq = StartStreamRequest(
            displayIndex: prev?.displayIndex ?? self.activeDisplayIndex,
            codec: resolvedCodec,
            width: resolvedW,
            height: resolvedH,
            fps: resolvedFps,
            bitrateKbps: resolvedBitrate,
            audioCodec: prev?.audioCodec ?? "opus",
            fecEnabled: prev?.fecEnabled ?? true,
            fullRangeSdr: fullRange,
            hdr10: hdr10,
            yuv444: resolvedYuv,
            hardwareCursor: prev?.hardwareCursor ?? true
        )

        var payload: [String: Any] = [
            "type": "quality",
            "bitrate_kbps": Int(resolvedBitrate),
            "full_range": fullRange,
            "hdr10": hdr10,
            "yuv444": resolvedYuv,
            "width": Int(resolvedW),
            "height": Int(resolvedH),
            "fps": Int(resolvedFps),
            "codec": resolvedCodec,
        ]
        bridge?.send(payload, stream: 1, control: true)

        DispatchQueue.main.async {
            self.activeScenePreset = scenePreset
            self.actualCodec = resolvedCodec
            self.actualYuv444 = resolvedYuv
            self.actualHdr10 = hdr10
            self.actualFullRange = fullRange
        }
    }

    func setLocalAudioMuted(_ muted: Bool) {
        netQueue.async { [weak self] in
            self?.localAudioMuted = muted
            self?.audioPlayer.setPlaybackMuted(muted)
        }
    }

    func requestCaptureWindows() {
        DispatchQueue.main.async { self.isLoadingCaptureWindows = true }
        netQueue.async { [weak self] in
            self?.bridge?.send(["type": "sources"], stream: 1, control: true)
        }
    }

    func selectCaptureWindow(_ hwnd: UInt64?) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            guard self.bridge?.send(["type": "window", "hwnd": hwnd.map { "\($0)" } ?? "0"],
                                    stream: 1, control: true) == true else { return }
            self.resetVideoWatchdog()
            DispatchQueue.main.async {
                self.activeCaptureWindow = hwnd
                self.sharedFormatRevision &+= 1
            }
        }
    }

    func switchDisplay(index: UInt32) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            guard self.bridge?.send(["type": "display", "index": Int(index)],
                                    stream: 1, control: true) == true else { return }
            self.resetVideoWatchdog()
            DispatchQueue.main.async {
                self.activeDisplayIndex = index
                self.activeCaptureWindow = nil
                self.sharedFormatRevision &+= 1
            }
        }
    }

    func switchToExtendedVirtualDisplay120Hz(displayIndex: UInt32) {
        switchDisplay(index: displayIndex)
        applyScenePreset("game_120hz")
    }

    func lockRemotePC() {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "lock"], stream: 1, control: true) }
    }

    func sendPowerAction(_ action: String) {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "power_action", "action": action], stream: 1, control: true) }
    }

    func setPrivacyMode(_ mode: String) {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "privacy", "mode": mode], stream: 1, control: true) }
    }

    func setHostMute(_ mute: Bool) {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "host_mute", "mute": mute], stream: 1, control: true) }
    }

    func sendCtrlAltDel() {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "send_ctrl_alt_del"], stream: 1, control: true) }
    }

    func sendWinCombo(vk: UInt16, scancode: UInt16) {
        sendInput([
            .keyEvent(vk: 0x5B, scancode: 0x5B, down: true, extended: true),
            .keyEvent(vk: vk, scancode: scancode, down: true, extended: false),
            .keyEvent(vk: vk, scancode: scancode, down: false, extended: false),
            .keyEvent(vk: 0x5B, scancode: 0x5B, down: false, extended: true),
        ])
    }

    func sendShowDesktop() { sendWinCombo(vk: 0x44, scancode: 0x20) }
    func sendTaskView() { sendWinCombo(vk: 0x09, scancode: 0x0F) }
    func sendDesktopShortcut() { sendShowDesktop() }
    func sendTaskViewShortcut() { sendTaskView() }

    func notifyGameModeImeEnglish() {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "game_ime_english"], stream: 1, control: true) }
    }

    func requestQuickLaunchApps() {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "app_list_req"], stream: 1, control: true) }
    }

    func launchQuickApp(_ app: QuickAppInfo) {
        netQueue.async { [weak self] in
            self?.bridge?.send(["type": "launch_app_req", "id": app.id, "path": app.path], stream: 1, control: true)
        }
    }

    func requestDesktopThumbnail() {
        netQueue.async { [weak self] in self?.bridge?.send(["type": "thumbnail_req"], stream: 2, control: false) }
    }

    // MARK: - Bidirectional Clipboard

    func configureClipboardSync(_ enabled: Bool) {
        netQueue.async { [weak self] in
            self?.autoClipboardSync = enabled
        }
    }

    func sendClipboardFromiPad(automatic: Bool = false) {
        DispatchQueue.main.async { [weak self] in
            guard let self else { return }
            let pb = UIPasteboard.general
            if let text = pb.string, !text.isEmpty {
                let bytes = Data(text.utf8)
                let digest = Data(SHA256.hash(data: bytes))
                if automatic && digest == self.lastClipboardDigest { return }
                self.lastClipboardDigest = digest
                self.netQueue.async {
                    self.bridge?.send(["type": "set_clipboard", "text": text], stream: 1, control: true)
                }
            } else if let img = pb.image, let png = img.pngData(),
                      png.count <= GroupImageClipboardAssembler.maxTotalBytes {
                let digest = Data(SHA256.hash(data: png))
                if automatic && digest == self.lastClipboardDigest { return }
                self.lastClipboardDigest = digest
                self.netQueue.async {
                    self.sendClipboardImageChunks(png)
                }
            }
        }
    }

    private func sendClipboardImageChunks(_ png: Data) {
        guard let bridge, !png.isEmpty else { return }
        let chunkSize = GroupImageClipboardAssembler.chunkSize
        let total = (png.count + chunkSize - 1) / chunkSize
        let id = UUID().uuidString
        for index in 0..<total {
            let start = index * chunkSize
            let end = min(png.count, start + chunkSize)
            let b64 = png[start..<end].base64EncodedString()
            bridge.send([
                "type": "image_clipboard",
                "id": id,
                "index": index,
                "total": total,
                "data_b64": b64,
            ], stream: 2, control: false)
        }
    }

    private func applyRemoteClipboard(text: String?, imageData: Data?) {
        guard let bytes = text.map({ Data($0.utf8) }) ?? imageData else { return }
        lastClipboardDigest = Data(SHA256.hash(data: bytes))
        DispatchQueue.main.async {
            guard self.appliesRemoteClipboard else { return }
            let clipboard = UIPasteboard.general
            if let text {
                clipboard.string = text
            } else if let imageData, let image = UIImage(data: imageData) {
                clipboard.image = image
            }
            self.clipboardChangeCount = clipboard.changeCount
        }
    }

    // MARK: - Binary Opus Microphone Uplink (Stream 0 B3 Fix)

    func setMicUplinkEnabled(_ enabled: Bool) {
        micPermissionRequest &+= 1
        let request = micPermissionRequest
        guard enabled else {
            netQueue.async { [weak self] in self?.stopMicrophone() }
            return
        }
        DispatchQueue.main.async { self.microphoneStatus = .waitingForPermission }
        AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
            guard let self else { return }
            self.netQueue.async {
                guard request == self.micPermissionRequest else { return }
                guard granted else {
                    self.failMicrophone("请在 iOS 系统设置中允许麦克风权限")
                    return
                }
                guard self.connected else {
                    self.failMicrophone("请先建立远程连接")
                    return
                }
                self.activeMicRequest = request
                let gen = UInt32(truncatingIfNeeded: request)
                self.micProgress = MicrophoneProgress(generation: gen, supportsReceipt: true, now: CACurrentMediaTime())
                self.bridge?.send(["type": "mic_start", "generation": Int(gen)], stream: 1, control: true)
                self.audioPlayer.setMicUplinkEnabled(true)
                self.publishMicrophone(.startingCapture, request: request)
            }
        }
    }

    private func handleMicrophoneCaptureEvent(_ event: MicrophoneCaptureEvent, request: UInt64) {
        guard request == activeMicRequest else { return }
        switch event {
        case .starting:
            publishMicrophone(.startingCapture, request: request)
        case .interrupted:
            micProgress?.suspendCapture(at: CACurrentMediaTime())
            publishMicrophone(.paused("音频会话已中断"), request: request)
        case .failed(let reason):
            failMicrophone(reason)
        }
    }

    private func sendMicrophoneSample(_ opusChunk: Data, count: UInt16, rms: Float, request: UInt64) {
        guard request == activeMicRequest, connected else { return }
        bridge?.sendMicOpus(opusChunk)
        let now = CACurrentMediaTime()
        if let next = micProgress?.sample(at: now) {
            publishMicrophone(next, request: request)
        }
        if now - lastMicLevelPublishedAt >= 0.066 {
            lastMicLevelPublishedAt = now
            DispatchQueue.main.async { self.micInputLevel = rms }
        }
    }

    private func handleMicUplinkStatus(_ status: MicUplinkStatus) {
        guard let state = micProgress?.receiver(status, at: CACurrentMediaTime()),
              let request = activeMicRequest else { return }
        if case .failed(let reason) = state {
            failMicrophone(reason)
        } else {
            publishMicrophone(state, request: request)
        }
    }

    private func stopMicrophone() {
        let gen = micProgress?.generation
        activeMicRequest = nil
        micProgress = nil
        lastMicLevelPublishedAt = 0
        audioPlayer.setMicUplinkEnabled(false)
        if let gen {
            bridge?.send(["type": "mic_stop", "generation": Int(gen)], stream: 1, control: true)
        }
        DispatchQueue.main.async {
            self.microphoneStatus = .off
            self.micInputLevel = 0
        }
    }

    private func failMicrophone(_ reason: String) {
        stopMicrophone()
        DispatchQueue.main.async { self.microphoneStatus = .failed(reason) }
    }

    private func publishMicrophone(_ status: MicrophoneStatus, request: UInt64) {
        guard request == activeMicRequest else { return }
        DispatchQueue.main.async { self.microphoneStatus = status }
    }

    // MARK: - Stream 2 Bulk File Transfer

    func requestFileList(path: String) {
        DispatchQueue.main.async {
            self.fileListError = nil
            self.isLoadingFileList = true
        }
        netQueue.async { [weak self] in
            guard let self else { return }
            guard self.bridge?.send(["type": "file_list_req", "path": path], stream: 2, control: false) == true else {
                DispatchQueue.main.async {
                    self.fileListError = "无法向电脑请求文件列表"
                    self.isLoadingFileList = false
                }
                return
            }
        }
    }

    func downloadRemoteFile(entry: FileEntryInfo) {
        downloadRemoteFiles([entry])
    }

    func downloadRemoteFiles(_ entries: [FileEntryInfo]) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.queuedDownloads.append(contentsOf: entries.filter { !$0.isDir })
            self.startNextQueuedDownloadIfNeeded()
        }
    }

    func uploadLocalFile(url: URL, targetDir: String?) {
        startUpload(url: url, targetDir: targetDir, importedPhoto: nil)
    }

    func uploadImportedPhoto(_ photo: ImportedPhoto, targetDir: String?, connectionGeneration: UInt64) {
        netQueue.async { [weak self] in
            guard let self, self.connectionGeneration == connectionGeneration else { return }
            self.startUploadOnNetQueue(url: photo.url, targetDir: targetDir, importedPhoto: photo)
        }
    }

    private func startUpload(url: URL, targetDir: String?, importedPhoto: ImportedPhoto?) {
        netQueue.async { [weak self] in
            self?.startUploadOnNetQueue(url: url, targetDir: targetDir, importedPhoto: importedPhoto)
        }
    }

    private func startUploadOnNetQueue(url: URL, targetDir: String?, importedPhoto: ImportedPhoto?) {
        guard connected else { return }
        guard outgoingFile == nil else {
            updateFileTransfer("请等待当前上传结束")
            return
        }
        do {
            let file = try OutgoingFileTransfer(url: url, importedPhoto: importedPhoto)
            outgoingFile = file
            uploadDirectory = nil
            uploadNeedsResume = true
            updateFileTransfer("正在上传「\(file.name)」")
            pumpUpload()
        } catch {
            updateFileTransfer("无法开始上传：\(error.localizedDescription)")
        }
    }

    func toggleFileTransferPause() {
        netQueue.async { [weak self] in
            guard let self, let out = self.outgoingFile else { return }
            out.paused.toggle()
            self.uploadNeedsResume = true
            if !out.paused { self.pumpUpload() }
            self.updateFileTransfer(out.paused ? "已暂停上传「\(out.name)」" : "继续上传「\(out.name)」")
        }
    }

    func cancelFileTransfer() {
        netQueue.async { [weak self] in
            guard let self else { return }
            if let inc = self.incomingFile {
                if let incId = inc.id {
                    self.cancelFileOnHost(incId)
                }
                self.incomingFile = nil
            }
            if let out = self.outgoingFile {
                out.cancelRequested = true
                self.cancelFileOnHost(out.id)
                self.outgoingFile = nil
                self.pendingUploadAcks.removeAll()
                self.waitingForUploadInit = false
            }
            self.queuedDownloads.removeAll()
            self.updateFileTransfer("已取消文件传输")
        }
    }

    private func startNextQueuedDownloadIfNeeded() {
        guard incomingFile == nil, !queuedDownloads.isEmpty else { return }
        let next = queuedDownloads.removeFirst()
        do {
            let inc = try IncomingFileTransfer(entry: next)
            incomingFile = inc
            try requestDownload(inc)
            updateFileTransfer("正在下载「\(next.name)」")
        } catch {
            incomingFile = nil
            updateFileTransfer("无法准备下载：\(error.localizedDescription)")
            startNextQueuedDownloadIfNeeded()
        }
    }

    private func requestDownload(_ file: IncomingFileTransfer) throws {
        let transferId = UUID().uuidString
        guard sendTypedBulk("file_download_req", body: FileDownloadReqMsg(
            transferId: transferId, remotePath: file.entry.path, offset: file.byteCount
        )) else { throw TransferIOError.sendFailed }
        file.id = transferId
    }

    private func pumpUpload() {
        guard let file = outgoingFile, !file.paused, file.expectedHash == nil,
              !waitingForUploadInit else { return }
        do {
            if uploadNeedsResume {
                guard pendingUploadAcks.isEmpty else { return }
                guard sendTypedBulk("file_upload_init", body: FileUploadInitMsg(
                    transferId: file.id, fileName: file.name, targetDir: uploadDirectory,
                    totalSize: file.totalSize, offset: file.byteCount
                )) else { throw TransferIOError.sendFailed }
                pendingUploadAcks.insert(file.byteCount)
                waitingForUploadInit = true
                uploadNeedsResume = false
                return
            }
            while pendingUploadAcks.count < 4, let chunk = try file.nextChunk() {
                guard sendTypedBulk("file_chunk", body: chunk) else { throw TransferIOError.sendFailed }
                pendingUploadAcks.insert(chunk.offset)
                let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: file.byteCount), countStyle: .file)
                updateFileTransfer("正在发送「\(file.name)」 · \(size)")
            }
            if pendingUploadAcks.isEmpty {
                let done = try file.completion()
                guard sendTypedBulk("file_complete", body: done) else { throw TransferIOError.sendFailed }
                updateFileTransfer("正在等待电脑校验「\(file.name)」")
            }
        } catch {
            cancelFileOnHost(file.id)
            outgoingFile = nil
            pendingUploadAcks.removeAll()
            waitingForUploadInit = false
            updateFileTransfer("上传失败：\(error.localizedDescription)")
        }
    }

    private func handleFileChunk(_ ch: FileChunkMsg) {
        guard let file = incomingFile, file.id == ch.transferId else { return }
        do {
            try file.append(ch)
            let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: file.byteCount), countStyle: .file)
            updateFileTransfer("正在接收「\(file.entry.name)」 · \(size)")
        } catch {
            cancelFileOnHost(ch.transferId)
            incomingFile = nil
            updateFileTransfer("下载失败：\(error.localizedDescription)")
            startNextQueuedDownloadIfNeeded()
        }
    }

    private func handleFileComplete(_ done: FileCompleteMsg) {
        if let file = incomingFile, file.id == done.transferId {
            incomingFile = nil
            if done.ok {
                do {
                    try file.publish(done)
                    let rec = FileTransferRecord(name: file.entry.name, sizeBytes: done.totalSize, direction: .received, timestamp: Date())
                    DispatchQueue.main.async { self.recentFileTransfers.insert(rec, at: 0) }
                    updateFileTransfer("已保存「\(file.entry.name)」到“文件”App")
                } catch {
                    updateFileTransfer("下载失败：\(error.localizedDescription)")
                }
            } else {
                updateFileTransfer(done.error ?? "文件下载失败")
            }
            startNextQueuedDownloadIfNeeded()
        } else if let file = outgoingFile, file.id == done.transferId {
            outgoingFile = nil
            pendingUploadAcks.removeAll()
            waitingForUploadInit = false
            if done.ok {
                let rec = FileTransferRecord(name: file.name, sizeBytes: done.totalSize, direction: .sent, timestamp: Date())
                DispatchQueue.main.async { self.recentFileTransfers.insert(rec, at: 0) }
                updateFileTransfer("「\(file.name)」上传完成")
            } else {
                updateFileTransfer(done.error ?? "上传校验失败")
            }
        }
    }

    private func cancelFileOnHost(_ transferId: String) {
        sendTypedBulk("file_complete", body: FileCompleteMsg(transferId: transferId, totalSize: 0, sha256Hex: "", ok: false, error: "cancelled"))
    }

    @discardableResult
    private func sendTypedBulk<T: Encodable>(_ typeName: String, body: T) -> Bool {
        guard let data = try? JSONEncoder().encode(body),
              var dict = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return false }
        dict["type"] = typeName
        return bridge?.send(dict, stream: 2, control: false) == true
    }

    private func updateFileTransfer(_ message: String) {
        let canPause = outgoingFile != nil && outgoingFile?.expectedHash == nil
        let paused = outgoingFile?.paused ?? false
        let canCancel = incomingFile != nil || outgoingFile.map { !$0.cancelRequested } == true
        let progress: Double?
        if let file = incomingFile {
            progress = min(1, Double(file.byteCount) / Double(max(1, file.entry.size)))
        } else if let file = outgoingFile {
            progress = file.expectedHash == nil ? min(1, Double(file.byteCount) / Double(max(1, file.totalSize))) : 1
        } else {
            progress = nil
        }
        let gen = connectionGeneration
        DispatchQueue.main.async {
            self.fileTransferStatus = message
            self.canPauseFileTransfer = canPause
            self.fileTransferPaused = paused
            self.canCancelFileTransfer = canCancel
            self.fileTransferProgress = progress
            self.fileTransferConnectionGeneration = gen
        }
    }

    // MARK: - Remote Terminal

    func openRemoteTerminal(termId: UInt32 = 1, cols: UInt16, rows: UInt16) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.terminalUTF8Tail.removeAll()
            self.remoteTerminal = RemoteTerminalProgress(id: termId, supportsStatus: true, startedAt: CACurrentMediaTime())
            self.bridge?.send([
                "type": "terminal_open",
                "term_id": Int(termId),
                "cols": Int(cols),
                "rows": Int(rows),
                "shell": "powershell",
            ], stream: 1, control: true)
            DispatchQueue.main.async {
                self.terminalCarriageReturnPending = false
                self.terminalStatus = .opening
                self.terminalNotice = nil
            }
        }
    }

    func sendTerminalInput(termId: UInt32 = 1, text: String) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            let b64 = Data(text.utf8).base64EncodedString()
            self.bridge?.send([
                "type": "terminal_data",
                "term_id": Int(termId),
                "data_b64": b64,
            ], stream: 1, control: true)
        }
    }

    func resizeRemoteTerminal(termId: UInt32 = 1, cols: UInt16, rows: UInt16) {
        netQueue.async { [weak self] in
            guard let self, self.connected else { return }
            self.bridge?.send([
                "type": "terminal_resize",
                "term_id": Int(termId),
                "cols": Int(cols),
                "rows": Int(rows),
            ], stream: 1, control: true)
        }
    }

    func closeRemoteTerminal(termId: UInt32 = 1) {
        netQueue.async { [weak self] in
            guard let self else { return }
            self.bridge?.send(["type": "terminal_close", "term_id": Int(termId)], stream: 1, control: true)
            self.remoteTerminal = nil
            DispatchQueue.main.async { self.terminalStatus = .idle }
        }
    }

    private func handleTerminalStatus(_ status: TerminalStatusMsg) {
        guard remoteTerminal?.id == status.termId else { return }
        if let phase = remoteTerminal?.apply(status) {
            DispatchQueue.main.async {
                self.terminalStatus = phase
                self.terminalNotice = nil
            }
        } else if status.state == .busy, remoteTerminal?.status.acceptsInput == true {
            DispatchQueue.main.async { self.terminalNotice = status.message
                let notice = status.message
                DispatchQueue.main.asyncAfter(deadline: .now() + 5) { [weak self] in
                    if self?.terminalNotice == notice { self?.terminalNotice = nil }
                }
            }
        }
    }

    private func handleTerminalData(_ td: TerminalDataMsg) {
        guard td.termId == remoteTerminal?.id,
              let raw = Data(base64Encoded: td.dataB64) else { return }
        var bytes = terminalUTF8Tail
        bytes.append(raw)
        terminalUTF8Tail.removeAll()
        if let start = bytes.indices.reversed().prefix(3).first(where: { bytes[$0] & 0xC0 != 0x80 }) {
            let lead = bytes[start]
            let expected: Int
            switch lead {
            case 0xC2...0xDF: expected = 2
            case 0xE0...0xEF: expected = 3
            case 0xF0...0xF4: expected = 4
            default: expected = 1
            }
            if bytes.distance(from: start, to: bytes.endIndex) < expected {
                terminalUTF8Tail = Data(bytes[start...])
                bytes.removeSubrange(start...)
            }
        }
        guard let str = String(data: bytes, encoding: .utf8) else {
            NSLog("Strata: invalid UTF-8 in terminal output")
            return
        }
        let legacyReady = remoteTerminal?.receivedOutput()
        let clean = Self.stripAnsiSequences(str)
        DispatchQueue.main.async {
            if let legacyReady { self.terminalStatus = legacyReady }
            if self.terminalOutput.count > 48_000 {
                self.terminalOutput = String(self.terminalOutput.suffix(32_000))
            }
            var output = self.terminalOutput
            for character in clean {
                if self.terminalCarriageReturnPending {
                    if character != "\n" {
                        let lineStart = output.lastIndex(of: "\n").map { output.index(after: $0) } ?? output.startIndex
                        output.removeSubrange(lineStart...)
                    }
                    self.terminalCarriageReturnPending = false
                }
                if character == "\r" {
                    self.terminalCarriageReturnPending = true
                } else {
                    output.append(character)
                }
            }
            self.terminalOutput = output
        }
    }

    // MARK: - Debounced NWPathMonitor & Timers

    private func startDebouncedPathMonitor() {
        pathMonitor.pathUpdateHandler = { [weak self] path in
            guard let self else { return }
            let fp = Self.primaryPathFingerprint(path)
            self.netQueue.async {
                if fp == "unsatisfied" {
                    // Do not overwrite last committed interface during transient handoff drops.
                    self.pendingPathFingerprint = nil
                    self.pathDebounceWork?.cancel()
                    self.pathDebounceWork = nil
                    return
                }
                guard self.lastCommittedPathFingerprint != nil else {
                    self.lastCommittedPathFingerprint = fp
                    return
                }
                guard fp != (self.pendingPathFingerprint ?? self.lastCommittedPathFingerprint) else { return }
                self.pendingPathFingerprint = fp
                self.pathDebounceWork?.cancel()
                let work = DispatchWorkItem { [weak self] in
                    guard let self else { return }
                    self.pendingPathFingerprint = nil
                    self.pathDebounceWork = nil
                    guard fp != self.lastCommittedPathFingerprint else { return }
                    self.lastCommittedPathFingerprint = fp
                    if self.connected && !self.userRequestedDisconnect {
                        self.bridge?.networkChanged()
                    }
                }
                self.pathDebounceWork = work
                self.netQueue.asyncAfter(deadline: .now() + 0.45, execute: work)
            }
        }
        pathMonitor.start(queue: netQueue)
    }

    private func startSessionTimers() {
        stopTimers()
        let ka = DispatchSource.makeTimerSource(queue: netQueue)
        ka.schedule(deadline: .now() + 2.0, repeating: .seconds(2))
        ka.setEventHandler { [weak self] in
            guard let self, self.connected else { return }
            self.bridge?.send(["type": "input_keepalive"], stream: 1, control: true)
            if let expired = self.remoteTerminal?.expire(at: CACurrentMediaTime()) {
                DispatchQueue.main.async {
                    self.terminalStatus = expired
                    self.terminalNotice = nil
                }
            }
            if self.autoClipboardSync {
                DispatchQueue.main.async { [weak self] in
                    guard let self, self.connected else { return }
                    let currentCount = UIPasteboard.general.changeCount
                    guard let previous = self.clipboardChangeCount else {
                        self.clipboardChangeCount = currentCount
                        return
                    }
                    if currentCount != previous {
                        self.clipboardChangeCount = currentCount
                        self.sendClipboardFromiPad(automatic: true)
                    }
                }
            }
        }
        keepaliveTimer = ka
        ka.resume()

        let mw = DispatchSource.makeTimerSource(queue: netQueue)
        mw.schedule(deadline: .now() + 1.0, repeating: .seconds(1))
        mw.setEventHandler { [weak self] in
            guard let self, let req = self.activeMicRequest,
                  let failure = self.micProgress?.failure(at: CACurrentMediaTime()) else { return }
            if req == self.micPermissionRequest {
                self.failMicrophone(failure)
            }
        }
        micWatchdogTimer = mw
        mw.resume()
    }

    private func stopTimers() {
        keepaliveTimer?.cancel()
        keepaliveTimer = nil
        clipboardPollTimer?.cancel()
        clipboardPollTimer = nil
        micWatchdogTimer?.cancel()
        micWatchdogTimer = nil
    }

    private static func primaryPathFingerprint(_ path: NWPath) -> String {
        guard path.status == .satisfied, let primary = path.availableInterfaces.first else {
            return "unsatisfied"
        }
        let addrs = interfaceAddresses(for: primary.name)
        return "\(primary.type)|\(primary.name)|\(addrs.v4 ?? "")|\(addrs.v6 ?? "")"
    }

    private static func interfaceAddresses(for ifName: String) -> (v4: String?, v6: String?) {
        var ifaddr: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifaddr) == 0, let first = ifaddr else { return (nil, nil) }
        defer { freeifaddrs(ifaddr) }
        var foundV4: String?
        var foundV6: String?
        var ptr: UnsafeMutablePointer<ifaddrs>? = first
        while let cur = ptr {
            let name = String(cString: cur.pointee.ifa_name)
            if name == ifName, let addr = cur.pointee.ifa_addr {
                let family = Int32(addr.pointee.sa_family)
                var buf = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
                if family == AF_INET {
                    addr.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { sin in
                        var s = sin.pointee.sin_addr
                        inet_ntop(AF_INET, &s, &buf, socklen_t(INET_ADDRSTRLEN))
                    }
                    let ip = String(cString: buf)
                    // Ignore iOS 5G CLAT internal translation range 192.0.0.x & loopback
                    if !ip.hasPrefix("192.0.0.") && ip != "127.0.0.1" && foundV4 == nil {
                        foundV4 = ip
                    }
                } else if family == AF_INET6 {
                    addr.withMemoryRebound(to: sockaddr_in6.self, capacity: 1) { sin6 in
                        var s = sin6.pointee.sin6_addr
                        inet_ntop(AF_INET6, &s, &buf, socklen_t(INET6_ADDRSTRLEN))
                    }
                    let ip = String(cString: buf)
                    if !ip.hasPrefix("fe80:") && ip != "::1" && foundV6 == nil {
                        foundV6 = ip
                    }
                }
            }
            ptr = cur.pointee.ifa_next
        }
        return (foundV4, foundV6)
    }

    private static func scenePresetName(for req: StartStreamRequest) -> String {
        if req.yuv444 { return "office_444" }
        if req.fps >= 120 { return "game_120hz" }
        if req.codec == "h264" && req.bitrateKbps <= 6000 { return "5g_saver" }
        return "balanced"
    }

    private static func sceneNotice(_ preset: String) -> String {
        switch preset {
        case "office_444": return "已切换：办公 4:4:4 原色模式"
        case "game_120hz": return "已切换：游戏 120Hz 高刷模式"
        case "5g_saver": return "已切换：5G 流畅省流模式"
        default: return "已关闭场景，恢复标准均衡（原生分辨率 / 60fps / 15Mbps）"
        }
    }

    private static func stripAnsiSequences(_ text: String) -> String {
        var s = text.replacingOccurrences(of: "\r\n", with: "\n")
        if let oscRegex = try? NSRegularExpression(pattern: "\\u{001B}\\][^\\u{0007}\\u{001B}]*(?:\\u{0007}|\\u{001B}\\\\)") {
            s = oscRegex.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: "")
        }
        if let csiRegex = try? NSRegularExpression(pattern: "\\u{001B}\\[[0-9;?]*[ -/]*[@-~]") {
            s = csiRegex.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: "")
        }
        return s.replacingOccurrences(of: "\u{001B}", with: "")
    }
}
