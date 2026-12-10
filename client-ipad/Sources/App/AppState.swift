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
    var osName: String? = "Windows"
    var ed25519Hex: String? = nil
    var pinSaltHex: String? = nil
    var isManualDirect: Bool = false
    var manualEndpoint: String? = nil

    var isWindowsHost: Bool {
        (osName ?? "Windows").caseInsensitiveCompare("Windows") == .orderedSame
    }

    var hasWiredMac: Bool {
        guard let m = macAddress?.trimmingCharacters(in: .whitespacesAndNewlines) else { return false }
        return m.split(whereSeparator: { $0 == ":" || $0 == "-" }).count == 6
    }

    var isIpv6: Bool { hostIp.contains(":") }

    init(
        id: String,
        deviceCode: String? = nil,
        name: String,
        hostIp: String,
        candidateIps: [String]? = nil,
        macAddress: String? = nil,
        mediaPort: UInt16,
        authToken: String? = nil,
        lastPin: String? = nil,
        pinnedIdentityPubB64: String? = nil,
        pinnedIdentityFingerprint: String? = nil,
        gpuName: String,
        resolutionText: String? = nil,
        thumbnailJpegB64: String? = nil,
        cachedQuickApps: [QuickAppInfo]? = nil,
        groupDeviceId: String? = nil,
        osName: String? = "Windows",
        ed25519Hex: String? = nil,
        pinSaltHex: String? = nil,
        isManualDirect: Bool = false,
        manualEndpoint: String? = nil
    ) {
        self.id = id
        self.deviceCode = deviceCode
        self.name = name
        self.hostIp = hostIp
        self.candidateIps = candidateIps
        self.macAddress = macAddress
        self.mediaPort = mediaPort
        self.authToken = authToken
        self.lastPin = lastPin
        self.pinnedIdentityPubB64 = pinnedIdentityPubB64
        self.pinnedIdentityFingerprint = pinnedIdentityFingerprint
        self.gpuName = gpuName
        self.resolutionText = resolutionText
        self.thumbnailJpegB64 = thumbnailJpegB64
        self.cachedQuickApps = cachedQuickApps
        self.groupDeviceId = groupDeviceId
        self.osName = osName
        self.ed25519Hex = ed25519Hex
        self.pinSaltHex = pinSaltHex
        self.isManualDirect = isManualDirect
        self.manualEndpoint = manualEndpoint
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        id = try c.decode(String.self, forKey: .id)
        deviceCode = try? c.decode(String.self, forKey: .deviceCode)
        name = try c.decode(String.self, forKey: .name)
        hostIp = try c.decode(String.self, forKey: .hostIp)
        candidateIps = try? c.decode([String].self, forKey: .candidateIps)
        macAddress = try? c.decode(String.self, forKey: .macAddress)
        mediaPort = (try? c.decode(UInt16.self, forKey: .mediaPort)) ?? 47990
        authToken = try? c.decode(String.self, forKey: .authToken)
        lastPin = try? c.decode(String.self, forKey: .lastPin)
        pinnedIdentityPubB64 = try? c.decode(String.self, forKey: .pinnedIdentityPubB64)
        pinnedIdentityFingerprint = try? c.decode(String.self, forKey: .pinnedIdentityFingerprint)
        gpuName = (try? c.decode(String.self, forKey: .gpuName)) ?? "Windows PC"
        resolutionText = try? c.decode(String.self, forKey: .resolutionText)
        thumbnailJpegB64 = try? c.decode(String.self, forKey: .thumbnailJpegB64)
        cachedQuickApps = try? c.decode([QuickAppInfo].self, forKey: .cachedQuickApps)
        groupDeviceId = try? c.decode(String.self, forKey: .groupDeviceId)
        osName = (try? c.decode(String.self, forKey: .osName)) ?? "Windows"
        ed25519Hex = try? c.decode(String.self, forKey: .ed25519Hex)
        pinSaltHex = try? c.decode(String.self, forKey: .pinSaltHex)
        isManualDirect = (try? c.decode(Bool.self, forKey: .isManualDirect)) ?? false
        manualEndpoint = try? c.decode(String.self, forKey: .manualEndpoint)
    }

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
    var qualityPreset: QualityPreset = .uhd
    var codec: String = "hevc" // "hevc" | "h264"
    var fps: UInt32 = 60
    var bitrateKbps: UInt32 = 15_000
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

    // v5 Advanced Network & Custom TURN (all inside Settings -> Advanced Network)
    var assistWorkerUrl: String = ""
    var customTurnHost: String = ""
    var customTurnUsername: String = ""
    var customTurnCredential: String = ""
    var customTurnUdpPort: UInt16 = 3478
    var customTurnTcpPort: UInt16 = 3478
    var customTurnTlsPort: UInt16 = 443
    var cloudflareTurnHost: String = ""
    var cloudflareTurnUsername: String = ""
    var cloudflareTurnCredential: String = ""

    func turnConfigDictionary() -> [String: Any]? {
        var root: [String: Any] = [:]
        let customH = customTurnHost.trimmingCharacters(in: .whitespacesAndNewlines)
        if !customH.isEmpty {
            root["custom"] = [
                "host": customH,
                "username": customTurnUsername.trimmingCharacters(in: .whitespacesAndNewlines),
                "credential": customTurnCredential.trimmingCharacters(in: .whitespacesAndNewlines),
                "udp_port": Int(customTurnUdpPort),
                "tcp_port": Int(customTurnTcpPort),
                "tls_port": Int(customTurnTlsPort),
            ]
        }
        let cfH = cloudflareTurnHost.trimmingCharacters(in: .whitespacesAndNewlines)
        if !cfH.isEmpty {
            root["cloudflare"] = [
                "host": cfH,
                "username": cloudflareTurnUsername.trimmingCharacters(in: .whitespacesAndNewlines),
                "credential": cloudflareTurnCredential.trimmingCharacters(in: .whitespacesAndNewlines),
                "udp_port": 3478,
                "tcp_port": 3478,
                "tls_port": 443,
            ]
        }
        return root.isEmpty ? nil : root
    }

    init() {}

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        themeMode = (try? c.decode(LumaThemeMode.self, forKey: .themeMode)) ?? .system
        qualityPreset = (try? c.decode(QualityPreset.self, forKey: .qualityPreset)) ?? .uhd
        codec = (try? c.decode(String.self, forKey: .codec)) ?? "hevc"
        fps = (try? c.decode(UInt32.self, forKey: .fps)) ?? 60
        bitrateKbps = (try? c.decode(UInt32.self, forKey: .bitrateKbps)) ?? 15_000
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
        assistWorkerUrl = StrataGroupQrParser.sanitizeWorkerUrl(try? c.decode(String.self, forKey: .assistWorkerUrl))
        customTurnHost = (try? c.decode(String.self, forKey: .customTurnHost)) ?? ""
        customTurnUsername = (try? c.decode(String.self, forKey: .customTurnUsername)) ?? ""
        customTurnCredential = (try? c.decode(String.self, forKey: .customTurnCredential)) ?? ""
        customTurnUdpPort = (try? c.decode(UInt16.self, forKey: .customTurnUdpPort)) ?? 3478
        customTurnTcpPort = (try? c.decode(UInt16.self, forKey: .customTurnTcpPort)) ?? 3478
        customTurnTlsPort = (try? c.decode(UInt16.self, forKey: .customTurnTlsPort)) ?? 443
        cloudflareTurnHost = (try? c.decode(String.self, forKey: .cloudflareTurnHost)) ?? ""
        cloudflareTurnUsername = (try? c.decode(String.self, forKey: .cloudflareTurnUsername)) ?? ""
        cloudflareTurnCredential = (try? c.decode(String.self, forKey: .cloudflareTurnCredential)) ?? ""
    }
}

struct GroupScanConflict: Identifiable, Equatable {
    let id = UUID()
    let newCode: String
    let newWorker: String
    let scannedHost: SavedHost?
}

final class AppState: ObservableObject {
    @Published var savedHosts: [SavedHost] = []
    @Published var preferences = ClientPreferences()
    @Published var activeHost: SavedHost?
    @Published var activeLaunchPanel: LaunchPanel = .desktop

    @Published private(set) var groupConfiguration: StrataGroupConfiguration?
    @Published private(set) var groupDevices: [StrataGroupDevice] = []
    @Published var pendingGroupConflict: GroupScanConflict?
    @Published private(set) var diagReport: StrataV5DiagReport?
    @Published private(set) var isRunningDiagnostics = false
    @Published var hubStatus: StrataHubStatus? = nil
    @Published var isTestingWorker: Bool = false
    @Published var workerTestResult: StrataWorkerTestResult? = nil
    private var groupBridge: StrataCoreBridge?
    private var groupGeneration = UUID()
    private var groupEmptyClearWork: DispatchWorkItem?
    private var workerTestGeneration = UUID()
    private var workerTestTimeoutWork: DispatchWorkItem?
    private var injectedLanPeers: [String: [String: Any]] = [:]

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
        } else {
            _ = openGroup(nil, persist: false)
        }
    }

    func injectDiscoveredLanPeer(_ peer: [String: Any]) {
        guard let id = peer["device_id"] as? String, !id.isEmpty else { return }
        injectedLanPeers[id] = peer
        groupBridge?.injectLanPeer(peer)
    }

    func removeDiscoveredLanPeer(id: String) {
        injectedLanPeers.removeValue(forKey: id)
        groupBridge?.removeLanPeer(deviceId: id)
    }

    func requestGroupJoinFromQr(code: String, worker: String, scannedHost: SavedHost? = nil) -> Bool {
        let validCode: String
        let payloadWorker: String?
        if let extracted = StrataCoreBridge.extractGroupPayload(code) {
            validCode = extracted.code
            payloadWorker = extracted.worker
        } else if let direct = StrataCoreBridge.validatedCode(code) {
            validCode = direct
            payloadWorker = nil
        } else {
            return false
        }
        let cleanWorker = StrataGroupQrParser.sanitizeWorkerUrl(payloadWorker ?? worker)
        if let existing = groupConfiguration, existing.code != validCode {
            pendingGroupConflict = GroupScanConflict(newCode: validCode, newWorker: cleanWorker, scannedHost: scannedHost)
            return false
        }
        let ok = joinGroup(code: validCode, worker: cleanWorker)
        if ok, var host = scannedHost {
            host.groupDeviceId = host.id
            upsertHost(host)
        }
        return ok
    }

    func resolveGroupConflict(merge: Bool) {
        guard let conflict = pendingGroupConflict else { return }
        pendingGroupConflict = nil
        if !merge {
            groupDevices = []
            UserDefaults.standard.removeObject(forKey: cachedGroupDevicesKey)
            savedHosts.removeAll { $0.groupDeviceId != nil && $0.id != conflict.scannedHost?.id }
            saveHosts()
        }
        if openGroup(.init(code: conflict.newCode, worker: conflict.newWorker), persist: true),
           var host = conflict.scannedHost {
            host.groupDeviceId = host.id
            upsertHost(host)
        }
    }

    @discardableResult
    func joinGroup(code: String, worker: String) -> Bool {
        guard let code = StrataCoreBridge.validatedCode(code) else { return false }
        return openGroup(.init(code: code, worker: StrataGroupQrParser.sanitizeWorkerUrl(worker)), persist: true)
    }

    @discardableResult
    func ensureGroupJoined(code: String, worker: String) -> Bool {
        guard let validCode = StrataCoreBridge.validatedCode(code) else { return false }
        let cleanWorker = StrataGroupQrParser.sanitizeWorkerUrl(worker)
        if groupConfiguration?.code == validCode && groupConfiguration?.worker == cleanWorker {
            return true
        }
        if let existing = groupConfiguration, existing.code != validCode {
            pendingGroupConflict = GroupScanConflict(newCode: validCode, newWorker: cleanWorker, scannedHost: nil)
            return false
        }
        return openGroup(.init(code: validCode, worker: cleanWorker), persist: true)
    }

    @discardableResult
    func resetGroupSecret() -> Bool {
        let freshCode = StrataCoreBridge.generateCode()
        guard !freshCode.isEmpty else { return false }
        groupDevices = []
        UserDefaults.standard.removeObject(forKey: cachedGroupDevicesKey)
        return openGroup(.init(code: freshCode, worker: groupConfiguration?.worker ?? ""), persist: true)
    }

    @discardableResult
    func removeGroupDevice(deviceId: String) -> Bool {
        guard groupBridge?.removeCard(targetDeviceID: deviceId) == true else { return false }
        groupDevices.removeAll { $0.id == deviceId }
        removeHost(id: deviceId)
        return true
    }

    func runOneClickNetworkDiagnostics() {
        isRunningDiagnostics = true
        let turnDict = preferences.turnConfigDictionary()
        if let bridge = groupBridge, bridge.diagnoseNetwork(turnConfig: turnDict) {
            DispatchQueue.main.asyncAfter(deadline: .now() + 9.0) { [weak self] in
                if self?.isRunningDiagnostics == true { self?.isRunningDiagnostics = false }
            }
            return
        }
        StrataCoreBridge.runDiagnostics(turnConfig: turnDict, queue: .main) { [weak self] report in
            self?.diagReport = report
            self?.isRunningDiagnostics = false
        }
    }

    func testWorkerConnectivity(url: String) {
        workerTestTimeoutWork?.cancel()
        workerTestTimeoutWork = nil
        let gen = UUID()
        workerTestGeneration = gen
        let cleanUrl = StrataGroupQrParser.sanitizeWorkerUrl(url)
        isTestingWorker = true
        workerTestResult = nil

        let timeoutWork = DispatchWorkItem { [weak self] in
            guard let self, self.workerTestGeneration == gen, self.isTestingWorker else { return }
            self.isTestingWorker = false
            self.workerTestResult = StrataWorkerTestResult(
                ok: false,
                mode: cleanUrl.isEmpty ? "emqx_default" : "custom_worker",
                worker: cleanUrl,
                rttMs: nil,
                message: "Worker 连通性测试超时（8 秒未响应），请检查网络或地址是否正确"
            )
        }
        workerTestTimeoutWork = timeoutWork
        DispatchQueue.main.asyncAfter(deadline: .now() + 8.0, execute: timeoutWork)

        StrataCoreBridge.testWorker(url: cleanUrl, queue: .main) { [weak self] result in
            guard let self, self.workerTestGeneration == gen else { return }
            self.workerTestTimeoutWork?.cancel()
            self.workerTestTimeoutWork = nil
            self.workerTestResult = result
            self.isTestingWorker = false
        }
    }

    private func openGroup(_ configuration: StrataGroupConfiguration?, persist: Bool) -> Bool {
        let generation = UUID()
        let switchingGroup = (configuration != nil && groupConfiguration != nil && groupConfiguration != configuration)
        groupEmptyClearWork?.cancel()
        groupEmptyClearWork = nil
        guard let bridge = StrataCoreBridge(
            configuration: configuration,
            id: clientId,
            deviceName: clientName,
            queue: .main,
            receive: { [weak self] message in
                guard let self, self.groupGeneration == generation else { return }
                switch message {
                case .devices(let data):
                    guard let devices = try? JSONDecoder().decode([StrataGroupDevice].self, from: data) else { return }
                    self.groupEmptyClearWork?.cancel()
                    self.groupEmptyClearWork = nil
                    if !devices.isEmpty {
                        self.groupDevices = devices
                        if self.groupConfiguration != nil, let encoded = try? JSONEncoder().encode(devices) {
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
                case .diag(let report):
                    self.diagReport = report
                    self.isRunningDiagnostics = false
                case .hubStatus(let st):
                    self.hubStatus = st
                default:
                    break
                }
            }
        ) else { return false }

        if let configuration {
            guard !persist || configuration.store() else { return false }
        }
        groupGeneration = generation
        groupBridge = bridge
        groupConfiguration = configuration
        if let configuration {
            let cleanWorker = StrataGroupQrParser.sanitizeWorkerUrl(configuration.worker)
            hubStatus = StrataHubStatus(
                state: "connecting",
                mode: cleanWorker.isEmpty ? "emqx_default" : "custom_worker",
                worker: cleanWorker,
                detail: nil
            )
        } else {
            hubStatus = nil
        }
        for (_, peer) in injectedLanPeers {
            bridge.injectLanPeer(peer)
        }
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
        groupConfiguration = nil
        groupDevices = []
        hubStatus = nil
        UserDefaults.standard.removeObject(forKey: cachedGroupDevicesKey)
        _ = openGroup(nil, persist: false)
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
            if merged.ed25519Hex == nil { merged.ed25519Hex = savedHosts[idx].ed25519Hex }
            if merged.pinSaltHex == nil { merged.pinSaltHex = savedHosts[idx].pinSaltHex }
            if merged.osName == nil { merged.osName = savedHosts[idx].osName }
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
        var toSave = preferences
        toSave.assistWorkerUrl = StrataGroupQrParser.sanitizeWorkerUrl(toSave.assistWorkerUrl)
        if let data = try? JSONEncoder().encode(toSave) {
            UserDefaults.standard.set(data, forKey: prefsKey)
        }
    }
}
