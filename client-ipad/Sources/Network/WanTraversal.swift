import CryptoKit
import Darwin
import Foundation
import Network

struct TurnIceCredentials: Codable {
    let turnUrl: String
    let username: String
    let credential: String

    enum CodingKeys: String, CodingKey {
        case turnUrl = "turn_url"
        case username
        case credential
    }
}

struct SignalEndpointBeacon: Codable {
    let deviceCode: String
    let hostName: String
    let mediaPort: UInt16
    let ipv6Addrs: [String]
    let stunPublicAddr: String?
    let upnpPublicAddr: String?
    let lanIpv4s: [String]
    let meshIpv4s: [String]?
    let macAddr: String?
    let turnRelayAddr: String?
    let turnIce: TurnIceCredentials?
    let timestampUnix: UInt64

    enum CodingKeys: String, CodingKey {
        case deviceCode = "device_code"
        case hostName = "host_name"
        case mediaPort = "media_port"
        case ipv6Addrs = "ipv6_addrs"
        case stunPublicAddr = "stun_public_addr"
        case upnpPublicAddr = "upnp_public_addr"
        case lanIpv4s = "lan_ipv4s"
        case meshIpv4s = "mesh_ipv4s"
        case macAddr = "mac_addr"
        case turnRelayAddr = "turn_relay_addr"
        case turnIce = "turn_ice"
        case timestampUnix = "timestamp_unix"
    }
}

struct SignalPunchOffer: Codable {
    let clientId: String
    let clientCandidates: [String]
    let clientSymmetric: Bool?
    let timestampUnix: UInt64

    enum CodingKeys: String, CodingKey {
        case clientId = "client_id"
        case clientCandidates = "client_candidates"
        case clientSymmetric = "client_symmetric"
        case timestampUnix = "timestamp_unix"
    }
}

struct EncryptedSignalEnvelope: Codable {
    let v: UInt32
    let ts: UInt64
    let seq: UInt64
    let ctB64: String
    let sigB64: String

    enum CodingKeys: String, CodingKey {
        case v, ts, seq
        case ctB64 = "ct_b64"
        case sigB64 = "sig_b64"
    }
}

/// Zero-dependency pure-Swift WAN Signaling & RFC 5389 STUN Client (Stage 1):
/// - Pure MQTT 3.1.1 over `URLSessionWebSocketTask` (`wss://broker-cn.emqx.io:8084/mqtt`)
/// - Hidden HMAC-SHA256 topic derivation matching Rust `derive_hidden_topic` bit-for-bit
/// - End-to-end AES-256-GCM + Ed25519 signature verification (retained beacon window <= 120s)
/// - Client -> Host encrypted `SignalPunchOffer` over `{hidden_topic}/punch` for simultaneous hole punching
/// - Pure-Swift RFC 5389 STUN probe to discover iOS public IPv4:Port
final class WanSignalingClient {
    static let defaultEmqxUrl = "wss://broker-cn.emqx.io:8084/mqtt"
    static let defaultStunHosts: [(String, UInt16)] = [
        ("stun.chat.bilibili.com", 3478),
        ("stun.miwifi.com", 3478),
        ("stun.yy.com", 3478),
        ("stun.cloudflare.com", 3478),
    ]

    static func deriveHiddenTopic(hostEd25519Pub: Data, deviceCode: String) -> String {
        let key = SymmetricKey(data: hostEd25519Pub)
        let mac = HMAC<SHA256>.authenticationCode(for: Data("topic:\(deviceCode)".utf8), using: key)
        return "lumadesk/v2/" + Data(mac.prefix(12)).hexString
    }

    private static func deriveSignalCipher(hostEd25519Pub: Data, deviceCode: String) -> SessionCipher {
        var hasher = SHA256()
        hasher.update(data: Data("lumadesk-signal-v2:".utf8))
        hasher.update(data: hostEd25519Pub)
        hasher.update(data: Data(deviceCode.utf8))
        let key = SymmetricKey(data: Data(hasher.finalize()))
        return SessionCipher(key: key)
    }

    static func openBeacon(
        hostEd25519Pub: Data,
        deviceCode: String,
        envelope: EncryptedSignalEnvelope
    ) -> SignalEndpointBeacon? {
        let now = UInt64(Date().timeIntervalSince1970)
        // Allow up to 120s freshness for retained MQTT beacons (host republishes every 20s)
        let envelopeAge = envelope.ts > now ? envelope.ts - now : now - envelope.ts
        guard envelopeAge <= 120,
              let ct = Data(base64Encoded: envelope.ctB64),
              let sig = Data(base64Encoded: envelope.sigB64),
              let pubKey = try? Curve25519.Signing.PublicKey(rawRepresentation: hostEd25519Pub),
              pubKey.isValidSignature(sig, for: ct) else {
            return nil
        }

        let cipher = deriveSignalCipher(hostEd25519Pub: hostEd25519Pub, deviceCode: deviceCode)
        let aad = Data("LD-SIG-V2:\(envelope.ts):\(envelope.seq)".utf8)

        guard let pt = try? cipher.decrypt(
            direction: 0x05,
            channel: 0x55,
            seq: envelope.seq,
            aad: aad,
            ciphertextAndTag: ct
        ) else {
            return nil
        }
        guard let beacon = try? JSONDecoder().decode(SignalEndpointBeacon.self, from: pt),
              beacon.deviceCode == deviceCode else { return nil }
        let age = beacon.timestampUnix > now ? beacon.timestampUnix - now : now - beacon.timestampUnix
        return age <= 120 ? beacon : nil
    }

    static func sealClientPunchOffer(
        hostEd25519Pub: Data,
        deviceCode: String,
        offer: SignalPunchOffer
    ) -> EncryptedSignalEnvelope? {
        let ts = UInt64(Date().timeIntervalSince1970)
        let seq = UInt64.random(in: 1...UInt64.max) | 1
        guard let pt = try? JSONEncoder().encode(offer) else { return nil }
        let aad = Data("LD-PUNCH-V2:\(ts):\(seq)".utf8)
        let cipher = deriveSignalCipher(hostEd25519Pub: hostEd25519Pub, deviceCode: deviceCode)
        guard let ct = try? cipher.encrypt(
            direction: 0x06,
            channel: 0x56,
            seq: seq,
            aad: aad,
            plaintext: pt
        ) else {
            return nil
        }
        return EncryptedSignalEnvelope(
            v: 2,
            ts: ts,
            seq: seq,
            ctB64: ct.base64EncodedString(),
            sigB64: ""
        )
    }

    // MARK: - Pure Swift POSIX BSD Multi-STUN Probe (keeps mapped NAT port alive for punching)

    struct StunProbeResult {
        let mappedAddrs: [String]
        let primaryMappedAddr: String?
        let localPort: UInt16?
        let isSymmetricNat: Bool
    }

    private static let stunProbeQueue = DispatchQueue(
        label: "com.lumadesk.stun", qos: .utility, attributes: .concurrent
    )

    static func probeStunMultiEndpoint(
        queue: DispatchQueue,
        completion: @escaping (StunProbeResult) -> Void
    ) {
        stunProbeQueue.async {
            let result = runStunProbe()
            queue.async { completion(result) }
        }
    }

    private static func runStunProbe() -> StunProbeResult {
        let fd = Darwin.socket(AF_INET6, SOCK_DGRAM, IPPROTO_UDP)
        guard fd >= 0 else {
            return StunProbeResult(mappedAddrs: [], primaryMappedAddr: nil, localPort: nil, isSymmetricNat: false)
        }
        defer { Darwin.close(fd) }

        var v6Only: Int32 = 0
        _ = Darwin.setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &v6Only, socklen_t(MemoryLayout<Int32>.size))
        var bindAddr = sockaddr_in6()
        bindAddr.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
        bindAddr.sin6_family = sa_family_t(AF_INET6)
        let size = socklen_t(MemoryLayout<sockaddr_in6>.size)
        let bindOk = withUnsafePointer(to: &bindAddr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.bind(fd, $0, size) }
        }
        guard bindOk == 0 else {
            return StunProbeResult(mappedAddrs: [], primaryMappedAddr: nil, localPort: nil, isSymmetricNat: false)
        }
        var assigned = sockaddr_in6()
        var assignedLen = size
        _ = withUnsafeMutablePointer(to: &assigned) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.getsockname(fd, $0, &assignedLen) }
        }
        let localPort = UInt16(bigEndian: assigned.sin6_port)

        let flags = Darwin.fcntl(fd, F_GETFL, 0)
        if flags >= 0 {
            _ = Darwin.fcntl(fd, F_SETFL, flags | O_NONBLOCK)
        }

        // Send parallel RFC 5389 Binding Requests to up to 4 independent STUN servers on the SAME localPort
        var txIds: [Data] = []
        for (host, port) in defaultStunHosts.prefix(4) {
            var hints = addrinfo(
                ai_flags: 0,
                ai_family: AF_UNSPEC,
                ai_socktype: SOCK_DGRAM,
                ai_protocol: IPPROTO_UDP,
                ai_addrlen: 0,
                ai_canonname: nil,
                ai_addr: nil,
                ai_next: nil
            )
            var res: UnsafeMutablePointer<addrinfo>?
            if Darwin.getaddrinfo(host, String(port), &hints, &res) == 0, let first = res {
                defer { Darwin.freeaddrinfo(res) }
                var seenFamilies = Set<Int32>()
                var address: UnsafeMutablePointer<addrinfo>? = first
                while let entry = address {
                    let target = entry.pointee
                    address = target.ai_next
                    guard seenFamilies.insert(target.ai_family).inserted else { continue }
                    var req = Data(count: 20)
                    req[1] = 0x01
                    req[4] = 0x21; req[5] = 0x12; req[6] = 0xA4; req[7] = 0x42
                    for i in 8..<20 { req[i] = UInt8.random(in: 0...255) }
                    let sent = req.withUnsafeBytes { rawPtr -> Int in
                        if target.ai_family == AF_INET6 {
                            return Darwin.sendto(fd, rawPtr.baseAddress, req.count, 0, target.ai_addr, target.ai_addrlen)
                        }
                        guard target.ai_family == AF_INET, let addr = target.ai_addr else { return -1 }
                        let ipv4 = UnsafeRawPointer(addr).assumingMemoryBound(to: sockaddr_in.self).pointee
                        var mapped = sockaddr_in6()
                        mapped.sin6_len = UInt8(size)
                        mapped.sin6_family = sa_family_t(AF_INET6)
                        mapped.sin6_port = ipv4.sin_port
                        var ip = ipv4.sin_addr.s_addr
                        withUnsafeMutableBytes(of: &mapped.sin6_addr) { bytes in
                            bytes[10] = 0xff; bytes[11] = 0xff
                            withUnsafeBytes(of: &ip) { ipv4Bytes in
                                for i in 0..<4 { bytes[12 + i] = ipv4Bytes[i] }
                            }
                        }
                        return withUnsafePointer(to: &mapped) {
                            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                                Darwin.sendto(fd, rawPtr.baseAddress, req.count, 0, $0, size)
                            }
                        }
                    }
                    if sent == req.count { txIds.append(req.subdata(in: 8..<20)) }
                }
            }
        }

        var mapped: [String] = []
        let deadline = CFAbsoluteTimeGetCurrent() + 0.85
        var recvBuf = [UInt8](repeating: 0, count: 512)
        while !txIds.isEmpty {
            let remMs = Int32((deadline - CFAbsoluteTimeGetCurrent()) * 1000.0)
            if remMs <= 0 { break }
            var pfd = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let rc = Darwin.poll(&pfd, 1, remMs)
            if rc <= 0 { break }
            while true {
                let n = Darwin.recvfrom(fd, &recvBuf, recvBuf.count, 0, nil, nil)
                if n <= 0 { break }
                let pkt = Data(recvBuf[0..<n])
                guard pkt.count >= 28 else { continue }
                let rxTx = pkt.subdata(in: 8..<20)
                guard let txIdx = txIds.firstIndex(of: rxTx) else { continue }
                txIds.remove(at: txIdx)
                if let addr = Self.parseStunXorMappedAddress(pkt) {
                    mapped.append(addr)
                }
            }
        }

        let mappedV4 = mapped.filter { !$0.hasPrefix("[") }
        let isSym = Set(mappedV4).count > 1
        var candidates = mapped
        if localPort > 0 {
            for endpoint in publicIpv6Candidates(port: localPort) {
                if !candidates.contains(endpoint) { candidates.append(endpoint) }
            }
        }
        return StunProbeResult(
            mappedAddrs: candidates,
            primaryMappedAddr: mappedV4.first ?? candidates.first,
            localPort: !candidates.isEmpty && localPort > 0 ? localPort : nil,
            isSymmetricNat: isSym
        )
    }

    private static func publicIpv6Candidates(port: UInt16) -> [String] {
        var interfaces: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&interfaces) == 0, let first = interfaces else { return [] }
        defer { freeifaddrs(first) }

        var endpoints: [String] = []
        var entry: UnsafeMutablePointer<ifaddrs>? = first
        while let interface = entry {
            let info = interface.pointee
            entry = info.ifa_next
            guard info.ifa_flags & UInt32(IFF_UP) != 0,
                  let address = info.ifa_addr, address.pointee.sa_family == sa_family_t(AF_INET6) else { continue }
            var ipv6 = UnsafeRawPointer(address).assumingMemoryBound(to: sockaddr_in6.self).pointee.sin6_addr
            // 2000::/3 is global unicast. Exclude link-local and private interface addresses.
            guard withUnsafeBytes(of: &ipv6, { ($0[0] & 0xe0) == 0x20 }) else { continue }
            var host = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
            guard inet_ntop(AF_INET6, &ipv6, &host, socklen_t(INET6_ADDRSTRLEN)) != nil else { continue }
            endpoints.append("[\(String(cString: host))]:\(port)")
        }
        return endpoints
    }

    static func probeStunPublicEndpoint(
        queue: DispatchQueue,
        completion: @escaping (String?) -> Void
    ) {
        probeStunMultiEndpoint(queue: queue) { res in
            completion(res.primaryMappedAddr)
        }
    }

    private static func parseStunXorMappedAddress(_ buf: Data) -> String? {
        guard buf.count >= 28,
              buf[0] == 0x01, buf[1] == 0x01,
              buf[4] == 0x21, buf[5] == 0x12, buf[6] == 0xA4, buf[7] == 0x42 else {
            return nil
        }
        var pos = 20
        while pos + 4 <= buf.count {
            let attrType = (UInt16(buf[pos]) << 8) | UInt16(buf[pos + 1])
            let attrLen = Int((UInt16(buf[pos + 2]) << 8) | UInt16(buf[pos + 3]))
            pos += 4
            guard pos + attrLen <= buf.count else { break }
            if attrType == 0x0020 && attrLen >= 8 && buf[pos + 1] == 0x01 {
                let xport = ((UInt16(buf[pos + 2]) << 8) | UInt16(buf[pos + 3])) ^ 0x2112
                let b0 = buf[pos + 4] ^ 0x21
                let b1 = buf[pos + 5] ^ 0x12
                let b2 = buf[pos + 6] ^ 0xA4
                let b3 = buf[pos + 7] ^ 0x42
                return "\(b0).\(b1).\(b2).\(b3):\(xport)"
            }
            if attrType == 0x0020 && attrLen == 20 && buf[pos + 1] == 0x02 {
                let port = ((UInt16(buf[pos + 2]) << 8) | UInt16(buf[pos + 3])) ^ 0x2112
                var address = in6_addr()
                withUnsafeMutableBytes(of: &address) { bytes in
                    for i in 0..<16 { bytes[i] = buf[pos + 4 + i] ^ buf[4 + i] }
                }
                var host = [CChar](repeating: 0, count: Int(INET6_ADDRSTRLEN))
                guard inet_ntop(AF_INET6, &address, &host, socklen_t(INET6_ADDRSTRLEN)) != nil else { return nil }
                return "[\(String(cString: host))]:\(port)"
            }
            pos += (attrLen + 3) & ~3
        }
        return nil
    }

    // MARK: - Pure Swift MQTT 3.1.1 over URLSessionWebSocketTask

    private let session = URLSession(configuration: .ephemeral)

    func fetchHostBeaconAndSendPunch(
        hostEd25519Pub: Data,
        deviceCode: String,
        clientId: String,
        clientCandidates: [String],
        clientSymmetric: Bool = false,
        brokerUrl: String = defaultEmqxUrl,
        completion: @escaping (SignalEndpointBeacon?) -> Void
    ) {
        guard let url = URL(string: brokerUrl) else {
            completion(nil)
            return
        }
        let topic = Self.deriveHiddenTopic(hostEd25519Pub: hostEd25519Pub, deviceCode: deviceCode)
        let punchTopic = "\(topic)/punch"
        var req = URLRequest(url: url)
        req.setValue("mqtt", forHTTPHeaderField: "Sec-WebSocket-Protocol")

        let task = session.webSocketTask(with: req)
        task.resume()

        let completionLock = NSLock()
        var completed = false
        let finishOnce: (SignalEndpointBeacon?) -> Void = { beacon in
            completionLock.lock()
            let shouldComplete = !completed
            completed = true
            completionLock.unlock()
            guard shouldComplete else { return }
            task.cancel(with: .normalClosure, reason: nil)
            completion(beacon)
        }

        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 5.0) {
            finishOnce(nil)
        }

        let connectPkt = Self.buildMqttConnect(clientId: "strata-ios-\(UInt32.random(in: 10000...99999))")
        let subPkt = Self.buildMqttSubscribe(packetId: 1, topic: topic)

        task.send(.data(connectPkt)) { err in
            if err != nil { finishOnce(nil); return }
            task.receive { result in
                guard case .success(.data(let ack)) = result,
                      ack.count == 4, ack[0] == 0x20, ack[1] == 2,
                      ack[2] == 0, ack[3] == 0 else {
                    finishOnce(nil)
                    return
                }
                task.send(.data(subPkt)) { err2 in
                    if err2 != nil { finishOnce(nil); return }
                    // Simultaneously publish encrypted punch offer if we have candidate endpoints
                    if !clientCandidates.isEmpty {
                        let offer = SignalPunchOffer(
                            clientId: clientId,
                            clientCandidates: clientCandidates,
                            clientSymmetric: clientSymmetric,
                            timestampUnix: UInt64(Date().timeIntervalSince1970)
                        )
                        if let env = Self.sealClientPunchOffer(
                            hostEd25519Pub: hostEd25519Pub,
                            deviceCode: deviceCode,
                            offer: offer
                        ), let json = try? JSONEncoder().encode(env) {
                            let pubPkt = Self.buildMqttPublish(topic: punchTopic, payload: json, retain: false)
                            task.send(.data(pubPkt)) { error in
                                if error == nil {
                                    Self.readLoop(task: task, hostPub: hostEd25519Pub, deviceCode: deviceCode, completion: finishOnce)
                                } else {
                                    finishOnce(nil)
                                }
                            }
                            return
                        }
                    }
                    Self.readLoop(task: task, hostPub: hostEd25519Pub, deviceCode: deviceCode, completion: finishOnce)
                }
            }
        }
    }

    func fetchHostBeaconViaEmqx(
        hostEd25519Pub: Data,
        deviceCode: String,
        brokerUrl: String = defaultEmqxUrl,
        completion: @escaping (SignalEndpointBeacon?) -> Void
    ) {
        fetchHostBeaconAndSendPunch(
            hostEd25519Pub: hostEd25519Pub,
            deviceCode: deviceCode,
            clientId: "strata-ios",
            clientCandidates: [],
            brokerUrl: brokerUrl,
            completion: completion
        )
    }

    func cancel() {
        session.invalidateAndCancel()
    }

    deinit { session.invalidateAndCancel() }

    private static func readLoop(
        task: URLSessionWebSocketTask,
        hostPub: Data,
        deviceCode: String,
        completion: @escaping (SignalEndpointBeacon?) -> Void
    ) {
        task.receive { result in
            switch result {
            case .failure:
                completion(nil)
            case .success(let msg):
                if case .data(let raw) = msg,
                   let payload = Self.extractMqttPublishPayload(raw),
                   let env = try? JSONDecoder().decode(EncryptedSignalEnvelope.self, from: payload),
                   let beacon = Self.openBeacon(hostEd25519Pub: hostPub, deviceCode: deviceCode, envelope: env) {
                    completion(beacon)
                    return
                }
                Self.readLoop(task: task, hostPub: hostPub, deviceCode: deviceCode, completion: completion)
            }
        }
    }

    private static func encodeRemainingLength(_ length: Int) -> Data {
        var len = length
        var out = Data()
        repeat {
            var byte = UInt8(len % 128)
            len /= 128
            if len > 0 { byte |= 0x80 }
            out.append(byte)
        } while len > 0
        return out
    }

    private static func buildMqttConnect(clientId: String) -> Data {
        var body = Data([0x00, 0x04, 0x4D, 0x51, 0x54, 0x54, 0x04, 0x02, 0x00, 0x1E])
        let cid = Data(clientId.utf8)
        body.append(UInt8((cid.count >> 8) & 0xFF))
        body.append(UInt8(cid.count & 0xFF))
        body.append(cid)
        var pkt = Data([0x10])
        pkt.append(encodeRemainingLength(body.count))
        pkt.append(body)
        return pkt
    }

    private static func buildMqttSubscribe(packetId: UInt16, topic: String) -> Data {
        var body = Data()
        body.append(UInt8((packetId >> 8) & 0xFF))
        body.append(UInt8(packetId & 0xFF))
        let tb = Data(topic.utf8)
        body.append(UInt8((tb.count >> 8) & 0xFF))
        body.append(UInt8(tb.count & 0xFF))
        body.append(tb)
        body.append(0x00)
        var pkt = Data([0x82])
        pkt.append(encodeRemainingLength(body.count))
        pkt.append(body)
        return pkt
    }

    private static func buildMqttPublish(topic: String, payload: Data, retain: Bool) -> Data {
        var body = Data()
        let tb = Data(topic.utf8)
        body.append(UInt8((tb.count >> 8) & 0xFF))
        body.append(UInt8(tb.count & 0xFF))
        body.append(tb)
        body.append(payload)
        let header: UInt8 = retain ? 0x31 : 0x30
        var pkt = Data([header])
        pkt.append(encodeRemainingLength(body.count))
        pkt.append(body)
        return pkt
    }

    private static func extractMqttPublishPayload(_ raw: Data) -> Data? {
        guard raw.count >= 4, (raw[raw.startIndex] & 0xF0) == 0x30 else { return nil }
        let qos = (raw[raw.startIndex] >> 1) & 0x03
        var idx = raw.startIndex + 1
        while idx < raw.endIndex {
            let b = raw[idx]
            idx += 1
            if (b & 0x80) == 0 { break }
        }
        guard idx + 2 <= raw.endIndex else { return nil }
        let topicLen = (Int(raw[idx]) << 8) | Int(raw[idx + 1])
        idx += 2 + topicLen
        if qos > 0 { idx += 2 }
        guard idx <= raw.endIndex else { return nil }
        return raw.subdata(in: idx..<raw.endIndex)
    }
}
