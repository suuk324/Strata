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
    var ed25519Hex: String? = nil
    var os: String = "Windows"
    var lanIps: [String] = []
    var ipv6Addrs: [String] = []
    var meshIps: [String] = []
    var isUsb: Bool = false
    var lastSeen: Date

    func toLanPeerDictionary() -> [String: Any] {
        var dict: [String: Any] = [
            "device_id": id,
            "device_code": deviceCode,
            "host_name": name,
            "os": os,
            "gpu_name": gpuName,
            "resolution": resolution,
            "lan_ips": lanIps.isEmpty ? candidateIps.filter { !$0.contains(":") } : lanIps,
            "ipv6_addrs": ipv6Addrs.isEmpty ? candidateIps.filter { $0.contains(":") } : ipv6Addrs,
            "mesh_ips": meshIps,
            "media_port": mediaPort,
            "is_usb": isUsb,
            "id_fp": identityFingerprint,
        ]
        if let macAddress, !macAddress.isEmpty {
            dict["mac_addr"] = macAddress
        }
        if let ed25519Hex, !ed25519Hex.isEmpty {
            dict["ed25519_hex"] = ed25519Hex
        }
        return dict
    }
}

/// Native Bonjour discovery via Apple `NWBrowser` on both `_strata-remote._udp` (v5) and
/// `_lumadesk._udp` (rich host metadata), merging TXT fields + endpoint IPs and injecting
/// discovered offline/USB peers directly into `strata-core-ffi`.
final class LanDiscoveryService: ObservableObject {
    enum BrowseStatus: Equatable {
        case checking, ready, localNetworkDenied, unavailable
    }

    @Published var discoveredHosts: [DiscoveredHost] = []
    @Published private(set) var browseStatus: BrowseStatus = .checking

    var localNetworkDeniedHint: Bool { browseStatus == .localNetworkDenied }
    var onPeerInjected: (([String: Any]) -> Void)?
    var onPeerRemoved: ((String) -> Void)?

    private var browsers: [NWBrowser] = []
    private let queue = DispatchQueue(label: "com.strata.bonjour", qos: .utility)
    private var activeResolvers: [String: NWConnection] = [:]
    private var rawByServiceKey: [String: DiscoveredHost] = [:]
    private var mergedById: [String: DiscoveredHost] = [:]

    func start() {
        queue.async { [weak self] in
            guard let self, self.browsers.isEmpty else { return }
            self.startBonjour()
        }
    }

    func stop() {
        queue.async { [weak self] in
            guard let self else { return }
            self.browsers.forEach { $0.cancel() }
            self.browsers.removeAll()
            self.activeResolvers.values.forEach { $0.cancel() }
            self.activeResolvers.removeAll()
            self.rawByServiceKey.removeAll()
        }
    }

    func probeNow() {
        queue.async { [weak self] in
            guard let self else { return }
            self.browsers.forEach { $0.cancel() }
            self.browsers.removeAll()
            self.startBonjour()
        }
    }

    private func startBonjour() {
        for serviceType in ["_strata-remote._udp", "_lumadesk._udp"] {
            let params = NWParameters()
            params.includePeerToPeer = true
            let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(type: serviceType, domain: nil)
            let b = NWBrowser(for: descriptor, using: params)
            b.stateUpdateHandler = { [weak self] state in
                guard let self else { return }
                switch state {
                case .ready:
                    self.publishBrowseStatus(.ready)
                case .failed(let err):
                    if case .dns(let code) = err, code == -65570 {
                        self.publishBrowseStatus(.localNetworkDenied)
                    } else {
                        self.publishBrowseStatus(.unavailable)
                    }
                    self.queue.asyncAfter(deadline: .now() + 3.0) { [weak self] in
                        guard let self, self.browsers.contains(where: { $0 === b }) else { return }
                        self.probeNow()
                    }
                case .waiting(let err):
                    if case .dns(let code) = err, code == -65570 {
                        self.publishBrowseStatus(.localNetworkDenied)
                    }
                default:
                    break
                }
            }
            b.browseResultsChangedHandler = { [weak self] results, changes in
                guard let self else { return }
                self.publishBrowseStatus(.ready)
                for change in changes {
                    switch change {
                    case .removed(let old):
                        let key = "\(serviceType)|\(old.endpoint.debugDescription)"
                        if let dropped = self.rawByServiceKey.removeValue(forKey: key) {
                            self.rebuildAndNotify(removedCandidateId: dropped.id)
                        }
                    default:
                        break
                    }
                }
                for r in results {
                    self.handleBonjourResult(r, serviceType: serviceType)
                }
            }
            b.start(queue: queue)
            browsers.append(b)
        }
    }

    private func publishBrowseStatus(_ status: BrowseStatus) {
        DispatchQueue.main.async { [weak self] in
            self?.browseStatus = status
        }
    }

    private func handleBonjourResult(_ result: NWBrowser.Result, serviceType: String) {
        var txt: [String: String] = [:]
        if case .bonjour(let record) = result.metadata {
            for (k, v) in record.dictionary {
                txt[k] = v
            }
        }

        let serviceKey = "\(serviceType)|\(result.endpoint.debugDescription)"
        let hostId = nonEmpty(txt["device_id"]) ?? nonEmpty(txt["host_id"]) ?? result.endpoint.debugDescription
        let deviceCode = txt["device_code"] ?? ""
        let endpointName: String = {
            if case .service(let name, _, _, _) = result.endpoint { return name }
            return "Windows PC"
        }()
        let hostName = nonEmpty(txt["host_name"]) ?? endpointName
        let gpu = nonEmpty(txt["gpu"]) ?? ""
        let resText = nonEmpty(txt["res"]) ?? ""
        let osName = nonEmpty(txt["os"]) ?? "Windows"
        let idFp = txt["id_fp"] ?? ""
        let edHex = nonEmpty(txt["ed25519"])
        let mediaPort = UInt16(txt["media_port"] ?? "") ?? LumaConstants.defaultMediaPort
        let macAddr = nonEmpty(txt["mac"])

        let lanIps = splitIps(txt["lan_ips"])
        let ipv6Addrs = splitIps(txt["ipv6_addrs"])
        let meshIps = splitIps(txt["mesh_ips"])
        let candidates = lanIps + ipv6Addrs + meshIps
        let isUsb = candidates.contains { $0.hasPrefix("169.254.") || $0.hasPrefix("172.20.10.") }

        if let primaryIp = candidates.first {
            let entry = DiscoveredHost(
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
                ed25519Hex: edHex,
                os: osName,
                lanIps: lanIps,
                ipv6Addrs: ipv6Addrs,
                meshIps: meshIps,
                isUsb: isUsb,
                lastSeen: Date()
            )
            rawByServiceKey[serviceKey] = entry
            rebuildAndNotify(removedCandidateId: nil)
            return
        }

        // Resolve via NWConnection when _strata-remote._udp advertises without explicit TXT IPs
        guard activeResolvers[serviceKey] == nil else { return }
        let conn = NWConnection(to: result.endpoint, using: .udp)
        activeResolvers[serviceKey] = conn
        conn.stateUpdateHandler = { [weak self] st in
            guard let self else { return }
            switch st {
            case .ready:
                if let path = conn.currentPath,
                   case .hostPort(let nwHost, let nwPort) = path.remoteEndpoint {
                    let ip = Self.cleanHostString(nwHost)
                    let portVal = nwPort.rawValue > 0 ? nwPort.rawValue : mediaPort
                    let isV6 = ip.contains(":")
                    let usb = ip.hasPrefix("169.254.") || ip.hasPrefix("172.20.10.")
                    let entry = DiscoveredHost(
                        id: hostId,
                        deviceCode: deviceCode,
                        name: hostName,
                        ip: ip,
                        candidateIps: [ip],
                        macAddress: macAddr,
                        mediaPort: portVal,
                        gpuName: gpu,
                        resolution: resText,
                        identityFingerprint: idFp,
                        ed25519Hex: edHex,
                        os: osName,
                        lanIps: isV6 ? [] : [ip],
                        ipv6Addrs: isV6 ? [ip] : [],
                        meshIps: [],
                        isUsb: usb,
                        lastSeen: Date()
                    )
                    self.rawByServiceKey[serviceKey] = entry
                    self.rebuildAndNotify(removedCandidateId: nil)
                }
                conn.cancel()
                self.activeResolvers.removeValue(forKey: serviceKey)
            case .failed, .cancelled:
                self.activeResolvers.removeValue(forKey: serviceKey)
            default:
                break
            }
        }
        conn.start(queue: queue)
    }

    private func rebuildAndNotify(removedCandidateId: String?) {
        var nextMerged: [String: DiscoveredHost] = [:]
        for item in rawByServiceKey.values {
            if let existing = nextMerged[item.id] {
                let mergedLan = uniqueAppend(existing.lanIps, item.lanIps)
                let mergedV6 = uniqueAppend(existing.ipv6Addrs, item.ipv6Addrs)
                let mergedMesh = uniqueAppend(existing.meshIps, item.meshIps)
                let all = mergedLan + mergedV6 + mergedMesh
                nextMerged[item.id] = DiscoveredHost(
                    id: item.id,
                    deviceCode: nonEmpty(existing.deviceCode) ?? item.deviceCode,
                    name: existing.name == "Windows PC" ? item.name : existing.name,
                    ip: all.first ?? existing.ip,
                    candidateIps: all.isEmpty ? existing.candidateIps : all,
                    macAddress: existing.macAddress ?? item.macAddress,
                    mediaPort: existing.mediaPort != LumaConstants.defaultMediaPort ? existing.mediaPort : item.mediaPort,
                    gpuName: nonEmpty(existing.gpuName) ?? item.gpuName,
                    resolution: nonEmpty(existing.resolution) ?? item.resolution,
                    identityFingerprint: nonEmpty(existing.identityFingerprint) ?? item.identityFingerprint,
                    ed25519Hex: existing.ed25519Hex ?? item.ed25519Hex,
                    os: item.os,
                    lanIps: mergedLan,
                    ipv6Addrs: mergedV6,
                    meshIps: mergedMesh,
                    isUsb: existing.isUsb || item.isUsb,
                    lastSeen: max(existing.lastSeen, item.lastSeen)
                )
            } else {
                nextMerged[item.id] = item
            }
        }

        if let removedCandidateId, nextMerged[removedCandidateId] == nil {
            let removeCb = onPeerRemoved
            DispatchQueue.main.async {
                removeCb?(removedCandidateId)
            }
        }

        mergedById = nextMerged
        let list = Array(nextMerged.values).sorted { $0.name < $1.name }
        let injectCb = onPeerInjected
        DispatchQueue.main.async { [weak self] in
            self?.discoveredHosts = list
            for host in list {
                injectCb?(host.toLanPeerDictionary())
            }
        }
    }

    private func splitIps(_ raw: String?) -> [String] {
        guard let raw else { return [] }
        return raw.split(separator: ",")
            .map { String($0).trimmingCharacters(in: .whitespacesAndNewlines) }
            .filter { !$0.isEmpty && $0 != "127.0.0.1" && $0 != "::1" }
    }

    private func uniqueAppend(_ a: [String], _ b: [String]) -> [String] {
        var out = a
        for x in b where !out.contains(x) {
            out.append(x)
        }
        return out
    }

    private func nonEmpty(_ s: String?) -> String? {
        guard let trimmed = s?.trimmingCharacters(in: .whitespacesAndNewlines), !trimmed.isEmpty else {
            return nil
        }
        return trimmed
    }

    private static func cleanHostString(_ host: NWEndpoint.Host) -> String {
        switch host {
        case .ipv4(let addr): return "\(addr)"
        case .ipv6(let addr):
            let raw = "\(addr)"
            return raw.split(separator: "%").first.map(String.init) ?? raw
        case .name(let name, _): return name
        @unknown default: return "\(host)"
        }
    }
}
