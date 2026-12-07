import Foundation

enum SessionExitOutcome: Equatable {
    case noSession
    case confirmed
    case unconfirmed
    case audioRestoreFailed

    var message: String? {
        switch self {
        case .noSession: return nil
        case .confirmed: return "电脑端已确认结束远控"
        case .unconfirmed: return "已退出远控，电脑端未确认结束"
        case .audioRestoreFailed: return "电脑端已结束远控，音频设备未能还原"
        }
    }
}

enum SessionCloseMessage: UInt8 {
    case request = 1
    case confirmed = 2
    case audioRestoreFailed = 3
    case sharingStopped = 4

    var payload: Data { Data([rawValue]) }

    init?(payload: Data) {
        guard payload.count == 1, let value = payload.first else { return nil }
        self.init(rawValue: value)
    }
}

struct SessionCloseAttempt {
    enum Action: Equatable {
        case sendRequest
        case flushLegacyControl
        case wait
        case timedOut
    }

    let supportsConfirmation: Bool
    let startedAt: TimeInterval
    private var nextRequestAt: TimeInterval

    var timeout: TimeInterval { supportsConfirmation ? 1.8 : 0.5 }

    init(supportsConfirmation: Bool, startedAt: TimeInterval) {
        self.supportsConfirmation = supportsConfirmation
        self.startedAt = startedAt
        nextRequestAt = startedAt
    }

    mutating func poll(now: TimeInterval) -> Action {
        guard now < startedAt + timeout else { return .timedOut }
        guard supportsConfirmation else { return .flushLegacyControl }
        guard now >= nextRequestAt else { return .wait }
        nextRequestAt = now + 0.15
        return .sendRequest
    }

    func receiptOutcome(_ payload: Data, receivedAt now: TimeInterval) -> SessionExitOutcome? {
        guard supportsConfirmation, let message = SessionCloseMessage(payload: payload) else { return nil }
        switch message {
        case .confirmed: return now < startedAt + timeout ? .confirmed : .unconfirmed
        case .audioRestoreFailed: return now < startedAt + timeout ? .audioRestoreFailed : .unconfirmed
        case .request, .sharingStopped: return nil
        }
    }
}
