import SwiftUI
import UIKit

/// Strata v3.0 Clean 3-Tab Architecture (Figma M01–M07)
enum MainTab: String, CaseIterable, Identifiable {
    case devices = "我的设备"
    case connect = "远程协助"
    case settings = "设置"

    var id: String { rawValue }
    var shortTitle: String {
        switch self {
        case .devices: return "设备"
        case .connect: return "协助"
        case .settings: return "设置"
        }
    }
    var icon: String {
        switch self {
        case .devices: return "desktopcomputer"
        case .connect: return "qrcode.viewfinder"
        case .settings: return "gearshape.fill"
        }
    }
}

private struct WanHeartbeatTarget: Hashable {
    let id: String
    let publicKey: Data
    let deviceCode: String

    init?(host: SavedHost) {
        guard let code = host.deviceCode, !code.isEmpty,
              let encodedKey = host.pinnedIdentityPubB64,
              let key = Data(base64Encoded: encodedKey), key.count == 32 else { return nil }
        id = host.id
        publicKey = key
        deviceCode = code
    }

    func fetch() async -> Date? {
        guard !Task.isCancelled else { return nil }
        let client = WanSignalingClient()
        return await withCheckedContinuation { continuation in
            client.fetchHostBeaconViaEmqx(hostEd25519Pub: publicKey, deviceCode: deviceCode) { beacon in
                continuation.resume(returning: beacon.map {
                    Date(timeIntervalSince1970: TimeInterval($0.timestampUnix))
                })
            }
        }
    }
}

struct HomeView: View {
    @ObservedObject var appState: AppState
    @StateObject private var discovery = LanDiscoveryService()

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @Environment(\.colorScheme) private var scheme
    @Environment(\.scenePhase) private var scenePhase

    @State private var wanHeartbeats: [WanHeartbeatTarget: Date] = [:]
    @State private var selectedTab: MainTab = .devices
    @State private var deviceNavPath: [String] = [] // NavigationStack push IDs -> DeviceDetailView (M03)
    @State private var searchText = ""
    @State private var showQRScanner = false
    @State private var showGroupScanner = false
    @State private var groupCodeInput = ""
    @State private var groupWorkerInput = ""
    @State private var revealGroupCode = false
    @State private var groupError = false
    @State private var scannedHost: SavedHost?
    @FocusState private var connectNumberFocused: Bool
    @FocusState private var manualPortFocused: Bool
    @State private var showOnboarding = false

    // Pin prompt for newly discovered LAN host
    @State private var pendingDiscoveredHost: DiscoveredHost?
    @State private var pendingLaunchPanel: LaunchPanel = .desktop
    @State private var pinInput = ""

    // Rename & MAC alerts
    @State private var renameTarget: SavedHost?
    @State private var renameText = ""
    @State private var macTarget: SavedHost?
    @State private var macText = ""

    // Remote Assist / Connect page (M07)
    @State private var assistCode = ""
    @State private var assistPin = ""
    @State private var mobileAssistAddress = ""
    @State private var mobileAssistFingerprint = ""
    @State private var mobileAssistPin = ""
    #if STRATA_ASSIST_SHARING
    @State private var showSupportShare = false
    #endif
    @State private var showAdvancedDirect = false
    @State private var manualName = ""
    @State private var manualIp = ""
    @State private var manualPort = "47990"
    @State private var manualPin = ""
    @State private var manualFingerprint = ""

    private var validManualFingerprint: Bool {
        let value = manualFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        return value.isEmpty || value.range(of: "^[0-9A-Fa-f]{16}$", options: .regularExpression) != nil
    }

    private var validMobileAssistInput: Bool {
        let addr = mobileAssistAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let fp = mobileAssistFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
        let pin = mobileAssistPin.trimmingCharacters(in: .whitespacesAndNewlines)
        return !addr.isEmpty
            && fp.range(of: "^[0-9A-Fa-f]{16}$", options: .regularExpression) != nil
            && !pin.isEmpty
    }

    // Settings collapsible advanced section
    @State private var showAdvancedSettings = false
    @State private var toastMessage: String?

    private var isCompact: Bool { hSizeClass == .compact }

    private var shouldShowFloatingTabBar: Bool {
        isCompact && !(selectedTab == .devices && !deviceNavPath.isEmpty)
    }

    private var heartbeatTargets: [WanHeartbeatTarget] {
        guard scenePhase == .active else { return [] }
        return appState.savedHosts.compactMap(WanHeartbeatTarget.init(host:))
    }

    @MainActor
    private func trackWanHeartbeats(for targets: [WanHeartbeatTarget]) async {
        wanHeartbeats = wanHeartbeats.filter { targets.contains($0.key) }
        guard !targets.isEmpty else { return }
        while !Task.isCancelled {
            await withTaskGroup(of: (WanHeartbeatTarget, Date?).self) { group in
                var waiting = targets.makeIterator()
                for _ in 0..<min(targets.count, 6) {
                    if let target = waiting.next() { group.addTask { (target, await target.fetch()) } }
                }
                for await (target, stamp) in group {
                    if Task.isCancelled { group.cancelAll(); return }
                    if let stamp = stamp, stamp > (wanHeartbeats[target] ?? .distantPast) {
                        wanHeartbeats[target] = stamp
                    }
                    if let next = waiting.next() { group.addTask { (next, await next.fetch()) } }
                }
            }
            do {
                try await Task.sleep(nanoseconds: 20_000_000_000)
            } catch {
                return
            }
        }
    }

    var body: some View {
        ZStack(alignment: .bottom) {
            Group {
                if !isCompact {
                    HStack(spacing: 0) {
                        ipadSidebar
                        Divider()
                        tabContent
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    }
                } else {
                    tabContent
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }

            // iOS 26 Floating Liquid Glass Capsule Tab Bar (Figma M02)
            if shouldShowFloatingTabBar {
                floatingLiquidGlassTabBar
                    .padding(.horizontal, 26)
                    .padding(.bottom, 10)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            if let toast = toastMessage {
                Text(toast)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.white)
                    .padding(.horizontal, 18)
                    .padding(.vertical, 10)
                    .strataCapsuleGlass(tint: Color.black.opacity(0.62), dark: true, shadowRadius: 12)
                    .padding(.bottom, shouldShowFloatingTabBar ? 84 : 30)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                    .allowsHitTesting(false)
            }
        }
        .background(LumaTheme.canvas(scheme).ignoresSafeArea())
        .onAppear {
            discovery.start()
            if !appState.preferences.hasCompletedOnboarding {
                showOnboarding = true
            }
        }
        .onDisappear { discovery.stop() }
        .task(id: heartbeatTargets) {
            await trackWanHeartbeats(for: heartbeatTargets)
        }
        .onChange(of: selectedTab) { _ in StrataHaptics.selection() }
        .sheet(isPresented: $showOnboarding, onDismiss: {
            if !appState.preferences.hasCompletedOnboarding {
                appState.preferences.hasCompletedOnboarding = true
                appState.savePreferences()
            }
        }) {
            OnboardingWelcomeSheet {
                appState.preferences.hasCompletedOnboarding = true
                appState.savePreferences()
                showOnboarding = false
            } onScanNow: {
                appState.preferences.hasCompletedOnboarding = true
                appState.savePreferences()
                showOnboarding = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
                    showQRScanner = true
                }
            }
        }
        .sheet(isPresented: $showQRScanner, onDismiss: {
            if let host = scannedHost {
                scannedHost = nil
                appState.launchHost(host, panel: .desktop)
            }
        }) {
            QRScannerSheet { payload in
                let candidates = payload.ips.filter { $0 != payload.turnRelay }
                let ip = candidates.first ?? ""
                var host = SavedHost(
                    id: payload.hostId,
                    deviceCode: payload.deviceCode,
                    name: payload.name,
                    hostIp: ip,
                    candidateIps: candidates,
                    macAddress: payload.macAddr,
                    mediaPort: payload.port,
                    authToken: nil,
                    lastPin: payload.pin,
                    pinnedIdentityPubB64: payload.identityPubB64,
                    gpuName: "Windows PC",
                    resolutionText: nil,
                    thumbnailJpegB64: nil
                )
                if let groupCode = payload.groupCode,
                   let validCode = StrataCoreBridge.validatedCode(groupCode),
                   appState.ensureGroupJoined(code: validCode, worker: payload.groupWorker ?? "") {
                    host.groupDeviceId = payload.hostId
                }
                appState.upsertHost(host)
                scannedHost = host
            }
        }
        .sheet(isPresented: $showGroupScanner) {
            QRScannerSheet(onGroupCode: { joinGroup($0) })
        }
        .alert("无法更新叠境设备组", isPresented: $groupError) {
            Button("好", role: .cancel) {}
        } message: {
            Text("请检查同步码、Worker 地址和设备的钥匙串访问状态。")
        }
        .alert("输入电脑端 6 位验证码", isPresented: Binding(
            get: { pendingDiscoveredHost != nil },
            set: { if !$0 { pendingDiscoveredHost = nil } }
        )) {
            TextField("6 位验证码或固定密码", text: $pinInput)
                .keyboardType(.asciiCapable)
            Button("立即连接") {
                if let d = pendingDiscoveredHost {
                    let existing = appState.savedHosts.first(where: { $0.id == d.id })
                    let host = SavedHost(
                        id: d.id,
                        deviceCode: d.deviceCode,
                        name: existing?.name ?? d.name,
                        hostIp: d.ip,
                        candidateIps: d.candidateIps,
                        macAddress: d.macAddress ?? existing?.macAddress,
                        mediaPort: d.mediaPort,
                        authToken: existing?.authToken,
                        lastPin: pinInput,
                        pinnedIdentityPubB64: existing?.pinnedIdentityPubB64,
                        gpuName: d.gpuName,
                        resolutionText: d.resolution,
                        thumbnailJpegB64: existing?.thumbnailJpegB64
                    )
                    appState.upsertHost(host)
                    appState.launchHost(host, panel: pendingLaunchPanel)
                    pinInput = ""
                    pendingDiscoveredHost = nil
                }
            }
            Button("取消", role: .cancel) {
                pinInput = ""
                pendingDiscoveredHost = nil
            }
        } message: {
            Text("在电脑端「Strata 叠境」主界面查看 6 位验证码，首次配对后下次一键秒连。")
        }
        .alert("修改电脑备注名称", isPresented: Binding(
            get: { renameTarget != nil },
            set: { if !$0 { renameTarget = nil } }
        )) {
            TextField("输入新备注名称", text: $renameText)
            Button("保存") {
                if let t = renameTarget {
                    appState.renameHost(id: t.id, newName: renameText)
                    showToast("已更新设备备注")
                }
                renameTarget = nil
            }
            Button("取消", role: .cancel) { renameTarget = nil }
        }
        .alert("设置远程开机 MAC 地址", isPresented: Binding(
            get: { macTarget != nil },
            set: { if !$0 { macTarget = nil } }
        )) {
            TextField("AA:BB:CC:DD:EE:FF", text: $macText)
                .autocorrectionDisabled()
                .textInputAutocapitalization(.characters)
            Button("保存并开机") {
                if let t = macTarget {
                    appState.updateHostMac(id: t.id, mac: macText)
                    if !macText.trimmingCharacters(in: .whitespaces).isEmpty {
                        WolSender.sendMagicPacket(macString: macText, lastKnownIp: t.hostIp) { _, msg in
                            showToast(msg)
                        }
                    }
                }
                macTarget = nil
            }
            Button("取消", role: .cancel) { macTarget = nil }
        } message: {
            Text("扫码绑定会自动同步电脑网卡 MAC；也可手动录入以支持局域网一键 WOL 远程开机。")
        }
    }

    // MARK: - iOS 26 Floating Liquid Glass Capsule Tab Bar

    private var floatingLiquidGlassTabBar: some View {
        HStack(spacing: 4) {
            ForEach(MainTab.allCases) { tab in
                let isSelected = selectedTab == tab
                Button {
                    withAnimation(.spring(response: 0.26, dampingFraction: 0.82)) {
                        selectedTab = tab
                    }
                } label: {
                    VStack(spacing: 3) {
                        Image(systemName: tab.icon)
                            .font(.system(size: 18, weight: isSelected ? .bold : .medium))
                        Text(tab.shortTitle)
                            .font(.system(size: 10.5, weight: isSelected ? .bold : .medium))
                    }
                    .frame(maxWidth: .infinity)
                    .frame(height: 50)
                    .background(
                        isSelected
                            ? LumaTheme.brandBlue.opacity(scheme == .dark ? 0.34 : 0.16)
                            : Color.clear,
                        in: Capsule()
                    )
                    .foregroundStyle(isSelected ? LumaTheme.brandBlue : .secondary)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 6)
        .padding(.vertical, 5)
        .strataCapsuleGlass(
            tint: scheme == .dark ? Color.black.opacity(0.28) : Color.white.opacity(0.32),
            interactive: true,
            dark: scheme == .dark,
            shadowRadius: 16
        )
    }

    // MARK: - iPad Left Sidebar

    private var ipadSidebar: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Image("LaunchIcon")
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .frame(width: 34, height: 34)
                    .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text("Strata 叠境")
                        .font(.headline)
                    Text("v3.0 · 120Hz 原画")
                        .font(.caption2)
                        .foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 18)
            .padding(.bottom, 14)

            ForEach(MainTab.allCases) { tab in
                Button {
                    selectedTab = tab
                } label: {
                    HStack(spacing: 11) {
                        Image(systemName: tab.icon)
                            .font(.system(size: 16, weight: .semibold))
                            .frame(width: 22)
                        Text(tab.rawValue)
                            .font(.subheadline.weight(selectedTab == tab ? .bold : .medium))
                        Spacer()
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 11)
                    .background(
                        selectedTab == tab ? LumaTheme.brandBlue.opacity(0.14) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                    )
                    .foregroundStyle(selectedTab == tab ? LumaTheme.brandBlue : .primary)
                }
                .buttonStyle(.plain)
                .padding(.horizontal, 10)
            }

            Spacer()

            Button {
                StrataHaptics.light()
                showQRScanner = true
            } label: {
                Label("扫一扫绑定电脑", systemImage: "qrcode.viewfinder")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 11)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                    .foregroundStyle(.white)
            }
            .buttonStyle(.plain)
            .padding(14)
        }
        .frame(width: 236)
        .background(LumaTheme.card(scheme))
    }

    @ViewBuilder
    private var tabContent: some View {
        switch selectedTab {
        case .devices:
            devicesPage
        case .connect:
            connectPage
        case .settings:
            settingsPage
        }
    }

    // MARK: - Page 1: 我的设备 (M02 + Push M03 DeviceDetailView)

    private var devicesPage: some View {
        NavigationStack(path: $deviceNavPath) {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if discovery.localNetworkDeniedHint {
                        HStack(spacing: 10) {
                            Image(systemName: "wifi.exclamationmark")
                                .foregroundStyle(LumaTheme.warnAmber)
                            Text("未获得本地网络权限，可能无法发现局域网电脑。")
                                .font(.caption)
                                .foregroundStyle(.primary)
                            Spacer()
                            Button("去开启") {
                                if let url = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(url)
                                }
                            }
                            .font(.caption.bold())
                        }
                        .padding(12)
                        .background(LumaTheme.warnAmber.opacity(0.14), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                    }

                    let unified = unifiedDeviceEntries.filter { entry in
                        searchText.isEmpty
                            || entry.effective.name.localizedCaseInsensitiveContains(searchText)
                            || entry.effective.gpuName.localizedCaseInsensitiveContains(searchText)
                            || (entry.effective.deviceCode?.localizedCaseInsensitiveContains(searchText) ?? false)
                    }
                    let knownIDs = Set(unifiedDeviceEntries.map(\.id))
                    let discoveredUnpaired = discovery.discoveredHosts.filter { d in
                        !knownIDs.contains(d.id)
                            && (searchText.isEmpty || d.name.localizedCaseInsensitiveContains(searchText))
                    }

                    if unified.isEmpty && discoveredUnpaired.isEmpty {
                        emptyDeviceHero
                    } else {
                        if !unified.isEmpty {
                            HStack {
                                Text("我的设备 (\(unified.count))")
                                    .font(.subheadline.bold())
                                    .foregroundStyle(.secondary)
                                Spacer()
                            }

                            let cols = isCompact
                                ? [GridItem(.flexible())]
                                : [GridItem(.adaptive(minimum: 340), spacing: 14)]

                            LazyVGrid(columns: cols, spacing: 12) {
                                ForEach(unified) { entry in
                                    let merged = entry.effective
                                    let subtitle = [merged.gpuName, merged.resolutionText ?? "高清桌面"]
                                        .filter { !$0.isEmpty }
                                        .joined(separator: " · ")
                                    DeviceCardView(
                                        title: merged.name,
                                        subtitle: subtitle,
                                        deviceCode: merged.deviceCode,
                                        isLanOnline: entry.liveLan != nil,
                                        isGroupOnline: entry.group?.online == true,
                                        wanHeartbeat: entry.saved.flatMap(WanHeartbeatTarget.init(host:)).flatMap { wanHeartbeats[$0] },
                                        hasMac: !(merged.macAddress ?? "").isEmpty,
                                        thumbnailB64: merged.thumbnailJpegB64,
                                        onConnect: {
                                            launchResolvedEntry(entry, panel: .desktop)
                                        },
                                        onOpenDetail: {
                                            deviceNavPath.append(entry.id)
                                        },
                                        onFiles: {
                                            launchResolvedEntry(entry, panel: .files)
                                        },
                                        onTerminal: {
                                            launchResolvedEntry(entry, panel: .terminal)
                                        },
                                        onWakeOnLan: { triggerWakeOnLan(for: merged) },
                                        onRename: entry.saved.map { saved in
                                            {
                                                renameText = saved.name
                                                renameTarget = saved
                                            }
                                        },
                                        onEditMac: entry.saved.map { saved in
                                            {
                                                macText = saved.macAddress ?? ""
                                                macTarget = saved
                                            }
                                        },
                                        onDelete: entry.saved.map { saved in
                                            {
                                                appState.removeHost(id: saved.id)
                                                showToast("已移除「\(saved.name)」")
                                            }
                                        }
                                    )
                                }
                            }
                        }

                        if !discoveredUnpaired.isEmpty {
                            Text("局域网发现的新电脑 (\(discoveredUnpaired.count))")
                                .font(.subheadline.bold())
                                .foregroundStyle(.secondary)
                                .padding(.top, 4)

                            VStack(spacing: 10) {
                                ForEach(discoveredUnpaired) { d in
                                    HStack(spacing: 12) {
                                        Image(systemName: "desktopcomputer")
                                            .font(.title3)
                                            .foregroundStyle(LumaTheme.brandBlue)
                                            .frame(width: 42, height: 42)
                                            .background(LumaTheme.brandBlue.opacity(0.12), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                        VStack(alignment: .leading, spacing: 2) {
                                            Text(d.name).font(.subheadline.bold())
                                            Text("\(d.gpuName) · \(d.ip)")
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                        Spacer()
                                        Button("配对") {
                                            StrataHaptics.light()
                                            pendingDiscoveredHost = d
                                            pendingLaunchPanel = .desktop
                                        }
                                        .font(.caption.bold())
                                        .padding(.horizontal, 14)
                                        .padding(.vertical, 7)
                                        .background(LumaTheme.brandBlue, in: Capsule())
                                        .foregroundStyle(.white)
                                    }
                                    .padding(12)
                                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 15, style: .continuous))
                                    .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).stroke(LumaTheme.border(scheme)))
                                }
                            }
                        }
                    }
                }
                .padding(.horizontal, isCompact ? 16 : 24)
                .padding(.top, 12)
                .padding(.bottom, isCompact ? 96 : 28)
            }
            .refreshable {
                discovery.probeNow()
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("我的设备")
            .searchable(text: $searchText, prompt: "搜索电脑名称或显卡")
            .toolbar {
                ToolbarItemGroup(placement: .primaryAction) {
                    Button {
                        StrataHaptics.light()
                        discovery.probeNow()
                        showToast("已刷新局域网设备")
                    } label: {
                        Image(systemName: "arrow.clockwise")
                    }
                    Button {
                        StrataHaptics.light()
                        showQRScanner = true
                    } label: {
                        Image(systemName: "qrcode.viewfinder")
                    }
                }
            }
            .navigationDestination(for: String.self) { hostId in
                if let entry = resolvedDeviceEntry(for: hostId) {
                    DeviceDetailView(
                        host: entry.effective,
                        isLanOnline: entry.liveLan != nil,
                        isGroupOnline: entry.group?.online == true,
                        onEnterDesktop: {
                            launchResolvedEntry(entry, panel: .desktop)
                        },
                        onViewOnly: {
                            launchResolvedEntry(entry, panel: .viewOnly)
                        },
                        onFiles: {
                            launchResolvedEntry(entry, panel: .files)
                        },
                        onTerminal: {
                            launchResolvedEntry(entry, panel: .terminal)
                        },
                        onLaunchApp: { app in
                            launchResolvedEntry(entry, panel: .launchApp(app))
                        },
                        onWakeOnLan: { triggerWakeOnLan(for: entry.effective) },
                        onRename: entry.saved.map { saved in
                            {
                                renameText = saved.name
                                renameTarget = saved
                            }
                        },
                        onDelete: entry.saved.map { saved in
                            {
                                deviceNavPath.removeAll()
                                appState.removeHost(id: saved.id)
                                showToast("已移除「\(saved.name)」")
                            }
                        }
                    )
                }
            }
        }
    }

    private func triggerWakeOnLan(for host: SavedHost) {
        if let mac = host.macAddress, !mac.isEmpty {
            WolSender.sendMagicPacket(macString: mac, lastKnownIp: host.hostIp) { _, msg in
                showToast(msg)
            }
        } else {
            macText = ""
            macTarget = host
        }
    }

    private var emptyDeviceHero: some View {
        VStack(spacing: 16) {
            Image("LaunchIcon")
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 70, height: 70)
                .clipShape(RoundedRectangle(cornerRadius: 17, style: .continuous))
                .shadow(color: .black.opacity(0.18), radius: 12, y: 4)
            Text("还没有绑定的电脑")
                .font(.title3.bold())
            Text("在 Windows 电脑上双击打开「Strata.exe」，用下方扫码即可 1 秒安全绑定，在家出门全自动高速直连。")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 18)
            Button {
                StrataHaptics.light()
                showQRScanner = true
            } label: {
                Label("扫一扫电脑二维码", systemImage: "qrcode.viewfinder")
                    .font(.headline)
                    .padding(.horizontal, 24)
                    .padding(.vertical, 12)
                    .background(LumaTheme.brandBlue, in: Capsule())
                    .foregroundStyle(.white)
            }
            .padding(.top, 4)
        }
        .frame(maxWidth: .infinity)
        .padding(.vertical, 52)
        .padding(.horizontal, 20)
        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .overlay(RoundedRectangle(cornerRadius: 20, style: .continuous).stroke(LumaTheme.border(scheme)))
    }

    private struct ResolvedDeviceEntry: Identifiable {
        let id: String
        let effective: SavedHost
        let saved: SavedHost?
        let group: StrataGroupDevice?
        let liveLan: DiscoveredHost?
    }

    private var unifiedDeviceEntries: [ResolvedDeviceEntry] {
        var entries: [ResolvedDeviceEntry] = []
        var seen = Set<String>()
        for saved in appState.savedHosts {
            seen.insert(saved.id)
            if let entry = buildResolvedEntry(saved: saved,
                                              group: appState.groupDevices.first(where: { $0.id == saved.id }),
                                              liveLan: discovery.discoveredHosts.first(where: { $0.id == saved.id })) {
                entries.append(entry)
            }
        }
        for group in appState.groupDevices where !seen.contains(group.id) {
            seen.insert(group.id)
            if let entry = buildResolvedEntry(saved: nil,
                                              group: group,
                                              liveLan: discovery.discoveredHosts.first(where: { $0.id == group.id })) {
                entries.append(entry)
            }
        }
        return entries
    }

    private func resolvedDeviceEntry(for id: String) -> ResolvedDeviceEntry? {
        buildResolvedEntry(
            saved: appState.savedHosts.first(where: { $0.id == id }),
            group: appState.groupDevices.first(where: { $0.id == id }),
            liveLan: discovery.discoveredHosts.first(where: { $0.id == id })
        )
    }

    private func buildResolvedEntry(saved: SavedHost?, group: StrataGroupDevice?, liveLan: DiscoveredHost?) -> ResolvedDeviceEntry? {
        if let saved {
            var merged = mergeLiveHost(saved: saved, live: liveLan)
            if let group {
                if merged.deviceCode == nil, !group.deviceCode.isEmpty { merged.deviceCode = group.deviceCode }
                if merged.macAddress == nil { merged.macAddress = group.macAddress }
                if merged.pinnedIdentityPubB64 == nil { merged.pinnedIdentityPubB64 = group.identityPublicKey }
                if merged.resolutionText == nil, !group.resolution.isEmpty { merged.resolutionText = group.resolution }
                if group.online && group.allowDirect { merged.groupDeviceId = group.id }
            }
            return ResolvedDeviceEntry(id: saved.id, effective: merged, saved: saved, group: group, liveLan: liveLan)
        }
        guard let group else { return nil }
        let synthesized = SavedHost(
            id: group.id,
            deviceCode: group.deviceCode.isEmpty ? nil : group.deviceCode,
            name: group.hostName,
            hostIp: liveLan?.ip ?? "",
            candidateIps: liveLan?.candidateIps,
            macAddress: liveLan?.macAddress ?? group.macAddress,
            mediaPort: liveLan?.mediaPort ?? 47990,
            pinnedIdentityPubB64: group.identityPublicKey,
            gpuName: liveLan?.gpuName ?? (group.gpuName.isEmpty ? "Windows PC" : group.gpuName),
            resolutionText: liveLan?.resolution ?? (group.resolution.isEmpty ? nil : group.resolution),
            thumbnailJpegB64: nil,
            groupDeviceId: (group.online && group.allowDirect) ? group.id : nil
        )
        return ResolvedDeviceEntry(id: group.id, effective: synthesized, saved: nil, group: group, liveLan: liveLan)
    }

    private func launchResolvedEntry(_ entry: ResolvedDeviceEntry, panel: LaunchPanel) {
        if entry.saved != nil {
            appState.upsertHost(entry.effective)
            appState.launchHost(entry.effective, panel: panel)
            return
        }
        if entry.effective.groupDeviceId != nil {
            appState.upsertHost(entry.effective)
            appState.launchHost(entry.effective, panel: panel)
        } else if let live = entry.liveLan {
            pendingDiscoveredHost = live
            pendingLaunchPanel = panel
        } else {
            showToast("该设备未开启同组直连或暂不在线")
        }
    }

    private func mergeLiveHost(saved: SavedHost, live: DiscoveredHost?) -> SavedHost {
        guard let live = live else { return saved }
        var m = saved
        m.name = live.name
        m.hostIp = live.ip
        var mergedIps = live.candidateIps
        for old in saved.candidateIps ?? [] where !mergedIps.contains(old) {
            mergedIps.append(old)
        }
        m.candidateIps = mergedIps
        if let mac = live.macAddress { m.macAddress = mac }
        m.mediaPort = live.mediaPort
        m.gpuName = live.gpuName
        m.resolutionText = live.resolution
        return m
    }

    // MARK: - Page 2: 远程协助 (Figma M07)

    private var connectPage: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    #if STRATA_ASSIST_SHARING
                    Button {
                        StrataHaptics.light()
                        showSupportShare = true
                    } label: {
                        HStack(spacing: 14) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .fill(LumaTheme.onlineGreen)
                                    .frame(width: 52, height: 52)
                                Image(systemName: "rectangle.on.rectangle")
                                    .font(.title2.weight(.semibold))
                                    .foregroundStyle(.white)
                            }
                            VStack(alignment: .leading, spacing: 3) {
                                Text("让别人协助这台设备（屏幕共享）")
                                    .font(.headline)
                                    .foregroundStyle(.primary)
                                Text("发起局域网屏幕共享，供协助人员观看并指导")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.right").foregroundStyle(.secondary)
                        }
                        .padding(16)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
                    }
                    .buttonStyle(.plain)
                    .sheet(isPresented: $showSupportShare) { SupportShareView(discovery: discovery) }
                    #else
                    VStack(alignment: .leading, spacing: 10) {
                        HStack(spacing: 12) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 12, style: .continuous)
                                    .fill(LumaTheme.onlineGreen.opacity(0.14))
                                    .frame(width: 44, height: 44)
                                Image(systemName: "rectangle.on.rectangle")
                                    .font(.title3.weight(.semibold))
                                    .foregroundStyle(LumaTheme.onlineGreen)
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text("让别人协助这台设备（屏幕共享）")
                                    .font(.headline)
                                Text("当前为 SideStore 免费签名兼容的单 Target 日常版")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                        }
                        Text("本包已专注提供主动控制电脑、手机与平板能力；如需本机发起屏幕共享供他人协助，请使用含 ReplayKit 扩展的签名安装包。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(16)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
                    #endif
                    Button {
                        StrataHaptics.light()
                        showQRScanner = true
                    } label: {
                        HStack(spacing: 14) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 14, style: .continuous)
                                    .fill(LumaTheme.brandBlue)
                                    .frame(width: 52, height: 52)
                                Image(systemName: "qrcode.viewfinder")
                                    .font(.title2.weight(.semibold))
                                    .foregroundStyle(.white)
                            }
                            VStack(alignment: .leading, spacing: 3) {
                                Text("扫一扫电脑端二维码（推荐）")
                                    .font(.headline)
                                    .foregroundStyle(.primary)
                                Text("自动同步局域网、公网 IPv6、安全指纹与远程开机 MAC")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.right").foregroundStyle(.secondary)
                        }
                        .padding(16)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
                    }
                    .buttonStyle(.plain)

                    VStack(alignment: .leading, spacing: 14) {
                        Text("通过 9 位设备码连接")
                            .font(.headline)
                        Text("输入电脑端显示的 9 位设备码与 6 位安全验证码")
                            .font(.caption)
                            .foregroundStyle(.secondary)

                        VStack(spacing: 10) {
                            TextField("输入 9 位设备码（如 937 676 976）", text: $assistCode)
                                .font(.system(size: 18, weight: .semibold, design: .monospaced))
                                .keyboardType(.numberPad)
                                .focused($connectNumberFocused)
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                            TextField("输入 6 位安全验证码 / 固定密码", text: $assistPin)
                                .font(.system(size: 16, design: .monospaced))
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }

                        Button {
                            connectByDeviceCode()
                        } label: {
                            Text("立即连接")
                                .font(.headline)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 12)
                                .background(
                                    cleanDigits(assistCode).count < 9 ? Color.gray.opacity(0.35) : LumaTheme.brandBlue,
                                    in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                                )
                                .foregroundStyle(.white)
                        }
                        .disabled(cleanDigits(assistCode).count < 9)
                    }
                    .padding(18)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))

                    VStack(alignment: .leading, spacing: 14) {
                        HStack(spacing: 10) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .fill(LumaTheme.brandBlue.opacity(0.14))
                                    .frame(width: 36, height: 36)
                                Image(systemName: "iphone.and.arrow.forward")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(LumaTheme.brandBlue)
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                Text("协助手机 / 平板（Android / iOS）")
                                    .font(.headline)
                                Text("输入被协助设备显示的局域网地址、16 位指纹与本次验证码")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }

                        VStack(spacing: 10) {
                            TextField("设备地址（如 192.168.1.25 或 192.168.1.25:47990）", text: $mobileAssistAddress)
                                .font(.system(size: 15, design: .monospaced))
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                            TextField("16 位设备指纹", text: $mobileAssistFingerprint)
                                .font(.system(size: 15, design: .monospaced))
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.characters)
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                            TextField("本次验证码", text: $mobileAssistPin)
                                .font(.system(size: 15, design: .monospaced))
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }

                        Button {
                            connectMobileAssist()
                        } label: {
                            Text("连接协助")
                                .font(.headline)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 12)
                                .background(
                                    validMobileAssistInput ? LumaTheme.brandBlue : Color.gray.opacity(0.35),
                                    in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                                )
                                .foregroundStyle(.white)
                        }
                        .disabled(!validMobileAssistInput)
                    }
                    .padding(18)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))

                    DisclosureGroup("高级直连（自定义端口 / 域名连电脑）", isExpanded: $showAdvancedDirect) {
                        VStack(spacing: 10) {
                            TextField("设备名称（可选）", text: $manualName)
                                .textFieldStyle(.roundedBorder)
                            TextField("IP / 公网 IPv6 / 域名", text: $manualIp)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                            HStack(spacing: 10) {
                                TextField("端口（默认 47990）", text: $manualPort)
                                    .textFieldStyle(.roundedBorder)
                                    .keyboardType(.numberPad)
                                    .focused($manualPortFocused)
                                TextField("6 位验证码 / 固定密码", text: $manualPin)
                                    .textFieldStyle(.roundedBorder)
                            }
                            TextField("设备指纹（连接手机或平板时必填）", text: $manualFingerprint)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.characters)
                            Button {
                                let cleanIp = manualIp.trimmingCharacters(in: .whitespacesAndNewlines)
                                let port = UInt16(manualPort) ?? LumaConstants.defaultMediaPort
                                let fingerprint = manualFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
                                let id = fingerprint.isEmpty ? "manual-\(cleanIp)-\(port)" : "manual-\(cleanIp)-\(port)-\(fingerprint)"
                                let host = SavedHost(
                                    id: id,
                                    deviceCode: nil,
                                    name: manualName.isEmpty ? cleanIp : manualName,
                                    hostIp: cleanIp,
                                    candidateIps: [cleanIp],
                                    macAddress: nil,
                                    mediaPort: port,
                                    authToken: nil,
                                    lastPin: manualPin,
                                    pinnedIdentityPubB64: nil,
                                    pinnedIdentityFingerprint: fingerprint.isEmpty ? nil : fingerprint,
                                    gpuName: fingerprint.isEmpty ? "Windows PC" : "",
                                    resolutionText: nil,
                                    thumbnailJpegB64: nil
                                )
                                if fingerprint.isEmpty {
                                    appState.upsertHost(host)
                                }
                                appState.launchHost(host, panel: .desktop)
                            } label: {
                                Text("通过指定地址直连")
                                    .font(.subheadline.bold())
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 10)
                                    .background(manualIp.trimmingCharacters(in: .whitespaces).isEmpty ? Color.gray.opacity(0.35) : LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10))
                                    .foregroundStyle(.white)
                            }
                            .disabled(manualIp.trimmingCharacters(in: .whitespaces).isEmpty || !validManualFingerprint)
                        }
                        .padding(.top, 10)
                    }
                    .padding(16)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(LumaTheme.border(scheme)))
                }
                .padding(.horizontal, isCompact ? 16 : 24)
                .padding(.top, 12)
                .padding(.bottom, isCompact ? 96 : 28)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("远程协助")
            .toolbar {
                ToolbarItemGroup(placement: .keyboard) {
                    if connectNumberFocused || manualPortFocused {
                        Spacer()
                        Button("完成") {
                            connectNumberFocused = false
                            manualPortFocused = false
                        }
                    }
                }
            }
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private func connectMobileAssist() {
        let raw = mobileAssistAddress.trimmingCharacters(in: .whitespacesAndNewlines)
        let fingerprint = mobileAssistFingerprint.trimmingCharacters(in: .whitespacesAndNewlines).uppercased()
        let pin = mobileAssistPin.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty, !fingerprint.isEmpty, !pin.isEmpty else { return }

        var hostIp = raw
        var port = LumaConstants.defaultMediaPort
        if raw.hasPrefix("["), let closeBracket = raw.firstIndex(of: "]") {
            hostIp = String(raw[raw.index(after: raw.startIndex)..<closeBracket])
            let suffix = raw[raw.index(after: closeBracket)...]
            if suffix.hasPrefix(":"), let parsed = UInt16(suffix.dropFirst()) {
                port = parsed
            }
        } else if let colon = raw.lastIndex(of: ":"), raw.firstIndex(of: ":") == colon,
                  let parsed = UInt16(raw[raw.index(after: colon)...]) {
            hostIp = String(raw[..<colon])
            port = parsed
        }

        let host = SavedHost(
            id: "assist-\(hostIp)-\(port)-\(fingerprint)",
            deviceCode: nil,
            name: hostIp,
            hostIp: hostIp,
            candidateIps: [hostIp],
            macAddress: nil,
            mediaPort: port,
            authToken: nil,
            lastPin: pin,
            pinnedIdentityPubB64: nil,
            pinnedIdentityFingerprint: fingerprint,
            gpuName: "",
            resolutionText: nil,
            thumbnailJpegB64: nil
        )
        mobileAssistPin = ""
        appState.launchHost(host, panel: .desktop)
    }

    private func cleanDigits(_ s: String) -> String {
        s.filter { $0.isNumber }
    }

    private func connectByDeviceCode() {
        let code = cleanDigits(assistCode)
        // Preserve existing TOFU pinned Ed25519 identity & authToken if this host is already bound!
        if let lanMatch = discovery.discoveredHosts.first(where: { $0.deviceCode == code }) {
            let existing = appState.savedHosts.first(where: { $0.id == lanMatch.id || $0.deviceCode == code })
            let host = SavedHost(
                id: lanMatch.id,
                deviceCode: lanMatch.deviceCode,
                name: existing?.name ?? lanMatch.name,
                hostIp: lanMatch.ip,
                candidateIps: lanMatch.candidateIps,
                macAddress: lanMatch.macAddress ?? existing?.macAddress,
                mediaPort: lanMatch.mediaPort,
                authToken: assistPin.trimmingCharacters(in: .whitespaces).isEmpty ? existing?.authToken : nil,
                lastPin: assistPin.trimmingCharacters(in: .whitespaces).isEmpty ? existing?.lastPin : assistPin,
                pinnedIdentityPubB64: existing?.pinnedIdentityPubB64,
                gpuName: lanMatch.gpuName,
                resolutionText: lanMatch.resolution,
                thumbnailJpegB64: existing?.thumbnailJpegB64
            )
            appState.upsertHost(host)
            appState.launchHost(host, panel: .desktop)
            return
        }
        if var savedMatch = appState.savedHosts.first(where: { $0.deviceCode == code }) {
            if !assistPin.trimmingCharacters(in: .whitespaces).isEmpty {
                savedMatch.lastPin = assistPin
            }
            appState.upsertHost(savedMatch)
            appState.launchHost(savedMatch, panel: .desktop)
            return
        }
        if let groupMatch = appState.groupDevices.first(where: { $0.deviceCode == code }),
           let entry = resolvedDeviceEntry(for: groupMatch.id) {
            launchResolvedEntry(entry, panel: .desktop)
            return
        }
        showToast("首次连接异地新电脑请先扫一次二维码以安全交换身份密钥")
    }

    // MARK: - Page 3: 设置 (Figma M06 — Clean Real Controls, Zero Dead Switches)

    private func joinGroup(_ code: String) {
        groupError = !appState.joinGroup(code: code, worker: groupWorkerInput)
        if !groupError { groupCodeInput = ""; revealGroupCode = false }
    }

    private var groupSettings: some View {
        Section("叠境设备组") {
            TextField("Cloudflare Worker 地址（可选）", text: $groupWorkerInput)
                .keyboardType(.URL)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .onAppear { groupWorkerInput = appState.groupConfiguration?.worker ?? "" }
            if let configuration = appState.groupConfiguration {
                Button("保存 Worker 地址") { joinGroup(configuration.code) }
                Button(revealGroupCode ? "隐藏同步码" : "查看同步码") { revealGroupCode.toggle() }
                if revealGroupCode { Text(configuration.code).font(.footnote.monospaced()).textSelection(.enabled) }
                Button("复制同步码") { UIPasteboard.general.string = configuration.code }
                Button("退出设备组", role: .destructive) {
                    groupError = !appState.leaveGroup()
                    if !groupError { revealGroupCode = false }
                }
            } else {
                Button("创建设备组") { joinGroup(StrataCoreBridge.generateCode()) }
                Button("扫描设备组二维码") { showGroupScanner = true }
                SecureField("粘贴设备组同步码", text: $groupCodeInput)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("加入设备组") { joinGroup(groupCodeInput) }
                    .disabled(groupCodeInput.isEmpty)
            }
        }
    }

    private var settingsPage: some View {
        NavigationStack {
            Form {
                groupSettings
                Section("画质与流畅度") {
                    Picker("默认画质", selection: $appState.preferences.qualityPreset) {
                        ForEach(QualityPreset.allCases) { q in
                            Text(q.rawValue).tag(q)
                        }
                    }
                    .onChange(of: appState.preferences.qualityPreset) { preset in
                        appState.preferences.bitrateKbps = preset.defaultBitrateKbps
                        appState.savePreferences()
                    }

                    Picker("帧率上限", selection: $appState.preferences.fps) {
                        ForEach(QualityPreset.frameRates.reversed(), id: \.self) { fps in
                            Text("\(fps) FPS").tag(fps)
                        }
                    }

                    Picker("画面节奏", selection: $appState.preferences.framePacingMode) {
                        ForEach(FramePacingMode.allCases) { mode in
                            Text(mode.rawValue).tag(mode)
                        }
                    }

                    VStack(alignment: .leading) {
                        HStack {
                            Text("画质码率上限")
                            Spacer()
                            Text("\(appState.preferences.bitrateKbps / 1000) Mbps")
                                .foregroundStyle(LumaTheme.brandBlue)
                                .monospacedDigit()
                        }
                        Slider(
                            value: Binding(
                                get: { Double(appState.preferences.bitrateKbps) / 1000.0 },
                                set: { appState.preferences.bitrateKbps = UInt32($0) * 1000 }
                            ),
                            in: QualityPreset.bitrateRange,
                            step: 1
                        )
                    }
                }

                Section("操控与外设") {
                    if UIDevice.current.userInterfaceIdiom == .phone {
                        Picker("进远控默认屏幕方向", selection: $appState.preferences.streamOrientationMode) {
                            ForEach(StreamOrientationMode.allCases) { mode in
                                Text(mode.rawValue).tag(mode)
                            }
                        }
                    }
                    Toggle("屏幕触控默认开启虚拟鼠标", isOn: $appState.preferences.showVirtualMouseButtons)
                    Toggle("鼠标指针默认显示悬浮左右键", isOn: $appState.preferences.showFloatingMouseButtons)
                    Toggle("Apple Pencil 原生压感与倾斜透传", isOn: $appState.preferences.applePencilPenEnabled)
                    Toggle("切回 App 自动同步剪贴板", isOn: $appState.preferences.autoClipboardSync)
                    Toggle("双指自然滚动方向", isOn: $appState.preferences.naturalScrolling)
                    Toggle("妙控键盘 fn 映射为 Esc", isOn: $appState.preferences.fnMapsToEsc)
                    Toggle("Command 键映射为 Windows 键", isOn: $appState.preferences.cmdMapsToWin)
                    Toggle("FPS 陀螺仪微调瞄准", isOn: $appState.preferences.gyroAimEnabled)
                }

                Section("外观与显示") {
                    Picker("界面主题", selection: $appState.preferences.themeMode) {
                        ForEach(LumaThemeMode.allCases) { m in
                            Text(m.rawValue).tag(m)
                        }
                    }
                    Toggle("远控左侧显示极简传输 HUD", isOn: $appState.preferences.showStatsOverlay)
                }

                Section {
                    DisclosureGroup("高级编解码与权限检查", isExpanded: $showAdvancedSettings) {
                        Picker("视频编码", selection: $appState.preferences.codec) {
                            Text("HEVC / H.265（高清省流）").tag("hevc")
                            Text("H.264（极速兼容）").tag("h264")
                        }
                        Picker("声音模式", selection: $appState.preferences.audioCodec) {
                            Text("高清低延迟（Opus · 推荐）").tag("opus")
                            Text("局域网无损（PCM）").tag("pcm")
                            Text("极速省流（ADPCM）").tag("adpcm")
                            Text("关闭声音").tag("none")
                        }
                        Toggle("弱网抗丢包优化 (FEC)", isOn: $appState.preferences.fecEnabled)
                        Toggle("全色域原画色彩 (BT.709)", isOn: $appState.preferences.fullRangeSdr)

                        Button("检查系统本地网络、麦克风与相机权限") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }

                        Button("重新查看新手引导") {
                            showOnboarding = true
                        }
                    }
                } footer: {
                    let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "3.0.0"
                    Text("Strata 叠境 v\(ver) · 端到端加密零月费远程桌面")
                        .padding(.bottom, isCompact ? 80 : 16)
                }
            }
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.inline)
            .onChange(of: appState.preferences.themeMode) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.codec) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fps) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.bitrateKbps) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.framePacingMode) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.audioCodec) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fecEnabled) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fullRangeSdr) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fnMapsToEsc) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.cmdMapsToWin) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.showStatsOverlay) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.autoClipboardSync) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.naturalScrolling) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.gyroAimEnabled) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.streamOrientationMode) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.showVirtualMouseButtons) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.showFloatingMouseButtons) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.applePencilPenEnabled) { _ in appState.savePreferences() }
        }
    }

    private func showToast(_ text: String) {
        withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
            toastMessage = text
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.4) {
            withAnimation {
                if toastMessage == text { toastMessage = nil }
            }
        }
    }
}

/// First-Launch 2-Step Minimal Onboarding Sheet (Figma M01)
private struct OnboardingWelcomeSheet: View {
    let onSkip: () -> Void
    let onScanNow: () -> Void

    @Environment(\.colorScheme) private var scheme

    var body: some View {
        VStack(spacing: 24) {
            Spacer()
            Image("LaunchIcon")
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 88, height: 88)
                .clipShape(RoundedRectangle(cornerRadius: 22, style: .continuous))
                .shadow(color: Color.black.opacity(0.24), radius: 18, y: 8)

            VStack(spacing: 6) {
                Text("欢迎使用 Strata 叠境")
                    .font(.title2.bold())
                Text("把你的 Windows 电脑装进平板与手机，120Hz 超清低延迟直连")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 24)
            }

            VStack(alignment: .leading, spacing: 14) {
                stepRow(num: "1", title: "电脑双击打开「Strata.exe」", desc: "自动就绪局域网与外网加密直连，零桌面干扰浮窗")
                stepRow(num: "2", title: "扫码 1 秒安全绑定", desc: "自动同步安全指纹、多线路与快捷应用真实图标")
            }
            .padding(18)
            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
            .padding(.horizontal, 24)

            Spacer()

            VStack(spacing: 10) {
                Button(action: onScanNow) {
                    Label("立即扫码连接电脑", systemImage: "qrcode.viewfinder")
                        .font(.headline)
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 14)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .foregroundStyle(.white)
                }
                Button("先进入首页看看", action: onSkip)
                    .font(.subheadline.weight(.medium))
                    .foregroundStyle(.secondary)
                    .padding(.vertical, 6)
            }
            .padding(.horizontal, 24)
            .padding(.bottom, 26)
        }
        .background(LumaTheme.canvas(scheme).ignoresSafeArea())
    }

    private func stepRow(num: String, title: String, desc: String) -> some View {
        HStack(alignment: .top, spacing: 12) {
            Text(num)
                .font(.caption.bold())
                .foregroundStyle(.white)
                .frame(width: 24, height: 24)
                .background(LumaTheme.brandBlue, in: Circle())
            VStack(alignment: .leading, spacing: 2) {
                Text(title).font(.subheadline.bold())
                Text(desc).font(.caption).foregroundStyle(.secondary)
            }
        }
    }
}

/// Figma M03: Push-Navigated Device Detail View
/// Hero 16:9 desktop preview + Liquid Glass「进入桌面 ›」CTA + 3 quick actions + 4-Col Real PNG Quick Launch Apps Grid
private struct DeviceDetailView: View {
    let host: SavedHost
    let isLanOnline: Bool
    let isGroupOnline: Bool
    let onEnterDesktop: () -> Void
    let onViewOnly: () -> Void
    let onFiles: () -> Void
    let onTerminal: () -> Void
    let onLaunchApp: (QuickAppInfo) -> Void
    let onWakeOnLan: () -> Void
    let onRename: (() -> Void)?
    let onDelete: (() -> Void)?

    @Environment(\.colorScheme) private var scheme

    private var quickApps: [QuickAppInfo] {
        host.cachedQuickApps ?? []
    }

    var body: some View {
        ScrollView {
            VStack(alignment: .leading, spacing: 18) {
                // Hero 16:9 Live Desktop Preview + Centered Liquid Glass CTA
                ZStack {
                    previewBackdrop
                    LinearGradient(
                        colors: [.black.opacity(0.28), .black.opacity(0.18), .black.opacity(0.55)],
                        startPoint: .top,
                        endPoint: .bottom
                    )

                    VStack(spacing: 12) {
                        HStack {
                            HStack(spacing: 6) {
                                Circle()
                                    .fill((isLanOnline || isGroupOnline) ? LumaTheme.onlineGreen : Color.white.opacity(0.5))
                                    .frame(width: 7, height: 7)
                                Text(isLanOnline ? "局域网高速直连" : isGroupOnline ? "设备组在线直连" : "已绑定设备")
                                    .font(.caption.bold())
                                    .foregroundStyle(.white)
                            }
                            .padding(.horizontal, 11)
                            .padding(.vertical, 5)
                            .strataCapsuleGlass(tint: Color.black.opacity(0.25), dark: true, shadowRadius: 8)
                            Spacer()
                        }

                        Spacer()

                        Button {
                            StrataHaptics.medium()
                            onEnterDesktop()
                        } label: {
                            HStack(spacing: 7) {
                                Image(systemName: "play.fill")
                                    .font(.system(size: 13, weight: .bold))
                                Text("进入桌面")
                                    .font(.system(size: 16, weight: .bold))
                                Image(systemName: "chevron.right")
                                    .font(.system(size: 12, weight: .bold))
                            }
                            .foregroundStyle(.white)
                            .padding(.horizontal, 26)
                            .padding(.vertical, 13)
                            .strataCapsuleGlass(
                                tint: LumaTheme.brandBlue.opacity(0.72),
                                interactive: true,
                                dark: true,
                                shadowRadius: 16
                            )
                        }
                        .buttonStyle(.plain)

                        Spacer()

                        HStack {
                            Text("\(host.gpuName) · \(host.resolutionText ?? "高清桌面")")
                                .font(.caption)
                                .foregroundStyle(.white.opacity(0.9))
                                .lineLimit(1)
                            Spacer()
                        }
                    }
                    .padding(14)
                }
                .aspectRatio(16.0 / 9.0, contentMode: .fit)
                .clipShape(RoundedRectangle(cornerRadius: 20, style: .continuous))
                .shadow(color: .black.opacity(0.14), radius: 14, y: 6)

                // Primary Action Strip: 文件传输 / 仅观看 / 远程终端 / 更多
                HStack(spacing: 10) {
                    detailActionTile(icon: "folder.fill", title: "文件传输", tint: LumaTheme.brandBlue, action: onFiles)
                    detailActionTile(icon: "eye.fill", title: "仅观看", tint: .teal, action: onViewOnly)
                    detailActionTile(icon: "terminal.fill", title: "远程终端", tint: .indigo, action: onTerminal)

                    Menu {
                        Button("远程开机 (WOL)", systemImage: "power.circle", action: onWakeOnLan)
                        if let onRename = onRename {
                            Button("修改备注名称", systemImage: "pencil", action: onRename)
                        }
                        if let onDelete = onDelete {
                            Divider()
                            Button("解绑此设备", systemImage: "trash", role: .destructive, action: onDelete)
                        }
                    } label: {
                        VStack(spacing: 6) {
                            Image(systemName: "ellipsis.circle.fill")
                                .font(.system(size: 20, weight: .semibold))
                                .foregroundStyle(.secondary)
                            Text("更多")
                                .font(.caption.bold())
                                .foregroundStyle(.primary)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 13)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(LumaTheme.border(scheme)))
                    }
                }

                // 4-Column Quick Launch Apps Grid (Real 64×64 Windows PNG Icons!)
                VStack(alignment: .leading, spacing: 12) {
                    HStack {
                        Label("快速启动应用", systemImage: "square.grid.2x2.fill")
                            .font(.subheadline.bold())
                        Spacer()
                        if !quickApps.isEmpty {
                            Text("\(quickApps.count) 个应用")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }

                    if quickApps.isEmpty {
                        HStack(spacing: 10) {
                            Image(systemName: "sparkles")
                                .foregroundStyle(LumaTheme.brandBlue)
                            Text("进入桌面一次后，将自动同步电脑桌面与开始菜单常用应用及真实图标，下次一键直达。")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                        .padding(14)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(LumaTheme.border(scheme)))
                    } else {
                        let cols = Array(repeating: GridItem(.flexible(), spacing: 10), count: 4)
                        LazyVGrid(columns: cols, spacing: 14) {
                            ForEach(quickApps) { app in
                                Button {
                                    StrataHaptics.light()
                                    onLaunchApp(app)
                                } label: {
                                    VStack(spacing: 7) {
                                        QuickAppIconThumb(app: app, size: 48)
                                            .shadow(color: .black.opacity(0.10), radius: 5, y: 2)
                                        Text(app.name)
                                            .font(.system(size: 11, weight: .medium))
                                            .foregroundStyle(.primary)
                                            .lineLimit(1)
                                            .truncationMode(.tail)
                                    }
                                    .frame(maxWidth: .infinity)
                                }
                                .buttonStyle(.plain)
                            }
                        }
                        .padding(14)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))
                    }
                }
            }
            .padding(16)
        }
        .background(LumaTheme.canvas(scheme))
        .navigationTitle(host.name)
        .navigationBarTitleDisplayMode(.inline)
    }

    @ViewBuilder
    private var previewBackdrop: some View {
        if let b64 = host.thumbnailJpegB64,
           let data = Data(base64Encoded: b64),
           let uiImg = UIImage(data: data) {
            Image(uiImage: uiImg)
                .resizable()
                .aspectRatio(contentMode: .fill)
        } else {
            LinearGradient(
                colors: [Color(red: 0.11, green: 0.16, blue: 0.28), Color(red: 0.06, green: 0.09, blue: 0.16)],
                startPoint: .topLeading,
                endPoint: .bottomTrailing
            )
        }
    }

    private func detailActionTile(icon: String, title: String, tint: Color, action: @escaping () -> Void) -> some View {
        Button {
            StrataHaptics.light()
            action()
        } label: {
            VStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.system(size: 20, weight: .semibold))
                    .foregroundStyle(tint)
                Text(title)
                    .font(.caption.bold())
                    .foregroundStyle(.primary)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 13)
            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(LumaTheme.border(scheme)))
        }
        .buttonStyle(.plain)
    }
}
