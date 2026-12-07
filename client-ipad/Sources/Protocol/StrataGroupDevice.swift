import Foundation

struct StrataGroupDevice: Codable, Identifiable, Equatable {
    let deviceID: String
    let deviceCode: String
    let hostName: String
    let os: String
    let gpuName: String
    let resolution: String
    let online: Bool
    let macAddress: String?
    let identityPublicKey: String?
    let updatedAt: UInt64
    let allowDirect: Bool

    var id: String { deviceID }

    enum CodingKeys: String, CodingKey {
        case deviceID = "device_id"
        case deviceCode = "device_code"
        case hostName = "host_name"
        case os, resolution, online
        case gpuName = "gpu_name"
        case macAddress = "mac_addr"
        case identityPublicKey = "identity_pub_b64"
        case updatedAt = "updated_at"
        case allowDirect = "allow_direct"
    }
}

extension InputEvent {
    var strataJSON: [String: Any] {
        switch self {
        case let .mouseMoveAbs(x, y): return ["MouseMoveAbs": ["x_norm": x, "y_norm": y]]
        case let .mouseMoveRel(x, y): return ["MouseMoveRel": ["dx": x, "dy": y]]
        case let .mouseButton(button, down): return ["MouseButton": ["button": button, "down": down]]
        case let .mouseWheel(x, y): return ["MouseWheel": ["dx": x, "dy": y]]
        case let .keyEvent(vk, scan, down, extended):
            return ["KeyEvent": ["vk": vk, "scancode": scan, "down": down, "extended": extended]]
        case let .gamepadState(buttons, lt, rt, lx, ly, rx, ry):
            return ["GamepadState": ["buttons": buttons, "lt": lt, "rt": rt, "lx": lx, "ly": ly, "rx": rx, "ry": ry]]
        case let .unicodeText(text): return ["UnicodeText": ["text": text]]
        case let .lockStateSync(caps, num): return ["LockStateSync": ["caps_lock": caps, "num_lock": num]]
        case let .touchContact(id, phase, x, y):
            return ["TouchContact": ["id": id, "phase": phase, "x_norm": x, "y_norm": y]]
        case let .penContact(phase, x, y, pressure, tiltX, tiltY, buttons):
            return ["PenContact": ["phase": phase, "x_norm": x, "y_norm": y, "pressure": pressure,
                                   "tilt_x": tiltX, "tilt_y": tiltY, "buttons": buttons]]
        }
    }
}

struct StrataRouteSnapshot: Decodable {
    enum Candidate: String, Decodable {
        case host, srflx, prflx, relay
    }

    let local: Candidate
    let remote: Candidate
    let rttMs: Double?

    enum CodingKeys: String, CodingKey {
        case local, remote
        case rttMs = "rtt_ms"
    }

    var label: String {
        if local == .relay || remote == .relay { return "TURN 中继" }
        if local == .host && remote == .host { return "P2P 局域网" }
        return "P2P 直连"
    }
}
