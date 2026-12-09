import Foundation

enum MicReceiverState: String, Codable {
    case receiving
    case paused
    case disabled
    case noDevice = "no_device"
    case unavailable
}

struct MicUplinkStatus: Codable {
    let generation: UInt32
    let state: MicReceiverState
    let message: String?
}

struct MicUplinkStop: Codable {
    let generation: UInt32
}

enum MicrophoneStatus: Equatable {
    case off
    case waitingForPermission
    case startingCapture
    case waitingForHost
    case receiving
    case sendingToLegacyHost
    case paused(String)
    case failed(String)

    var isRequested: Bool {
        switch self {
        case .off, .failed: return false
        default: return true
        }
    }

    var showsLocalLevel: Bool {
        self == .waitingForHost || self == .receiving || self == .sendingToLegacyHost
    }

    var label: String {
        switch self {
        case .off: return "麦克风"
        case .waitingForPermission: return "等待授权"
        case .startingCapture: return "启动采集"
        case .waitingForHost: return "等待电脑"
        case .receiving: return "电脑已接收"
        case .sendingToLegacyHost: return "发送中"
        case .paused: return "采集暂停"
        case .failed: return "麦克风失败"
        }
    }

    var detail: String {
        switch self {
        case .off: return "麦克风已关闭"
        case .waitingForPermission: return "请允许使用 iOS 麦克风"
        case .startingCapture: return "权限已允许，等待本机采集"
        case .waitingForHost: return "本机已采集，等待电脑端虚拟麦克风确认"
        case .receiving: return "电脑端虚拟麦克风已收到采样"
        case .sendingToLegacyHost: return "本机已采集，旧版电脑端无法确认接收"
        case .paused(let reason), .failed(let reason): return reason
        }
    }
}

struct MicrophoneProgress {
    let generation: UInt32
    let supportsReceipt: Bool
    private(set) var lastSampleAt: TimeInterval?
    private(set) var deadline: TimeInterval?

    init(generation: UInt32, supportsReceipt: Bool, now: TimeInterval) {
        self.generation = generation
        self.supportsReceipt = supportsReceipt
        deadline = now + 3
    }

    mutating func sample(at now: TimeInterval) -> MicrophoneStatus? {
        let firstSample = lastSampleAt == nil
        lastSampleAt = now
        guard firstSample else { return nil }
        deadline = supportsReceipt ? now + 4 : nil
        return supportsReceipt ? .waitingForHost : .sendingToLegacyHost
    }

    mutating func receiver(_ status: MicUplinkStatus, at now: TimeInterval) -> MicrophoneStatus? {
        guard supportsReceipt, generation == status.generation, lastSampleAt != nil else { return nil }
        switch status.state {
        case .receiving:
            deadline = nil
            return .receiving
        case .paused:
            deadline = now + 4
            return .waitingForHost
        case .disabled, .noDevice, .unavailable:
            return .failed(status.message ?? "电脑端无法接收麦克风")
        }
    }

    mutating func suspendCapture(at now: TimeInterval) {
        lastSampleAt = nil
        deadline = now + 15
    }

    func failure(at now: TimeInterval) -> String? {
        if let lastSampleAt, now - lastSampleAt >= 3 {
            return "本机麦克风已停止提供采样，请检查输入设备"
        }
        guard let deadline, now >= deadline else { return nil }
        return lastSampleAt == nil
            ? "本机麦克风启动后未提供采样，请检查输入设备"
            : "电脑端未确认收到麦克风，请检查虚拟音频设备"
    }
}
