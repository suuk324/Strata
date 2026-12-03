import CryptoKit
import Foundation
import Network

struct SignalEndpointBeacon: Codable {
    let deviceCode: String
    let hostName: String
    let mediaPort: UInt16
    let ipv6Addrs: [String]
    let stunPublicAddr: String?
    let lanIpv4s: [String]
    let timestampUnix: UInt64

    enum CodingKeys: String, CodingKey {
        case deviceCode = "device_code"
        case hostName = "host_name"
        case mediaPort = "media_port"
        case ipv6Addrs = "ipv6_addrs"
        case stunPublicAddr = "stun_public_addr"
        case lanIpv4s = "lan_ipv4s"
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

/// Zero-dependency pure-Swift WAN Signaling & STUN Client (V5 M5):
/// - ~120 lines of pure MQTT 3.1.1 over `URLSessionWebSocketTask` (`wss://broker-cn.emqx.io:8084/mqtt`)
/// - Hidden HMAC-SHA256 topic derivation matching Rust `derive_hidden_topic` bit-for-bit
/// - End-to-end AES-256-GCM + Ed25519 signature verification + ±30s replay rejection
/// - Also supports self-hosted Cloudflare Workers Durable Object WebSocket URLs
final class WanSignalingClient {
    static let defaultEmqxUrl = "wss://broker-cn.emqx.io:8084/mqtt"

    static func deriveHiddenTopic(hostEd25519Pub: Data, deviceCode: String) -> String {
        let key = SymmetricKey(data: hostEd25519Pub)
        let mac = HMAC<SHA256>.authenticationCode(for: Data("topic:\(deviceCode)".utf8), using: key)
        return "lumadesk/v2/" + Data(mac.prefix(12)).hexString
    }

    static func openBeacon(
        hostEd25519Pub: Data,
        deviceCode: String,
        envelope: EncryptedSignalEnvelope
    ) -> SignalEndpointBeacon? {
        let now = UInt64(Date().timeIntervalSince1970)
        guard abs(Int64(now) - Int64(envelope.ts)) <= 30,
              let ct = Data(base64Encoded: envelope.ctB64),
              let sig = Data(base64Encoded: envelope.sigB64),
              let pubKey = try? Curve25519.Signing.PublicKey(rawRepresentation: hostEd25519Pub),
              pubKey.isValidSignature(sig, for: ct) else {
            return nil
        }

        var hasher = SHA256()
        hasher.update(data: Data("lumadesk-signal-v2:".utf8))
        hasher.update(data: hostEd25519Pub)
        hasher.update(data: Data(deviceCode.utf8))
        let key = SymmetricKey(data: Data(hasher.finalize()))
        let cipher = SessionCipher(key: key)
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
        return try? JSONDecoder().decode(SignalEndpointBeacon.self, from: pt)
    }

    // MARK: - Pure Swift MQTT 3.1.1 over URLSessionWebSocketTask

    private var wsTask: URLSessionWebSocketTask?
    private let session = URLSession(configuration: .ephemeral)

    func fetchHostBeaconViaEmqx(
        hostEd25519Pub: Data,
        deviceCode: String,
        brokerUrl: String = defaultEmqxUrl,
        completion: @escaping (SignalEndpointBeacon?) -> Void
    ) {
        guard let url = URL(string: brokerUrl) else {
            completion(nil)
            return
        }
        let topic = Self.deriveHiddenTopic(hostEd25519Pub: hostEd25519Pub, deviceCode: deviceCode)
        var req = URLRequest(url: url)
        req.setValue("mqtt", forHTTPHeaderField: "Sec-WebSocket-Protocol")

        let task = session.webSocketTask(with: req)
        self.wsTask = task
        task.resume()

        let connectPkt = Self.buildMqttConnect(clientId: "ld-ios-\(UInt32.random(in: 10000...99999))")
        let subPkt = Self.buildMqttSubscribe(packetId: 1, topic: topic)

        task.send(.data(connectPkt)) { [weak self] err in
            if err != nil { completion(nil); return }
            task.send(.data(subPkt)) { err2 in
                if err2 != nil { completion(nil); return }
                self?.readLoop(task: task, hostPub: hostEd25519Pub, deviceCode: deviceCode, completion: completion)
            }
        }
    }

    func cancel() {
        wsTask?.cancel(with: .normalClosure, reason: nil)
        wsTask = nil
    }

    private func readLoop(
        task: URLSessionWebSocketTask,
        hostPub: Data,
        deviceCode: String,
        completion: @escaping (SignalEndpointBeacon?) -> Void
    ) {
        task.receive { [weak self] result in
            switch result {
            case .failure:
                completion(nil)
            case .success(let msg):
                if case .data(let raw) = msg,
                   let payload = Self.extractMqttPublishPayload(raw),
                   let env = try? JSONDecoder().decode(EncryptedSignalEnvelope.self, from: payload),
                   let beacon = Self.openBeacon(hostEd25519Pub: hostPub, deviceCode: deviceCode, envelope: env) {
                    self?.cancel()
                    completion(beacon)
                    return
                }
                self?.readLoop(task: task, hostPub: hostPub, deviceCode: deviceCode, completion: completion)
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
