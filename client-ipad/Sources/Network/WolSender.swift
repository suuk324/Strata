import Foundation
import Network

/// Pure-Swift Wake-on-LAN (WOL) 102-byte Magic Packet Sender (zero third-party dependencies).
/// Sends 6×0xFF + 16×MAC over UDP port 9 (and port 7) to wake sleeping/powered-off LAN PCs.
enum WolSender {
    static func parseMacBytes(_ macString: String) -> [UInt8]? {
        let cleaned = macString
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .replacingOccurrences(of: "-", with: ":")
        let parts = cleaned.split(separator: ":")
        guard parts.count == 6 else { return nil }
        var bytes: [UInt8] = []
        bytes.reserveCapacity(6)
        for p in parts {
            guard p.count == 2, let b = UInt8(p, radix: 16) else { return nil }
            bytes.append(b)
        }
        return bytes
    }

    static func buildMagicPacket(macBytes: [UInt8]) -> Data {
        var data = Data(capacity: 102)
        data.append(contentsOf: [UInt8](repeating: 0xFF, count: 6))
        for _ in 0..<16 {
            data.append(contentsOf: macBytes)
        }
        return data
    }

    /// Computes a directed subnet broadcast address from a known LAN IPv4 (e.g. `192.168.1.42` -> `192.168.1.255`)
    /// and sends magic packets to both the subnet broadcast and the host's last IP on UDP 9 & 7.
    static func sendMagicPacket(macString: String, lastKnownIp: String?, completion: @escaping (Bool, String) -> Void) {
        guard let macBytes = parseMacBytes(macString) else {
            DispatchQueue.main.async {
                completion(false, "MAC 地址格式无效（示例：AA:BB:CC:DD:EE:FF）")
            }
            return
        }
        let magic = buildMagicPacket(macBytes: macBytes)
        var targets: [String] = []
        if let ip = lastKnownIp?.trimmingCharacters(in: .whitespacesAndNewlines), !ip.isEmpty {
            let cleanIp = ip
                .trimmingCharacters(in: CharacterSet(charactersIn: "[]"))
                .components(separatedBy: ":").count == 2
                ? String(ip.split(separator: ":").first ?? Substring(ip))
                : ip
            let octets = cleanIp.split(separator: ".")
            if octets.count == 4 {
                targets.append("\(octets[0]).\(octets[1]).\(octets[2]).255")
                targets.append(cleanIp)
            } else if cleanIp.contains(":") {
                // IPv6 host: also target link-local all-nodes multicast alongside LAN broadcast
                targets.append("ff02::1")
            }
        }
        if !targets.contains("255.255.255.255") {
            targets.append("255.255.255.255")
        }

        let queue = DispatchQueue(label: "com.strata.wol", qos: .userInitiated)
        var connections: [NWConnection] = []
        var succeeded = false
        var lastError: String?

        for host in targets {
            for port: UInt16 in [9, 7] {
                let endpoint = NWEndpoint.hostPort(
                    host: NWEndpoint.Host(host), port: NWEndpoint.Port(rawValue: port) ?? 9
                )
                let connection = NWConnection(to: endpoint, using: .udp)
                connections.append(connection)
                connection.stateUpdateHandler = { [weak connection] state in
                    switch state {
                    case .ready:
                        for _ in 0..<3 {
                            connection?.send(content: magic, completion: .contentProcessed { error in
                                if let error = error { lastError = error.localizedDescription }
                                else { succeeded = true }
                            })
                        }
                    case .failed(let error):
                        lastError = error.localizedDescription
                    default:
                        break
                    }
                }
                connection.start(queue: queue)
            }
        }

        queue.asyncAfter(deadline: .now() + 0.65) {
            for connection in connections {
                connection.stateUpdateHandler = nil
                connection.cancel()
            }
            let ok = succeeded
            let error = lastError ?? "网络未就绪或缺少本地网络权限"
            DispatchQueue.main.async {
                if ok {
                    completion(true, "已向 \(macString.uppercased()) 发送局域网唤醒包（需电脑插网线通电且已在 BIOS 与网卡启用 Wake-on-LAN）")
                } else {
                    completion(false, "发送唤醒包失败（\(error)）")
                }
            }
        }
    }
}
