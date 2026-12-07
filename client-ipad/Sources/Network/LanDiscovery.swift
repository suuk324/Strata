import Combine
import Foundation
import Network

struct DiscoveredHost: Identifiable, Equatable {
    let id: String
    let deviceCode: String
    let name: String
    let ip: String
    let candidateIps: [String]
    let macAddress: String?
    let mediaPort: UInt16
    let gpuName: String
    let resolution: String
    let identityFingerprint: String
    var lastSeen: Date
}

/// Free-Apple-ID-compatible LAN Discovery using Apple's native Bonjour `NWBrowser`
/// (`_lumadesk._udp`, declared in `Info.plist` `NSBonjourServices` — zero paid multicast entitlement!).
/// Stage 1 Fix (B2): Reads `lan_ips` / `ipv6_addrs` / `mesh_ips` / `mac` directly from Bonjour TXT
/// records immediately without fragile connectionless UDP reverse-resolution, and preserves `%en0`
/// scope on link-local IPv6 addresses when falling back to NWConnection resolution.
final class LanDiscoveryService: ObservableObject {
    enum BrowseStatus: Equatable {
        case checking, ready, localNetworkDenied, unavailable
    }

    @Published var discoveredHosts: [DiscoveredHost] = []
    @Published private(set) var browseStatus: BrowseStatus = .checking

    var localNetworkDeniedHint: Bool { browseStatus == .localNetworkDenied }

    private var browser: NWBrowser?
    private let queue = DispatchQueue(label: "com.lumadesk.bonjour", qos: .utility)
    private var activeResolvers: [String: NWConnection] = [:]

    func start() {
        queue.async { [weak self] in
            guard let self, self.browser == nil else { return }
            self.startBonjour()
        }
    }

    func stop() {
        queue.async { [weak self] in
            self?.browser?.cancel()
            self?.browser = nil
            self?.publishBrowseStatus(.checking)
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
        publishBrowseStatus(.checking)
        let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(type: "_lumadesk._udp", domain: nil)
        let params = NWParameters.udp
        params.includePeerToPeer = true
        let b = NWBrowser(for: descriptor, using: params)

        b.stateUpdateHandler = { [weak self, weak b] state in
            guard let self, let b, self.browser === b else { return }
            switch state {
            case .ready:
                self.publishBrowseStatus(.ready)
            case .waiting(let error), .failed(let error):
                if case .dns(let code) = error, code == -65570 {
                    self.publishBrowseStatus(.localNetworkDenied)
                } else {
                    self.publishBrowseStatus(.unavailable)
                }
            default:
                break
            }
        }

        b.browseResultsChangedHandler = { [weak self] results, changes in
            guard let self = self else { return }
            var currentIds = Set<String>()
            for res in results {
                if case .bonjour(let record) = res.metadata,
                   let hid = record.dictionary["host_id"], !hid.isEmpty {
                    currentIds.insert(hid)
                } else {
                    currentIds.insert(res.endpoint.debugDescription)
                }
                self.handleBonjourResult(res)
            }
            for change in changes {
                if case .removed(let oldRes) = change {
                    let removedId: String
                    if case .bonjour(let record) = oldRes.metadata,
                       let hid = record.dictionary["host_id"], !hid.isEmpty {
                        removedId = hid
                    } else {
                        removedId = oldRes.endpoint.debugDescription
                    }
                    DispatchQueue.main.async {
                        self.discoveredHosts.removeAll { $0.id == removedId }
                    }
                }
            }
            DispatchQueue.main.async {
                let cutoff = Date().addingTimeInterval(-10)
                self.discoveredHosts.removeAll { h in
                    !currentIds.contains(h.id) && h.lastSeen < cutoff
                }
            }
        }
        self.browser = b
        b.start(queue: queue)
    }

    private func publishBrowseStatus(_ status: BrowseStatus) {
        DispatchQueue.main.async { [weak self] in
            self?.browseStatus = status
        }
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
        let macAddr = txt["mac"]?.isEmpty == false ? txt["mac"] : nil

        // Parse direct TXT IP lists first (avoids broken UDP .service resolution on iOS)
        var candidates: [String] = []
        for key in ["lan_ips", "ipv6_addrs", "mesh_ips"] {
            if let raw = txt[key] {
                for item in raw.split(separator: ",").map({ String($0).trimmingCharacters(in: .whitespaces) }) {
                    if !item.isEmpty && item != "127.0.0.1" && !candidates.contains(item) {
                        candidates.append(item)
                    }
                }
            }
        }

        if let primaryIp = candidates.first {
            let discovered = DiscoveredHost(
                id: hostId,
                deviceCode: deviceCode,
                name: hostName,
                ip: primaryIp,
                candidateIps: candidates,
                macAddress: macAddr,
                mediaPort: mediaPort,
                gpuName: gpu,
                resolution: resText,
                identityFingerprint: idFp,
                lastSeen: Date()
            )
            publishDiscovered(discovered)
            return
        }

        // Legacy fallback: resolve Bonjour endpoint via short-lived NWConnection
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
                        candidateIps: [ipStr],
                        macAddress: macAddr,
                        mediaPort: resolvedPort,
                        gpuName: gpu,
                        resolution: resText,
                        identityFingerprint: idFp,
                        lastSeen: Date()
                    )
                    self.publishDiscovered(discovered)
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

    private func publishDiscovered(_ discovered: DiscoveredHost) {
        DispatchQueue.main.async {
            if let idx = self.discoveredHosts.firstIndex(where: { $0.id == discovered.id }) {
                self.discoveredHosts[idx] = discovered
            } else {
                self.discoveredHosts.append(discovered)
            }
        }
    }

    private static func cleanHostString(_ host: NWEndpoint.Host) -> String {
        switch host {
        case .ipv4(let addr):
            return "\(addr)".components(separatedBy: "%").first ?? "\(addr)"
        case .ipv6(let addr):
            let raw = "\(addr)"
            // Preserve `%en0` interface scope for link-local fe80:: addresses so iOS can route them!
            if raw.lowercased().hasPrefix("fe80:") {
                return raw
            }
            return raw.components(separatedBy: "%").first ?? raw
        case .name(let name, _):
            return name
        @unknown default:
            return "\(host)"
        }
    }
}
