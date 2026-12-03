import SwiftUI
import UIKit

struct SavedHost: Identifiable, Codable, Equatable {
    var id: String // host_id
    var deviceCode: String?
    var name: String
    var hostIp: String
    var candidateIps: [String]? = nil
    var macAddress: String? = nil
    var mediaPort: UInt16
    var authToken: String?
    var lastPin: String?
    /// TOFU-pinned Ed25519 host identity public key (base64, 32 bytes raw) to prevent MITM attacks
    var pinnedIdentityPubB64: String?
    var gpuName: String
    var resolutionText: String?
    var thumbnailJpegB64: String?

    var isIpv6: Bool { hostIp.contains(":") }

    var allCandidateEndpoints: [String] {
        var list: [String] = []
        if !hostIp.isEmpty { list.append(hostIp) }
        for ip in candidateIps ?? [] where !ip.isEmpty && !list.contains(ip) {
            list.append(ip)
        }
        return list
    }
}

struct ClientPreferences: Codable {
    var themeMode: LumaThemeMode = .system
    var qualityPreset: QualityPreset = .original
    var codec: String = "hevc" // "hevc" | "h264"
    var fps: UInt32 = 120
    var bitrateKbps: UInt32 = 30_000
    var fullRangeSdr: Bool = true
    var hardwareCursor: Bool = true
    var trueColor444: Bool = false
    var hdrEnabled: Bool = false
    var audioCodec: String = "opus" // "opus" | "pcm" | "adpcm" | "none"
    var fecEnabled: Bool = true
    var fnMapsToEsc: Bool = true
    var cmdMapsToWin: Bool = true
    var hideBallInFullscreen: Bool = false
    var showStatsOverlay: Bool = true
    var pointerSensitivity: Double = 1.65
}

final class AppState: ObservableObject {
    @Published var savedHosts: [SavedHost] = []
    @Published var preferences = ClientPreferences()
    @Published var activeHost: SavedHost?

    let clientId: String
    let clientName: String
    let platformName: String

    private let hostsKey = "lumadesk.saved_hosts.v3"
    private let prefsKey = "lumadesk.prefs.v3"
    private let idKey = "lumadesk.client_id.v1"

    init() {
        if let existingId = UserDefaults.standard.string(forKey: idKey) {
            self.clientId = existingId
        } else {
            let newId = UUID().uuidString
            UserDefaults.standard.set(newId, forKey: idKey)
            self.clientId = newId
        }
        self.clientName = UIDevice.current.name
        self.platformName = UIDevice.current.userInterfaceIdiom == .pad ? "ipad" : "iphone"

        if let data = UserDefaults.standard.data(forKey: hostsKey),
           let decoded = try? JSONDecoder().decode([SavedHost].self, from: data) {
            self.savedHosts = decoded
        }
        if let data = UserDefaults.standard.data(forKey: prefsKey),
           let decoded = try? JSONDecoder().decode(ClientPreferences.self, from: data) {
            self.preferences = decoded
        }
    }

    func upsertHost(_ host: SavedHost) {
        if let idx = savedHosts.firstIndex(where: { $0.id == host.id }) {
            var merged = host
            if merged.thumbnailJpegB64 == nil { merged.thumbnailJpegB64 = savedHosts[idx].thumbnailJpegB64 }
            if merged.authToken == nil { merged.authToken = savedHosts[idx].authToken }
            if merged.pinnedIdentityPubB64 == nil { merged.pinnedIdentityPubB64 = savedHosts[idx].pinnedIdentityPubB64 }
            if merged.macAddress == nil { merged.macAddress = savedHosts[idx].macAddress }
            if merged.candidateIps == nil || merged.candidateIps?.isEmpty == true {
                merged.candidateIps = savedHosts[idx].candidateIps
            }
            savedHosts[idx] = merged
        } else {
            savedHosts.insert(host, at: 0)
        }
        saveHosts()
    }

    func updateAuthToken(hostId: String, token: String) {
        if let idx = savedHosts.firstIndex(where: { $0.id == hostId }) {
            savedHosts[idx].authToken = token
            savedHosts[idx].lastPin = nil
            saveHosts()
        }
    }

    func updatePinnedIdentity(hostId: String, pubB64: String) {
        if let idx = savedHosts.firstIndex(where: { $0.id == hostId }) {
            savedHosts[idx].pinnedIdentityPubB64 = pubB64
            saveHosts()
        }
    }

    func updateThumbnail(hostId: String, jpegB64: String) {
        if let idx = savedHosts.firstIndex(where: { $0.id == hostId }) {
            savedHosts[idx].thumbnailJpegB64 = jpegB64
            saveHosts()
        }
    }

    func removeHost(id: String) {
        savedHosts.removeAll { $0.id == id }
        saveHosts()
    }

    func saveHosts() {
        if let data = try? JSONEncoder().encode(savedHosts) {
            UserDefaults.standard.set(data, forKey: hostsKey)
        }
    }

    func savePreferences() {
        if let data = try? JSONEncoder().encode(preferences) {
            UserDefaults.standard.set(data, forKey: prefsKey)
        }
    }
}
