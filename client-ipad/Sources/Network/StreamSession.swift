import Combine
import Compression
import CryptoKit
import Foundation
import Network
import UIKit

enum StreamConnectionState: Equatable {
    case idle
    case connecting(String)
    case streaming
    case reconnecting(Int, String)
    case failed(String)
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
    let codec: VideoCodecId
    let isKeyframe: Bool
    let isFullRange: Bool
    let isHdr10: Bool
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
        self.codec = shard.codec
        self.isKeyframe = shard.isKeyframe
        self.isFullRange = shard.isFullRange
        self.isHdr10 = shard.isHdr10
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
    @Published var stats = StreamStatsSnapshot()
    @Published var displays: [DisplayInfo] = []
    @Published var activeDisplayIndex: UInt32 = 0
    @Published var issuedAuthToken: String?
    @Published var verifiedIdentityPubB64: String?
    @Published var latestThumbnailB64: String?
    @Published var latestHostNotice: String?
    @Published var remoteFileEntries: [FileEntryInfo] = []
    @Published var fileTransferStatus: String?
    @Published var terminalOutput: String = ""

    let videoDecoder = HardwareVideoDecoder()
    let audioPlayer = LowLatencyAudioPlayer()

    /// Callbacks wired by `StreamSurfaceView` & `HardwareInputManager`
    var onCursorShape: ((UInt32, Int, Int, Int, Int, Data) -> Void)?
    var onCursorPos: ((UInt32, UInt16, UInt16) -> Void)?
    var onGamepadHaptics: ((UInt8, UInt8) -> Void)?

    private var activeDownloadBuffers: [String: (name: String, data: Data)] = [:]

    private var udpConn: NWConnection?
    private var cipher: SessionCipher?
    private var sessionId: UInt32 = 0
    private var pendingKeyExchange: LumaKeyExchange?
    private var handshakeCompleted = false
    private var authenticated = false

    private let netQueue = DispatchQueue(label: "com.lumadesk.net", qos: .userInteractive)
    private var txSeqByChannel: [UInt8: UInt64] = [:]
    private var rxReplayByChannel: [UInt8: ReplayWindow] = [:]

    private var arqControl = ArqStreamEngine(streamId: ArqStreamId.control)
    private var arqFile = ArqStreamEngine(streamId: ArqStreamId.file)
    private var arqTerminal = ArqStreamEngine(streamId: ArqStreamId.terminal)

    // Saved connection parameters for seamless exponential-backoff auto-reconnect
    private var hostIp: String = ""
    private var mediaPort: UInt16 = LumaConstants.defaultMediaPort
    private var clientId: String = ""
    private var clientName: String = ""
    private var platformName: String = "ipad"
    private var pin: String?
    private var authToken: String?
    private var pinnedIdentityPubB64: String?
    private var targetStreamReq: StartStreamRequest?
    private var userRequestedDisconnect = false
    private var reconnectAttempt = 0
    private var handshakeRetryCount = 0
    private var cachedHelloPacket: Data?
    private var lastHelloSentTime: CFAbsoluteTime = 0
    private var lastRxPacketTime: CFAbsoluteTime = 0

    // Frame reassembly & stats (accessed only on netQueue)
    private var buckets: [UInt32: FrameBucket] = [:]
    private var lastDeliveredFrameId: UInt32 = 0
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
    private var lastSentClip: String = ""

    init() {
        videoDecoder.onDecodeError = { [weak self] in
            self?.requestKeyframe()
        }
    }

    func connect(
        hostIp: String,
        port: UInt16,
        clientId: String,
        clientName: String,
        platform: String,
        pin: String?,
        authToken: String?,
        pinnedIdentityPubB64: String?,
        streamConfig: StartStreamRequest
    ) {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.userRequestedDisconnect = false
            self.reconnectAttempt = 0
            self.hostIp = hostIp
            self.mediaPort = port
            self.clientId = clientId
            self.clientName = clientName
            self.platformName = platform
            self.pin = pin
            self.authToken = authToken
            self.pinnedIdentityPubB64 = pinnedIdentityPubB64
            self.targetStreamReq = streamConfig
            self.startFreshUdpHandshake(isReconnect: false)
        }
    }

    func disconnect() {
        netQueue.async { [weak self] in
            guard let self = self else { return }
            self.userRequestedDisconnect = true
            self.sendControlMessage(.disconnect, body: [String: String]())
            self.flushArqOnNetQueue()
            self.teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .idle
            }
        }
    }

    private func teardownTransportOnNetQueue() {
        arqTimer?.cancel()
        arqTimer = nil
        telemetryTimer?.cancel()
        telemetryTimer = nil
        audioPlayer.stop()
        videoDecoder.invalidate()

        udpConn?.cancel()
        udpConn = nil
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
        buckets.removeAll()
        lastDeliveredFrameId = 0
    }

    private func startFreshUdpHandshake(isReconnect: Bool) {
        teardownTransportOnNetQueue()

        let targetHost = hostIp
        let targetPort = mediaPort
        DispatchQueue.main.async {
            if isReconnect {
                self.state = .reconnecting(self.reconnectAttempt, "网络波动，正在无感重连（第 \(self.reconnectAttempt) 次）...")
            } else {
                self.state = .connecting("正在连接 \(targetHost):\(targetPort) (Single-UDP)...")
            }
        }

        let endpoint = NWEndpoint.hostPort(
            host: NWEndpoint.Host(targetHost),
            port: NWEndpoint.Port(rawValue: targetPort) ?? 47990
        )
        let udp = NWConnection(to: endpoint, using: .udp)
        self.udpConn = udp
        self.lastRxPacketTime = CFAbsoluteTimeGetCurrent()

        udp.stateUpdateHandler = { [weak self] newState in
            guard let self = self else { return }
            switch newState {
            case .ready:
                self.sendClientHelloOnNetQueue()
                self.startArqAndWatchdogTimer()
            case .failed(let err):
                if !self.userRequestedDisconnect {
                    self.scheduleReconnectOrFail(reason: "连接失败：\(err.localizedDescription)")
                }
            default:
                break
            }
        }
        udp.start(queue: netQueue)
        receiveUdpLoop(udp)
    }

    private func sendClientHelloOnNetQueue() {
        guard let udp = udpConn else { return }
        // Brand-new ephemeral X25519 keypair on EVERY connection & reconnect -> zero nonce reuse!
        let kp = LumaKeyExchange()
        self.pendingKeyExchange = kp
        self.handshakeRetryCount = 0

        let hello = ClientHello(
            protocolVersion: LumaConstants.protocolVersion,
            minSupportedVersion: LumaConstants.minSupportedVersion,
            clientId: clientId,
            clientName: clientName,
            platform: platformName,
            ephemeralPubkeyB64: kp.publicKeyBase64,
            nonceId: UInt32.random(in: 1...UInt32.max)
        )
        guard let payload = try? encodeControlPayload(.clientHello, body: hello) else { return }
        let pkt = buildPlainUdpPacket(sessionId: 0, channel: .handshakePlain, seq: 1, payload: payload)
        self.cachedHelloPacket = pkt
        self.lastHelloSentTime = CFAbsoluteTimeGetCurrent()
        udp.send(content: pkt, completion: .idempotent)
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
        guard let udp = udpConn else { return }
        let now = CFAbsoluteTimeGetCurrent()

        if !handshakeCompleted {
            if let pkt = cachedHelloPacket, now - lastHelloSentTime >= 0.35 {
                handshakeRetryCount += 1
                if handshakeRetryCount > 8 {
                    scheduleReconnectOrFail(reason: "握手超时，请确认电脑端已启动且 UDP \(mediaPort) 未被防火墙拦截")
                    return
                }
                lastHelloSentTime = now
                udp.send(content: pkt, completion: .idempotent)
            }
            return
        }

        flushArqOnNetQueue()

        // 5-second silent reconnect watchdog if active stream goes dark
        if authenticated && (now - lastRxPacketTime) > 5.0 {
            scheduleReconnectOrFail(reason: "与电脑端网络中断")
        }
    }

    private func scheduleReconnectOrFail(reason: String) {
        if userRequestedDisconnect { return }
        // Only auto-reconnect if we already had a verified token/session or transient network drop
        if reconnectAttempt >= 5 {
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed(reason)
            }
            return
        }
        reconnectAttempt += 1
        let delay = min(4.0, 0.5 * pow(2.0, Double(reconnectAttempt - 1)))
        teardownTransportOnNetQueue()
        DispatchQueue.main.async {
            self.state = .reconnecting(self.reconnectAttempt, "\(reason)，\(String(format: "%.1f", delay))s 后重连...")
        }
        netQueue.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self = self, !self.userRequestedDisconnect else { return }
            self.startFreshUdpHandshake(isReconnect: true)
        }
    }

    private func receiveUdpLoop(_ udp: NWConnection) {
        udp.receiveMessage { [weak self] content, _, _, error in
            guard let self = self else { return }
            if let data = content, !data.isEmpty {
                self.handleUdpDatagram(data)
            }
            if error == nil && self.udpConn === udp {
                self.receiveUdpLoop(udp)
            }
        }
    }

    private func handleUdpDatagram(_ datagram: Data) {
        guard let hdr = UdpEnvelopeHeader.parse(datagram) else { return }
        lastRxPacketTime = CFAbsoluteTimeGetCurrent()

        if hdr.channel == .handshakePlain {
            if !handshakeCompleted {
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
            }
            flushArqOnNetQueue()

        case .video:
            if let shard = VideoShard.decode(pt) {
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
            if pt.count >= 8 {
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

        // 2. Ed25519 TOFU Pinning Check
        if let pinned = pinnedIdentityPubB64, !pinned.isEmpty, pinned != serverHello.identityPubkeyB64 {
            let newFp = HostIdentityVerifier.fingerprintHex(hostPubData)
            userRequestedDisconnect = true
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed("安全警报：电脑端身份公钥已发生变更（新指纹 \(newFp)），已阻断连接！若已重装系统，请先移除该设备再重新扫码绑定。")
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

            let verifiedPub = serverHello.identityPubkeyB64
            self.pinnedIdentityPubB64 = verifiedPub
            DispatchQueue.main.async {
                self.verifiedIdentityPubB64 = verifiedPub
            }

            // Send encrypted AuthRequest via Single-UDP ARQ ReliableControl
            let authReq = AuthRequest(pin: pin, authToken: authToken, clientEd25519PubB64: nil)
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
            guard let resp = try? JSONDecoder().decode(AuthResponse.self, from: body) else { return }
            if !resp.ok {
                userRequestedDisconnect = true
                teardownTransportOnNetQueue()
                let msg = resp.error ?? "配对码错误或设备未授权"
                DispatchQueue.main.async { self.state = .failed(msg) }
                return
            }
            self.authenticated = true
            self.reconnectAttempt = 0
            if let tok = resp.authToken {
                self.authToken = tok
            }
            DispatchQueue.main.async {
                self.displays = resp.displays
                self.issuedAuthToken = resp.authToken
            }
            if let req = targetStreamReq {
                sendControlMessage(.startStream, body: req)
                flushArqOnNetQueue()
            }
            startTelemetryTimer()

        case .streamStarted:
            if let resp = try? JSONDecoder().decode(StreamStartedResponse.self, from: body) {
                if resp.audioCodec != "none" {
                    audioPlayer.start()
                }
                DispatchQueue.main.async {
                    self.stats.resolutionText = "\(resp.width)x\(resp.height)"
                    self.stats.codecText = resp.codec.uppercased()
                    self.state = .streaming
                }
                sendUdpPing()
                requestDesktopThumbnail()
            }

        case .thumbnailResponse:
            if let thumb = try? JSONDecoder().decode(ThumbnailResponseMsg.self, from: body) {
                DispatchQueue.main.async {
                    self.latestThumbnailB64 = thumb.jpegB64
                }
            }

        case .clipboardSync:
            if let clip = try? JSONDecoder().decode(ClipboardSyncMsg.self, from: body) {
                lastSentClip = clip.text
                DispatchQueue.main.async {
                    UIPasteboard.general.string = clip.text
                }
            }

        case .cursorShape:
            if let cs = try? JSONDecoder().decode(CursorShapeMsg.self, from: body),
               let compressed = Data(base64Encoded: cs.rgbaDeflateB64),
               let rgba = Self.inflateRawDeflate(compressed, expectedSize: Int(cs.width) * Int(cs.height) * 4) {
                onCursorShape?(cs.shapeId, Int(cs.width), Int(cs.height), Int(cs.hotspotX), Int(cs.hotspotY), rgba)
            }

        case .fileListResp:
            if let resp = try? JSONDecoder().decode(FileListRespMsg.self, from: body) {
                DispatchQueue.main.async {
                    self.remoteFileEntries = resp.entries
                    if let err = resp.error { self.fileTransferStatus = err }
                }
            }

        case .fileChunk:
            if let ch = try? JSONDecoder().decode(FileChunkMsg.self, from: body),
               let bytes = Data(base64Encoded: ch.dataB64),
               var entry = activeDownloadBuffers[ch.transferId] {
                entry.data.append(bytes)
                activeDownloadBuffers[ch.transferId] = entry
                let gotStr = ByteCountFormatter.string(fromByteCount: Int64(entry.data.count), countStyle: .file)
                DispatchQueue.main.async {
                    self.fileTransferStatus = "正在接收「\(entry.name)」已下载 \(gotStr)..."
                }
            }

        case .fileComplete:
            if let done = try? JSONDecoder().decode(FileCompleteMsg.self, from: body) {
                if let entry = activeDownloadBuffers.removeValue(forKey: done.transferId) {
                    if done.ok {
                        let actualSha = Data(SHA256.hash(data: entry.data)).hexString
                        if done.sha256Hex.isEmpty || actualSha.caseInsensitiveCompare(done.sha256Hex) == .orderedSame {
                            let docs = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask).first
                            if let dst = docs?.appendingPathComponent(entry.name) {
                                try? entry.data.write(to: dst, options: .atomic)
                                DispatchQueue.main.async {
                                    self.fileTransferStatus = "已保存「\(entry.name)」到“文件” App（SHA-256 校验通过）"
                                }
                            }
                        } else {
                            DispatchQueue.main.async {
                                self.fileTransferStatus = "「\(entry.name)」SHA-256 校验不一致，请重试"
                            }
                        }
                    } else {
                        DispatchQueue.main.async {
                            self.fileTransferStatus = done.error ?? "文件下载失败"
                        }
                    }
                } else {
                    DispatchQueue.main.async {
                        self.fileTransferStatus = done.ok
                            ? "文件上传成功（SHA-256 校验通过）"
                            : (done.error ?? "文件上传失败")
                    }
                }
            }

        case .terminalData:
            if let td = try? JSONDecoder().decode(TerminalDataMsg.self, from: body),
               let raw = Data(base64Encoded: td.dataB64),
               let str = String(data: raw, encoding: .utf8) ?? String(data: raw, encoding: .ascii) {
                DispatchQueue.main.async {
                    if self.terminalOutput.count > 48_000 {
                        self.terminalOutput = String(self.terminalOutput.suffix(32_000))
                    }
                    self.terminalOutput.append(str)
                }
            }

        case .hostNotice:
            if let notice = try? JSONDecoder().decode(HostNoticeMsg.self, from: body) {
                DispatchQueue.main.async {
                    self.latestHostNotice = notice.message
                }
            }

        case .disconnect:
            userRequestedDisconnect = true
            teardownTransportOnNetQueue()
            DispatchQueue.main.async {
                self.state = .failed("电脑端已主动断开远程连接")
            }

        default:
            break
        }
    }

    private func processVideoShard(_ shard: VideoShard) {
        if lastDeliveredFrameId > 0 && shard.frameId <= lastDeliveredFrameId && (lastDeliveredFrameId - shard.frameId) < 1000 {
            return
        }

        let bucket: FrameBucket
        if let existing = buckets[shard.frameId] {
            bucket = existing
        } else {
            bucket = FrameBucket(shard: shard)
            buckets[shard.frameId] = bucket
            packetsExpected += Int(shard.dataShards)
        }

        if bucket.add(shard) {
            packetsReceived += 1
            bytesInWindow += shard.data.count
        }

        if bucket.isRecoverable {
            buckets.removeValue(forKey: shard.frameId)
            // Update one-way inter-frame delay gradient for Windows GCC congestion controller
            let recvUs = Self.nowUs()
            if prevFrameSendUs > 0 && shard.timestampUs > prevFrameSendUs && recvUs > prevFrameRecvUs {
                let dSend = Double(shard.timestampUs - prevFrameSendUs) / 1000.0
                let dRecv = Double(recvUs - prevFrameRecvUs) / 1000.0
                let grad = max(-20.0, min(50.0, dRecv - dSend))
                smoothDelayGradMs = smoothDelayGradMs * 0.85 + grad * 0.15
            }
            prevFrameSendUs = shard.timestampUs
            prevFrameRecvUs = recvUs

            if let frameData = bucket.assemble() {
                lastDeliveredFrameId = max(lastDeliveredFrameId, shard.frameId)
                framesInWindow += 1
                videoDecoder.decodeAnnexB(
                    frameData,
                    codec: shard.codec,
                    isFullRange: bucket.isFullRange,
                    isHdr10: bucket.isHdr10
                )
            } else {
                requestKeyframe()
            }
            let now = CFAbsoluteTimeGetCurrent()
            let staleIds = buckets.filter { $0.key < shard.frameId || now - $0.value.createdAt > 0.12 }.map { $0.key }
            for id in staleIds {
                buckets.removeValue(forKey: id)
            }
            if !staleIds.isEmpty {
                requestKeyframe()
            }
        } else {
            // Selective LAN NACK: if a newer shard arrived and earlier shards are missing after 6ms
            let now = CFAbsoluteTimeGetCurrent()
            if !bucket.nackSent && (now - bucket.createdAt) >= 0.006 {
                let mask = bucket.missingDataMask(base: 0)
                if mask != 0 {
                    bucket.nackSent = true
                    let nack = NackBitmapPacket(frameId: shard.frameId, baseShard: 0, missingMask: mask)
                    sendEncryptedUdp(channel: .nackBitmap, plaintext: nack.encode())
                }
            }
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
        timer.schedule(deadline: .now() + 0.5, repeating: 1.0)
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
            delayGradientMs: Float(max(0.0, smoothDelayGradMs)),
            decodeMs: Float(avgDec),
            renderFps: Float(fps)
        )
        sendControlMessage(.statsReport, body: report)
        flushArqOnNetQueue()
    }

    // MARK: - Outbound API

    func sendInput(_ events: [InputEvent]) {
        guard !events.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendEncryptedUdp(channel: .input, plaintext: encodeInputBatch(events))
        }
    }

    func requestKeyframe() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let now = CFAbsoluteTimeGetCurrent()
            guard now - self.lastKeyframeReqTime > 0.25 else { return }
            self.lastKeyframeReqTime = now
            self.sendEncryptedUdp(channel: .keyframeReq, plaintext: Data([1]))
        }
    }

    func updateQuality(bitrateKbps: UInt32? = nil, fps: UInt32? = nil, hdr10: Bool? = nil, yuv444: Bool? = nil) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let upd = UpdateStreamConfig(
                displayIndex: nil,
                bitrateKbps: bitrateKbps,
                fps: fps,
                width: nil,
                height: nil,
                codec: nil,
                hdr10: hdr10,
                yuv444: yuv444
            )
            self.sendControlMessage(.updateStreamConfig, body: upd)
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

    func sendClipboardFromiPad() {
        guard let text = UIPasteboard.general.string, !text.isEmpty else { return }
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.lastSentClip = text
            self.sendControlMessage(.clipboardSync, body: ClipboardSyncMsg(text: text))
            self.flushArqOnNetQueue()
        }
    }

    func lockRemotePC() {
        sendPowerAction("lock")
    }

    func sendPowerAction(_ action: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.powerAction, body: PowerActionMsg(action: action))
            self.flushArqOnNetQueue()
        }
    }

    func setPrivacyMode(_ mode: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.privacyModeUpdate, body: PrivacyModeMsg(mode: mode))
            self.flushArqOnNetQueue()
        }
    }

    func setHostMute(_ mute: Bool) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.audioControlUpdate, body: AudioControlMsg(streamAudio: nil, muteHost: mute))
            self.flushArqOnNetQueue()
        }
    }

    func sendCtrlAltDel() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.sendCtrlAltDel, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    func notifyGameModeImeEnglish() {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.sendControlMessage(.gameModeImeSwitch, body: [String: String]())
            self.flushArqOnNetQueue()
        }
    }

    // MARK: - V1.1 Single-UDP ARQ File Transfer & ConPTY Terminal APIs

    func requestFileList(path: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated,
                  let payload = try? encodeControlPayload(.fileListReq, body: FileListReqMsg(path: path)) else { return }
            self.arqFile.queueMessage(payload)
            self.flushArqOnNetQueue()
        }
    }

    func downloadRemoteFile(entry: FileEntryInfo) {
        let tid = UUID().uuidString
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            self.activeDownloadBuffers[tid] = (name: entry.name, data: Data())
            let req = FileDownloadReqMsg(transferId: tid, remotePath: entry.path, offset: 0)
            if let payload = try? encodeControlPayload(.fileDownloadReq, body: req) {
                self.arqFile.queueMessage(payload)
                self.flushArqOnNetQueue()
            }
        }
    }

    func uploadLocalFile(fileName: String, data: Data, targetDir: String?) {
        let tid = UUID().uuidString
        let sha = Data(SHA256.hash(data: data)).hexString
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let initMsg = FileUploadInitMsg(
                transferId: tid,
                fileName: fileName,
                targetDir: targetDir,
                totalSize: UInt64(data.count),
                offset: 0
            )
            if let p = try? encodeControlPayload(.fileUploadInit, body: initMsg) {
                self.arqFile.queueMessage(p)
            }
            let chunkSize = 48 * 1024
            var offset = 0
            while offset < data.count {
                let end = min(offset + chunkSize, data.count)
                let slice = data.subdata(in: offset..<end)
                let ch = FileChunkMsg(transferId: tid, offset: UInt64(offset), dataB64: slice.base64EncodedString())
                if let p = try? encodeControlPayload(.fileChunk, body: ch) {
                    self.arqFile.queueMessage(p)
                }
                offset = end
            }
            let done = FileCompleteMsg(transferId: tid, totalSize: UInt64(data.count), sha256Hex: sha, ok: true, error: nil)
            if let p = try? encodeControlPayload(.fileComplete, body: done) {
                self.arqFile.queueMessage(p)
            }
            self.flushArqOnNetQueue()
        }
    }

    func openRemoteTerminal(termId: UInt32 = 1) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let req = TerminalOpenMsg(termId: termId, cols: 100, rows: 32, shell: "powershell")
            if let p = try? encodeControlPayload(.terminalOpen, body: req) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
    }

    func sendTerminalInput(termId: UInt32 = 1, text: String) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            let msg = TerminalDataMsg(termId: termId, dataB64: Data(text.utf8).base64EncodedString())
            if let p = try? encodeControlPayload(.terminalData, body: msg) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
    }

    func closeRemoteTerminal(termId: UInt32 = 1) {
        netQueue.async { [weak self] in
            guard let self = self, self.authenticated else { return }
            if let p = try? encodeControlPayload(.terminalClose, body: ["term_id": termId]) {
                self.arqTerminal.queueMessage(p)
                self.flushArqOnNetQueue()
            }
        }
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
        guard let cipher = cipher, let udp = udpConn else { return }
        let seq = nextSeq(for: channel)
        if let pkt = try? cipher.sealUdpPacket(sessionId: sessionId, channel: channel, seq: seq, plaintext: plaintext) {
            udp.send(content: pkt, completion: .idempotent)
        }
    }

    private func sendControlMessage<T: Encodable>(_ type: ControlMsgType, body: T) {
        guard let payload = try? encodeControlPayload(type, body: body) else { return }
        arqControl.queueMessage(payload)
    }

    private func flushArqOnNetQueue() {
        guard cipher != nil, udpConn != nil else { return }
        let now = CFAbsoluteTimeGetCurrent()
        for pkt in arqControl.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
        for pkt in arqFile.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
        for pkt in arqTerminal.pollTransmit(now: now) {
            sendEncryptedUdp(channel: .reliableControl, plaintext: pkt.encode())
        }
    }

    private func sendUdpPing() {
        var ts = Data(capacity: 8)
        ts.appendLE(Self.nowUs())
        sendEncryptedUdp(channel: .udpPing, plaintext: ts)
    }

    private static func nowUs() -> UInt64 {
        UInt64(Date().timeIntervalSince1970 * 1_000_000)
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
