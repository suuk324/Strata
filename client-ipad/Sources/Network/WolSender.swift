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
        if let ip = lastKnownIp {
            let octets = ip.split(separator: ".")
            if octets.count == 4 {
                targets.append("\(octets[0]).\(octets[1]).\(octets[2]).255")
            }
            if !ip.isEmpty {
                targets.append(ip)
            }
        }
        if targets.isEmpty {
            targets.append("255.255.255.255")
        }

        let queue = DispatchQueue(label: "com.strata.wol", qos: .userInitiated)
        for host in targets {
            for port: UInt16 in [9, 7] {
                let ep = NWEndpoint.hostPort(
                    host: NWEndpoint.Host(host),
                    port: NWEndpoint.Port(rawValue: port) ?? 9
                )
                let conn = NWConnection(to: ep, using: .udp)
                conn.stateUpdateHandler = { st in
                    if case .ready = st {
                        for _ in 0..<3 {
                            conn.send(content: magic, completion: .idempotent)
                        }
                        queue.asyncAfter(deadline: .now() + 0.3) { conn.cancel() }
                    } else if case .failed = st {
                        conn.cancel()
                    }
                }
                conn.start(queue: queue)
            }
        }

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
            completion(true, "已向 \(macString.uppercased()) 发送局域网唤醒包（WOL），请等待电脑开机")
        }
    }
}
