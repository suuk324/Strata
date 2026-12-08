import AVFoundation
import Combine
import Compression
import CryptoKit
import Foundation
import Network
import QuartzCore
import UIKit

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
    var resolutionText: String = "--"
    var codecText: String = "--"
}

private final class FrameBucket {
    let frameId: UInt32
    let timestampUs: UInt64
    let codec: VideoCodecId
    let isKeyframe: Bool
    let isFullRange: Bool
    let isHdr10: Bool
    let isYuv444: Bool
    let k: Int
    let m: Int
    let byteLen: Int
    var shards: [[UInt8]?]
    var receivedDataCount: Int = 0
    var receivedTotalCount: Int = 0
    var nackSent: Bool = false
    let createdAt: CFAbsoluteTime

    init(shard: VideoShard) {
        self.frameId = shard.frameId
        self.timestampUs = shard.timestampUs
        self.codec = shard.codec
        self.isKeyframe = shard.isKeyframe
        self.isFullRange = shard.isFullRange
        self.isHdr10 = shard.isHdr10
        self.isYuv444 = shard.isYuv444
        self.k = Int(shard.dataShards)
        self.m = Int(shard.parityShards)
        self.byteLen = Int(shard.frameByteLen)
        self.shards = Array(repeating: nil, count: self.k + self.m)
        self.createdAt = CFAbsoluteTimeGetCurrent()
    }

    func missingDataMask(base: Int = 0) -> UInt64 {
        var mask: UInt64 = 0
        for bit in 0..<64 {
            let idx = base + bit
            if idx < k && shards[idx] == nil {
                mask |= (1 << UInt64(bit))
            }
        }
        return mask
    }

    func add(_ shard: VideoShard) -> Bool {
        let idx = Int(shard.shardIndex)
        guard idx >= 0 && idx < shards.count else { return false }
        if shards[idx] == nil {
            shards[idx] = [UInt8](shard.data)
            receivedTotalCount += 1
            if idx < k {
                receivedDataCount += 1
            }
            return true
        }
        return false
    }

    var isRecoverable: Bool {
        receivedTotalCount >= k && k > 0
    }

    func assemble() -> Data? {
        if receivedDataCount < k {
            guard ReedSolomonFEC.decodeMissingData(shards: &shards, k: k, m: m) else {
                return nil
            }
        }
        var out = Data(capacity: byteLen)
        for d in 0..<k {
            guard let chunk = shards[d] else { return nil }
            out.append(contentsOf: chunk)
        }
        if out.count > byteLen {
            out.removeSubrange(byteLen..<out.count)
        }
        return out
    }
}

/// V5 Unified Single-UDP Stream Session:
/// - Multiplexes HandshakePlain (0x00), ARQ ReliableControl (0x01), Video (0x10), Audio (0x11),
///   Input (0x12), CursorPos (0x13), NackBitmap (0x14), KeyframeReq (0x15), Ping/Pong (0x16/0x17)
///   over ONE single UDP socket (`mediaPort = 47990`).
/// - Enforces Ed25519 TOFU host identity verification (blocks MITM), fresh X25519 session keys
///   on every connect & reconnect (zero nonce reuse), and per-channel RFC 6479 256-bit anti-replay.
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
    private var captureWindowRequest: UInt64 = 0
    private var waitingForCaptureWindows = false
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
    private var pendingDownloadQueue: [FileEntryInfo] = []
    @Published var terminalOutput: String = ""
    @Published private(set) var terminalStatus: RemoteTerminalStatus = .idle
    @Published private(set) var terminalNotice: String?
    private var remoteTerminal: RemoteTerminalProgress?
    private var supportsTerminalStatus = false
    @Published private(set) var microphoneStatus: MicrophoneStatus = .off
    @Published private(set) var micInputLevel: Float = 0
    @Published private(set) var hostState: HostStateSync?
    @Published private(set) var sharedFormatRevision: UInt64 = 0
    @Published private(set) var authenticatedHostName: String?
    @Published private(set) var actualCodec: String?
    @Published private(set) var actualHdr10 = false
    @Published private(set) var actualFullRange = false
    @Published private(set) var hdrFallbackNoticeGeneration: UInt64 = 0
    private var reportedHdrFallback = false
    private(set) var hdrFallbackNotice = ""
    @Published private(set) var actualYuv444 = false
    @Published private(set) var activePrivacyMode: String = "off"
    @Published private(set) var activeHostMute: Bool = false

    let videoDecoder = HardwareVideoDecoder()
    private var groupRTC: StrataCoreBridge?
    private var groupAudioFrame: UInt32 = 0
    private var groupVideoFrames = 0
    private var groupVideoCodec: UInt32?
    private var groupHasVideo = false
    private var groupFormat = (fullRange: false, hdr10: false, yuv444: false)
    private var groupKeepalive: DispatchSourceTimer?
    private var groupUploadInFlight = 0
    private var groupImageClipboard = GroupImageClipboardAssembler()
    private let audioPlayer = LowLatencyAudioPlayer()
    private var hostSendsAudio = false
    private var localAudioMuted = false
    private var desiredMicEnabled = false
    private var micPermissionRequest: UInt64 = 0
    private var activeMicRequest: UInt64?
    private var micProgress: MicrophoneProgress?
    private var micGeneration: UInt32 = 0
    private var supportsMicReceipt = false
    private var lastMicLevelPublish: TimeInterval = 0
    private var micFrameId: UInt32 = 1
    private var inputPressGeneration: UInt64 = 0

    /// Callbacks wired by `StreamSurfaceView` & `HardwareInputManager`
    var onCursorShape: ((UInt32, Int, Int, Int, Int, Data) -> Void)?
    var onCursorPos: ((UInt32, UInt16, UInt16) -> Void)?
    var onGamepadHaptics: ((UInt8, UInt8) -> Void)?
    var onStreamNativeSize: ((CGSize) -> Void)?

    private var incomingFile: IncomingFileTransfer?
    private var outgoingFile: OutgoingFileTransfer?
    private var requestedFileListPath: String?

    private var udpConn: NWConnection?
    private weak var udpReceiving: NWConnection?
    private var advertisedRelayUsesStream = false
    private var usesStreamRelay: Bool {
        selectedRouteUsesRelay && (advertisedRelayUsesStream || turnConn?.usesStreamTransport == true)
    }

    private var turnConn: TurnRelayConnection?
    private var cipher: SessionCipher?
    private var sessionId: UInt32 = 0
    private var pendingKeyExchange: LumaKeyExchange?
    private var handshakeCompleted = false
    private var authenticated = false
    private var hasAuthenticated = false
    private var verifiedHostName: String?
    private var hostAllowsInput = true
    private var receivedHostState = false
    private var disconnectCompletion: ((SessionExitOutcome) -> Void)?
    private var closeAttempt: SessionCloseAttempt?
    private var supportsSessionClose = false
    private var heldInputReleases = Set<InputEvent>()
    private var localInputEnabled = false // Accessed only on netQueue.

    private let pathMonitor = NWPathMonitor()
    private var networkPath: NWPath?
    private let netQueue = DispatchQueue(label: "com.lumadesk.net", qos: .userInteractive)
    private var txSeqByChannel: [UInt8: UInt64] = [:]
    private var rxReplayByChannel: [UInt8: ReplayWindow] = [:]

    private var arqControl = ArqStreamEngine(streamId: ArqStreamId.control)
    private var arqFile = ArqStreamEngine(streamId: ArqStreamId.file)
    private var arqTerminal = ArqStreamEngine(streamId: ArqStreamId.terminal)

    // Saved connection parameters for Happy Eyeballs multi-candidate racing & auto-reconnect
    private var hostIp: String = ""
    private var mediaPort: UInt16 = LumaConstants.defaultMediaPort
    private var candidateEndpoints: [String] = []
    private var hostDeviceCode: String?
    private var clientId: String = ""
    private var clientName: String = ""
    private var platformName: String = "ipad"
    private var pin: String?
    private var authToken: String?
    private var pinnedIdentityPubB64: String?
    private var pinnedIdentityFingerprint: String?
    private var targetStreamReq: StartStreamRequest?
    private var userRequestedDisconnect = false
    private var reconnectAttempt = 0
    private var handshakeRetryCount = 0
    private var handshakeRetryLimit = 18
    private var cachedHelloPacket: Data?
    private var lastHelloSentTime: CFAbsoluteTime = 0
    private var lastRxPacketTime: CFAbsoluteTime = 0
    // Accessed only on netQueue; each reconnect invalidates the preceding presentation.
    private var connectionGeneration: UInt64 = 0
    private var attemptStartedAt: CFTimeInterval = 0
    private var startupWait: StreamStartupWait?
    private var startupDeadline: CFTimeInterval = 0
    private var firstFramePresentedAt: CFTimeInterval?
    private var selectedRouteLabel: String?
    private var selectedRouteUsesRelay = false
    private var startupRelayFallback = StartupRelayFallback()

    // Happy Eyeballs parallel racing state (accessed only on netQueue)
    private struct RacerEntry {
        let routeLabel: String
        let conn: NWConnection
        let usesRelay: Bool
        let endpointKey: String
    }
    private var racerConns: [RacerEntry] = []
    private var racersReceiving: Set<ObjectIdentifier> = []
    private var racerTurnConn: TurnRelayConnection?
    private var attemptedKeys: Set<String> = []
    private var wanSignaling: WanSignalingClient?
    private var retiredStartupEndpoint: String?
    private var selectedRacerEndpoint: String?
    private var relayHandshakeAllowed = false
    private var directOfferReady = false
    private var directPunchCandidates: [String] = []
    private var pendingRelayedAddress: String?
    private var upgradeDeadline: CFTimeInterval = 0
    private var nextUpgradeProbe: CFTimeInterval = 0
    private var candidateTokens: [ObjectIdentifier: UInt64] = [:]
    private var pendingDirectUpgrade: (entry: RacerEntry, token: UInt64)?


    // Frame reassembly & stats (accessed only on netQueue)
    private var buckets: [UInt32: FrameBucket] = [:]
    private var lastDeliveredFrameId: UInt32?
    private var waitingForVideoKeyframe = true
    private var typicalFrameShards = 1
    private var framesInWindow = 0
    private var bytesInWindow = 0
    private var packetsExpected = 0
    private var packetsReceived = 0
    private var decodeMsAccum = 0.0
    private var decodeCount = 0
    private var lastStatsTime = CFAbsoluteTimeGetCurrent()
    private var lastKeyframeReqTime: CFAbsoluteTime = 0
    private var lastRttMs: Double = 0
    private var rttJitterMs: Double = 0
    private var prevFrameSendUs: UInt64 = 0
    private var prevFrameRecvUs: UInt64 = 0
    private var smoothDelayGradMs: Double = 0

    private var arqTimer: DispatchSourceTimer?
    private var telemetryTimer: DispatchSourceTimer?
    private var clipboardChangeCount: Int?
    private var appliesRemoteClipboard = true
    private var lastClipboardDigest: Data?
    private var autoClipboardSync = true

    init() {
        videoDecoder.onDecodeError = { [weak self] in
            self?.requestKeyframe()
        }
        pathMonitor.pathUpdateHandler = { [weak self] path in
            guard let self = self else { return }
            let previous = self.networkPath
            self.networkPath = path
            guard let previous, !self.userRequestedDisconnect, self.closeAttempt == nil else { return }
            if let groupRTC = self.groupRTC {
                let interfaceChanged =
                    path.usesInterfaceType(.wifi) != previous.usesInterfaceType(.wifi)
                    || path.usesInterfaceType(.cellular) != previous.usesInterfaceType(.cellular)
                    || path.usesInterfaceType(.wiredEthernet) != previous.usesInterfaceType(.wiredEthernet)
                let recovered = previous.status != .satisfied && path.status == .satisfied
                if path.status == .satisfied && (interfaceChanged || recovered) {
                    groupRTC.networkChanged()
                }
                return
            }
            guard self.arqTimer != nil else { return }
            if path.status != previous.status
                || path.usesInterfaceType(.wifi) != previous.usesInterfaceType(.wifi)
                || path.usesInterfaceType(.cellular) != previous.usesInterfaceType(.cellular) {
                self.scheduleReconnectOrFail(reason: "网络路径已变化")
            }
        }
        pathMonitor.start(queue: netQueue)
    }

    deinit {
        pathMonitor.cancel()
    }

    func connectGroup(configuration: StrataGroupConfiguration, host: SavedHost, request: StartStreamRequest) {
        netQueue.async { [weak self] in
            guard let self, let target = host.groupDeviceId else { return }
            self.teardownTransportOnNetQueue()
            self.userRequestedDisconnect = false
            self.targetStreamReq = request
            self.groupAudioFrame = 0
            self.groupVideoFrames = 0
            self.groupVideoCodec = nil
            self.groupHasVideo = false
            self.groupFormat = (false, false, false)
            self.groupUploadInFlight = 0
            self.groupImageClipboard.reset()
            let generation = self.connectionGeneration
            let bridge = StrataCoreBridge(configuration: configuration, id: UUID().uuidString, queue: self.netQueue) { [weak self] message in
                guard let self, self.connectionGeneration == generation else { return }
                self.receiveGroupMessage(message)
            }
            self.groupRTC = bridge
            guard bridge?.connect(to: target, preferHEVC: request.codec == "hevc") == true else {
                self.groupRTC = nil
                DispatchQueue.main.async { self.state = .failed("无法启动设备组连接") }
                return
            }
            DispatchQueue.main.async {
                self.authenticatedHostName = host.name
                self.activeRouteLabel = "WebRTC 正在连接"
                self.stats.resolutionText = host.resolutionText ?? "--"
                self.state = .connecting(host.name)
                self.connectStage = .handshake
            }
        }
    }

    private func receiveGroupMessage(_ message: StrataCoreBridge.Message) {
        switch message {
        case let .video(data, codec, keyframe):
            guard authenticated, groupVideoCodec == codec || keyframe else { return }
            let formatChanged = groupVideoCodec != codec
            groupVideoCodec = codec
            groupHasVideo = true
            groupVideoFrames += 1
            videoDecoder.decodeAnnexB(data, codec: codec == 264 ? .h264 : .hevc, isFullRange: groupFormat.fullRange,
                                      isHdr10: groupFormat.hdr10, isYuv444: groupFormat.yuv444,
                                      connectionGeneration: connectionGeneration)
            if formatChanged {
                DispatchQueue.main.async {
                    self.actualCodec = codec == 264 ? "h264" : "hevc"
                    self.stats.codecText = codec == 264 ? "H.264" : "HEVC"
                    self.state = .streaming
                }
            }
        case let .audio(data):
            guard authenticated, targetStreamReq?.audioCodec != "none" else { return }
            groupAudioFrame &+= 1
            audioPlayer.enqueue(packet: AudioPacket(frameId: groupAudioFrame, timestampUs: Self.nowUs(),
                codec: .opus, channels: 2, sampleRate: 48_000, sampleCount: 480, data: data))
        case let .event(kind, data):
            guard let value = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return }
            switch kind {
            case 2:
                switch value["state"] as? String {
                case "authenticating":
                    guard closeAttempt == nil, !userRequestedDisconnect else { return }
                    DispatchQueue.main.async { self.connectStage = .verifying }
                case "connected":
                    guard closeAttempt == nil, !userRequestedDisconnect else { return }
                    if !authenticated {
                        authenticated = true
                        supportsMicReceipt = true
                        supportsTerminalStatus = true
                        let generation = connectionGeneration
                        DispatchQueue.main.async {
                            self.fileTransferConnectionGeneration = generation
                        }
                        if targetStreamReq?.audioCodec != "none" { audioPlayer.start() }
                        groupRTC?.send(["type": "sources"], control: true)
                        sendGroupQuality()
                        groupKeepalive?.cancel()
                        let timer = DispatchSource.makeTimerSource(queue: netQueue)
                        timer.schedule(deadline: .now() + 1, repeating: 1)
                        timer.setEventHandler { [weak self] in
                            guard let self else { return }
                            let frames = self.groupVideoFrames
                            self.groupVideoFrames = 0
                            let avgDec = self.decodeCount > 0 ? self.decodeMsAccum / Double(self.decodeCount) : 0.0
                            self.decodeMsAccum = 0
                            self.decodeCount = 0
                            DispatchQueue.main.async {
                                self.stats.fps = Double(frames)
                                self.stats.decodeMs = avgDec
                            }
                            if self.localInputEnabled { self.groupRTC?.send(["type": "input_keepalive"], control: true) }
                            let now = CACurrentMediaTime()
                            self.expireRemoteTerminalIfNeeded(now: now)
                            if let failure = self.micProgress?.failure(at: now) {
                                self.failMicrophone(failure)
                            }
                        }
                        groupKeepalive = timer
                        timer.resume()
                    }
                    let streaming = groupHasVideo
                    DispatchQueue.main.async {
                        self.connectStage = .waitingForFirstFrame
                        self.state = streaming ? .streaming : .connecting("WebRTC")
                    }
                case "reconnecting":
                    guard closeAttempt == nil, !userRequestedDisconnect else { return }
                    DispatchQueue.main.async { self.state = .reconnecting(1, "WebRTC ICE") }
                case "failed":
                    if closeAttempt != nil {
                        groupRTC?.disconnect()
                        finishDisconnect(.unconfirmed)
                        return
                    }
                    guard !userRequestedDisconnect else {
                        teardownTransportOnNetQueue()
                        return
                    }
                    teardownTransportOnNetQueue()
                    let error = value["error"] as? String ?? "设备组连接失败"
                    DispatchQueue.main.async { self.state = .failed(error) }
                default: break
                }
            case 3:
                guard let route = try? JSONDecoder().decode(StrataRouteSnapshot.self, from: data) else { return }
                selectedRouteUsesRelay = (route.local == .relay || route.remote == .relay)
                if let rtt = route.rttMs {
                    if self.lastRttMs > 0 {
                        let diff = abs(rtt - self.lastRttMs)
                        self.rttJitterMs = self.rttJitterMs == 0 ? diff : (self.rttJitterMs * 0.75 + diff * 0.25)
                    }
                    self.lastRttMs = rtt
                }
                let jitter = self.rttJitterMs
                DispatchQueue.main.async {
                    self.activeRouteLabel = route.label
                    if let rtt = route.rttMs {
                        self.stats.rttMs = rtt
                        self.stats.jitterMs = jitter
                    }
                }
            case 4:
                switch value["type"] as? String {
                case "disconnected_ack":
                    guard let attempt = closeAttempt else { return }
                    let restored = value["audio_restored"] as? Bool ?? true
                    let outcome: SessionExitOutcome = CACurrentMediaTime() < attempt.startedAt + attempt.timeout
                        ? (restored ? .confirmed : .audioRestoreFailed)
                        : .unconfirmed
                    groupRTC?.disconnect()
                    finishDisconnect(outcome)
                case "capabilities":
                    if let caps = try? JSONDecoder().decode(HostCapabilities.self, from: data) {
                        DispatchQueue.main.async { self.hostCapabilities = caps }
                    }
                case "host_state":
                    if authenticated, let sync = try? JSONDecoder().decode(HostStateSync.self, from: data) {
                        applyHostStateSync(sync)
                    }
                case "sources":
                    waitingForCaptureWindows = false
                    let displays = (try? JSONSerialization.data(withJSONObject: value["displays"] ?? []))
                        .flatMap { try? JSONDecoder().decode([DisplayInfo].self, from: $0) } ?? []
                    let windows = (value["windows"] as? [[String: String]] ?? []).compactMap { value -> CaptureWindowInfo? in
                        guard let raw = value["hwnd"], let hwnd = UInt64(raw), let title = value["title"] else { return nil }
                        return CaptureWindowInfo(hwnd: hwnd, title: title, processName: "", width: 0, height: 0)
                    }
                    DispatchQueue.main.async {
                        self.displays = displays
                        self.captureWindows = windows
                        self.isLoadingCaptureWindows = false
                        self.captureWindowListError = nil
                    }
                case "format":
                    groupFormat = (value["full_range"] as? Bool ?? false,
                                   value["hdr10"] as? Bool ?? false, value["yuv444"] as? Bool ?? false)
                    let format = groupFormat
                    let width = value["width"] as? Int
                    let height = value["height"] as? Int
                    DispatchQueue.main.async {
                        self.actualFullRange = format.fullRange
                        self.actualHdr10 = format.hdr10
                        self.actualYuv444 = format.yuv444
                        if let width, let height { self.stats.resolutionText = "\(width)x\(height)" }
                    }
                case "notice":
                    if let message = value["message"] as? String {
                        let code = value["code"] as? String ?? ""
                        if code == "ERR_MIC_DISABLED" || code == "ERR_MIC_UNAVAILABLE" || code == "ERR_MIC_NO_DRIVER" {
                            failMicrophone(message)
                        }
                        DispatchQueue.main.async { self.latestHostNotice = message }
                    }
                case "host_mute":
                    let muted = value["muted"] as? Bool ?? false
                    DispatchQueue.main.async { self.activeHostMute = muted }
                case "privacy":
                    let mode = value["mode"] as? String ?? "off"
                    DispatchQueue.main.async { self.activePrivacyMode = mode }
                case "clipboard":
                    if authenticated, autoClipboardSync, let text = value["text"] as? String {
                        applyRemoteClipboard(text: text, imageData: nil)
                    }
                case "image_clipboard":
                    if authenticated, autoClipboardSync,
                       let id = value["id"] as? String,
                       let index = value["index"] as? Int,
                       let total = value["total"] as? Int,
                       let dataB64 = value["data_b64"] as? String,
                       let png = groupImageClipboard.push(id: id, index: index, total: total, dataB64: dataB64) {
                        applyRemoteClipboard(text: nil, imageData: png)
                    }
                case "thumbnail_resp":
                    if let thumb = try? JSONDecoder().decode(ThumbnailResponseMsg.self, from: data) {
                        handleThumbnailResponse(thumb)
                    }
                case "app_list_resp":
                    if let resp = try? JSONDecoder().decode(AppListResp.self, from: data) {
                        handleAppListResponse(resp)
                    }
                case "file_list_resp":
                    if let resp = try? JSONDecoder().decode(FileListRespMsg.self, from: data) {
                        handleFileListResponse(resp)
                    }
                case "file_chunk":
                    if let ch = try? JSONDecoder().decode(FileChunkMsg.self, from: data) {
                        handleFileChunk(ch)
                    }
                case "file_chunk_ack":
                    if let transferId = value["transfer_id"] as? String,
                       let file = outgoingFile, file.id == transferId {
                        if file.byteCount > 0 && groupUploadInFlight > 0 {
                            groupUploadInFlight -= 1
                        }
                        pumpGroupUpload()
                    }
                case "file_complete":
                    if let done = try? JSONDecoder().decode(FileCompleteMsg.self, from: data) {
                        handleFileComplete(done)
                    }
                case "terminal_status":
                    if let status = try? JSONDecoder().decode(TerminalStatusMsg.self, from: data) {
                        handleTerminalStatus(status)
                    }
                case "terminal_data":
                    if let td = try? JSONDecoder().decode(TerminalDataMsg.self, from: data) {
                        handleTerminalData(td)
                    }
                case "mic_status":
                    if let status = try? JSONDecoder().decode(MicUplinkStatus.self, from: data) {
                        handleMicUplinkStatus(status)
                    }
                default: break
                }
            case 5:
                let bitrate = value["kbps"] as? Double
                let loss = value["loss"] as? Double
                DispatchQueue.main.async {
                    if let bitrate { self.stats.bitrateMbps = bitrate / 1000 }
                    if let loss { self.stats.lossPct = loss * 100 }
                }
            case 7:
                if let message = value["message"] as? String {
                    DispatchQueue.main.async { self.latestHostNotice = message }
                }
            default: break
            }
        }
    }

    func connect(
        hostIp: String,
        port: UInt16,
        candidateIps: [String] = [],
        deviceCode: String? = nil,
        clientId: String,
        clientName: String,
        platform: String,
        pin: String?,
        authToken: String?,
        pinnedIdentityPubB64: String?,
        pinnedIdentityFingerprint: String? = nil,
        streamConfig: StartStreamRequest
    ) {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.userRequestedDisconnect = false
            self.hasAuthenticated = false
            self.reconnectAttempt = 0
            self.startupRelayFallback = StartupRelayFallback()
            self.hostIp = hostIp
            self.mediaPort = port
            var eps = candidateIps
            if !hostIp.isEmpty && !eps.contains(hostIp) {
                eps.insert(hostIp, at: 0)
            }
            self.candidateEndpoints = eps
            self.hostDeviceCode = deviceCode
            self.clientId = clientId
            self.clientName = clientName
            self.platformName = platform
            self.pin = pin
            self.authToken = authToken
            self.pinnedIdentityPubB64 = pinnedIdentityPubB64
            self.pinnedIdentityFingerprint = pinnedIdentityFingerprint
            self.targetStreamReq = streamConfig
            self.startFreshUdpHandshake(isReconnect: false)
        }
    }

    func disconnect(completion: ((SessionExitOutcome) -> Void)? = nil) {
        netQueue.async {
            guard !self.userRequestedDisconnect else {
                if self.closeAttempt == nil, let completion {
                    DispatchQueue.main.async { completion(.noSession) }
                }
                return
            }
            self.userRequestedDisconnect = true
            self.disconnectCompletion = completion
            if let groupRTC = self.groupRTC {
                guard self.authenticated else {
                    groupRTC.disconnect()
                    self.finishDisconnect(.noSession)
                    return
                }
                let generation = self.connectionGeneration
                let now = CACurrentMediaTime()
                let attempt = SessionCloseAttempt(supportsConfirmation: true, startedAt: now)
                self.closeAttempt = attempt
                DispatchQueue.main.async { self.state = .disconnecting }
                groupRTC.send(["type": "disconnect"], control: true)
                self.netQueue.asyncAfter(deadline: .now() + 0.35) { [weak self] in
                    guard let self, self.connectionGeneration == generation, self.closeAttempt != nil else { return }
                    self.groupRTC?.send(["type": "disconnect"], control: true)
                }
                self.netQueue.asyncAfter(deadline: .now() + attempt.timeout + 0.02) { [weak self] in
                    guard let self, self.connectionGeneration == generation, self.closeAttempt != nil else { return }
                    self.groupRTC?.disconnect()
                    self.finishDisconnect(.unconfirmed)
                }
                return
            }
            guard self.authenticated else {
                let mayHaveSession = self.hasAuthenticated || self.startupWait == .authorization
                    || self.startupWait == .assistOwner
                self.finishDisconnect(mayHaveSession ? .unconfirmed : .noSession)
                return
            }
            let generation = self.connectionGeneration
            let now = CACurrentMediaTime()
            let attempt = SessionCloseAttempt(supportsConfirmation: self.supportsSessionClose, startedAt: now)
            self.closeAttempt = attempt
            DispatchQueue.main.async { self.state = .disconnecting }
            if !attempt.supportsConfirmation {
                self.queueHeldInputReleases()
                self.sendControlMessage(.disconnect, body: [String: String]())
            }
            self.pollDisconnect(now: now)
            self.netQueue.asyncAfter(deadline: .now() + attempt.timeout + 0.02) {
                guard self.connectionGeneration == generation else { return }
                self.pollDisconnect(now: CACurrentMediaTime())
            }
        }
    }

    private func pollDisconnect(now: TimeInterval) {
        guard var attempt = closeAttempt else { return }
        let action = attempt.poll(now: now)
        closeAttempt = attempt
        switch action {
        case .sendRequest:
            sendEncryptedUdp(channel: .sessionClose, plaintext: SessionCloseMessage.request.payload)
        case .flushLegacyControl:
            flushControlArq(now: CFAbsoluteTimeGetCurrent())
        case .timedOut:
            finishDisconnect(.unconfirmed)
        case .wait:
            break
        }
    }

    private func finishDisconnect(_ outcome: SessionExitOutcome) {
        let completion = disconnectCompletion
        teardownTransportOnNetQueue()
        DispatchQueue.main.async {
            self.state = .idle
            completion?(outcome)
        }
    }

    private func appendProbeLog(_ entry: String) {
        let stamp = String(format: "%.2fs", CFAbsoluteTimeGetCurrent().truncatingRemainder(dividingBy: 1000))
        let line = "[\(stamp)] \(entry)"
        DispatchQueue.main.async {
            if self.routeProbeLog.count >= 40 {
                self.routeProbeLog.removeFirst(self.routeProbeLog.count - 39)
            }
            self.routeProbeLog.append(line)
        }
    }

    private func cancelAllRacersAndSignalingOnNetQueue() {
        for r in racerConns {
            r.conn.cancel()
        }
        racerConns.removeAll()
        racersReceiving.removeAll()
        racerTurnConn?.cancel()
        racerTurnConn = nil
        attemptedKeys.removeAll()
        wanSignaling?.cancel()
        wanSignaling = nil
        relayHandshakeAllowed = false
        directOfferReady = false
        directPunchCandidates.removeAll()
        pendingRelayedAddress = nil
        upgradeDeadline = 0
        nextUpgradeProbe = 0
        candidateTokens.removeAll()
        pendingDirectUpgrade = nil
        selectedRacerEndpoint = nil
    }

    private func teardownTransportOnNetQueue() {
        groupKeepalive?.cancel()
        groupKeepalive = nil
        groupRTC = nil
        groupUploadInFlight = 0
        groupImageClipboard.reset()
        connectionGeneration &+= 1
        disconnectCompletion = nil
        closeAttempt = nil
        supportsSessionClose = false
        heldInputReleases.removeAll()
        hostAllowsInput = true
        receivedHostState = false
        startupWait = nil
        startupDeadline = 0
        firstFramePresentedAt = nil
        selectedRouteLabel = nil
        selectedRouteUsesRelay = false
        DispatchQueue.main.async {
            self.activeRouteLabel = "未连接"
            self.fileTransferConnectionGeneration = nil
            self.hostState = nil
            self.activeCaptureWindow = nil
            self.captureWindows = []
            self.isLoadingCaptureWindows = false
            self.captureWindowListError = nil
        }
        waitingForCaptureWindows = false
        lastRxPacketTime = 0
        lastKeyframeReqTime = 0
        arqTimer?.cancel()
        arqTimer = nil
        telemetryTimer?.cancel()
        telemetryTimer = nil
        hostSendsAudio = false
        desiredMicEnabled = false
        activeMicRequest = nil
        micProgress = nil
        micGeneration = 0
        supportsMicReceipt = false
        DispatchQueue.main.async {
            self.micPermissionRequest &+= 1
            self.microphoneStatus = .off
            self.micInputLevel = 0
        }
        audioPlayer.stop()
        videoDecoder.invalidate()

        cancelAllRacersAndSignalingOnNetQueue()
        udpConn?.cancel()
        udpConn = nil
        udpReceiving = nil
        turnConn?.cancel()
        turnConn = nil
        advertisedRelayUsesStream = false
        cipher = nil
        pendingKeyExchange = nil
        cachedHelloPacket = nil
        handshakeCompleted = false
        authenticated = false
        sessionId = 0
        txSeqByChannel.removeAll()
        rxReplayByChannel.removeAll()
        arqControl = ArqStreamEngine(streamId: ArqStreamId.control)
        arqFile = ArqStreamEngine(streamId: ArqStreamId.file)
        arqTerminal = ArqStreamEngine(streamId: ArqStreamId.terminal)
        if incomingFile != nil || outgoingFile != nil {
            incomingFile = nil
            outgoingFile = nil
            updateFileTransfer("连接已断开，文件传输已结束")
        }
        pendingDownloadQueue.removeAll()
        if remoteTerminal != nil {
            remoteTerminal = nil
            DispatchQueue.main.async {
                self.terminalStatus = .closed("远控连接已断开")
                self.terminalNotice = nil
            }
        }
        supportsTerminalStatus = false
        requestedFileListPath = nil
        DispatchQueue.main.async { self.isLoadingFileList = false }
        buckets.removeAll()
        lastDeliveredFrameId = nil
        waitingForVideoKeyframe = true
        typicalFrameShards = 1
    }

    private func startFreshUdpHandshake(isReconnect: Bool, excludingEndpoint: String? = nil) {
        teardownTransportOnNetQueue()
        retiredStartupEndpoint = excludingEndpoint
        attemptStartedAt = CACurrentMediaTime()
        reportedHdrFallback = false

        DispatchQueue.main.async {
            self.connectStage = .routeDiscovery
            self.wanDiagnosticHint = nil
            if isReconnect {
                self.state = .reconnecting(self.reconnectAttempt, "网络波动，正在无感重连（第 \(self.reconnectAttempt) 次）...")
            } else {
                self.state = .connecting("正在探测局域网、IPv6 与外网最佳线路...")
            }
        }

        // Prepare ONE fresh ephemeral X25519 keypair + ClientHello packet shared across all racing candidates
        let kp = LumaKeyExchange()
        self.pendingKeyExchange = kp
        self.handshakeRetryCount = 0
        let initialList = candidateEndpoints.isEmpty ? [hostIp] : candidateEndpoints
        let hasWanSignaling = pinnedIdentityPubB64 != nil && hostDeviceCode?.isEmpty == false
        self.handshakeRetryLimit = hasWanSignaling ? 75 : 18
        let hello = ClientHello(
            protocolVersion: LumaConstants.protocolVersion,
            minSupportedVersion: LumaConstants.minSupportedVersion,
            clientId: clientId,
            clientName: clientName,
            platform: platformName,
            ephemeralPubkeyB64: kp.publicKeyBase64,
            nonceId: UInt32.random(in: 1...UInt32.max),
            supportsHostStateSync: true
        )
        guard let payload = try? encodeControlPayload(.clientHello, body: hello) else { return }
        self.cachedHelloPacket = buildPlainUdpPacket(sessionId: 0, channel: .handshakePlain, seq: 1, payload: payload)
        self.lastHelloSentTime = CFAbsoluteTimeGetCurrent()
        self.lastRxPacketTime = CFAbsoluteTimeGetCurrent()

        // Stage 1 Happy Eyeballs: race known LAN/IPv6/Mesh/STUN endpoints immediately
        if !isReconnect {
            DispatchQueue.main.async { self.routeProbeLog.removeAll() }
        }
        startArqAndWatchdogTimer()
        appendProbeLog("开始并发探测：已知节点 \(candidateEndpoints.count) 条")
        for raw in initialList {
            let parsed = Self.parseCandidate(raw, defaultPort: mediaPort)
            launchRacerCandidate(host: parsed.host, port: parsed.port, routeLabel: parsed.routeLabel, sendPunchFirst: parsed.isWan)
        }

        guard let pubB64 = pinnedIdentityPubB64, let hostPub = Data(base64Encoded: pubB64),
              let code = hostDeviceCode, !code.isEmpty else { return }
        let signaling = WanSignalingClient()
        wanSignaling = signaling
        var fetchedBeacon: SignalEndpointBeacon?
        var fetchedStun: WanSignalingClient.StunProbeResult?

        let startPunchAndRelayWindow: () -> Void = { [weak self, weak signaling] in
            guard let self = self, let signaling = signaling, self.wanSignaling === signaling,
                  let beacon = fetchedBeacon, let stun = fetchedStun, !self.directOfferReady,
                  !self.userRequestedDisconnect else { return }

            signaling.sendPunchOffer(hostEd25519Pub: hostPub, deviceCode: code, clientId: self.clientId,
                                     clientCandidates: stun.mappedAddrs, clientSymmetric: stun.isSymmetricNat)
            let publicIPv6 = !beacon.ipv6Addrs.isEmpty && stun.mappedAddrs.contains { $0.hasPrefix("[") }
            if let pin = stun.localPort {
                let candidates = [(beacon.upnpPublicAddr, "UPnP 直连"), (beacon.stunPublicAddr, "UDP 打洞直连")]
                for (raw, label) in candidates {
                    guard let raw = raw, !raw.isEmpty else { continue }
                    let endpoint = Self.parseCandidate(raw, defaultPort: beacon.mediaPort)
                    self.launchRacerCandidate(host: endpoint.host, port: endpoint.port,
                                              routeLabel: label, sendPunchFirst: true, pinnedLocalPort: pin)
                }
                for ip in beacon.ipv6Addrs {
                    self.launchRacerCandidate(host: ip, port: beacon.mediaPort,
                                              routeLabel: "公网 IPv6", sendPunchFirst: true, pinnedLocalPort: pin)
                }
            }
            self.directPunchCandidates = stun.isSymmetricNat
                ? stun.mappedAddrs.filter { $0.hasPrefix("[") } : stun.mappedAddrs
            self.directOfferReady = true
            self.publishPendingRelayAddress()
            guard let relay = beacon.turnRelayAddr, !relay.isEmpty else { return }
            let delay = RelayRacePolicy.delay(clientSymmetric: stun.isSymmetricNat, hasPublicIPv6: publicIPv6)
            self.netQueue.asyncAfter(deadline: .now() + delay) { [weak self, weak signaling] in
                guard let self = self, let signaling = signaling, self.wanSignaling === signaling,
                      !self.handshakeCompleted, self.turnConn == nil, self.udpConn == nil,
                      !self.userRequestedDisconnect else { return }
                self.relayHandshakeAllowed = true
                self.appendProbeLog("直连探测未建立会话，开放 TURN 中继握手")
                self.launchRelayCandidates(beacon: beacon, relay: relay)
            }
        }

        WanSignalingClient.probeStunMultiEndpoint(queue: netQueue) { [weak self, weak signaling] stun in
            guard let self = self, let signaling = signaling, self.wanSignaling === signaling else { return }
            fetchedStun = stun
            self.appendProbeLog("STUN 探测结束：\(stun.mappedAddrs.count) 个映射")
            startPunchAndRelayWindow()
        }
        signaling.fetchHostBeaconViaEmqx(hostEd25519Pub: hostPub, deviceCode: code, keepOpen: true) { [weak self, weak signaling] beacon in
            guard let self = self, let signaling = signaling, let beacon = beacon else { return }
            self.netQueue.async {
                guard self.wanSignaling === signaling, !self.handshakeCompleted,
                      !self.userRequestedDisconnect else { return }
                fetchedBeacon = beacon
                let hasRelay = beacon.turnRelayAddr?.isEmpty == false
                self.appendProbeLog("已发现候选：IPv6 \(beacon.ipv6Addrs.count) 条、局域网 \(beacon.lanIpv4s.count) 条、中继 \(hasRelay ? "有" : "无")")
                let hint = hasRelay ? nil : "已收到电脑的在线信息，本次没有发现中继兜底。候选需实际连接才能确认可用。"
                DispatchQueue.main.async { self.wanDiagnosticHint = hint }
                for ip in beacon.lanIpv4s where ip != "127.0.0.1" {
                    self.launchRacerCandidate(host: ip, port: beacon.mediaPort, routeLabel: "局域网", sendPunchFirst: false)
                }
                for ip in beacon.ipv6Addrs {
                    self.launchRacerCandidate(host: ip, port: beacon.mediaPort, routeLabel: "公网 IPv6", sendPunchFirst: true)
                }
                for mesh in beacon.meshIpv4s ?? [] {
                    self.launchRacerCandidate(host: mesh, port: beacon.mediaPort, routeLabel: "虚拟组网", sendPunchFirst: false)
                }
                let candidates = [(beacon.upnpPublicAddr, "UPnP 直连"), (beacon.stunPublicAddr, "UDP 打洞直连")]
                for (raw, label) in candidates {
                    guard let raw = raw, !raw.isEmpty else { continue }
                    let endpoint = Self.parseCandidate(raw, defaultPort: beacon.mediaPort)
                    self.launchRacerCandidate(host: endpoint.host, port: endpoint.port,
                                              routeLabel: label, sendPunchFirst: true)
                }
                if let relay = beacon.turnRelayAddr, !relay.isEmpty, let ice = beacon.turnIce {
                    self.advertisedRelayUsesStream = TurnWire.parseTurnEndpoint(ice.turnUrl)
                        .map { $0.transport != .udp } ?? false
                    self.startTurnRelayRacer(credentials: ice, peerRelayAddr: relay)
                }
                startPunchAndRelayWindow()
            }
        }
    }

    private func publishPendingRelayAddress() {
        guard directOfferReady, let address = pendingRelayedAddress else { return }
        pendingRelayedAddress = nil
        publishPunchCandidates([address])
    }

    private func publishPunchCandidates(_ candidates: [String]) {
        guard !candidates.isEmpty, let signaling = wanSignaling,
              let key = pinnedIdentityPubB64.flatMap({ Data(base64Encoded: $0) }), let code = hostDeviceCode else { return }
        signaling.sendPunchOffer(hostEd25519Pub: key, deviceCode: code, clientId: clientId,
                                 clientCandidates: candidates)
    }

    private func launchRelayCandidates(beacon: SignalEndpointBeacon, relay: String) {
        let endpoint = Self.parseCandidate(relay, defaultPort: beacon.mediaPort)
        launchRacerCandidate(host: endpoint.host, port: endpoint.port,
                             routeLabel: "TURN 中继", sendPunchFirst: true, usesRelay: true)
        if let hello = cachedHelloPacket { racerTurnConn?.send(payload: hello) }
    }

    private func startTurnRelayRacer(credentials: TurnIceCredentials, peerRelayAddr: String) {
        guard let tc = TurnRelayConnection(credentials: credentials, peerAddrRaw: peerRelayAddr, queue: netQueue) else { return }
        appendProbeLog("正在尝试 TURN 中继兜底")
        racerTurnConn = tc
        tc.onReady = { [weak self, weak tc] relayedAddress in
            guard let self = self, let tc = tc, self.racerTurnConn === tc,
                  !self.handshakeCompleted, !self.userRequestedDisconnect else { return }
            self.appendProbeLog("TURN 中继通道已预分配并绑定")
            self.pendingRelayedAddress = relayedAddress
            self.publishPendingRelayAddress()
            if self.relayHandshakeAllowed, let hello = self.cachedHelloPacket { tc.send(payload: hello) }
        }
        tc.onInboundPayload = { [weak self, weak tc] data in
            guard let self = self, let tc = tc else { return }
            if self.racerTurnConn === tc && self.relayHandshakeAllowed && !self.handshakeCompleted && self.turnConn == nil && self.udpConn == nil {
                if let hdr = UdpEnvelopeHeader.parse(data), hdr.channel == .handshakePlain {
                    self.promoteWinningTurn(tc, initialDatagram: data)
                    return
                }
            } else if self.turnConn === tc {
                self.handleUdpDatagram(data)
            }
        }
        tc.onFailed = { [weak self, weak tc] in
            guard let self = self, let tc = tc else { return }
            if self.turnConn === tc {
                self.scheduleReconnectOrFail(reason: "TURN 中继通道已断开")
            } else if self.racerTurnConn === tc {
                self.racerTurnConn = nil
                self.appendProbeLog("TURN 中继通道连接失败")
            }
        }
        tc.start()
    }

    private func promoteWinningTurn(_ winner: TurnRelayConnection, initialDatagram: Data) {
        self.turnConn = winner
        selectedRouteLabel = "TURN 中继"
        selectedRouteUsesRelay = true
        self.racerTurnConn = nil
        retainDirectRacers()
        appendProbeLog("TURN 中继候选收到回应，正在验证电脑身份")
        publishStartup(.verifying, "「TURN 中继」已收到回应，正在验证电脑身份")
        handleUdpDatagram(initialDatagram)
    }

    private func launchRacerCandidate(
        host: String, port: UInt16, routeLabel: String, sendPunchFirst: Bool,
        pinnedLocalPort: UInt16? = nil, usesRelay: Bool = false
    ) {
        let trimmed = host.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, port > 0 else { return }
        let suffix = pinnedLocalPort.map { "@p\($0)" } ?? ""
        let endpointKey = "\(trimmed):\(port)"
        let key = "\(endpointKey)\(suffix):\(usesRelay)"
        guard !attemptedKeys.contains(key), !handshakeCompleted,
              usesRelay ? relayHandshakeAllowed : retiredStartupEndpoint != endpointKey else { return }
        attemptedKeys.insert(key)

        let endpoint = NWEndpoint.hostPort(
            host: NWEndpoint.Host(trimmed),
            port: NWEndpoint.Port(rawValue: port) ?? 47990
        )
        let params = NWParameters.udp
        if let lp = pinnedLocalPort, let np = NWEndpoint.Port(rawValue: lp) {
            params.allowLocalEndpointReuse = true
            let localHost: NWEndpoint.Host = IPv6Address(trimmed) != nil ? .ipv6(.any) : .ipv4(.any)
            params.requiredLocalEndpoint = NWEndpoint.hostPort(host: localHost, port: np)
        }
        let conn = NWConnection(to: endpoint, using: params)
        let entry = RacerEntry(routeLabel: routeLabel, conn: conn, usesRelay: usesRelay, endpointKey: endpointKey)
        racerConns.append(entry)

        conn.stateUpdateHandler = { [weak self, weak conn] st in
            guard let self = self, let conn = conn else { return }
            if case .ready = st {
                guard self.racerConns.contains(where: { $0.conn === conn }) else { return }
                self.receiveRacerLoop(entry)
                guard !self.handshakeCompleted, self.udpConn == nil, self.turnConn == nil,
                      self.racerConns.contains(where: { $0.conn === conn }),
                      !usesRelay || self.relayHandshakeAllowed else { return }
                DispatchQueue.main.async {
                    if self.connectStage == .routeDiscovery {
                        self.connectStage = .handshake
                    }
                }
                if sendPunchFirst {
                    let punch = buildPlainUdpPacket(sessionId: 0, channel: .punchProbe, seq: 1, payload: Data("LD-PUNCH".utf8))
                    conn.send(content: punch, completion: .idempotent)
                }
                if let helloPkt = self.cachedHelloPacket {
                    conn.send(content: helloPkt, completion: .idempotent)
                }
            }
        }
        conn.start(queue: netQueue)
    }

    private func receiveRacerLoop(_ entry: RacerEntry) {
        let key = ObjectIdentifier(entry.conn)
        guard racersReceiving.insert(key).inserted else { return }
        entry.conn.receiveMessage { [weak self] content, _, _, error in
            guard let self = self else { return }
            self.racersReceiving.remove(key)
            guard self.racerConns.contains(where: { $0.conn === entry.conn }) else { return }
            if let data = content, let hdr = UdpEnvelopeHeader.parse(data) {
                if self.selectedRouteUsesRelay && !entry.usesRelay {
                    self.handleDirectUpgradeDatagram(data, header: hdr, entry: entry)
                } else if !self.handshakeCompleted, self.udpConn == nil, self.turnConn == nil,
                          !entry.usesRelay || self.relayHandshakeAllowed {
                    if hdr.channel == .handshakePlain {
                        self.promoteWinningRacer(entry, initialDatagram: data)
                        return
                    } else if hdr.channel == .punchProbe, let hello = self.cachedHelloPacket {
                        entry.conn.send(content: hello, completion: .idempotent)
                    }
                }
            }
            if error == nil && self.racerConns.contains(where: { $0.conn === entry.conn }) {
                self.receiveRacerLoop(entry)
            }
        }
    }

    private func retainDirectRacers(except winner: NWConnection? = nil) {
        for entry in racerConns where entry.usesRelay && entry.conn !== winner { entry.conn.cancel() }
        racerConns.removeAll { $0.usesRelay }
    }

    private func promoteWinningRacer(_ winner: RacerEntry, initialDatagram: Data) {
        udpConn = winner.conn
        selectedRouteLabel = winner.routeLabel
        selectedRouteUsesRelay = winner.usesRelay
        selectedRacerEndpoint = winner.endpointKey
        if winner.usesRelay {
            retainDirectRacers(except: winner.conn)
        } else {
            racerConns.removeAll { $0.conn === winner.conn }
            cancelAllRacersAndSignalingOnNetQueue()
            selectedRacerEndpoint = winner.endpointKey
        }
        racerTurnConn?.cancel()
        racerTurnConn = nil
        appendProbeLog("候选线路「\(winner.routeLabel)」收到回应，正在验证电脑身份")
        publishStartup(.verifying, "「\(winner.routeLabel)」已收到回应，正在验证电脑身份")
        monitorActiveUdp(winner.conn)
        handleUdpDatagram(initialDatagram)
    }

    private func monitorActiveUdp(_ udp: NWConnection) {
        udp.stateUpdateHandler = { [weak self, weak udp] state in
            guard let self = self, let udp = udp, self.udpConn === udp, self.closeAttempt == nil else { return }
            switch state {
            case .ready:
                self.receiveUdpLoop(udp)
            case .failed, .cancelled:
                self.scheduleReconnectOrFail(reason: "UDP 通道已断开")
            default:
                break
            }
        }
        receiveUdpLoop(udp)
    }

    private func tickDirectUpgrade() {
        guard authenticated, selectedRouteUsesRelay, upgradeDeadline != 0 else { return }
        let now = CACurrentMediaTime()
        if now >= upgradeDeadline && pendingDirectUpgrade == nil {
            cancelAllRacersAndSignalingOnNetQueue()
            return
        }
        guard now >= nextUpgradeProbe else { return }
        if let pending = pendingDirectUpgrade {
            if now >= upgradeDeadline + 2 {
                cancelAllRacersAndSignalingOnNetQueue()
                return
            }
            nextUpgradeProbe = now + 0.2
            sendDirectUpgradeProbe(.commit, token: pending.token, entry: pending.entry)
        } else {
            nextUpgradeProbe = now + 3
            publishPunchCandidates(directPunchCandidates)
            for candidate in racerConns where !candidate.usesRelay {
                guard case .ready = candidate.conn.state else { continue }
                receiveRacerLoop(candidate)
                let key = ObjectIdentifier(candidate.conn)
                let token = candidateTokens[key] ?? UInt64.random(in: 1...UInt64.max)
                candidateTokens[key] = token
                sendDirectUpgradeProbe(.probe, token: token, entry: candidate)
            }
        }
    }

    private func sendDirectUpgradeProbe(_ phase: DirectRouteProbe.Phase, token: UInt64, entry: RacerEntry) {
        guard let cipher = cipher else { return }
        let body = DirectRouteProbe(phase: phase, token: token).payload
        let seq = nextSeq(for: .udpPing)
        if let packet = try? cipher.sealUdpPacket(sessionId: sessionId, channel: .udpPing, seq: seq, plaintext: body) {
            entry.conn.send(content: packet, completion: .idempotent)
        }
    }

    private func handleDirectUpgradeDatagram(_ data: Data, header: UdpEnvelopeHeader, entry: RacerEntry) {
        guard authenticated, header.sessionId == sessionId, closeAttempt == nil else { return }
        if header.channel == .udpPong,
           let cipher = cipher, let (opened, payload) = try? cipher.openUdpPacket(data),
           let probe = DirectRouteProbe(payload: payload),
           candidateTokens[ObjectIdentifier(entry.conn)] == probe.token {
            switch probe.phase {
            case .probe:
                guard pendingDirectUpgrade == nil, CACurrentMediaTime() < upgradeDeadline else { return }
            case .commit:
                guard let pending = pendingDirectUpgrade, pending.entry.conn === entry.conn,
                      pending.token == probe.token else { return }
            }
            var replay = rxReplayByChannel[opened.channel.rawValue] ?? ReplayWindow()
            guard replay.checkAndAccept(opened.seq) else { return }
            rxReplayByChannel[opened.channel.rawValue] = replay
            if probe.phase == .probe {
                pendingDirectUpgrade = (entry, probe.token)
                nextUpgradeProbe = 0
                tickDirectUpgrade()
            } else {
                finishDirectUpgrade(entry)
            }
            return
        }
        if pendingDirectUpgrade?.entry.conn === entry.conn {
            // The host may start sending direct media before the commit acknowledgment arrives.
            handleUdpDatagram(data, confirmedDirectRoute: entry)
        }
    }

    private func finishDirectUpgrade(_ entry: RacerEntry) {
        let previousUdp = udpConn
        udpConn = entry.conn
        selectedRouteLabel = entry.routeLabel
        selectedRouteUsesRelay = false
        lastRxPacketTime = CFAbsoluteTimeGetCurrent()
        racerConns.removeAll { $0.conn === entry.conn }
        cancelAllRacersAndSignalingOnNetQueue()
        selectedRacerEndpoint = entry.endpointKey
        previousUdp?.cancel()
        turnConn?.cancel()
        turnConn = nil
        monitorActiveUdp(entry.conn)
        startTelemetryTimer()
        appendProbeLog("已保留会话并热切换至「\(entry.routeLabel)」")
        DispatchQueue.main.async { self.activeRouteLabel = entry.routeLabel }
    }

    private static func parseCandidate(_ raw: String, defaultPort: UInt16) -> (host: String, port: UInt16, routeLabel: String, isWan: Bool) {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        if s.hasPrefix("["), let closeBracket = s.firstIndex(of: "]") {
            let host = String(s[s.index(after: s.startIndex)..<closeBracket])
            let rest = s[s.index(after: closeBracket)...]
            let port = rest.hasPrefix(":") ? (UInt16(rest.dropFirst()) ?? defaultPort) : defaultPort
            return (host, port, "IPv6 直连", true)
        }
        let colonCount = s.filter { $0 == ":" }.count
        if colonCount > 1 {
            return (s, defaultPort, "IPv6 直连", true)
        }
        if colonCount == 1, let idx = s.firstIndex(of: ":") {
            let host = String(s[..<idx])
            let port = UInt16(s[s.index(after: idx)...]) ?? defaultPort
            return (host, port, Self.classifyIpv4Route(host), !Self.isPrivateLanIpv4(host))
        }
        return (s, defaultPort, Self.classifyIpv4Route(s), !Self.isPrivateLanIpv4(s))
    }

    private static func isPrivateLanIpv4(_ ip: String) -> Bool {
        let parts = ip.split(separator: ".").compactMap { Int($0) }
        guard parts.count == 4 else { return false }
        if parts[0] == 10 || parts[0] == 127 { return true }
        if parts[0] == 192 && parts[1] == 168 { return true }
        if parts[0] == 172 && (16...31).contains(parts[1]) { return true }
        return false
    }

    private static func classifyIpv4Route(_ ip: String) -> String {
        if isPrivateLanIpv4(ip) { return "局域网" }
        let parts = ip.split(separator: ".", omittingEmptySubsequences: false)
        if parts.count == 4 && parts.allSatisfy({ UInt8($0) != nil }) {
            return "IPv4 直连"
        }
        return "主机地址直连"
    }

    private func startArqAndWatchdogTimer() {
        arqTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: netQueue)
        timer.schedule(deadline: .now() + 0.02, repeating: 0.02)
        timer.setEventHandler { [weak self] in
            self?.tickArqAndWatchdog()
        }
        timer.resume()
        arqTimer = timer
    }

    private func tickArqAndWatchdog() {
        if closeAttempt != nil {
            pollDisconnect(now: CACurrentMediaTime())
            return
        }
        let now = CFAbsoluteTimeGetCurrent()

        if !handshakeCompleted {
            if let pkt = cachedHelloPacket, now - lastHelloSentTime >= 0.20 {
                handshakeRetryCount += 1
                if handshakeRetryCount > handshakeRetryLimit {
                    let onlyRelay = !racerConns.isEmpty && racerConns.allSatisfy(\.usesRelay)
                    let reason = selectedRouteUsesRelay || onlyRelay
                        ? "中继兜底握手超时"
                        : "连接超时：请确认电脑端「叠境」已运行、未开启代理冲突且已授权本地网络权限"
                    scheduleReconnectOrFail(reason: reason)
                    return
                }
                lastHelloSentTime = now
                if let tc = turnConn {
                    tc.send(payload: pkt)
                } else if let udp = udpConn {
                    udp.send(content: pkt, completion: .idempotent)
                } else {
                    let punch = buildPlainUdpPacket(
                        sessionId: 0,
                        channel: .punchProbe,
                        seq: UInt64(handshakeRetryCount + 1),
                        payload: Data("LD-PUNCH".utf8)
                    )
                    for entry in racerConns where !entry.usesRelay || relayHandshakeAllowed {
                        entry.conn.send(content: punch, completion: .idempotent)
                        entry.conn.send(content: pkt, completion: .idempotent)
                    }
                    if relayHandshakeAllowed { racerTurnConn?.send(payload: pkt) }
                }
            }
            return
        }

        guard udpConn != nil || turnConn != nil else { return }
        tickDirectUpgrade()
        if let startupWait = startupWait, CACurrentMediaTime() >= startupDeadline {
            scheduleReconnectOrFail(reason: startupWait.failure)
            return
        }
        flushArqOnNetQueue()
        if let failure = micProgress?.failure(at: CACurrentMediaTime()) {
            failMicrophone(failure)
        }
        expireRemoteTerminalIfNeeded(now: CACurrentMediaTime())

        for bucket in buckets.values {
            sendVideoNackIfNeeded(bucket, now: now)
        }
        drainVideoFrames(now: now)

        // 5-second silent reconnect watchdog if active stream goes dark
        if authenticated && (now - lastRxPacketTime) > 5.0 {
            scheduleReconnectOrFail(reason: "与电脑端网络中断")
        }
    }

    private func scheduleReconnectOrFail(reason: String) {
        if userRequestedDisconnect { return }
        if reconnectAttempt >= (hasAuthenticated ? 5 : 1) {
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed(reason)
            }
            return
        }
        let tryRelayFirst = startupRelayFallback.takeRetry(
            stalledOnAuthorizedDirect: authenticated && !selectedRouteUsesRelay && startupWait != nil,
            canReadHostBeacon: pinnedIdentityPubB64 != nil && hostDeviceCode?.isEmpty == false
        )
        let excludedEndpoint = tryRelayFirst ? selectedRacerEndpoint : nil
        if tryRelayFirst {
            appendProbeLog("直连授权后仍未出画面，下次重试将尝试中继兜底")
        }
        reconnectAttempt += 1
        let retry = reconnectAttempt
        let delay = min(4.0, 0.5 * pow(2.0, Double(reconnectAttempt - 1)))
        teardownTransportOnNetQueue()
        let retryGeneration = connectionGeneration
        DispatchQueue.main.async {
            self.state = .reconnecting(retry, "\(reason)，\(String(format: "%.1f", delay))s 后重连...")
        }
        netQueue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self = self, !self.userRequestedDisconnect,
                  self.connectionGeneration == retryGeneration else { return }
            self.startFreshUdpHandshake(isReconnect: true, excludingEndpoint: excludedEndpoint)
        }
    }

    private func waitForStartup(_ step: StreamStartupWait) {
        startupWait = step
        startupDeadline = CACurrentMediaTime() + step.timeout
    }

    private func publishStartup(_ stage: ConnectStage, _ message: String) {
        let retry = reconnectAttempt
        DispatchQueue.main.async {
            self.connectStage = stage
            self.state = retry == 0 ? .connecting(message) : .reconnecting(retry, message)
        }
    }

    func recordFirstPresentation(generation: UInt64, at presentedAt: CFTimeInterval) {
        netQueue.async { [weak self] in
            guard let self = self, self.connectionGeneration == generation, self.authenticated,
                  self.firstFramePresentedAt == nil else { return }
            self.firstFramePresentedAt = presentedAt
            self.completeStartupIfReady()
        }
    }

    private func completeStartupIfReady() {
        guard startupWait == .firstFrame, let presentedAt = firstFramePresentedAt else { return }
        startupWait = nil
        reconnectAttempt = 0
        startupRelayFallback = StartupRelayFallback()
        let elapsed = max(0, (presentedAt - attemptStartedAt) * 1000)
        let route = selectedRouteLabel ?? "线路未识别"
        appendProbeLog("会话线路「\(route)」首帧已显示，用时 \(Int(elapsed)) ms")
        DispatchQueue.main.async {
            self.activeRouteLabel = route
            self.state = .streaming
        }
    }

    private func receiveUdpLoop(_ udp: NWConnection) {
        guard udpReceiving !== udp else { return }
        udpReceiving = udp
        udp.receiveMessage { [weak self] content, _, _, error in
            guard let self = self, self.udpConn === udp else { return }
            self.udpReceiving = nil
            if let data = content, !data.isEmpty {
                self.handleUdpDatagram(data)
            }
            if self.udpConn === udp, error == nil {
                self.receiveUdpLoop(udp)
            }
        }
    }

    private func handleUdpDatagram(_ datagram: Data, confirmedDirectRoute: RacerEntry? = nil) {
        guard let hdr = UdpEnvelopeHeader.parse(datagram) else { return }

        if hdr.channel == .handshakePlain {
            if confirmedDirectRoute == nil && !handshakeCompleted {
                handleServerHello(Data(datagram.dropFirst(16)))
            }
            return
        }

        guard let cipher = cipher,
              hdr.sessionId == sessionId,
              let (openedHdr, pt) = try? cipher.openUdpPacket(datagram) else {
            return
        }

        // Per-channel RFC 6479 256-bit anti-replay window
        var rw = rxReplayByChannel[openedHdr.channel.rawValue] ?? ReplayWindow()
        guard rw.checkAndAccept(openedHdr.seq) else { return }
        rxReplayByChannel[openedHdr.channel.rawValue] = rw
        lastRxPacketTime = CFAbsoluteTimeGetCurrent()
        if let directRoute = confirmedDirectRoute { finishDirectUpgrade(directRoute) }

        if let attempt = closeAttempt {
            if openedHdr.channel == .sessionClose,
               let outcome = attempt.receiptOutcome(pt, receivedAt: CACurrentMediaTime()) {
                finishDisconnect(outcome)
            } else if !attempt.supportsConfirmation, openedHdr.channel == .reliableControl,
                      let packet = ArqPacket.decode(pt), packet.streamId == ArqStreamId.control {
                // Advance the legacy ARQ window, without processing new user commands.
                _ = arqControl.onReceive(packet)
                flushControlArq(now: CFAbsoluteTimeGetCurrent())
            }
            return
        }

        switch openedHdr.channel {
        case .reliableControl:
            guard let arq = ArqPacket.decode(pt) else { return }
            let completed: [Data]
            switch arq.streamId {
            case ArqStreamId.control:
                completed = arqControl.onReceive(arq)
            case ArqStreamId.file:
                completed = arqFile.onReceive(arq)
            case ArqStreamId.terminal:
                completed = arqTerminal.onReceive(arq)
            default:
                completed = []
            }
            for msg in completed {
                handleControlMessage(msg)
                if userRequestedDisconnect { return }
            }
            flushArqOnNetQueue()

        case .sessionClose:
            guard SessionCloseMessage(payload: pt) == .sharingStopped else { return }
            finishRemoteDisconnect(message: "机主已停止屏幕共享")

        case .video:
            if authenticated, let shard = VideoShard.decode(pt) {
                processVideoShard(shard)
            }

        case .audio:
            if let pkt = AudioPacket.decode(pt) {
                audioPlayer.enqueue(packet: pkt)
            }

        case .cursorPos:
            if let cp = CursorPosPacket.decode(pt) {
                onCursorPos?(cp.shapeId, cp.xNorm, cp.yNorm)
            }

        case .gamepadHaptics:
            if let h = GamepadHapticsPacket.decode(pt) {
                DispatchQueue.main.async { [weak self] in
                    self?.onGamepadHaptics?(h.leftMotor, h.rightMotor)
                }
            }

        case .udpPong:
            if pt.count == 8 {
                let sentTs = pt.readUInt64LE(at: 0)
                let rtt = Double(Self.nowUs() &- sentTs) / 1000.0
                let diff = abs(rtt - lastRttMs)
                rttJitterMs = rttJitterMs * 0.85 + diff * 0.15
                lastRttMs = rtt
                audioPlayer.updateNetworkJitterMs(rttJitterMs)
                DispatchQueue.main.async {
                    self.stats.rttMs = rtt
                    self.stats.jitterMs = self.rttJitterMs
                }
            }

        default:
            break
        }
    }

    private func handleServerHello(_ payload: Data) {
        guard payload.count > 1,
              payload[payload.startIndex] == ControlMsgType.serverHello.rawValue,
              let serverHello = try? JSONDecoder().decode(ServerHello.self, from: Data(payload.dropFirst())),
              let kp = pendingKeyExchange else {
            return
        }

        if !serverHello.compatible {
            userRequestedDisconnect = true
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed(serverHello.incompatibleReason ?? "协议版本不兼容，请更新客户端或电脑端")
            }
            return
        }

        // 1. Mandatory Ed25519 Host Signature Verification (MITM Defense)
        guard let hostPubData = Data(base64Encoded: serverHello.identityPubkeyB64),
              let serverEphData = Data(base64Encoded: serverHello.ephemeralPubkeyB64),
              let saltData = Data(base64Encoded: serverHello.saltB64),
              let sigData = Data(base64Encoded: serverHello.handshakeSigB64),
              HostIdentityVerifier.verifyHandshakeSignature(
                hostIdentityPub: hostPubData,
                clientEph: kp.publicKeyData,
                serverEph: serverEphData,
                salt: saltData,
                signature: sigData
              ) else {
            userRequestedDisconnect = true
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed("安全警报：主机 Ed25519 身份签名校验失败，已阻断疑似中间人连接！")
            }
            return
        }

        let newFp = HostIdentityVerifier.fingerprintHex(hostPubData)
        let publicKeyChanged = pinnedIdentityPubB64.map {
            !$0.isEmpty && $0 != serverHello.identityPubkeyB64
        } ?? false
        let fingerprintMismatch = pinnedIdentityFingerprint.map {
            $0.caseInsensitiveCompare(newFp) != .orderedSame
        } ?? false
        if publicKeyChanged || fingerprintMismatch {
            userRequestedDisconnect = true
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed("设备身份与已确认的指纹不符（对方显示为 \(newFp)）。请向机主核对本次邀请。")
            }
            return
        }

        do {
            let key = try kp.deriveSessionKey(peerPublicKeyData: serverEphData, saltData: saltData)
            self.cipher = SessionCipher(key: key)
            self.sessionId = serverHello.sessionId
            self.handshakeCompleted = true
            self.pendingKeyExchange = nil
            self.cachedHelloPacket = nil
            waitForStartup(.authorization)

            let verifiedPub = serverHello.identityPubkeyB64
            let caps = serverHello.capabilities
            verifiedHostName = serverHello.hostName
            self.pinnedIdentityPubB64 = verifiedPub
            DispatchQueue.main.async {
                self.verifiedIdentityPubB64 = verifiedPub
                self.hostCapabilities = caps
            }

            // Send encrypted AuthRequest via Single-UDP ARQ ReliableControl
            let authReq = AuthRequest(pin: pin, authToken: authToken, clientEd25519PubB64: nil,
                                      relayUsesStream: turnConn?.usesStreamTransport == true ? true : nil)
            sendControlMessage(.authRequest, body: authReq)
            flushArqOnNetQueue()
        } catch {
            scheduleReconnectOrFail(reason: "会话密钥派生失败")
        }
    }

    private func handleControlMessage(_ frame: Data) {
        guard frame.count > 1, let msgType = ControlMsgType(rawValue: frame[frame.startIndex]) else { return }
        let body = Data(frame.dropFirst())
        switch msgType {
        case .authResponse:
            guard startupWait?.acceptsAuthorizationResponse == true,
                  let resp = try? JSONDecoder().decode(AuthResponse.self, from: body) else { return }
            if !resp.ok {
                userRequestedDisconnect = true
                teardownTransportOnNetQueue()
                let msg = resp.error ?? "配对码错误或设备未授权"
                DispatchQueue.main.async { self.state = .failed(msg) }
                return
            }
            self.authenticated = true
            if selectedRouteUsesRelay {
                upgradeDeadline = CACurrentMediaTime() + 15
                nextUpgradeProbe = 0
            }
            self.hasAuthenticated = true
            self.supportsSessionClose = resp.sessionCloseConfirmation == true
            self.supportsMicReceipt = resp.micUplinkStatus == true
            self.supportsTerminalStatus = resp.terminalStatus == true
            waitForStartup(.streamReply)
            publishStartup(.startingStream, ConnectStage.startingStream.title)
            if let tok = resp.authToken {
                self.authToken = tok
            }
            let generation = connectionGeneration
            let hostName = verifiedHostName
            let displayIndex = targetStreamReq?.displayIndex ?? 0
            let primaryDisplay = resp.displays.first(where: \.primary) ?? resp.displays.first
            let selectedDisplay = reconnectAttempt == 0 ? primaryDisplay
                : resp.displays.first { $0.index == displayIndex } ?? primaryDisplay
            if let display = selectedDisplay, display.index != displayIndex,
               let req = targetStreamReq {
                targetStreamReq = req.selectingDisplay(display.index)
            }
            DispatchQueue.main.async {
                self.authenticatedHostName = hostName
                self.activeDisplayIndex = selectedDisplay?.index ?? displayIndex
                self.displays = resp.displays
                self.issuedAuthToken = resp.authToken
                self.fileTransferConnectionGeneration = generation
            }
            if let req = targetStreamReq {
                sendControlMessage(.startStream, body: req)
                flushArqOnNetQueue()
            }
            startTelemetryTimer()

        case .streamStarted:
            if authenticated, let resp = try? JSONDecoder().decode(StreamStartedResponse.self, from: body) {
                if let first = resp.firstVideoFrameId {
                    buckets.removeAll()
                    lastDeliveredFrameId = first &- 1
                    waitingForVideoKeyframe = true
                    prevFrameSendUs = 0
                    prevFrameRecvUs = 0
                    videoDecoder.invalidate()
                }
                hostSendsAudio = resp.audioCodec != "none"
                if hostSendsAudio || desiredMicEnabled {
                    audioPlayer.start(allowMicPassthrough: desiredMicEnabled)
                }
                let nativeW = CGFloat((resp.nativeWidth ?? 0) > 0 ? (resp.nativeWidth ?? resp.width) : resp.width)
                let nativeH = CGFloat((resp.nativeHeight ?? 0) > 0 ? (resp.nativeHeight ?? resp.height) : resp.height)
                onStreamNativeSize?(CGSize(width: nativeW, height: nativeH))
                let hdrFallback = self.targetStreamReq?.hdr10 == true && resp.hdr10 != true
                let showHdrFallback = hdrFallback && !reportedHdrFallback
                reportedHdrFallback = hdrFallback
                DispatchQueue.main.async {
                    if resp.firstVideoFrameId != nil {
                        self.sharedFormatRevision &+= 1
                    }
                    self.stats.resolutionText = "\(resp.width)x\(resp.height)"
                    self.activeCaptureWindow = resp.captureHwnd
                    self.actualCodec = resp.codec.lowercased()
                    self.actualHdr10 = resp.hdr10 == true
                    self.actualFullRange = resp.fullRange == true
                    if showHdrFallback {
                        self.hdrFallbackNotice = resp.desktopHdrEnabled == false
                            ? "电脑端尚未开启 Windows HDR，已保持 SDR"
                            : "电脑端未能启用 HDR10，已保持 SDR"
                        self.hdrFallbackNoticeGeneration &+= 1
                    }
                    self.actualYuv444 = resp.yuv444 == true
                    let codecLabel = resp.codec.lowercased() == "h264" ? "H.264" : resp.codec.uppercased()
                    self.stats.codecText = ([codecLabel]
                        + (resp.hdr10 == true ? ["HDR10"] : [])
                        + (resp.yuv444 == true ? ["4:4:4"] : [])).joined(separator: " · ")
                }
                if startupWait == .streamReply {
                    waitForStartup(.firstFrame)
                    publishStartup(.waitingForFirstFrame, ConnectStage.waitingForFirstFrame.title)
                    if firstFramePresentedAt == nil { requestKeyframe() }
                    completeStartupIfReady()
                }
                sendUdpPing()
                if resp.captureHwnd == nil { requestDesktopThumbnail() }
            }

        case .windowListResp:
            guard authenticated, waitingForCaptureWindows,
                  let response = try? JSONDecoder().decode(WindowListResp.self, from: body) else { return }
            waitingForCaptureWindows = false
            DispatchQueue.main.async {
                self.captureWindows = response.windows
                self.isLoadingCaptureWindows = false
                self.captureWindowListError = nil
            }

        case .thumbnailResponse:
            if let thumb = try? JSONDecoder().decode(ThumbnailResponseMsg.self, from: body) {
                handleThumbnailResponse(thumb)
            }

        case .hostStateSync:
            guard authenticated,
                  let sync = try? JSONDecoder().decode(HostStateSync.self, from: body) else { return }
            applyHostStateSync(sync)

        case .clipboardSync:
            if authenticated, autoClipboardSync,
               let clip = try? JSONDecoder().decode(ClipboardSyncMsg.self, from: body) {
                applyRemoteClipboard(text: clip.text, imageData: nil)
            }

        case .imageClipboardSync:
            if authenticated, autoClipboardSync,
               let ic = try? JSONDecoder().decode(ImageClipboardSyncMsg.self, from: body),
               ic.pngB64.utf8.count <= 5_592_408,
               let raw = Data(base64Encoded: ic.pngB64), raw.count <= 4 * 1024 * 1024 {
                applyRemoteClipboard(text: nil, imageData: raw)
            }

        case .cursorShape:
            if let cs = try? JSONDecoder().decode(CursorShapeMsg.self, from: body),
               let compressed = Data(base64Encoded: cs.rgbaDeflateB64),
               let rgba = Self.inflateRawDeflate(compressed, expectedSize: Int(cs.width) * Int(cs.height) * 4) {
                onCursorShape?(cs.shapeId, Int(cs.width), Int(cs.height), Int(cs.hotspotX), Int(cs.hotspotY), rgba)
            }

        case .fileListResp:
            if let resp = try? JSONDecoder().decode(FileListRespMsg.self, from: body) {
                handleFileListResponse(resp)
            }

        case .fileChunk:
            if let ch = try? JSONDecoder().decode(FileChunkMsg.self, from: body) {
                handleFileChunk(ch)
            }

        case .fileComplete:
            if let done = try? JSONDecoder().decode(FileCompleteMsg.self, from: body) {
                handleFileComplete(done)
            }

        case .appListResp:
            if let resp = try? JSONDecoder().decode(AppListResp.self, from: body) {
                handleAppListResponse(resp)
            }

        case .terminalStatus:
            if let status = try? JSONDecoder().decode(TerminalStatusMsg.self, from: body) {
                handleTerminalStatus(status)
            }

        case .terminalData:
            if let td = try? JSONDecoder().decode(TerminalDataMsg.self, from: body) {
                handleTerminalData(td)
            }

        case .micUplinkStatus:
            if let status = try? JSONDecoder().decode(MicUplinkStatus.self, from: body) {
                handleMicUplinkStatus(status)
            }

        case .hostNotice:
            if let notice = try? JSONDecoder().decode(HostNoticeMsg.self, from: body) {
                if notice.code == "ASSIST_PENDING", startupWait == .authorization {
                    hostAllowsInput = false
                    waitForStartup(.assistOwner)
                    publishStartup(.verifying, notice.message)
                }
                if notice.code == "ERR_MIC_DISABLED" || notice.code == "ERR_MIC_UNAVAILABLE" || notice.code == "ERR_MIC_NO_DRIVER" {
                    failMicrophone(notice.message)
                }
                DispatchQueue.main.async {
                    self.latestHostNotice = notice.message
                }
            }

        case .disconnect:
            finishRemoteDisconnect(message: "电脑端已主动断开远程连接")

        default:
            break
        }
    }

    private func finishRemoteDisconnect(message: String) {
        userRequestedDisconnect = true
        teardownTransportOnNetQueue()
        DispatchQueue.main.async { self.state = .failed(message) }
    }

    private func processVideoShard(_ shard: VideoShard) {
        if let delivered = lastDeliveredFrameId {
            let distance = shard.frameId &- delivered
            guard distance > 0, distance < 0x8000_0000 else { return }
        }

        let bucket: FrameBucket
        if let existing = buckets[shard.frameId] {
            bucket = existing
        } else {
            bucket = FrameBucket(shard: shard)
            buckets[shard.frameId] = bucket
            packetsExpected += bucket.k
            if !usesStreamRelay {
                let generation = connectionGeneration
                netQueue.asyncAfter(deadline: .now() + .milliseconds(6)) { [weak self, weak bucket] in
                    guard let self = self, let bucket = bucket, self.connectionGeneration == generation,
                          self.buckets[bucket.frameId] === bucket else { return }
                    self.sendVideoNackIfNeeded(bucket, now: CFAbsoluteTimeGetCurrent())
                }
            }
        }
        if bucket.add(shard) {
            if Int(shard.shardIndex) < bucket.k { packetsReceived += 1 }
            bytesInWindow += shard.data.count
        }
        drainVideoFrames(now: CFAbsoluteTimeGetCurrent())
    }

    private func sendVideoNackIfNeeded(_ bucket: FrameBucket, now: CFAbsoluteTime) {
        guard !usesStreamRelay, !bucket.isRecoverable, !bucket.nackSent, now - bucket.createdAt >= 0.006 else { return }
        for base in stride(from: 0, to: bucket.k, by: 64) {
            let mask = bucket.missingDataMask(base: base)
            if mask != 0 {
                let nack = NackBitmapPacket(frameId: bucket.frameId, baseShard: UInt16(base), missingMask: mask)
                sendEncryptedUdp(channel: .nackBitmap, plaintext: nack.encode())
            }
        }
        bucket.nackSent = true
    }

    private func drainVideoFrames(now: CFAbsoluteTime) {
        let reorderWindow = usesStreamRelay ? 0.25 : min(0.12, max(0.028, lastRttMs / 1000 + 0.014))
        if lastDeliveredFrameId == nil, let start = buckets.values
            .filter({ $0.isKeyframe && $0.isRecoverable })
            .min(by: { $0.createdAt < $1.createdAt }) {
            lastDeliveredFrameId = start.frameId &- 1
            buckets = buckets.filter { frameId, _ in (frameId &- start.frameId) < 0x8000_0000 }
        }
        while let bucket = buckets.values.min(by: {
            guard let delivered = lastDeliveredFrameId else { return $0.createdAt < $1.createdAt }
            return ($0.frameId &- delivered) < ($1.frameId &- delivered)
        }) {
            let distance = lastDeliveredFrameId.map { bucket.frameId &- $0 } ?? 1
            let expired = now - bucket.createdAt >= reorderWindow || buckets.count > (usesStreamRelay ? 40 : 24)
            if distance > 1 {
                guard expired else { return }
                packetsExpected += Int(min(distance - 1, 120)) * typicalFrameShards
                waitingForVideoKeyframe = true
                requestKeyframe()
            }

            if !expired && (!bucket.isRecoverable || (lastDeliveredFrameId == nil && !bucket.isKeyframe)) {
                return
            }
            buckets.removeValue(forKey: bucket.frameId)
            lastDeliveredFrameId = bucket.frameId
            if !bucket.isKeyframe {
                typicalFrameShards = max(1, (3 * typicalFrameShards + bucket.k) / 4)
            }
            guard bucket.isRecoverable, let frameData = bucket.assemble() else {
                waitingForVideoKeyframe = true
                requestKeyframe()
                continue
            }
            guard !waitingForVideoKeyframe || bucket.isKeyframe else { continue }
            waitingForVideoKeyframe = false
            let recvUs = Self.nowUs()
            if prevFrameSendUs > 0 && bucket.timestampUs > prevFrameSendUs && recvUs > prevFrameRecvUs {
                let dSend = Double(bucket.timestampUs - prevFrameSendUs) / 1000.0
                let dRecv = Double(recvUs - prevFrameRecvUs) / 1000.0
                let grad = max(-20.0, min(50.0, dRecv - dSend))
                smoothDelayGradMs = smoothDelayGradMs * 0.85 + grad * 0.15
            }
            prevFrameSendUs = bucket.timestampUs
            prevFrameRecvUs = recvUs
            framesInWindow += 1
            videoDecoder.decodeAnnexB(
                frameData, codec: bucket.codec, isFullRange: bucket.isFullRange,
                isHdr10: bucket.isHdr10, isYuv444: bucket.isYuv444, connectionGeneration: connectionGeneration
            )
        }
    }

    func recordDecodeLatency(_ ms: Double) {
        netQueue.async {
            self.decodeMsAccum += ms
            self.decodeCount += 1
        }
    }

    private func startTelemetryTimer() {
        telemetryTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: netQueue)
        let interval = usesStreamRelay ? 0.4 : 1.0
        timer.schedule(deadline: .now() + min(interval, 0.5), repeating: interval)
        timer.setEventHandler { [weak self] in
            self?.tickTelemetry()
        }
        timer.resume()
        telemetryTimer = timer
    }

    private func tickTelemetry() {
        sendUdpPing()
        let now = CFAbsoluteTimeGetCurrent()
        let dt = max(now - lastStatsTime, 0.001)
        let fps = Double(framesInWindow) / dt
        let mbps = (Double(bytesInWindow) * 8.0) / (dt * 1_000_000.0)
        let lossPct = packetsExpected > 0
            ? max(0.0, Double(packetsExpected - min(packetsReceived, packetsExpected)) / Double(packetsExpected) * 100.0)
            : 0.0
        let avgDec = decodeCount > 0 ? decodeMsAccum / Double(decodeCount) : 0.0

        framesInWindow = 0
        bytesInWindow = 0
        packetsExpected = 0
        packetsReceived = 0
        decodeMsAccum = 0
        decodeCount = 0
        lastStatsTime = now

        let curRtt = lastRttMs
        let curJitter = rttJitterMs
        DispatchQueue.main.async {
            self.stats.fps = fps
            self.stats.bitrateMbps = mbps
            self.stats.lossPct = lossPct
            self.stats.decodeMs = avgDec
        }

        let report = StatsReportMsg(
            rttMs: Float(curRtt),
            lossPct: Float(lossPct),
            jitterMs: Float(curJitter),
            delayGradientMs: Float(smoothDelayGradMs),
            decodeMs: Float(avgDec),
            renderFps: Float(fps)
        )
        sendControlMessage(.statsReport, body: report)
        flushArqOnNetQueue()
    }

    // MARK: - Outbound API

    func setLocalInputEnabled(_ enabled: Bool) {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.localInputEnabled = enabled
            if !enabled && self.authenticated {
                if let groupRTC = self.groupRTC {
                    groupRTC.send(["type": "release_input"], control: true)
                    return
                }
                self.queueHeldInputReleases()
                self.flushArqOnNetQueue()
            }
        }
    }

    func sendInput(_ events: [InputEvent]) {
        guard !events.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, !self.userRequestedDisconnect, self.startupWait == nil else { return }
            // Input can finish releasing after the controls are disabled or removed.
            let outbound = self.localInputEnabled && self.hostAllowsInput ? events : events.filter(\.isRelease)
            guard !outbound.isEmpty else { return }
            if let groupRTC = self.groupRTC {
                let reliable = outbound.contains {
                    switch $0 {
                    case .mouseButton, .keyEvent, .unicodeText, .lockStateSync: return true
                    case let .touchContact(_, phase, _, _), let .penContact(phase, _, _, _, _, _, _): return phase != 1
                    default: return false
                    }
                }
                for start in stride(from: 0, to: outbound.count, by: 16) {
                    let wire = outbound[start..<min(start + 16, outbound.count)].map(\.strataJSON)
                    if reliable { groupRTC.send(["type": "input", "events": wire], control: true) }
                    else { groupRTC.send(wire, control: false) }
                }
                return
            }
            for event in outbound {
                if let release = event.trackedRelease {
                    if event.isRelease { self.heldInputReleases.remove(release) }
                    else { self.heldInputReleases.insert(release) }
                }
            }
            let hasPress = outbound.contains { !$0.isRelease }
            if hasPress {
                self.inputPressGeneration &+= 1
            }
            let containsText = outbound.contains { event in
                if case .unicodeText = event { return true }
                return false
            }
            if containsText {
                // Preserve the ordering of text and modifiers on a lossy link.
                let expanded = outbound.flatMap { event -> [InputEvent] in
                    if case .unicodeText(let text) = event {
                        return inputTextChunks(text).map { .unicodeText(text: $0) }
                    }
                    return [event]
                }
                for start in stride(from: 0, to: expanded.count, by: 64) {
                    let end = min(start + 64, expanded.count)
                    var frame = Data([ControlMsgType.reliableInput.rawValue])
                    frame.append(encodeInputBatch(Array(expanded[start..<end])))
                    self.arqControl.queueMessage(frame)
                }
                self.flushArqOnNetQueue()
                return
            }
            self.sendEncryptedUdp(channel: .input, plaintext: encodeInputBatch(outbound))

            // Guard against stuck keys/buttons on lossy Wi-Fi/5G: send 1 idempotent release repeat after 18ms
            // ONLY if no newer press has occurred since (zero out-of-order clobber).
            let releases = outbound.filter(\.isRelease)
            if !releases.isEmpty {
                let genSnapshot = self.inputPressGeneration
                let releasePayload = encodeInputBatch(releases)
                self.netQueue.asyncAfter(deadline: .now() + 0.018) { [weak self] in
                    guard let self = self, self.authenticated, self.inputPressGeneration == genSnapshot else { return }
                    self.sendEncryptedUdp(channel: .input, plaintext: releasePayload)
                }
            }
        }
    }

    private func queueHeldInputReleases() {
        guard !heldInputReleases.isEmpty else { return }
        let releases = Array(heldInputReleases)
        for start in stride(from: 0, to: releases.count, by: 64) {
            let end = min(start + 64, releases.count)
            var frame = Data([ControlMsgType.reliableInput.rawValue])
            frame.append(encodeInputBatch(Array(releases[start..<end])))
            arqControl.queueMessage(frame)
        }
        heldInputReleases.removeAll()
    }

    /// Sends an ARQ-guaranteed batch of release events (used on View-Only toggle, mode switch, backgrounding).
    func sendReliableReleases(_ events: [InputEvent]) {
        let releases = events.filter(\.isRelease)
        guard !releases.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            if let groupRTC = self.groupRTC {
                groupRTC.send(["type": "release_input"], control: true)
                return
            }
            var frame = Data([ControlMsgType.reliableInput.rawValue])
            frame.append(encodeInputBatch(releases))
            self.arqControl.queueMessage(frame)
            self.flushArqOnNetQueue()
        }
    }

    func requestKeyframe() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let now = CFAbsoluteTimeGetCurrent()
            let interval = self.usesStreamRelay ? 0.75 : 0.25
            guard now - self.lastKeyframeReqTime > interval else { return }
            self.lastKeyframeReqTime = now
            if let groupRTC = self.groupRTC {
                groupRTC.send(["type": "keyframe"], control: true)
                return
            }
            self.sendEncryptedUdp(channel: .keyframeReq, plaintext: Data([1]))
        }
    }

    func updateQuality(
        width: UInt32? = nil,
        height: UInt32? = nil,
        bitrateKbps: UInt32? = nil,
        fps: UInt32? = nil,
        codec: String? = nil,
        hdr10: Bool? = nil,
        yuv444: Bool? = nil
    ) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            if let req = self.targetStreamReq {
                self.targetStreamReq = StartStreamRequest(
                    displayIndex: req.displayIndex,
                    codec: codec ?? req.codec,
                    width: width ?? req.width,
                    height: height ?? req.height,
                    fps: fps ?? req.fps,
                    bitrateKbps: bitrateKbps ?? req.bitrateKbps,
                    audioCodec: req.audioCodec,
                    fecEnabled: req.fecEnabled,
                    fullRangeSdr: req.fullRangeSdr,
                    hdr10: hdr10 ?? req.hdr10,
                    yuv444: yuv444 ?? req.yuv444,
                    hardwareCursor: req.hardwareCursor
                )
            }
            let upd = UpdateStreamConfig(
                displayIndex: nil,
                bitrateKbps: bitrateKbps,
                fps: fps,
                width: width,
                height: height,
                codec: codec,
                hdr10: hdr10,
                yuv444: yuv444
            )
            self.sendControlMessage(.updateStreamConfig, body: upd)
            self.flushArqOnNetQueue()
        }
    }

    func updateColorMode(hdr10: Bool, yuv444: Bool) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.reportedHdrFallback = false
            let nextCodec = hdr10 ? "hevc" : nil
            if let req = self.targetStreamReq {
                self.targetStreamReq = StartStreamRequest(
                    displayIndex: req.displayIndex,
                    codec: nextCodec ?? req.codec,
                    width: req.width,
                    height: req.height,
                    fps: req.fps,
                    bitrateKbps: req.bitrateKbps,
                    audioCodec: req.audioCodec,
                    fecEnabled: req.fecEnabled,
                    fullRangeSdr: req.fullRangeSdr,
                    hdr10: hdr10,
                    yuv444: yuv444,
                    hardwareCursor: req.hardwareCursor
                )
            }
            let upd = UpdateStreamConfig(
                displayIndex: nil,
                bitrateKbps: nil,
                fps: nil,
                width: nil,
                height: nil,
                codec: nextCodec,
                hdr10: hdr10,
                yuv444: yuv444
            )
            self.sendControlMessage(.updateStreamConfig, body: upd)
            self.flushArqOnNetQueue()
        }
    }

    func updateFullRangeSdr(_ fullRange: Bool) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, let req = self.targetStreamReq else { return }
            let next = StartStreamRequest(
                displayIndex: req.displayIndex,
                codec: req.codec,
                width: req.width,
                height: req.height,
                fps: req.fps,
                bitrateKbps: req.bitrateKbps,
                audioCodec: req.audioCodec,
                fecEnabled: req.fecEnabled,
                fullRangeSdr: fullRange,
                hdr10: req.hdr10,
                yuv444: req.yuv444,
                hardwareCursor: req.hardwareCursor
            )
            self.targetStreamReq = next
            self.sendControlMessage(.startStream, body: next)
            self.flushArqOnNetQueue()
        }
    }

    func setLocalAudioMuted(_ muted: Bool) {
        netQueue.async { [weak self] in
            guard let self = self, self.localAudioMuted != muted else { return }
            self.localAudioMuted = muted
            self.audioPlayer.setPlaybackMuted(muted)
        }
    }

    func handleForegroundResume() {
        let resumingStartup: Bool
        switch state {
        case .connecting, .reconnecting: resumingStartup = true
        default: resumingStartup = false
        }
        netQueue.async { [weak self] in
            guard let self = self, !self.userRequestedDisconnect else { return }
            if let groupRTC = self.groupRTC {
                if self.targetStreamReq?.audioCodec != "none" { self.audioPlayer.ensureRunningIfNeeded() }
                groupRTC.networkChanged()
                return
            }
            if resumingStartup {
                self.startFreshUdpHandshake(isReconnect: self.reconnectAttempt > 0)
                return
            }
            guard self.authenticated, self.udpConn != nil || self.turnConn != nil else { return }
            if self.hostSendsAudio || self.desiredMicEnabled {
                self.audioPlayer.ensureRunningIfNeeded()
            }
            let resumeTs = CFAbsoluteTimeGetCurrent()
            let generation = self.connectionGeneration
            self.sendUdpPing()
            self.requestKeyframe()
            // Fast 1.8s probe: if iOS backgrounding broke the UDP socket, silently reconnect immediately instead of waiting 5s
            self.netQueue.asyncAfter(deadline: .now() + 1.8) { [weak self] in
                guard let self = self, !self.userRequestedDisconnect, self.authenticated,
                      self.connectionGeneration == generation else { return }
                if self.lastRxPacketTime < resumeTs {
                    self.scheduleReconnectOrFail(reason: "切回前台快速恢复连接")
                }
            }
        }
    }

    func requestCaptureWindows() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, !self.waitingForCaptureWindows else { return }
            if let groupRTC = self.groupRTC {
                groupRTC.send(["type": "sources"], control: true)
                return
            }
            self.waitingForCaptureWindows = true
            self.captureWindowRequest &+= 1
            let request = self.captureWindowRequest
            DispatchQueue.main.async {
                self.isLoadingCaptureWindows = true
                self.captureWindowListError = nil
            }
            self.sendControlMessage(.windowListReq, body: [String: String]())
            self.flushArqOnNetQueue()
            self.netQueue.asyncAfter(deadline: .now() + 5) { [weak self] in
                guard let self = self, self.waitingForCaptureWindows, self.captureWindowRequest == request else { return }
                self.waitingForCaptureWindows = false
                DispatchQueue.main.async {
                    self.isLoadingCaptureWindows = false
                    self.captureWindowListError = "未收到窗口列表，请刷新重试"
                }
            }
        }
    }

    func selectCaptureWindow(_ hwnd: UInt64?) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            if self.groupRTC != nil {
                DispatchQueue.main.async { self.activeCaptureWindow = hwnd }
            }
            self.sendControlMessage(.selectCaptureWindow, body: SelectCaptureWindow(hwnd: hwnd))
            self.flushArqOnNetQueue()
        }
    }

    func switchDisplay(index: UInt32) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, let req = self.targetStreamReq else { return }
            let next = StartStreamRequest(
                displayIndex: index,
                codec: req.codec,
                width: req.width,
                height: req.height,
                fps: req.fps,
                bitrateKbps: req.bitrateKbps,
                audioCodec: req.audioCodec,
                fecEnabled: req.fecEnabled,
                fullRangeSdr: req.fullRangeSdr,
                hdr10: req.hdr10,
                yuv444: req.yuv444,
                hardwareCursor: req.hardwareCursor
            )
            self.targetStreamReq = next
            DispatchQueue.main.async { self.activeDisplayIndex = index }
            self.sendControlMessage(.startStream, body: next)
            self.flushArqOnNetQueue()
        }
    }

    func configureClipboardSync(_ enabled: Bool) {
        appliesRemoteClipboard = enabled
        clipboardChangeCount = UIPasteboard.general.changeCount
        netQueue.async { [weak self] in self?.autoClipboardSync = enabled }
    }

    func sendClipboardFromiPad(automatic: Bool = false) {
        let clipboard = UIPasteboard.general
        let change = clipboard.changeCount
        if automatic && clipboardChangeCount == change { return }
        clipboardChangeCount = change
        let text = clipboard.string.flatMap { $0.isEmpty ? nil : $0 }
        let image = text == nil ? clipboard.image : nil

        DispatchQueue.global(qos: .utility).async { [weak self] in
            let png = image?.pngData().flatMap { $0.count <= 4 * 1024 * 1024 ? $0 : nil }
            guard let bytes = text.map({ Data($0.utf8) }) ?? png else { return }
            let digest = Data(SHA256.hash(data: bytes))
            DispatchQueue.main.async {
                guard let self = self, self.clipboardChangeCount == change,
                      UIPasteboard.general.changeCount == change else { return }
                self.netQueue.async {
                    guard self.authenticated, self.localInputEnabled, self.hostAllowsInput,
                          !automatic || (self.autoClipboardSync && self.lastClipboardDigest != digest) else { return }
                    self.lastClipboardDigest = digest
                    if let text = text {
                        self.sendControlMessage(.clipboardSync, body: ClipboardSyncMsg(text: text))
                    } else if let png = png {
                        if self.groupRTC != nil {
                            self.sendGroupClipboardImage(png)
                        } else {
                            self.sendControlMessage(.imageClipboardSync, body: ImageClipboardSyncMsg(pngB64: png.base64EncodedString()))
                        }
                    }
                    self.flushArqOnNetQueue()
                }
            }
        }
    }

    private func applyRemoteClipboard(text: String?, imageData: Data?) {
        guard let bytes = text.map({ Data($0.utf8) }) ?? imageData else { return }
        lastClipboardDigest = Data(SHA256.hash(data: bytes))
        DispatchQueue.main.async {
            guard self.appliesRemoteClipboard else { return }
            let clipboard = UIPasteboard.general
            if let text = text {
                clipboard.string = text
            } else if let imageData = imageData, let image = UIImage(data: imageData) {
                clipboard.image = image
            }
            self.clipboardChangeCount = clipboard.changeCount
        }
    }

func setMicUplinkEnabled(_ enabled: Bool) {
        micPermissionRequest &+= 1
        let request = micPermissionRequest
        guard enabled else {
            microphoneStatus = .off
            micInputLevel = 0
            netQueue.async { [weak self] in self?.stopMicrophone() }
            return
        }

        if (hostState?.virtualMicReady ?? hostCapabilities?.virtualMicReady) == false {
            microphoneStatus = .failed("电脑端未开启麦克风穿透或没有可用的虚拟音频设备")
            return
        }

        let startCapture = { [weak self] in
            guard let self, self.micPermissionRequest == request, self.state == .streaming else { return }
            self.microphoneStatus = .startingCapture
            self.netQueue.async { [weak self] in
                guard let self, self.authenticated, !self.userRequestedDisconnect else { return }
                self.activeMicRequest = request
                self.desiredMicEnabled = true
                self.audioPlayer.setMicUplinkEnabled(true, onEvent: { [weak self] event in
                    self?.netQueue.async { [weak self] in
                        guard let self, self.activeMicRequest == request else { return }
                        self.handleMicrophoneCaptureEvent(event, request: request)
                    }
                }, onChunk: { [weak self] chunk, count, rms in
                    self?.netQueue.async { [weak self] in
                        guard let self, self.activeMicRequest == request else { return }
                        self.sendMicrophoneSample(chunk, count: count, rms: rms, request: request)
                    }
                })
            }
        }

        let permissionError = "麦克风权限未开启，请前往「设置 → 叠境 → 麦克风」开启"
        switch AVAudioSession.sharedInstance().recordPermission {
        case .granted:
            startCapture()
        case .undetermined:
            microphoneStatus = .waitingForPermission
            AVAudioSession.sharedInstance().requestRecordPermission { [weak self] granted in
                DispatchQueue.main.async {
                    guard let self, self.micPermissionRequest == request else { return }
                    if granted {
                        startCapture()
                    } else {
                        self.microphoneStatus = .failed(permissionError)
                    }
                }
            }
        case .denied:
            microphoneStatus = .failed(permissionError)
        @unknown default:
            microphoneStatus = .failed(permissionError)
        }
    }

    private func handleMicrophoneCaptureEvent(_ event: MicrophoneCaptureEvent, request: UInt64) {
        switch event {
        case .starting:
            stopMicrophoneGeneration()
            micGeneration += 1
            micProgress = MicrophoneProgress(generation: micGeneration, supportsReceipt: supportsMicReceipt, now: CACurrentMediaTime())
            publishMicrophone(.startingCapture, request: request)
        case .interrupted:
            stopMicrophoneGeneration()
            publishMicrophone(.paused("系统暂停了麦克风，正在等待音频恢复"), request: request)
        case .failed(let reason):
            failMicrophone(reason)
        }
    }

    private func sendMicrophoneSample(_ chunk: Data, count: UInt16, rms: Float, request: UInt64) {
        guard authenticated, !userRequestedDisconnect, var progress = micProgress else { return }
        let now = CACurrentMediaTime()
        if let status = progress.sample(at: now) {
            publishMicrophone(status, request: request)
        }
        micProgress = progress
        let packet = AudioPacket(
            frameId: micFrameId,
            timestampUs: Self.nowUs(),
            codec: .imaAdpcm,
            channels: 2,
            sampleRate: 48_000,
            sampleCount: count,
            data: chunk
        )
        micFrameId &+= 1
        if let groupRTC {
            groupRTC.send([
                "type": "mic_audio",
                "generation": progress.generation,
                "packet_b64": packet.encode().base64EncodedString()
            ], control: true)
        } else if progress.supportsReceipt {
            var frame = Data()
            frame.appendLE(progress.generation)
            frame.append(packet.encode())
            sendEncryptedUdp(channel: .microphone, plaintext: frame)
        } else {
            sendEncryptedUdp(channel: .audio, plaintext: packet.encode())
        }
        if now - lastMicLevelPublish >= 0.05 {
            lastMicLevelPublish = now
            DispatchQueue.main.async {
                guard self.micPermissionRequest == request, self.microphoneStatus.showsLocalLevel else { return }
                self.micInputLevel = rms
            }
        }
    }

    private func stopMicrophoneGeneration() {
        let progress = micProgress
        micProgress = nil
        guard authenticated, !userRequestedDisconnect, let progress, progress.supportsReceipt else { return }
        if let groupRTC {
            groupRTC.send(["type": "mic_stop", "generation": progress.generation], control: true)
            return
        }
        sendControlMessage(.micUplinkStop, body: MicUplinkStop(generation: progress.generation))
        flushControlArq(now: CFAbsoluteTimeGetCurrent())
    }

    private func stopMicrophone() {
        stopMicrophoneGeneration()
        guard activeMicRequest != nil else { return }
        activeMicRequest = nil
        desiredMicEnabled = false
        audioPlayer.setMicUplinkEnabled(false)
    }

    private func failMicrophone(_ reason: String) {
        guard let request = activeMicRequest else { return }
        stopMicrophone()
        publishMicrophone(.failed(reason), request: request)
    }

    private func publishMicrophone(_ status: MicrophoneStatus, request: UInt64) {
        DispatchQueue.main.async {
            guard self.micPermissionRequest == request else { return }
            self.microphoneStatus = status
            if !status.showsLocalLevel { self.micInputLevel = 0 }
        }
    }


    func lockRemotePC() {
        sendPowerAction("lock")
    }

    func sendPowerAction(_ action: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled, self.hostAllowsInput else { return }
            self.sendControlMessage(.powerAction, body: PowerActionMsg(action: action))
            self.flushArqOnNetQueue()
        }
    }

    func setPrivacyMode(_ mode: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled, self.hostAllowsInput else { return }
            if self.groupRTC == nil && !self.receivedHostState {
                DispatchQueue.main.async { self.activePrivacyMode = mode }
            }
            self.sendControlMessage(.privacyModeUpdate, body: PrivacyModeMsg(mode: mode))
            self.flushArqOnNetQueue()
        }
    }

    func setHostMute(_ mute: Bool) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled, self.hostAllowsInput else { return }
            if self.groupRTC == nil && !self.receivedHostState {
                DispatchQueue.main.async { self.activeHostMute = mute }
            }
            self.sendControlMessage(.audioControlUpdate, body: AudioControlMsg(streamAudio: nil, muteHost: mute))
            self.flushArqOnNetQueue()
        }
    }

    func sendCtrlAltDel() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled else { return }
            self.sendControlMessage(.sendCtrlAltDel, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    func sendWinCombo(vk: UInt16, scancode: UInt16) {
        sendInput([
            .keyEvent(vk: 0x5B, scancode: 0x5B, down: true, extended: true),
            .keyEvent(vk: vk, scancode: scancode, down: true, extended: false),
            .keyEvent(vk: vk, scancode: scancode, down: false, extended: false),
            .keyEvent(vk: 0x5B, scancode: 0x5B, down: false, extended: true)
        ])
    }

    func sendShowDesktop() {
        sendWinCombo(vk: 0x44, scancode: 0x20)
    }

    func sendTaskView() {
        sendWinCombo(vk: 0x09, scancode: 0x0F)
    }

    func notifyGameModeImeEnglish() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled else { return }
            self.sendControlMessage(.gameModeImeSwitch, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    // MARK: - V1.1 Single-UDP ARQ File Transfer & ConPTY Terminal APIs

    func requestFileList(path: String) {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            let req = FileListReqMsg(path: path)
            guard self.authenticated else {
                self.updateFileTransfer("连接电脑后才能读取目录")
                return
            }
            self.requestedFileListPath = path
            DispatchQueue.main.async {
                self.isLoadingFileList = true
                self.remoteFileEntries = []
            }
            if self.groupRTC != nil {
                self.sendGroupTypedControl("file_list_req", body: req)
                return
            }
            guard let payload = try? encodeControlPayload(.fileListReq, body: req) else {
                self.updateFileTransfer("连接电脑后才能读取目录")
                return
            }
            self.arqFile.queueMessage(payload)
            self.flushArqOnNetQueue()
        }
    }

    func downloadRemoteFile(entry: FileEntryInfo) {
        netQueue.async { [weak self] in
            guard let self = self, self.canStartFileTransfer() else { return }
            do {
                let file = try IncomingFileTransfer(entry: entry)
                try self.queueDownload(file)
                self.incomingFile = file
                self.updateFileTransfer("正在下载「\(entry.name)」")
            } catch {
                self.updateFileTransfer("无法开始下载：\(error.localizedDescription)")
            }
            self.flushArqOnNetQueue()
        }
    }

    func downloadRemoteFiles(_ entries: [FileEntryInfo]) {
        let filesOnly = entries.filter { !$0.isDir }
        guard !filesOnly.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.pendingDownloadQueue.append(contentsOf: filesOnly)
            self.startNextQueuedDownloadIfNeeded()
        }
    }

    private func startNextQueuedDownloadIfNeeded() {
        guard incomingFile == nil, outgoingFile == nil, !pendingDownloadQueue.isEmpty else { return }
        guard authenticated else {
            pendingDownloadQueue.removeAll()
            return
        }
        let next = pendingDownloadQueue.removeFirst()
        do {
            let file = try IncomingFileTransfer(entry: next)
            try queueDownload(file)
            incomingFile = file
            let rem = pendingDownloadQueue.count
            updateFileTransfer(rem > 0 ? "正在下载「\(next.name)」（队列剩余 \(rem) 个）" : "正在下载「\(next.name)」")
            flushArqOnNetQueue()
        } catch {
            updateFileTransfer("无法开始下载「\(next.name)」：\(error.localizedDescription)")
            startNextQueuedDownloadIfNeeded()
        }
    }

    func requestQuickLaunchApps() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.appListReq, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    func launchQuickApp(_ app: QuickAppInfo) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated, self.localInputEnabled else { return }
            self.sendControlMessage(.launchAppReq, body: LaunchAppReq(id: app.id, path: app.path))
            self.flushArqOnNetQueue()
        }
    }

    func sendDesktopShortcut() {
        sendInput([
            .keyEvent(vk: 0, scancode: 0x5B, down: true, extended: true),
            .keyEvent(vk: 0, scancode: 0x20, down: true, extended: false),
            .keyEvent(vk: 0, scancode: 0x20, down: false, extended: false),
            .keyEvent(vk: 0, scancode: 0x5B, down: false, extended: true),
        ])
    }

    func sendTaskViewShortcut() {
        sendInput([
            .keyEvent(vk: 0, scancode: 0x5B, down: true, extended: true),
            .keyEvent(vk: 0, scancode: 0x0F, down: true, extended: false),
            .keyEvent(vk: 0, scancode: 0x0F, down: false, extended: false),
            .keyEvent(vk: 0, scancode: 0x5B, down: false, extended: true),
        ])
    }

    func uploadLocalFile(url: URL, targetDir: String?) {
        queueFileUpload(url: url, targetDir: targetDir, importedPhoto: nil, expectedGeneration: nil)
    }

    func uploadImportedPhoto(_ photo: ImportedPhoto, targetDir: String?, connectionGeneration: UInt64) {
        queueFileUpload(
            url: photo.url, targetDir: targetDir, importedPhoto: photo, expectedGeneration: connectionGeneration
        )
    }

    private func queueFileUpload(
        url: URL, targetDir: String?, importedPhoto: ImportedPhoto?, expectedGeneration: UInt64?
    ) {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            if let expectedGeneration = expectedGeneration, expectedGeneration != self.connectionGeneration {
                self.updateFileTransfer("连接已变化，请重新选择相册文件")
                return
            }
            guard self.canStartFileTransfer() else { return }
            do {
                let file = try OutgoingFileTransfer(url: url, importedPhoto: importedPhoto)
                let initMsg = FileUploadInitMsg(
                    transferId: file.id, fileName: file.name, targetDir: targetDir,
                    totalSize: file.totalSize, offset: 0
                )
                if self.groupRTC != nil {
                    self.groupUploadInFlight = 0
                    self.sendGroupTypedControl("file_upload_init", body: initMsg)
                } else {
                    self.arqFile.queueMessage(try encodeControlPayload(.fileUploadInit, body: initMsg))
                }
                self.outgoingFile = file
                self.updateFileTransfer("正在上传「\(file.name)」")
            } catch {
                self.updateFileTransfer("无法开始上传：\(error.localizedDescription)")
            }
            self.flushArqOnNetQueue()
        }
    }

    func toggleFileTransferPause() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            if let file = self.incomingFile {
                if let id = file.id {
                    self.cancelFileOnHost(id)
                    file.id = nil
                    self.updateFileTransfer("已暂停「\(file.entry.name)」")
                } else {
                    do {
                        try self.queueDownload(file)
                        self.updateFileTransfer("继续下载「\(file.entry.name)」")
                    } catch {
                        self.updateFileTransfer("无法继续下载：\(error.localizedDescription)")
                    }
                }
            } else if let file = self.outgoingFile, file.expectedHash == nil {
                file.paused.toggle()
                self.updateFileTransfer(file.paused ? "已暂停「\(file.name)」" : "继续上传「\(file.name)」")
                if !file.paused && self.groupRTC != nil {
                    self.pumpGroupUpload()
                }
            }
            self.flushArqOnNetQueue()
        }
    }

    func cancelFileTransfer() {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.pendingDownloadQueue.removeAll()
            if let file = self.incomingFile {
                if let id = file.id { self.cancelFileOnHost(id) }
                self.incomingFile = nil
            } else if let file = self.outgoingFile, !file.cancelRequested {
                self.cancelFileOnHost(file.id)
                if file.expectedHash != nil {
                    file.cancelRequested = true
                    self.updateFileTransfer("正在请求取消上传…")
                    self.flushArqOnNetQueue()
                    let generation = self.connectionGeneration
                    self.netQueue.asyncAfter(deadline: .now() + 5) { [weak self, weak file] in
                        guard let self = self, let file = file, self.outgoingFile === file,
                              self.connectionGeneration == generation else { return }
                        self.outgoingFile = nil
                        self.updateFileTransfer("电脑未确认取消，请核对目标目录")
                        self.startNextQueuedDownloadIfNeeded()
                    }
                    return
                }
                self.outgoingFile = nil
            } else {
                return
            }
            self.updateFileTransfer("已取消文件传输")
            self.flushArqOnNetQueue()
        }
    }

    private func canStartFileTransfer() -> Bool {
        guard authenticated else {
            updateFileTransfer("连接电脑后才能传输文件")
            return false
        }
        guard incomingFile == nil, outgoingFile == nil else {
            updateFileTransfer("已有文件正在传输")
            return false
        }
        return true
    }

    private func queueDownload(_ file: IncomingFileTransfer) throws {
        let id = UUID().uuidString
        let req = FileDownloadReqMsg(transferId: id, remotePath: file.entry.path, offset: file.byteCount)
        if groupRTC != nil {
            sendGroupTypedControl("file_download_req", body: req)
        } else {
            arqFile.queueMessage(try encodeControlPayload(.fileDownloadReq, body: req))
        }
        file.id = id
    }

    private func cancelFileOnHost(_ id: String) {
        let cancel = FileCompleteMsg(transferId: id, totalSize: 0, sha256Hex: "", ok: false, error: nil)
        if groupRTC != nil {
            sendGroupTypedControl("file_complete", body: cancel)
        } else if let payload = try? encodeControlPayload(.fileComplete, body: cancel) {
            arqFile.queueMessage(payload)
        }
    }

    private func updateFileTransfer(_ message: String) {
        let canPause = incomingFile != nil || (outgoingFile != nil && outgoingFile?.expectedHash == nil)
        let paused = (incomingFile != nil && incomingFile?.id == nil) || (outgoingFile?.paused ?? false)
        let canCancel = incomingFile != nil || outgoingFile.map { !$0.cancelRequested } == true
        let progress: Double?
        if let file = incomingFile {
            progress = min(1, Double(file.byteCount) / Double(max(1, file.entry.size)))
        } else if let file = outgoingFile {
            progress = file.expectedHash == nil ? min(1, Double(file.byteCount) / Double(max(1, file.totalSize))) : 1
        } else {
            progress = nil
        }
        DispatchQueue.main.async {
            self.canPauseFileTransfer = canPause
            self.canCancelFileTransfer = canCancel
            self.fileTransferPaused = paused
            self.fileTransferStatus = message
            self.fileTransferProgress = progress
        }
    }

    private func pumpGroupUpload() {
        guard groupRTC != nil, let file = outgoingFile, !file.paused, file.expectedHash == nil else { return }
        do {
            while groupUploadInFlight < 4 {
                if let chunk = try file.nextChunk() {
                    groupUploadInFlight += 1
                    sendGroupTypedControl("file_chunk", body: chunk)
                    let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: file.byteCount), countStyle: .file)
                    updateFileTransfer("正在发送「\(file.name)」 · \(size)")
                } else {
                    let done = try file.completion()
                    sendGroupTypedControl("file_complete", body: done)
                    updateFileTransfer("正在等待电脑校验「\(file.name)」")
                    break
                }
            }
        } catch {
            cancelFileOnHost(file.id)
            outgoingFile = nil
            groupUploadInFlight = 0
            updateFileTransfer("上传失败：\(error.localizedDescription)")
            netQueue.async { [weak self] in self?.startNextQueuedDownloadIfNeeded() }
        }
    }

    private func pumpUpload() {
        guard groupRTC == nil, !arqFile.hasPendingMessages, let file = outgoingFile,
              !file.paused, file.expectedHash == nil else { return }
        do {
            if let chunk = try file.nextChunk() {
                arqFile.queueMessage(try encodeControlPayload(.fileChunk, body: chunk))
                let size = ByteCountFormatter.string(fromByteCount: Int64(clamping: file.byteCount), countStyle: .file)
                updateFileTransfer("正在发送「\(file.name)」 · \(size)")
            } else {
                let done = try file.completion()
                arqFile.queueMessage(try encodeControlPayload(.fileComplete, body: done))
                updateFileTransfer("正在等待电脑校验「\(file.name)」")
            }
        } catch {
            cancelFileOnHost(file.id)
            outgoingFile = nil
            updateFileTransfer("上传失败：\(error.localizedDescription)")
            netQueue.async { [weak self] in self?.startNextQueuedDownloadIfNeeded() }
        }
    }

    func openRemoteTerminal(termId: UInt32 = 1, cols: UInt16, rows: UInt16) {
        netQueue.async { [weak self] in
            guard let self, self.authenticated, !self.userRequestedDisconnect else { return }
            if let current = self.remoteTerminal, current.status.acceptsOutput {
                guard current.id != termId else { return }
                self.sendTerminalClose(current.id)
            }
            let req = TerminalOpenMsg(termId: termId, cols: cols, rows: rows, shell: "powershell")
            self.remoteTerminal = RemoteTerminalProgress(id: termId, supportsStatus: self.supportsTerminalStatus, startedAt: CACurrentMediaTime())
            DispatchQueue.main.async {
                self.terminalOutput = ""
                self.terminalStatus = .opening
                self.terminalNotice = nil
            }
            if self.groupRTC != nil {
                self.sendGroupTypedControl("terminal_open", body: req)
                return
            }
            if let p = try? encodeControlPayload(.terminalOpen, body: req) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
    }

    func sendTerminalInput(termId: UInt32 = 1, text: String) {
        netQueue.async { [weak self] in
            guard let self, self.authenticated, !self.userRequestedDisconnect,
                  let terminal = self.remoteTerminal, terminal.id == termId, terminal.status.acceptsInput else { return }
            guard text.utf8.count <= 64 * 1024 else {
                DispatchQueue.main.async { self.terminalNotice = "单次终端输入过长，请分段执行" }
                return
            }
            let msg = TerminalDataMsg(termId: termId, dataB64: Data(text.utf8).base64EncodedString())
            if self.groupRTC != nil {
                self.sendGroupTypedControl("terminal_data", body: msg)
                return
            }
            if let p = try? encodeControlPayload(.terminalData, body: msg) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
    }

    func closeRemoteTerminal(termId: UInt32 = 1) {
        netQueue.async { [weak self] in
            guard let self, let current = self.remoteTerminal, current.id == termId else { return }
            self.remoteTerminal = nil
            if current.status.acceptsOutput && self.authenticated && !self.userRequestedDisconnect {
                self.sendTerminalClose(termId)
            }
            DispatchQueue.main.async {
                self.terminalStatus = .idle
                self.terminalNotice = nil
            }
        }
    }

    private func expireRemoteTerminalIfNeeded(now: TimeInterval) {
        guard let status = remoteTerminal?.expire(at: now), let terminal = remoteTerminal else { return }
        sendTerminalClose(terminal.id)
        DispatchQueue.main.async {
            self.terminalStatus = status
            self.terminalNotice = nil
        }
    }

    private func sendTerminalClose(_ termId: UInt32) {
        if let groupRTC {
            groupRTC.send(["type": "terminal_close", "term_id": termId], control: true)
            return
        }
        if let p = try? encodeControlPayload(.terminalClose, body: ["term_id": termId]) {
            arqTerminal.queueMessage(p)
            flushArqOnNetQueue()
        }
    }

    func resizeRemoteTerminal(termId: UInt32 = 1, cols: UInt16, rows: UInt16) {
        netQueue.async { [weak self] in
            guard let self, self.authenticated, !self.userRequestedDisconnect,
                  let terminal = self.remoteTerminal, terminal.id == termId, terminal.status.acceptsOutput else { return }
            let msg = TerminalResizeMsg(termId: termId, cols: cols, rows: rows)
            if self.groupRTC != nil {
                self.sendGroupTypedControl("terminal_resize", body: msg)
                return
            }
            if let p = try? encodeControlPayload(.terminalResize, body: msg) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
    }

    private static func stripAnsiSequences(_ text: String) -> String {
        // Strip ConPTY CSI (`ESC[...X`) and OSC (`ESC]...BEL/ST`) control sequences for clean plain display
        var s = text.replacingOccurrences(of: "\r\n", with: "\n").replacingOccurrences(of: "\r", with: "\n")
        if let oscRegex = try? NSRegularExpression(pattern: "\\u{001B}\\][^\\u{0007}\\u{001B}]*(?:\\u{0007}|\\u{001B}\\\\)") {
            s = oscRegex.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: "")
        }
        if let csiRegex = try? NSRegularExpression(pattern: "\\u{001B}\\[[0-9;?]*[ -/]*[@-~]") {
            s = csiRegex.stringByReplacingMatches(in: s, range: NSRange(s.startIndex..., in: s), withTemplate: "")
        }
        return s.replacingOccurrences(of: "\u{001B}", with: "")
    }

    func requestDesktopThumbnail() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.thumbnailRequest, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    // MARK: - Internal Single-UDP Helpers (netQueue only)

    private func nextSeq(for channel: UdpChannel) -> UInt64 {
        let cur = txSeqByChannel[channel.rawValue] ?? 1
        txSeqByChannel[channel.rawValue] = cur + 1
        return cur
    }

    private func sendEncryptedUdp(channel: UdpChannel, plaintext: Data) {
        if let closeAttempt {
            let allowed: UdpChannel = closeAttempt.supportsConfirmation ? .sessionClose : .reliableControl
            guard channel == allowed else { return }
        }
        guard let cipher = cipher else { return }
        let seq = nextSeq(for: channel)
        if let pkt = try? cipher.sealUdpPacket(sessionId: sessionId, channel: channel, seq: seq, plaintext: plaintext) {
            if let tc = turnConn {
                tc.send(payload: pkt)
            } else if let udp = udpConn {
                udp.send(content: pkt, completion: .idempotent)
            }
            pendingDirectUpgrade?.entry.conn.send(content: pkt, completion: .idempotent)
        }
    }

    private func sendGroupTypedControl<T: Encodable>(_ typeName: String, body: T) {
        guard let groupRTC,
              let data = try? JSONEncoder().encode(body),
              var dict = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any] else { return }
        dict["type"] = typeName
        groupRTC.send(dict, control: true)
    }

    private func sendGroupClipboardImage(_ png: Data) {
        guard let groupRTC, !png.isEmpty, png.count <= GroupImageClipboardAssembler.maxTotalBytes else { return }
        let chunkSize = GroupImageClipboardAssembler.chunkSize
        let total = (png.count + chunkSize - 1) / chunkSize
        let id = UUID().uuidString
        for index in 0..<total {
            let start = index * chunkSize
            let end = min(start + chunkSize, png.count)
            let chunk = png.subdata(in: start..<end)
            groupRTC.send([
                "type": "image_clipboard",
                "id": id,
                "index": index,
                "total": total,
                "data_b64": chunk.base64EncodedString()
            ], control: true)
        }
    }

    private func applyHostStateSync(_ sync: HostStateSync) {
        receivedHostState = true
        hostAllowsInput = sync.allowInputControl
        DispatchQueue.main.async {
            self.hostState = sync
            self.activePrivacyMode = sync.privacyMode
            self.activeHostMute = sync.hostMuteEnabled
        }
        if !sync.micPassthrough || !sync.virtualMicReady {
            failMicrophone("电脑端麦克风穿透或虚拟音频设备已停用")
        }
    }

    private func handleThumbnailResponse(_ thumb: ThumbnailResponseMsg) {
        DispatchQueue.main.async { self.latestThumbnailB64 = thumb.jpegB64 }
    }

    private func handleAppListResponse(_ resp: AppListResp) {
        DispatchQueue.main.async { self.quickApps = resp.apps }
    }

    private func handleFileListResponse(_ resp: FileListRespMsg) {
        guard resp.path == requestedFileListPath else { return }
        DispatchQueue.main.async {
            self.isLoadingFileList = false
            self.remoteFileEntries = resp.entries
            if let err = resp.error { self.fileTransferStatus = err }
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
                    updateFileTransfer("已校验并保存「\(file.entry.name)」到“文件” App")
                } catch {
                    updateFileTransfer("下载失败：\(error.localizedDescription)")
                }
            } else {
                updateFileTransfer(done.error ?? "文件下载失败")
            }
            startNextQueuedDownloadIfNeeded()
        } else if let file = outgoingFile, file.id == done.transferId {
            outgoingFile = nil
            groupUploadInFlight = 0
            if done.ok, let expected = file.expectedHash, done.totalSize == file.totalSize,
               expected.caseInsensitiveCompare(done.sha256Hex) == .orderedSame {
                let rec = FileTransferRecord(name: file.name, sizeBytes: file.totalSize, direction: .sent, timestamp: Date())
                DispatchQueue.main.async { self.recentFileTransfers.insert(rec, at: 0) }
                updateFileTransfer("已校验并上传「\(file.name)」")
            } else {
                updateFileTransfer(done.error ?? "上传大小或 SHA-256 校验失败")
            }
            startNextQueuedDownloadIfNeeded()
        }
    }

    private func handleTerminalStatus(_ status: TerminalStatusMsg) {
        expireRemoteTerminalIfNeeded(now: CACurrentMediaTime())
        guard remoteTerminal?.id == status.termId else { return }
        if let phase = remoteTerminal?.apply(status) {
            DispatchQueue.main.async {
                self.terminalStatus = phase
                self.terminalNotice = nil
            }
        } else if status.state == .busy, remoteTerminal?.status.acceptsInput == true {
            DispatchQueue.main.async { self.terminalNotice = status.message }
        }
    }

    private func handleTerminalData(_ td: TerminalDataMsg) {
        expireRemoteTerminalIfNeeded(now: CACurrentMediaTime())
        guard td.termId == remoteTerminal?.id,
              remoteTerminal?.status.acceptsOutput == true,
              let raw = Data(base64Encoded: td.dataB64) else { return }
        let legacyReady = remoteTerminal?.receivedOutput()
        let str = String(decoding: raw, as: UTF8.self)
        let clean = Self.stripAnsiSequences(str)
        DispatchQueue.main.async {
            if let legacyReady { self.terminalStatus = legacyReady }
            if self.terminalOutput.count > 48_000 {
                self.terminalOutput = String(self.terminalOutput.suffix(32_000))
            }
            self.terminalOutput.append(clean)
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

    private func sendGroupQuality() {
        guard let request = targetStreamReq else { return }
        groupRTC?.send(["type": "quality", "bitrate_kbps": request.bitrateKbps,
                        "full_range": request.fullRangeSdr, "hdr10": request.hdr10,
                        "yuv444": request.yuv444, "width": request.width, "height": request.height,
                        "fps": request.fps, "codec": request.codec], control: true)
    }

    private func sendControlMessage<T: Encodable>(_ type: ControlMsgType, body: T) {
        if let groupRTC {
            switch type {
            case .startStream:
                if let request = body as? StartStreamRequest {
                    groupRTC.send(["type": "display", "index": request.displayIndex], control: true)
                    sendGroupQuality()
                }
            case .updateStreamConfig:
                sendGroupQuality()
            case .windowListReq:
                groupRTC.send(["type": "sources"], control: true)
            case .selectCaptureWindow:
                if let request = body as? SelectCaptureWindow, let hwnd = request.hwnd {
                    groupRTC.send(["type": "window", "hwnd": String(hwnd)], control: true)
                } else {
                    groupRTC.send(["type": "display", "index": activeDisplayIndex], control: true)
                }
            case .sendCtrlAltDel:
                groupRTC.send(["type": "send_ctrl_alt_del"], control: true)
            case .audioControlUpdate:
                if let audio = body as? AudioControlMsg, let mute = audio.muteHost {
                    groupRTC.send(["type": "host_mute", "mute": mute], control: true)
                }
            case .privacyModeUpdate:
                if let privacy = body as? PrivacyModeMsg {
                    groupRTC.send(["type": "privacy", "mode": privacy.mode], control: true)
                }
            case .powerAction:
                if let power = body as? PowerActionMsg {
                    groupRTC.send(["type": "power_action", "action": power.action], control: true)
                }
            case .gameModeImeSwitch:
                groupRTC.send(["type": "game_ime_english"], control: true)
            case .appListReq:
                groupRTC.send(["type": "app_list_req"], control: true)
            case .launchAppReq:
                if let req = body as? LaunchAppReq {
                    sendGroupTypedControl("launch_app_req", body: req)
                }
            case .thumbnailRequest:
                groupRTC.send(["type": "thumbnail_req"], control: true)
            case .clipboardSync:
                if let clipboard = body as? ClipboardSyncMsg {
                    groupRTC.send(["type": "set_clipboard", "text": clipboard.text], control: true)
                }
            default: break
            }
            return
        }
        guard let payload = try? encodeControlPayload(type, body: body) else { return }
        arqControl.queueMessage(payload)
    }

    private func flushArqOnNetQueue() {
        guard groupRTC == nil, closeAttempt == nil, cipher != nil, (udpConn != nil || turnConn != nil) else { return }
        pumpUpload()
        let now = CFAbsoluteTimeGetCurrent()
        flushControlArq(now: now)
        for pkt in arqTerminal.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
        for pkt in arqFile.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
    }

    private func flushControlArq(now: CFAbsoluteTime) {
        for pkt in arqControl.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
    }

    private func sendUdpPing() {
        var ts = Data(capacity: 8)
        ts.appendLE(Self.nowUs())
        sendEncryptedUdp(channel: .udpPing, plaintext: ts)
    }

    private static func nowUs() -> UInt64 {
        DispatchTime.now().uptimeNanoseconds / 1000
    }

    private static func inflateRawDeflate(_ compressed: Data, expectedSize: Int) -> Data? {
        guard !compressed.isEmpty, expectedSize > 0, expectedSize <= 512 * 512 * 4 else { return nil }
        let dstCap = max(expectedSize, 4096)
        var dst = Data(count: dstCap)
        let decodedSize: Int = compressed.withUnsafeBytes { srcRaw in
            guard let srcPtr = srcRaw.bindMemory(to: UInt8.self).baseAddress else { return 0 }
            return dst.withUnsafeMutableBytes { dstRaw in
                guard let dstPtr = dstRaw.bindMemory(to: UInt8.self).baseAddress else { return 0 }
                return compression_decode_buffer(
                    dstPtr,
                    dstCap,
                    srcPtr,
                    compressed.count,
                    nil,
                    COMPRESSION_ZLIB
                )
            }
        }
        guard decodedSize >= expectedSize else { return nil }
        dst.count = decodedSize
        return dst
    }
}
