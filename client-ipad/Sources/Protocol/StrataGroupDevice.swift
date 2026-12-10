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
    var lanReachable: Bool? = nil
    var usbReachable: Bool? = nil
    var wolCapable: Bool? = nil
    var source: String? = nil
    var lanIps: [String]? = nil
    var ipv6Addrs: [String]? = nil
    var meshIps: [String]? = nil
    var mediaPort: UInt16? = nil
    var ed25519Hex: String? = nil

    var id: String { deviceID }

    var isWindows: Bool { os.caseInsensitiveCompare("Windows") == .orderedSame }
    var isAndroid: Bool { os.caseInsensitiveCompare("Android") == .orderedSame }
    var isLanReachable: Bool { lanReachable == true || !(lanIps ?? []).isEmpty || !(ipv6Addrs ?? []).isEmpty }
    var isUsbReachable: Bool { usbReachable == true }
    var isWolCapable: Bool { wolCapable == true }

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
        case lanReachable = "lan_reachable"
        case usbReachable = "usb_reachable"
        case wolCapable = "wol_capable"
        case source
        case lanIps = "lan_ips"
        case ipv6Addrs = "ipv6_addrs"
        case meshIps = "mesh_ips"
        case mediaPort = "media_port"
        case ed25519Hex = "ed25519_hex"
    }
}

struct StrataV5TelemetrySnapshot: Decodable, Equatable {
    let route: String
    let routeKind: String
    let routeRaw: String?
    let rttMs: Double?
    let jitterMs: Double?
    let fps: Double
    let bitrateKbps: Double
    let lossPct: Double?
    let fecRecovered: UInt64
    let nackRetransmits: UInt64?
    let rfiSent: UInt64?
    let codec: String
    let resolution: String
    let upgrading: Bool

    enum CodingKeys: String, CodingKey {
        case route, fps, codec, resolution, upgrading
        case routeKind = "route_kind"
        case routeRaw = "route_raw"
        case rttMs = "rtt_ms"
        case jitterMs = "jitter_ms"
        case bitrateKbps = "bitrate_kbps"
        case lossPct = "loss_pct"
        case fecRecovered = "fec_recovered"
        case nackRetransmits = "nack_retransmits"
        case rfiSent = "rfi_sent"
    }
}

struct StrataV5DiagStunItem: Decodable, Equatable, Identifiable {
    var id: String { server }
    let server: String
    let ok: Bool
    let mapped: String?
    let rttMs: Double?

    enum CodingKeys: String, CodingKey {
        case server, ok, mapped
        case rttMs = "rtt_ms"
    }
}

struct StrataV5DiagTurnProtoItem: Decodable, Equatable, Identifiable {
    var id: String { protocolName }
    let protocolName: String
    let ok: Bool
    let rttMs: Double?
    let lossPct: Double?

    enum CodingKeys: String, CodingKey {
        case ok
        case protocolName = "protocol"
        case rttMs = "rtt_ms"
        case lossPct = "loss_pct"
    }
}

struct StrataV5DiagTurnReport: Decodable, Equatable {
    let host: String
    let protocols: [StrataV5DiagTurnProtoItem]
}

struct StrataV5DiagReport: Decodable, Equatable {
    let summaryZh: String
    let natMapping: String?
    let portStride: Int?
    let ipv6Ready: Bool?
    let usbDetected: Bool?
    let lanIpv4: [String]?
    let ipv6Globals: [String]?
    let clatDetected: Bool?
    let proxyDetected: Bool?
    let udpRcvbufBytes: Int?
    let udpSndbufBytes: Int?
    let stun: [StrataV5DiagStunItem]?
    let customTurn: StrataV5DiagTurnReport?
    let cloudflareTurn: StrataV5DiagTurnReport?
    let recommendationsZh: [String]
    let error: String?

    enum CodingKeys: String, CodingKey {
        case stun, error
        case summaryZh = "summary_zh"
        case natMapping = "nat_mapping"
        case portStride = "port_stride"
        case ipv6Ready = "ipv6_ready"
        case usbDetected = "usb_detected"
        case lanIpv4 = "lan_ipv4"
        case ipv6Globals = "ipv6_globals"
        case clatDetected = "clat_detected"
        case proxyDetected = "proxy_detected"
        case udpRcvbufBytes = "udp_rcvbuf_bytes"
        case udpSndbufBytes = "udp_sndbuf_bytes"
        case customTurn = "custom_turn"
        case cloudflareTurn = "cloudflare_turn"
        case recommendationsZh = "recommendations_zh"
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

enum StrataGroupQrParser {
    static let legacyFakeWorkerHosts: Set<String> = [
        "signal.strata-remote.workers.dev",
        "signal.strata.example",
        "signal.lumadesk.workers.dev",
    ]

    static func sanitizeWorkerUrl(_ raw: String?) -> String {
        guard let raw else { return "" }
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }

        let withScheme: String
        if trimmed.contains("://") {
            withScheme = trimmed
        } else {
            withScheme = "https://" + trimmed
        }

        guard var comps = URLComponents(string: withScheme),
              let scheme = comps.scheme?.lowercased(),
              (scheme == "https" || scheme == "http"),
              let host = comps.host?.lowercased(),
              !host.isEmpty else {
            let withoutScheme = trimmed.components(separatedBy: "://").last ?? trimmed
            let authority = withoutScheme.split(whereSeparator: { "/?#".contains($0) }).first.map(String.init) ?? ""
            let hostOnly = (authority.split(separator: ":").first.map(String.init) ?? authority).lowercased()
            if hostOnly.isEmpty || legacyFakeWorkerHosts.contains(hostOnly) {
                return ""
            }
            let prefix = trimmed.lowercased().hasPrefix("http://") ? "http://" : "https://"
            return prefix + authority
        }

        if legacyFakeWorkerHosts.contains(host) {
            return ""
        }

        comps.scheme = scheme
        comps.host = host
        comps.path = ""
        comps.query = nil
        comps.fragment = nil
        return comps.string ?? "\(scheme)://\(host)"
    }

    static func isValidGroupCodeFormat(_ raw: String) -> Bool {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard trimmed.hasPrefix("STRATA-GRP-") else { return false }
        let token = String(trimmed.dropFirst("STRATA-GRP-".count))
        guard token.count == 43 else { return false }
        return token.unicodeScalars.allSatisfy { scalar in
            let v = scalar.value
            return (v >= 48 && v <= 57)
                || (v >= 65 && v <= 90)
                || (v >= 97 && v <= 122)
                || v == 45 || v == 95
        }
    }

    /// Parses plain `STRATA-GRP-...`, exported recovery JSON `{"code","worker"}`,
    /// home `PairingQrPayload` JSON (`group_code` / `group_worker`), and `strata://join?code=...`.
    static func extractGroupPayload(_ raw: String) -> (code: String, worker: String?)? {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return nil }

        if isValidGroupCodeFormat(trimmed) {
            return (trimmed, nil)
        }

        if trimmed.hasPrefix("{"), let data = trimmed.data(using: .utf8),
           let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any] {
            if (obj["assist_only"] as? Bool) == true {
                return nil
            }
            let rawCode = (obj["code"] as? String) ?? (obj["group_code"] as? String)
            if let code = rawCode?.trimmingCharacters(in: .whitespacesAndNewlines),
               isValidGroupCodeFormat(code) {
                let rawWorker = (obj["worker"] as? String) ?? (obj["group_worker"] as? String)
                return (code, rawWorker.map { sanitizeWorkerUrl($0) })
            }
        }

        if trimmed.lowercased().hasPrefix("strata://"),
           let components = URLComponents(string: trimmed),
           let queryItems = components.queryItems {
            let codeVal = queryItems
                .first(where: { $0.name == "code" || $0.name == "group_code" })?
                .value?
                .trimmingCharacters(in: .whitespacesAndNewlines)
            if let codeVal, isValidGroupCodeFormat(codeVal) {
                let workerVal = queryItems
                    .first(where: { $0.name == "worker" || $0.name == "group_worker" })?
                    .value
                    .map { sanitizeWorkerUrl($0) }
                return (codeVal, workerVal)
            }
        }

        return nil
    }
}
