import Foundation

enum LumaConstants {
    static let protocolVersion: UInt32 = 2
    static let minSupportedVersion: UInt32 = 2
    static let defaultMediaPort: UInt16 = 47990
    static let discoveryPort: UInt16 = 47988
    static let maxUdpDatagram: Int = 1200
    static let maxVideoShardPayload: Int = 1100
    static let maxArqChunkPayload: Int = 1120
    static let udpMagic: [UInt8] = [0x4C, 0x44] // "LD"
    static let discoveryMagic: [UInt8] = Array("LMDS".utf8)
    static let directionC2S: UInt8 = 0x01
    static let directionS2C: UInt8 = 0x02
}

enum ControlMsgType: UInt8 {
    case clientHello = 0x01
    case serverHello = 0x02
    case authRequest = 0x03
    case authResponse = 0x04
    case startStream = 0x05
    case streamStarted = 0x06
    case updateStreamConfig = 0x07
    case requestKeyframe = 0x08
    case clipboardSync = 0x09
    case statsReport = 0x0A
    case ping = 0x0B
    case pong = 0x0C
    case lockScreen = 0x0D
    case disconnect = 0x0E
    case reliableInput = 0x0F
    case displayList = 0x10
    case thumbnailRequest = 0x11
    case thumbnailResponse = 0x12
    case powerAction = 0x13
    case privacyModeUpdate = 0x14
    case audioControlUpdate = 0x15
    case cursorShape = 0x16
    case sendCtrlAltDel = 0x17
    case hostNotice = 0x18
    case gameModeImeSwitch = 0x19
    case fileListReq = 0x20
    case fileListResp = 0x21
    case fileDownloadReq = 0x22
    case fileUploadInit = 0x23
    case fileChunk = 0x24
    case fileComplete = 0x25
    case terminalOpen = 0x30
    case terminalData = 0x31
    case terminalResize = 0x32
    case terminalClose = 0x33
    case imageClipboardSync = 0x34
    case appListReq = 0x35
    case appListResp = 0x36
    case launchAppReq = 0x37
    case hostStateSync = 0x38
    case micUplinkStatus = 0x39
    case micUplinkStop = 0x3A
    case terminalStatus = 0x3B
    case windowListReq = 0x3C
    case windowListResp = 0x3D
    case selectCaptureWindow = 0x3E
}

struct CaptureWindowInfo: Codable, Identifiable {
    let hwnd: UInt64
    let title: String
    let processName: String
    let width: UInt32
    let height: UInt32

    var id: UInt64 { hwnd }

    enum CodingKeys: String, CodingKey {
        case hwnd, title, width, height
        case processName = "process_name"
    }
}

struct WindowListResp: Codable {
    let windows: [CaptureWindowInfo]
}

struct SelectCaptureWindow: Codable {
    let hwnd: UInt64?
}

struct QuickAppInfo: Codable, Identifiable, Equatable, Hashable {
    let id: String
    let name: String
    let path: String
    let iconPngB64: String?

    enum CodingKeys: String, CodingKey {
        case id, name, path
        case iconPngB64 = "icon_png_b64"
    }
}

struct AppListResp: Codable {
    let apps: [QuickAppInfo]
}

struct LaunchAppReq: Codable {
    let id: String
    let path: String
}

enum UdpChannel: UInt8, CaseIterable {
    case handshakePlain = 0x00
    case reliableControl = 0x01
    case video = 0x10
    case audio = 0x11
    case input = 0x12
    case cursorPos = 0x13
    case nackBitmap = 0x14
    case keyframeReq = 0x15
    case udpPing = 0x16
    case udpPong = 0x17
    case punchProbe = 0x18
    case gamepadHaptics = 0x19
    case sessionClose = 0x1A
    case microphone = 0x1B
}

enum VideoCodecId: UInt8 {
    case h264 = 1
    case hevc = 2
}

enum AudioCodecId: UInt8 {
    case pcmS16Le = 1
    case opus = 2
    case imaAdpcm = 3
}

enum VideoFlags {
    static let keyframe: UInt8 = 0x01
    static let parity: UInt8 = 0x02
    static let hdr10: UInt8 = 0x04
    static let yuv444: UInt8 = 0x08
    static let fullRange: UInt8 = 0x10
}

struct DisplayInfo: Codable, Identifiable, Equatable {
    let index: UInt32
    let name: String
    let width: UInt32
    let height: UInt32
    let refreshHz: UInt32
    let primary: Bool
    var id: UInt32 { index }

    var isVirtualDisplay: Bool {
        let lower = name.lowercased()
        return lower.contains("virtual") || lower.contains("vdd") || name.contains("虚拟") || lower.contains("idd")
    }

    enum CodingKeys: String, CodingKey {
        case index, name, width, height, primary
        case refreshHz = "refresh_hz"
    }
}

struct HostCapabilities: Codable {
    let codecs: [String]
    let audioCodecs: [String]
    let maxFps: UInt32
    let gpuName: String
    let supportsNvencZeroCopy: Bool?
    let supportsHdr10: Bool?
    let supportsYuv444: Bool?
    let supportsHardwareCursor: Bool?
    let supportsWindowCapture: Bool?
    let virtualMicReady: Bool?
    let virtualMicName: String?

    enum CodingKeys: String, CodingKey {
        case codecs
        case audioCodecs = "audio_codecs"
        case maxFps = "max_fps"
        case gpuName = "gpu_name"
        case supportsNvencZeroCopy = "supports_nvenc_zero_copy"
        case supportsHdr10 = "supports_hdr10"
        case supportsYuv444 = "supports_yuv444"
        case supportsHardwareCursor = "supports_hardware_cursor"
        case supportsWindowCapture = "supports_window_capture"
        case virtualMicReady = "virtual_mic_ready"
        case virtualMicName = "virtual_mic_name"
    }
}

struct ClientHello: Codable {
    let protocolVersion: UInt32
    let minSupportedVersion: UInt32
    let clientId: String
    let clientName: String
    let platform: String
    let ephemeralPubkeyB64: String
    let nonceId: UInt32
    let supportsHostStateSync: Bool

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol_version"
        case minSupportedVersion = "min_supported_version"
        case clientId = "client_id"
        case clientName = "client_name"
        case platform
        case ephemeralPubkeyB64 = "ephemeral_pubkey_b64"
        case nonceId = "nonce_id"
        case supportsHostStateSync = "supports_host_state_sync"
    }
}

struct ServerHello: Codable {
    let protocolVersion: UInt32
    let minSupportedVersion: UInt32
    let compatible: Bool
    let incompatibleReason: String?
    let hostId: String
    let deviceCode: String
    let hostName: String
    let sessionId: UInt32
    let ephemeralPubkeyB64: String
    let saltB64: String
    let identityPubkeyB64: String
    let handshakeSigB64: String
    let pairingRequired: Bool
    let capabilities: HostCapabilities

    enum CodingKeys: String, CodingKey {
        case protocolVersion = "protocol_version"
        case minSupportedVersion = "min_supported_version"
        case compatible
        case incompatibleReason = "incompatible_reason"
        case hostId = "host_id"
        case deviceCode = "device_code"
        case hostName = "host_name"
        case sessionId = "session_id"
        case ephemeralPubkeyB64 = "ephemeral_pubkey_b64"
        case saltB64 = "salt_b64"
        case identityPubkeyB64 = "identity_pubkey_b64"
        case handshakeSigB64 = "handshake_sig_b64"
        case pairingRequired = "pairing_required"
        case capabilities
    }
}

struct AuthRequest: Codable {
    let pin: String?
    let authToken: String?
    let clientEd25519PubB64: String?
    let relayUsesStream: Bool?

    enum CodingKeys: String, CodingKey {
        case pin
        case authToken = "auth_token"
        case clientEd25519PubB64 = "client_ed25519_pub_b64"
        case relayUsesStream = "relay_uses_stream"
    }
}

struct AuthResponse: Codable {
    let ok: Bool
    let authToken: String?
    let sessionId: UInt32
    let displays: [DisplayInfo]
    let errorCode: String?
    let retryAfterS: UInt64?
    let error: String?
    let sessionCloseConfirmation: Bool?
    let micUplinkStatus: Bool?
    let terminalStatus: Bool?

    enum CodingKeys: String, CodingKey {
        case ok, displays, error
        case authToken = "auth_token"
        case sessionId = "session_id"
        case errorCode = "error_code"
        case retryAfterS = "retry_after_s"
        case sessionCloseConfirmation = "session_close_confirmation"
        case micUplinkStatus = "mic_uplink_status"
        case terminalStatus = "terminal_status"
    }
}

struct StartStreamRequest: Codable {
    let displayIndex: UInt32
    let codec: String
    let width: UInt32
    let height: UInt32
    let fps: UInt32
    let bitrateKbps: UInt32
    let audioCodec: String
    let fecEnabled: Bool
    let fullRangeSdr: Bool
    let hdr10: Bool
    let yuv444: Bool
    let hardwareCursor: Bool

    func selectingDisplay(_ index: UInt32) -> Self {
        Self(displayIndex: index, codec: codec, width: width, height: height,
             fps: fps, bitrateKbps: bitrateKbps, audioCodec: audioCodec, fecEnabled: fecEnabled,
             fullRangeSdr: fullRangeSdr, hdr10: hdr10, yuv444: yuv444, hardwareCursor: hardwareCursor)
    }

    enum CodingKeys: String, CodingKey {
        case codec, width, height, fps, hdr10, yuv444
        case displayIndex = "display_index"
        case bitrateKbps = "bitrate_kbps"
        case audioCodec = "audio_codec"
        case fecEnabled = "fec_enabled"
        case fullRangeSdr = "full_range_sdr"
        case hardwareCursor = "hardware_cursor"
    }
}

struct StreamStartedResponse: Codable {
    let width: UInt32
    let height: UInt32
    let fps: UInt32
    let codec: String
    let audioCodec: String
    let sampleRate: UInt32
    let channels: UInt8
    let encoderName: String?
    let fullRange: Bool?
    let desktopHdrEnabled: Bool?
    let captureHwnd: UInt64?
    let hdr10: Bool?
    let yuv444: Bool?
    let nativeWidth: UInt32?
    let nativeHeight: UInt32?
    let firstVideoFrameId: UInt32?

    enum CodingKeys: String, CodingKey {
        case width, height, fps, codec, channels, hdr10, yuv444
        case audioCodec = "audio_codec"
        case sampleRate = "sample_rate"
        case encoderName = "encoder_name"
        case fullRange = "full_range"
        case desktopHdrEnabled = "desktop_hdr_enabled"
        case captureHwnd = "capture_hwnd"
        case nativeWidth = "native_width"
        case nativeHeight = "native_height"
        case firstVideoFrameId = "first_video_frame_id"
    }
}

struct UpdateStreamConfig: Codable {
    let displayIndex: UInt32?
    let bitrateKbps: UInt32?
    let fps: UInt32?
    let width: UInt32?
    let height: UInt32?
    let codec: String?
    let hdr10: Bool?
    let yuv444: Bool?

    enum CodingKeys: String, CodingKey {
        case fps, width, height, codec, hdr10, yuv444
        case displayIndex = "display_index"
        case bitrateKbps = "bitrate_kbps"
    }
}

struct ClipboardSyncMsg: Codable { let text: String }
struct ImageClipboardSyncMsg: Codable {
    let pngB64: String
    enum CodingKeys: String, CodingKey { case pngB64 = "png_b64" }
}

struct StatsReportMsg: Codable {
    let rttMs: Float
    let lossPct: Float
    let jitterMs: Float
    let delayGradientMs: Float
    let decodeMs: Float
    let renderFps: Float

    enum CodingKeys: String, CodingKey {
        case rttMs = "rtt_ms"
        case lossPct = "loss_pct"
        case jitterMs = "jitter_ms"
        case delayGradientMs = "delay_gradient_ms"
        case decodeMs = "decode_ms"
        case renderFps = "render_fps"
    }
}

struct PingPongMsg: Codable {
    let clientTsUs: UInt64
    let serverTsUs: UInt64
    enum CodingKeys: String, CodingKey {
        case clientTsUs = "client_ts_us"
        case serverTsUs = "server_ts_us"
    }
}

struct CursorShapeMsg: Codable {
    let shapeId: UInt32
    let width: UInt16
    let height: UInt16
    let hotspotX: Int16
    let hotspotY: Int16
    let rgbaDeflateB64: String

    enum CodingKeys: String, CodingKey {
        case width, height
        case shapeId = "shape_id"
        case hotspotX = "hotspot_x"
        case hotspotY = "hotspot_y"
        case rgbaDeflateB64 = "rgba_deflate_b64"
    }
}

struct HostNoticeMsg: Codable {
    let code: String
    let message: String
}

struct HostStateSync: Codable, Equatable {
    let privacyMode: String
    let hostMuteEnabled: Bool
    let audioEnabled: Bool
    let allowInputControl: Bool
    let micPassthrough: Bool
    let virtualMicReady: Bool
    let virtualMicName: String?

    enum CodingKeys: String, CodingKey {
        case privacyMode = "privacy_mode"
        case hostMuteEnabled = "host_mute_enabled"
        case audioEnabled = "audio_enabled"
        case allowInputControl = "allow_input_control"
        case micPassthrough = "mic_passthrough"
        case virtualMicReady = "virtual_mic_ready"
        case virtualMicName = "virtual_mic_name"
    }
}

struct DiscoveryAnnouncement: Codable {
    let hostId: String
    let deviceCode: String?
    let hostName: String
    let mediaPort: UInt16
    let gpuName: String
    let resolution: String?
    let identityFp: String?
    let protocolVersion: UInt32

    enum CodingKeys: String, CodingKey {
        case hostId = "host_id"
        case deviceCode = "device_code"
        case hostName = "host_name"
        case mediaPort = "media_port"
        case gpuName = "gpu_name"
        case resolution
        case identityFp = "identity_fp"
        case protocolVersion = "protocol_version"
    }
}

struct PairingQrPayload: Codable {
    let v: UInt32
    let hostId: String
    let deviceCode: String?
    let name: String
    let ips: [String]
    let port: UInt16
    let pin: String
    let identityPubB64: String?
    let macAddr: String?
    let turnRelay: String?
    let assistOnly: Bool?
    let groupCode: String?
    let groupWorker: String?

    var isTemporaryAssistOnly: Bool {
        if assistOnly == true { return true }
        return groupCode?.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ?? true
    }

    enum CodingKeys: String, CodingKey {
        case v, name, ips, port, pin
        case hostId = "host_id"
        case deviceCode = "device_code"
        case identityPubB64 = "identity_pub_b64"
        case macAddr = "mac_addr"
        case turnRelay = "turn_relay"
        case assistOnly = "assist_only"
        case groupCode = "group_code"
        case groupWorker = "group_worker"
    }
}

struct ThumbnailResponseMsg: Codable {
    let jpegB64: String
    let width: UInt32
    let height: UInt32
    enum CodingKeys: String, CodingKey {
        case width, height
        case jpegB64 = "jpeg_b64"
    }
}

struct PowerActionMsg: Codable { let action: String }
struct PrivacyModeMsg: Codable { let mode: String }
struct AudioControlMsg: Codable {
    let streamAudio: Bool?
    let muteHost: Bool?
    enum CodingKeys: String, CodingKey {
        case streamAudio = "stream_audio"
        case muteHost = "mute_host"
    }
}

// MARK: - V1.1 File & Terminal Messages
struct FileEntryInfo: Codable, Identifiable, Equatable {
    let name: String
    let path: String
    let isDir: Bool
    let size: UInt64
    let modifiedUnix: UInt64
    var id: String { path }
    enum CodingKeys: String, CodingKey {
        case name, path, size
        case isDir = "is_dir"
        case modifiedUnix = "modified_unix"
    }
}

struct FileListReqMsg: Codable { let path: String }
struct FileListRespMsg: Codable {
    let path: String
    let entries: [FileEntryInfo]
    let error: String?
}
struct FileDownloadReqMsg: Codable {
    let transferId: String
    let remotePath: String
    let offset: UInt64
    enum CodingKeys: String, CodingKey {
        case offset
        case transferId = "transfer_id"
        case remotePath = "remote_path"
    }
}
struct FileUploadInitMsg: Codable {
    let transferId: String
    let fileName: String
    let targetDir: String?
    let totalSize: UInt64
    let offset: UInt64
    enum CodingKeys: String, CodingKey {
        case offset
        case transferId = "transfer_id"
        case fileName = "file_name"
        case targetDir = "target_dir"
        case totalSize = "total_size"
    }
}
struct FileChunkMsg: Codable {
    let transferId: String
    let offset: UInt64
    let dataB64: String
    enum CodingKeys: String, CodingKey {
        case offset
        case transferId = "transfer_id"
        case dataB64 = "data_b64"
    }
}
struct FileCompleteMsg: Codable {
    let transferId: String
    let totalSize: UInt64
    let sha256Hex: String
    let ok: Bool
    let error: String?
    enum CodingKeys: String, CodingKey {
        case ok, error
        case transferId = "transfer_id"
        case totalSize = "total_size"
        case sha256Hex = "sha256_hex"
    }
}

struct TerminalOpenMsg: Codable {
    let termId: UInt32
    let cols: UInt16
    let rows: UInt16
    let shell: String?
    enum CodingKeys: String, CodingKey {
        case cols, rows, shell
        case termId = "term_id"
    }
}
struct TerminalDataMsg: Codable {
    let termId: UInt32
    let dataB64: String
    enum CodingKeys: String, CodingKey {
        case termId = "term_id"
        case dataB64 = "data_b64"
    }
}
struct TerminalResizeMsg: Codable {
    let termId: UInt32
    let cols: UInt16
    let rows: UInt16
    enum CodingKeys: String, CodingKey {
        case cols, rows
        case termId = "term_id"
    }
}

// MARK: - Binary Packet Codecs

struct UdpEnvelopeHeader: Equatable {
    let sessionId: UInt32
    let channel: UdpChannel
    let flags: UInt8
    let seq: UInt64

    func toData() -> Data {
        var d = Data(capacity: 16)
        d.append(contentsOf: LumaConstants.udpMagic)
        d.appendLE(sessionId)
        d.append(channel.rawValue)
        d.append(flags)
        d.appendLE(seq)
        return d
    }

    static func parse(_ data: Data) -> UdpEnvelopeHeader? {
        guard data.count >= 16,
              data[data.startIndex] == LumaConstants.udpMagic[0],
              data[data.startIndex + 1] == LumaConstants.udpMagic[1],
              let ch = UdpChannel(rawValue: data[data.startIndex + 6]) else {
            return nil
        }
        let sid = data.readUInt32LE(at: 2)
        let flags = data[data.startIndex + 7]
        let seq = data.readUInt64LE(at: 8)
        return UdpEnvelopeHeader(sessionId: sid, channel: ch, flags: flags, seq: seq)
    }
}

func buildPlainUdpPacket(sessionId: UInt32, channel: UdpChannel, seq: UInt64, payload: Data) -> Data {
    let hdr = UdpEnvelopeHeader(sessionId: sessionId, channel: channel, flags: 0x00, seq: seq).toData()
    var out = Data(capacity: hdr.count + payload.count)
    out.append(hdr)
    out.append(payload)
    return out
}

struct VideoShard: Equatable {
    let frameId: UInt32
    let timestampUs: UInt64
    let codec: VideoCodecId
    let frameFlags: UInt8
    let dataShards: UInt16
    let parityShards: UInt16
    let shardIndex: UInt16
    let frameByteLen: UInt32
    let data: Data

    var isKeyframe: Bool { (frameFlags & VideoFlags.keyframe) != 0 }
    var isParity: Bool { (frameFlags & VideoFlags.parity) != 0 }
    var isHdr10: Bool { (frameFlags & VideoFlags.hdr10) != 0 }
    var isYuv444: Bool { (frameFlags & VideoFlags.yuv444) != 0 }
    var isFullRange: Bool { (frameFlags & VideoFlags.fullRange) != 0 }

    func encode() -> Data {
        var d = Data(capacity: 24 + data.count)
        d.appendLE(frameId)
        d.appendLE(timestampUs)
        d.append(codec.rawValue)
        d.append(frameFlags)
        d.appendLE(dataShards)
        d.appendLE(parityShards)
        d.appendLE(shardIndex)
        d.appendLE(frameByteLen)
        d.append(data)
        return d
    }

    static func decode(_ bytes: Data) -> VideoShard? {
        guard bytes.count >= 24,
              let codec = VideoCodecId(rawValue: bytes[bytes.startIndex + 12]) else {
            return nil
        }
        return VideoShard(
            frameId: bytes.readUInt32LE(at: 0),
            timestampUs: bytes.readUInt64LE(at: 4),
            codec: codec,
            frameFlags: bytes[bytes.startIndex + 13],
            dataShards: bytes.readUInt16LE(at: 14),
            parityShards: bytes.readUInt16LE(at: 16),
            shardIndex: bytes.readUInt16LE(at: 18),
            frameByteLen: bytes.readUInt32LE(at: 20),
            data: bytes.subdata(in: (bytes.startIndex + 24)..<bytes.endIndex)
        )
    }
}

struct AudioPacket: Equatable {
    let frameId: UInt32
    let timestampUs: UInt64
    let codec: AudioCodecId
    let channels: UInt8
    let sampleRate: UInt32
    let sampleCount: UInt16
    let data: Data

    func encode() -> Data {
        var d = Data(capacity: 20 + data.count)
        d.appendLE(frameId)
        d.appendLE(timestampUs)
        d.append(codec.rawValue)
        d.append(channels)
        d.appendLE(sampleRate)
        d.appendLE(sampleCount)
        d.append(data)
        return d
    }

    static func decode(_ bytes: Data) -> AudioPacket? {
        guard bytes.count >= 20,
              let codec = AudioCodecId(rawValue: bytes[bytes.startIndex + 12]) else {
            return nil
        }
        return AudioPacket(
            frameId: bytes.readUInt32LE(at: 0),
            timestampUs: bytes.readUInt64LE(at: 4),
            codec: codec,
            channels: bytes[bytes.startIndex + 13],
            sampleRate: bytes.readUInt32LE(at: 14),
            sampleCount: bytes.readUInt16LE(at: 18),
            data: bytes.subdata(in: (bytes.startIndex + 20)..<bytes.endIndex)
        )
    }
}

struct CursorPosPacket: Equatable {
    let cursorSeq: UInt32
    let shapeId: UInt32
    let xNorm: UInt16
    let yNorm: UInt16

    func encode() -> Data {
        var d = Data(capacity: 12)
        d.appendLE(cursorSeq)
        d.appendLE(shapeId)
        d.appendLE(xNorm)
        d.appendLE(yNorm)
        return d
    }

    static func decode(_ bytes: Data) -> CursorPosPacket? {
        guard bytes.count >= 12 else { return nil }
        return CursorPosPacket(
            cursorSeq: bytes.readUInt32LE(at: 0),
            shapeId: bytes.readUInt32LE(at: 4),
            xNorm: bytes.readUInt16LE(at: 8),
            yNorm: bytes.readUInt16LE(at: 10)
        )
    }
}

struct NackBitmapPacket: Equatable {
    let frameId: UInt32
    let baseShard: UInt16
    let missingMask: UInt64

    func encode() -> Data {
        var d = Data(capacity: 14)
        d.appendLE(frameId)
        d.appendLE(baseShard)
        d.appendLE(missingMask)
        return d
    }

    static func decode(_ bytes: Data) -> NackBitmapPacket? {
        guard bytes.count >= 14 else { return nil }
        return NackBitmapPacket(
            frameId: bytes.readUInt32LE(at: 0),
            baseShard: bytes.readUInt16LE(at: 4),
            missingMask: bytes.readUInt64LE(at: 6)
        )
    }
}

struct GamepadHapticsPacket: Equatable {
    let leftMotor: UInt8
    let rightMotor: UInt8

    static func decode(_ bytes: Data) -> GamepadHapticsPacket? {
        guard bytes.count >= 2 else { return nil }
        return GamepadHapticsPacket(leftMotor: bytes[bytes.startIndex], rightMotor: bytes[bytes.startIndex + 1])
    }
}

enum InputEvent: Hashable {
    case mouseMoveAbs(xNorm: UInt16, yNorm: UInt16)
    case mouseMoveRel(dx: Int16, dy: Int16)
    case mouseButton(button: UInt8, down: Bool)
    case mouseWheel(dx: Int16, dy: Int16)
    case keyEvent(vk: UInt16, scancode: UInt16, down: Bool, extended: Bool)
    case gamepadState(buttons: UInt16, lt: UInt8, rt: UInt8, lx: Int16, ly: Int16, rx: Int16, ry: Int16)
    case unicodeText(text: String)
    case lockStateSync(capsLock: Bool, numLock: Bool)
    case touchContact(id: UInt32, phase: UInt8, xNorm: UInt16, yNorm: UInt16)
    case penContact(phase: UInt8, xNorm: UInt16, yNorm: UInt16, pressure: UInt16, tiltX: Int8, tiltY: Int8, buttons: UInt8)

    /// The release corresponding to a tracked key or button edge.
    var trackedRelease: InputEvent? {
        switch self {
        case .keyEvent(let vk, let scancode, _, let extended):
            return .keyEvent(vk: vk, scancode: scancode, down: false, extended: extended)
        case .mouseButton(let button, _):
            return .mouseButton(button: button, down: false)
        default:
            return nil
        }
    }

    var isRelease: Bool {
        switch self {
        case .mouseButton(_, false), .keyEvent(_, _, false, _), .gamepadState(0, 0, 0, 0, 0, 0, 0):
            return true
        case .touchContact(_, let phase, _, _) where phase == 2 || phase == 3:
            return true
        case .penContact(let phase, _, _, _, _, _, _) where phase == 2 || phase == 3:
            return true
        default:
            return false
        }
    }
}

/// Splits Unicode text into valid UTF-8 wire events without splitting a scalar.
func inputTextChunks(_ text: String) -> [String] {
    let bytes = text.utf8
    var next = bytes.startIndex
    var chunks: [String] = []
    while next < bytes.endIndex {
        let end = inputTextChunkEnd(bytes, from: next)
        chunks.append(String(decoding: bytes[next..<end], as: UTF8.self))
        next = end
    }
    return chunks
}

private func inputTextChunkEnd(_ bytes: String.UTF8View, from start: String.Index) -> String.Index {
    var end = bytes.index(start, offsetBy: 512, limitedBy: bytes.endIndex) ?? bytes.endIndex
    while end < bytes.endIndex && (bytes[end] & 0xc0) == 0x80 {
        bytes.formIndex(before: &end)
    }
    return end
}

func encodeInputBatch(_ events: [InputEvent]) -> Data {
    let count = min(events.count, 255)
    var out = Data(capacity: 1 + count * 10)
    out.append(UInt8(count))
    for i in 0..<count {
        switch events[i] {
        case .mouseMoveAbs(let x, let y):
            out.append(1)
            out.appendLE(x)
            out.appendLE(y)
        case .mouseMoveRel(let dx, let dy):
            out.append(2)
            out.appendLE(dx)
            out.appendLE(dy)
        case .mouseButton(let btn, let down):
            out.append(3)
            out.append(btn)
            out.append(down ? 1 : 0)
        case .mouseWheel(let dx, let dy):
            out.append(4)
            out.appendLE(dx)
            out.appendLE(dy)
        case .keyEvent(let vk, let sc, let down, let ext):
            out.append(5)
            out.appendLE(vk)
            out.appendLE(sc)
            out.append(down ? 1 : 0)
            out.append(ext ? 1 : 0)
        case .gamepadState(let b, let lt, let rt, let lx, let ly, let rx, let ry):
            out.append(6)
            out.appendLE(b)
            out.append(lt)
            out.append(rt)
            out.appendLE(lx)
            out.appendLE(ly)
            out.appendLE(rx)
            out.appendLE(ry)
        case .unicodeText(let text):
            let bytes = text.utf8
            let utf8 = bytes[..<inputTextChunkEnd(bytes, from: bytes.startIndex)]
            out.append(7)
            out.appendLE(UInt16(utf8.count))
            out.append(contentsOf: utf8)
        case .lockStateSync(let caps, let num):
            out.append(8)
            out.append((caps ? 1 : 0) | (num ? 2 : 0))
        case .touchContact(let id, let phase, let x, let y):
            out.append(9)
            out.appendLE(id)
            out.append(phase)
            out.appendLE(x)
            out.appendLE(y)
        case .penContact(let phase, let x, let y, let pressure, let tiltX, let tiltY, let buttons):
            out.append(10)
            out.append(phase)
            out.appendLE(x)
            out.appendLE(y)
            out.appendLE(pressure)
            out.append(UInt8(bitPattern: tiltX))
            out.append(UInt8(bitPattern: tiltY))
            out.append(buttons)
        }
    }
    return out
}

func encodeControlPayload<T: Encodable>(_ type: ControlMsgType, body: T) throws -> Data {
    let json = try JSONEncoder().encode(body)
    var d = Data(capacity: 1 + json.count)
    d.append(type.rawValue)
    d.append(json)
    return d
}

extension Data {
    mutating func appendLE<T: FixedWidthInteger>(_ value: T) {
        var v = value.littleEndian
        Swift.withUnsafeBytes(of: &v) { self.append(contentsOf: $0) }
    }

    func readUInt16LE(at offset: Int) -> UInt16 {
        let i = startIndex + offset
        return UInt16(self[i]) | (UInt16(self[i + 1]) << 8)
    }

    func readUInt32LE(at offset: Int) -> UInt32 {
        let i = startIndex + offset
        return UInt32(self[i])
            | (UInt32(self[i + 1]) << 8)
            | (UInt32(self[i + 2]) << 16)
            | (UInt32(self[i + 3]) << 24)
    }

    func readUInt64LE(at offset: Int) -> UInt64 {
        let lo = UInt64(readUInt32LE(at: offset))
        let hi = UInt64(readUInt32LE(at: offset + 4))
        return lo | (hi << 32)
    }

    init?(hexString: String) {
        let chars = Array(hexString)
        guard chars.count % 2 == 0 else { return nil }
        var data = Data(capacity: chars.count / 2)
        var i = 0
        while i < chars.count {
            let pair = String(chars[i...(i + 1)])
            guard let byte = UInt8(pair, radix: 16) else { return nil }
            data.append(byte)
            i += 2
        }
        self = data
    }

    var hexString: String {
        map { String(format: "%02x", $0) }.joined()
    }
}

struct GroupImageClipboardAssembler {
    static let chunkSize = 96 * 1024
    static let maxChunks = 64
    static let maxTotalBytes = 4 * 1024 * 1024

    private var transferId = ""
    private var expectedTotal = 0
    private var parts: [Data?] = []
    private var receivedCount = 0
    private var receivedBytes = 0

    mutating func push(id: String, index: Int, total: Int, dataB64: String) -> Data? {
        guard !id.isEmpty, total > 0, total <= Self.maxChunks, index >= 0, index < total,
              let chunk = Data(base64Encoded: dataB64), chunk.count <= Self.chunkSize else {
            return nil
        }
        if transferId != id || expectedTotal != total {
            transferId = id
            expectedTotal = total
            parts = Array(repeating: nil, count: total)
            receivedCount = 0
            receivedBytes = 0
        }
        guard parts[index] == nil else { return nil }
        let nextTotal = receivedBytes + chunk.count
        guard nextTotal <= Self.maxTotalBytes else {
            reset()
            return nil
        }
        receivedBytes = nextTotal
        parts[index] = chunk
        receivedCount += 1
        guard receivedCount == expectedTotal else { return nil }
        var out = Data(capacity: receivedBytes)
        for part in parts {
            guard let part else { return nil }
            out.append(part)
        }
        reset()
        return out
    }

    mutating func reset() {
        transferId = ""
        expectedTotal = 0
        parts = []
        receivedCount = 0
        receivedBytes = 0
    }
}
