import Foundation
import Network

struct DiscoveredHost: Identifiable, Equatable {
    let id: String
    let deviceCode: String
    let name: String
    let ip: String
    let mediaPort: UInt16
    let gpuName: String
    let resolution: String
    let identityFingerprint: String
    var lastSeen: Date
}

/// Free-Apple-ID-compatible LAN Discovery using Apple's native Bonjour `NWBrowser`
/// (`_lumadesk._udp`, declared in `Info.plist` `NSBonjourServices` — zero paid multicast entitlement!).
final class LanDiscoveryService: ObservableObject {
    @Published var discoveredHosts: [DiscoveredHost] = []

    private var browser: NWBrowser?
    private let queue = DispatchQueue(label: "com.lumadesk.bonjour", qos: .utility)
    private var activeResolvers: [String: NWConnection] = [:]

    func start() {
        queue.async { [weak self] in
            self?.startBonjour()
        }
    }

    func stop() {
        queue.async { [weak self] in
            self?.browser?.cancel()
            self?.browser = nil
            self?.activeResolvers.values.forEach { $0.cancel() }
            self?.activeResolvers.removeAll()
        }
    }

    func probeNow() {
        stop()
        queue.asyncAfter(deadline: .now() + 0.15) { [weak self] in
            self?.startBonjour()
        }
    }

    private func startBonjour() {
        browser?.cancel()
        let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(type: "_lumadesk._udp", domain: nil)
        let params = NWParameters.udp
        params.includePeerToPeer = true
        let b = NWBrowser(for: descriptor, using: params)

        b.browseResultsChangedHandler = { [weak self] results, _ in
            guard let self = self else { return }
            for res in results {
                self.handleBonjourResult(res)
            }
        }
        b.start(queue: queue)
        self.browser = b
    }

    private func handleBonjourResult(_ result: NWBrowser.Result) {
        var txt: [String: String] = [:]
        if case .bonjour(let record) = result.metadata {
            for (k, v) in record.dictionary {
                txt[k] = v
            }
        }

        let hostId = txt["host_id"] ?? result.endpoint.debugDescription
        let deviceCode = txt["device_code"] ?? ""
        let hostName = txt["host_name"] ?? "Windows PC"
        let gpu = txt["gpu"] ?? "Windows GPU"
        let resText = txt["res"] ?? "1920x1080"
        let idFp = txt["id_fp"] ?? ""
        let mediaPort = UInt16(txt["media_port"] ?? "") ?? LumaConstants.defaultMediaPort

        // Resolve the Bonjour UDP endpoint to an IP + Port via a short-lived NWConnection
        if activeResolvers[hostId] != nil { return }
        let conn = NWConnection(to: result.endpoint, using: .udp)
        activeResolvers[hostId] = conn

        conn.stateUpdateHandler = { [weak self] st in
            guard let self = self else { return }
            switch st {
            case .ready:
                if let remote = conn.currentPath?.remoteEndpoint,
                   case .hostPort(let host, let port) = remote {
                    let ipStr = Self.cleanHostString(host)
                    let resolvedPort = port.rawValue > 0 ? port.rawValue : mediaPort
                    let discovered = DiscoveredHost(
                        id: hostId,
                        deviceCode: deviceCode,
                        name: hostName,
                        ip: ipStr,
                        mediaPort: resolvedPort,
                        gpuName: gpu,
                        resolution: resText,
                        identityFingerprint: idFp,
                        lastSeen: Date()
                    )
                    DispatchQueue.main.async {
                        if let idx = self.discoveredHosts.firstIndex(where: { $0.id == discovered.id }) {
                            self.discoveredHosts[idx] = discovered
                        } else {
                            self.discoveredHosts.append(discovered)
                        }
                    }
                }
                conn.cancel()
                self.activeResolvers.removeValue(forKey: hostId)
            case .failed, .cancelled:
                self.activeResolvers.removeValue(forKey: hostId)
            default:
                break
            }
        }
        conn.start(queue: queue)
    }

    private static func cleanHostString(_ host: NWEndpoint.Host) -> String {
        switch host {
        case .ipv4(let addr):
            return "\(addr)".components(separatedBy: "%").first ?? "\(addr)"
        case .ipv6(let addr):
            return "\(addr)".components(separatedBy: "%").first ?? "\(addr)"
        case .name(let name, _):
            return name
        @unknown default:
            return "\(host)"
        }
    }
}
