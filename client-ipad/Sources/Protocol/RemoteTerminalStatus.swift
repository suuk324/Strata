import Foundation

enum TerminalStatusKind: String, Codable {
    case ready, rejected, closed, busy
}

struct TerminalStatusMsg: Codable {
    let termId: UInt32
    let state: TerminalStatusKind
    let message: String?

    enum CodingKeys: String, CodingKey {
        case termId = "term_id"
        case state, message
    }
}

enum RemoteTerminalStatus: Equatable {
    case idle
    case opening
    case ready
    case unavailable(String)
    case closed(String)

    var acceptsOutput: Bool { self == .opening || self == .ready }
    var acceptsInput: Bool { self == .ready }

    var message: String {
        switch self {
        case .idle: return "等待远控连接"
        case .opening: return "正在连接 Windows 终端"
        case .ready: return "电脑端终端已就绪"
        case .unavailable(let reason), .closed(let reason): return reason
        }
    }
}

struct RemoteTerminalProgress {
    let id: UInt32
    let supportsStatus: Bool
    let startedAt: TimeInterval
    private(set) var status: RemoteTerminalStatus = .opening

    mutating func apply(_ response: TerminalStatusMsg) -> RemoteTerminalStatus? {
        guard response.termId == id, status.acceptsOutput else { return nil }
        switch response.state {
        case .ready: status = .ready
        case .rejected: status = .unavailable(response.message ?? "电脑端拒绝启动终端")
        case .closed: status = .closed(response.message ?? "电脑端终端已关闭")
        case .busy: return nil
        }
        return status
    }

    mutating func receivedOutput() -> RemoteTerminalStatus? {
        guard !supportsStatus, status == .opening else { return nil }
        status = .ready
        return status
    }

    mutating func expire(at now: TimeInterval) -> RemoteTerminalStatus? {
        guard status == .opening, now - startedAt >= 5 else { return nil }
        status = .unavailable("电脑端终端启动超时，请重试")
        return status
    }
}
