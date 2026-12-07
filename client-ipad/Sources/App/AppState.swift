import SwiftUI
import UIKit

enum LaunchPanel: Equatable {
    case desktop
    case viewOnly
    case files
    case terminal
    case launchApp(QuickAppInfo)
}

enum FramePacingMode: String, Codable, CaseIterable, Identifiable {
    case ultraLowLatency = "极速模式"
    case smooth = "丝滑防抖"
    var id: String { rawValue }
}

enum StrataHaptics {
    static func light() {
        let gen = UIImpactFeedbackGenerator(style: .light)
        gen.impactOccurred()
    }
    static func medium() {
        let gen = UIImpactFeedbackGenerator(style: .medium)
        gen.impactOccurred()
    }
    static func selection() {
        let gen = UISelectionFeedbackGenerator()
        gen.selectionChanged()
    }
    static func success() {
        let gen = UINotificationFeedbackGenerator()
        gen.notificationOccurred(.success)
    }
    static func warning() {
        let gen = UINotificationFeedbackGenerator()
        gen.notificationOccurred(.warning)
    }
}

struct PerHostPreference: Codable, Equatable {
    var controlModeRaw: String?
    var keymapProfileName: String?
    var fillScreen: Bool?
}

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
    var pinnedIdentityFingerprint: String? = nil
    var gpuName: String
    var resolutionText: String?
    var thumbnailJpegB64: String?
    var cachedQuickApps: [QuickAppInfo]? = nil

    var groupDeviceId: String? = nil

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
    var bitrateKbps: UInt32 = QualityPreset.original.defaultBitrateKbps
    var fullRangeSdr: Bool = true
    var hardwareCursor: Bool = true
    var trueColor444: Bool = false
    var hdrEnabled: Bool = false
    var audioCodec: String = "opus" // "opus" | "pcm" | "adpcm" | "none"
    var fecEnabled: Bool = true
    var fnMapsToEsc: Bool = true
    var cmdMapsToWin: Bool = true
    var autoCollapseRightRail: Bool = true
    var showStatsOverlay: Bool = true
    var pointerSensitivity: Double = 1.65
    var naturalScrolling: Bool = true
    var autoClipboardSync: Bool = true
    var framePacingMode: FramePacingMode = .ultraLowLatency
    var defaultControlModeRaw: String = "触控板"
    var gyroAimEnabled: Bool = false
    var gyroSensitivity: Double = 1.0
    var streamOrientationMode: StreamOrientationMode = .autoLandscape
    var cursorScale: Double = UIDevice.current.userInterfaceIdiom == .pad ? 1.25 : 1.65
    var showVirtualMouseButtons: Bool = false
    var showFloatingMouseButtons: Bool = false
    var applePencilPenEnabled: Bool = true
    var pcKeyboardOpacity: Double = 0.86
    var hasCompletedOnboarding: Bool = false
    var perHostPreferences: [String: PerHostPreference] = [:]

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        themeMode = (try? c.decode(LumaThemeMode.self, forKey: .themeMode)) ?? .system
        qualityPreset = (try? c.decode(QualityPreset.self, forKey: .qualityPreset)) ?? .original
        codec = (try? c.decode(String.self, forKey: .codec)) ?? "hevc"
        fps = (try? c.decode(UInt32.self, forKey: .fps)) ?? 120
        bitrateKbps = (try? c.decode(UInt32.self, forKey: .bitrateKbps)) ?? qualityPreset.defaultBitrateKbps
        fullRangeSdr = (try? c.decode(Bool.self, forKey: .fullRangeSdr)) ?? true
        hardwareCursor = (try? c.decode(Bool.self, forKey: .hardwareCursor)) ?? true
        trueColor444 = (try? c.decode(Bool.self, forKey: .trueColor444)) ?? false
        hdrEnabled = (try? c.decode(Bool.self, forKey: .hdrEnabled)) ?? false
        audioCodec = (try? c.decode(String.self, forKey: .audioCodec)) ?? "opus"
        fecEnabled = (try? c.decode(Bool.self, forKey: .fecEnabled)) ?? true
        fnMapsToEsc = (try? c.decode(Bool.self, forKey: .fnMapsToEsc)) ?? true
        cmdMapsToWin = (try? c.decode(Bool.self, forKey: .cmdMapsToWin)) ?? true
        autoCollapseRightRail = (try? c.decode(Bool.self, forKey: .autoCollapseRightRail)) ?? true
        showStatsOverlay = (try? c.decode(Bool.self, forKey: .showStatsOverlay)) ?? true
        pointerSensitivity = (try? c.decode(Double.self, forKey: .pointerSensitivity)) ?? 1.65
        naturalScrolling = (try? c.decode(Bool.self, forKey: .naturalScrolling)) ?? true
        autoClipboardSync = (try? c.decode(Bool.self, forKey: .autoClipboardSync)) ?? true
        framePacingMode = (try? c.decode(FramePacingMode.self, forKey: .framePacingMode)) ?? .ultraLowLatency
        defaultControlModeRaw = (try? c.decode(String.self, forKey: .defaultControlModeRaw)) ?? "触控板"
        gyroAimEnabled = (try? c.decode(Bool.self, forKey: .gyroAimEnabled)) ?? false
        gyroSensitivity = (try? c.decode(Double.self, forKey: .gyroSensitivity)) ?? 1.0
        streamOrientationMode = (try? c.decode(StreamOrientationMode.self, forKey: .streamOrientationMode)) ?? .autoLandscape
        let defaultCursorScale: Double = UIDevice.current.userInterfaceIdiom == .pad ? 1.25 : 1.65
        cursorScale = (try? c.decode(Double.self, forKey: .cursorScale)) ?? defaultCursorScale
        showVirtualMouseButtons = (try? c.decode(Bool.self, forKey: .showVirtualMouseButtons)) ?? false
        showFloatingMouseButtons = (try? c.decode(Bool.self, forKey: .showFloatingMouseButtons)) ?? false
        applePencilPenEnabled = (try? c.decode(Bool.self, forKey: .applePencilPenEnabled)) ?? true
        pcKeyboardOpacity = (try? c.decode(Double.self, forKey: .pcKeyboardOpacity)) ?? 0.86
        hasCompletedOnboarding = (try? c.decode(Bool.self, forKey: .hasCompletedOnboarding)) ?? false
        perHostPreferences = (try? c.decode([String: PerHostPreference].self, forKey: .perHostPreferences)) ?? [:]
    }
}

final class AppState: ObservableObject {
    @Published var savedHosts: [SavedHost] = []
    @Published var preferences = ClientPreferences()
    @Published var activeHost: SavedHost?
    @Published var activeLaunchPanel: LaunchPanel = .desktop

    @Published private(set) var groupConfiguration: StrataGroupConfiguration?
    @Published private(set) var groupDevices: [StrataGroupDevice] = []
    private var groupBridge: StrataCoreBridge?
    private var groupGeneration = UUID()
    private var groupEmptyClearWork: DispatchWorkItem?

    let clientId: String
    let clientName: String
    let platformName: String

    private let hostsKey = "lumadesk.saved_hosts.v3"
    private let prefsKey = "lumadesk.prefs.v3"
    private let idKey = "lumadesk.client_id.v1"
    private let cachedGroupDevicesKey = "lumadesk.group_devices_cache.v1"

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
        if let configuration = StrataGroupConfiguration.load() {
            if let data = UserDefaults.standard.data(forKey: cachedGroupDevicesKey),
               let cached = try? JSONDecoder().decode([StrataGroupDevice].self, from: data) {
                self.groupDevices = cached
            }
            _ = openGroup(configuration, persist: false)
        }
    }

    @discardableResult
    func joinGroup(code: String, worker: String) -> Bool {
        guard let code = StrataCoreBridge.validatedCode(code) else { return false }
        return openGroup(.init(code: code, worker: worker.trimmingCharacters(in: .whitespacesAndNewlines)), persist: true)
    }

    @discardableResult
    func ensureGroupJoined(code: String, worker: String) -> Bool {
        guard let validCode = StrataCoreBridge.validatedCode(code) else { return false }
        let cleanWorker = worker.trimmingCharacters(in: .whitespacesAndNewlines)
        if groupConfiguration?.code == validCode && groupConfiguration?.worker == cleanWorker {
            return true
        }
        return openGroup(.init(code: validCode, worker: cleanWorker), persist: true)
    }

    private func openGroup(_ configuration: StrataGroupConfiguration, persist: Bool) -> Bool {
        let generation = UUID()
        let switchingGroup = groupConfiguration != nil && groupConfiguration != configuration
        groupEmptyClearWork?.cancel()
        groupEmptyClearWork = nil
        guard let bridge = StrataCoreBridge(configuration: configuration, id: clientId, queue: .main, receive: { [weak self] message in
            guard let self, self.groupGeneration == generation,
                  case let .event(1, data) = message,
                  let devices = try? JSONDecoder().decode([StrataGroupDevice].self, from: data) else { return }
            self.groupEmptyClearWork?.cancel()
            self.groupEmptyClearWork = nil
            if !devices.isEmpty {
                self.groupDevices = devices
                if let encoded = try? JSONEncoder().encode(devices) {
                    UserDefaults.standard.set(encoded, forKey: self.cachedGroupDevicesKey)
                }
            } else if !self.groupDevices.isEmpty {
                let clearWork = DispatchWorkItem { [weak self] in
                    guard let self, self.groupGeneration == generation else { return }
                    self.groupDevices = []
                    UserDefaults.standard.removeObject(forKey: self.cachedGroupDevicesKey)
                }
                self.groupEmptyClearWork = clearWork
                DispatchQueue.main.asyncAfter(deadline: .now() + 2.0, execute: clearWork)
            }
        }) else { return false }
        guard !persist || configuration.store() else { return false }
        groupGeneration = generation
        groupBridge = bridge
        groupConfiguration = configuration
        if switchingGroup {
            groupDevices = []
            UserDefaults.standard.removeObject(forKey: cachedGroupDevicesKey)
        }
        return true
    }

    func leaveGroup() -> Bool {
        guard StrataGroupConfiguration.remove() else { return false }
        groupEmptyClearWork?.cancel()
        groupEmptyClearWork = nil
        groupGeneration = UUID()
        groupBridge = nil
        groupConfiguration = nil
        groupDevices = []
        UserDefaults.standard.removeObject(forKey: cachedGroupDevicesKey)
        return true
    }

    func launchGroupDevice(_ device: StrataGroupDevice) {
        guard groupConfiguration != nil, device.online, device.allowDirect else { return }
        var host = savedHosts.first { $0.id == device.id } ?? SavedHost(
            id: device.id, deviceCode: device.deviceCode, name: device.hostName,
            hostIp: "", mediaPort: 47990, gpuName: device.gpuName,
            resolutionText: device.resolution
        )
        host.groupDeviceId = device.id
        launchHost(host)
    }

    func launchHost(_ host: SavedHost, panel: LaunchPanel = .desktop) {
        StrataHaptics.light()
        activeLaunchPanel = panel
        var selected = host
        if groupConfiguration != nil {
            if let card = groupDevices.first(where: { $0.id == host.id }) {
                selected.groupDeviceId = (card.online && card.allowDirect) ? card.id : nil
            }
        } else {
            selected.groupDeviceId = nil
        }
        activeHost = selected
    }

    func upsertHost(_ host: SavedHost) {
        if let idx = savedHosts.firstIndex(where: { $0.id == host.id }) {
            var merged = host
            if merged.thumbnailJpegB64 == nil { merged.thumbnailJpegB64 = savedHosts[idx].thumbnailJpegB64 }
            if merged.cachedQuickApps == nil { merged.cachedQuickApps = savedHosts[idx].cachedQuickApps }
            if merged.authToken == nil { merged.authToken = savedHosts[idx].authToken }
            if merged.pinnedIdentityPubB64 == nil { merged.pinnedIdentityPubB64 = savedHosts[idx].pinnedIdentityPubB64 }
            if merged.pinnedIdentityFingerprint == nil { merged.pinnedIdentityFingerprint = savedHosts[idx].pinnedIdentityFingerprint }
            if merged.macAddress == nil { merged.macAddress = savedHosts[idx].macAddress }
            if merged.groupDeviceId == nil { merged.groupDeviceId = savedHosts[idx].groupDeviceId }
            if merged.candidateIps == nil || merged.candidateIps?.isEmpty == true {
                merged.candidateIps = savedHosts[idx].candidateIps
            }
            savedHosts[idx] = merged
        } else {
            savedHosts.insert(host, at: 0)
        }
        saveHosts()
    }

    func renameHost(id: String, newName: String) {
        let trimmed = newName.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, let idx = savedHosts.firstIndex(where: { $0.id == id }) else { return }
        savedHosts[idx].name = trimmed
        saveHosts()
    }

    func updateHostDetails(id: String, name: String, gpuName: String, primaryDisplay: DisplayInfo?) {
        guard let idx = savedHosts.firstIndex(where: { $0.id == id }) else { return }
        var updated = savedHosts[idx]
        if !name.isEmpty { updated.name = name }
        if !gpuName.isEmpty { updated.gpuName = gpuName }
        if let display = primaryDisplay {
            updated.resolutionText = "\(display.width)x\(display.height)@\(display.refreshHz)Hz"
        }
        guard updated != savedHosts[idx] else { return }
        savedHosts[idx] = updated
        saveHosts()
    }

    func updateHostMac(id: String, mac: String) {
        let trimmed = mac.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        guard let idx = savedHosts.firstIndex(where: { $0.id == id }) else { return }
        savedHosts[idx].macAddress = trimmed.isEmpty ? nil : trimmed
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

    func updateQuickApps(hostId: String, apps: [QuickAppInfo]) {
        if let idx = savedHosts.firstIndex(where: { $0.id == hostId }) {
            savedHosts[idx].cachedQuickApps = apps
            saveHosts()
        }
    }

    func updatePerHostPreference(hostId: String, mutate: (inout PerHostPreference) -> Void) {
        var pref = preferences.perHostPreferences[hostId] ?? PerHostPreference()
        mutate(&pref)
        preferences.perHostPreferences[hostId] = pref
        savePreferences()
    }

    func removeHost(id: String) {
        savedHosts.removeAll { $0.id == id }
        preferences.perHostPreferences.removeValue(forKey: id)
        saveHosts()
        savePreferences()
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
