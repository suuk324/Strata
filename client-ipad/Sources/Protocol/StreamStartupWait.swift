import Foundation

enum StreamStartupWait: Equatable {
    case authorization, assistOwner, streamReply, firstFrame

    var acceptsAuthorizationResponse: Bool {
        self == .authorization || self == .assistOwner
    }

    var timeout: TimeInterval {
        switch self {
        case .authorization, .streamReply: return 5
        case .assistOwner: return 45
        case .firstFrame: return 8
        }
    }

    var failure: String {
        switch self {
        case .authorization: return "等待电脑授权超时，请检查电脑端连接状态"
        case .assistOwner: return "等待机主确认协助超时，请对方重新发起共享"
        case .streamReply: return "电脑尚未确认启动串流，请检查电脑端采集状态"
        case .firstFrame: return "电脑已启动串流，但首帧未显示，请检查电脑端采集或降低分辨率后重试"
        }
    }
}
