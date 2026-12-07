import Foundation

enum RelayRacePolicy {
    static func delay(clientSymmetric: Bool, hasPublicIPv6: Bool) -> TimeInterval {
        clientSymmetric && !hasPublicIPv6 ? 0 : 2
    }
}

struct DirectRouteProbe: Equatable {
    enum Phase: UInt8 {
        case probe = 0
        case commit = 1
    }

    private static let magic = Data("LDUP".utf8)
    let phase: Phase
    let token: UInt64

    init(phase: Phase, token: UInt64) {
        self.phase = phase
        self.token = token
    }

    init?(payload: Data) {
        guard payload.count == 13, payload.starts(with: Self.magic),
              let phase = Phase(rawValue: payload[payload.startIndex + 4]) else { return nil }
        self.init(phase: phase, token: Data(payload.dropFirst(5)).readUInt64LE(at: 0))
    }

    var payload: Data {
        var data = Self.magic
        data.append(phase.rawValue)
        data.appendLE(token)
        return data
    }
}
