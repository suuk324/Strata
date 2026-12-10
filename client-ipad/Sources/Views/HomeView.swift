import SwiftUI
import CryptoKit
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

struct HomeView: View {
    @ObservedObject var appState: AppState
    @StateObject private var discovery = LanDiscoveryService()

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @Environment(\.colorScheme) private var scheme
    @Environment(\.scenePhase) private var scenePhase

    @State private var selectedTab: MainTab = .devices
    @State private var deviceNavPath: [String] = [] // NavigationStack push IDs -> DeviceDetailView (M03)
    @State private var searchText = ""
    @State private var showQRScanner = false
    @State private var showGroupScanner = false
    @State private var showGroupManagerSheet = false
    @State private var confirmResetGroupSecret = false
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
        return value.isEmpty || value.range(of: "^([0-9A-Fa-f]{16}|[0-9A-Fa-f]{64})$", options: .regularExpression) != nil
    }

    // Settings collapsible advanced section
    @State private var showAdvancedSettings = false
    @State private var showNetworkCaveats = false
    @State private var toastMessage: String?

    private var isCompact: Bool { hSizeClass == .compact }

    private var shouldShowFloatingTabBar: Bool {
        isCompact && !(selectedTab == .devices && !deviceNavPath.isEmpty)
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
            discovery.onPeerInjected = { [weak state = appState] peer in
                state?.injectDiscoveredLanPeer(peer)
            }
            discovery.onPeerRemoved = { [weak state = appState] id in
                state?.removeDiscoveredLanPeer(id: id)
            }
            discovery.start()
            if !appState.preferences.hasCompletedOnboarding {
                showOnboarding = true
            }
        }
        .onDisappear { discovery.stop() }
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
            QRScannerSheet(
                onScanned: { payload in handleScannedPairingQr(payload) },
                onGroupPayload: { code, worker in joinGroup(code, scannedWorker: worker) }
            )
        }
        .sheet(isPresented: $showGroupScanner, onDismiss: {
            if let host = scannedHost {
                scannedHost = nil
                appState.launchHost(host, panel: .desktop)
            }
        }) {
            QRScannerSheet(
                onScanned: nil,
                onGroupPayload: { code, worker in joinGroup(code, scannedWorker: worker) }
            )
        }
        .sheet(isPresented: $showGroupManagerSheet) {
            GroupSpaceManagerSheet(
                appState: appState,
                groupWorkerInput: $groupWorkerInput,
                revealGroupCode: $revealGroupCode,
                confirmResetGroupSecret: $confirmResetGroupSecret,
                showGroupScanner: $showGroupScanner,
                showToast: showToast
            )
        }
        .alert(
            "扫描到新的设备空间",
            isPresented: Binding(
                get: { appState.pendingGroupConflict != nil },
                set: { if !$0 { appState.pendingGroupConflict = nil } }
            ),
            presenting: appState.pendingGroupConflict
        ) { conflict in
            Button("合并到当前空间（保留现有设备）") {
                let pendingHost = conflict.scannedHost
                appState.resolveGroupConflict(merge: true)
                showToast("已合并至当前设备空间")
                if let h = pendingHost { appState.launchHost(h, panel: .desktop) }
            }
            Button("切换到新空间（仅保留新空间）", role: .destructive) {
                let pendingHost = conflict.scannedHost
                appState.resolveGroupConflict(merge: false)
                showToast("已切换至新设备空间")
                if let h = pendingHost { appState.launchHost(h, panel: .desktop) }
            }
            Button("取消", role: .cancel) {
                appState.pendingGroupConflict = nil
            }
        } message: { _ in
            Text("当前已加入一个设备空间。请选择将新扫码设备合并加入，或切换到新的设备空间，防止误覆盖已有设备。")
        }
        .alert("无法更新设备空间", isPresented: $groupError) {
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
                        thumbnailJpegB64: existing?.thumbnailJpegB64,
                        osName: d.os,
                        ed25519Hex: existing?.ed25519Hex ?? d.ed25519Hex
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
            Text("在电脑端「Strata Remote」主界面查看 6 位验证码，首次配对后下次一键秒连。")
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
                    let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "5.1.1"
                    Text("Strata 远程")
                        .font(.headline)
                    Text("v\(ver) · 120Hz 原画")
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

                    if appState.groupConfiguration != nil,
                       let hub = appState.hubStatus,
                       hub.isError,
                       hub.isCustomWorker || !(appState.groupConfiguration?.worker.isEmpty ?? true) {
                        HStack(alignment: .top, spacing: 10) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundStyle(LumaTheme.dangerRed)
                                .padding(.top, 2)
                            VStack(alignment: .leading, spacing: 3) {
                                Text("自建信令 Worker 连接异常（\(hub.stateLabel)）")
                                    .font(.caption.bold())
                                    .foregroundStyle(.primary)
                                Text(hub.detail?.isEmpty == false ? hub.detail! : "请检查 Worker 地址、域名解析或 TLS 握手是否正常。")
                                    .font(.caption2)
                                    .foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                            Spacer()
                            Button("去检查") {
                                StrataHaptics.light()
                                selectedTab = .settings
                            }
                            .font(.caption.bold())
                        }
                        .padding(12)
                        .background(LumaTheme.dangerRed.opacity(0.12), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 13, style: .continuous).stroke(LumaTheme.dangerRed.opacity(0.30)))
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
                                Button {
                                    StrataHaptics.light()
                                    showGroupManagerSheet = true
                                } label: {
                                    HStack(spacing: 5) {
                                        Image(systemName: appState.groupConfiguration != nil ? "checkmark.shield.fill" : "person.2.badge.key")
                                            .font(.caption.weight(.semibold))
                                        Text(appState.groupConfiguration != nil ? "设备空间 (\(appState.groupDevices.count))" : "加入设备空间")
                                            .font(.caption.weight(.semibold))
                                    }
                                    .padding(.horizontal, 10)
                                    .padding(.vertical, 5)
                                    .background(LumaTheme.brandBlue.opacity(0.12), in: Capsule())
                                    .foregroundStyle(LumaTheme.brandBlue)
                                }
                                .buttonStyle(.plain)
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
                                    let lanOnline = entry.liveLan != nil || entry.group?.isLanReachable == true
                                    let usbOnline = entry.liveLan?.isUsb == true || entry.group?.isUsbReachable == true
                                    let groupOnline = entry.group?.online == true
                                    let isOnline = lanOnline || usbOnline || groupOnline
                                    let allowDirect = entry.group?.allowDirect ?? merged.isWindowsHost
                                    let wolEligible = !isOnline
                                        && allowDirect
                                        && merged.isWindowsHost
                                        && merged.hasWiredMac
                                        && (entry.group?.isWolCapable == true || lanOnline || !(entry.group?.lanIps ?? []).isEmpty || !merged.allCandidateEndpoints.filter { !$0.contains(":") }.isEmpty)
                                    DeviceCardView(
                                        title: merged.name,
                                        subtitle: !allowDirect ? "\(subtitle) · 仅控制端" : subtitle,
                                        deviceCode: merged.deviceCode,
                                        isLanOnline: lanOnline,
                                        isUsbOnline: usbOnline,
                                        isGroupOnline: groupOnline,
                                        allowDirect: allowDirect,
                                        hasMac: merged.hasWiredMac,
                                        thumbnailB64: merged.thumbnailJpegB64,
                                        onConnect: {
                                            if allowDirect {
                                                launchResolvedEntry(entry, panel: .desktop)
                                            } else {
                                                showToast("该设备仅支持作为控制端，暂不支持被远程控制")
                                            }
                                        },
                                        onOpenDetail: {
                                            if allowDirect {
                                                deviceNavPath.append(entry.id)
                                            } else {
                                                showToast("该设备仅支持作为控制端，暂不支持被远程控制")
                                            }
                                        },
                                        onFiles: {
                                            launchResolvedEntry(entry, panel: .files)
                                        },
                                        onTerminal: {
                                            launchResolvedEntry(entry, panel: .terminal)
                                        },
                                        onWakeOnLan: wolEligible ? { triggerWakeOnLan(for: merged) } : nil,
                                        onRename: entry.saved.map { saved in
                                            {
                                                renameText = saved.name
                                                renameTarget = saved
                                            }
                                        },
                                        onEditMac: merged.isWindowsHost ? {
                                            macText = merged.macAddress ?? ""
                                            macTarget = merged
                                        } : nil,
                                        onDelete: entry.saved.map { saved in
                                            {
                                                appState.removeHost(id: saved.id)
                                                showToast("已移除「\(saved.name)」")
                                            }
                                        },
                                        onKickFromGroup: (entry.group != nil && (entry.group?.source != "lan")) ? {
                                            let submitted = appState.removeGroupDevice(deviceId: entry.id)
                                            showToast(submitted ? "已提交移除「\(merged.name)」的请求" : "无法提交设备移除请求")
                                        } : nil
                                    )
                                }
                            }
                        }

                        if !discoveredUnpaired.isEmpty {
                            Text("附近可直接连接的设备 (\(discoveredUnpaired.count))")
                                .font(.subheadline.bold())
                                .foregroundStyle(.secondary)
                                .padding(.top, 4)

                            VStack(spacing: 10) {
                                ForEach(discoveredUnpaired) { d in
                                    HStack(spacing: 12) {
                                        Image(systemName: d.isUsb ? "cable.connector" : "desktopcomputer")
                                            .font(.title3)
                                            .foregroundStyle(LumaTheme.brandBlue)
                                            .frame(width: 42, height: 42)
                                            .background(LumaTheme.brandBlue.opacity(0.12), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                                        VStack(alignment: .leading, spacing: 2) {
                                            HStack(spacing: 6) {
                                                Text(d.name).font(.subheadline.bold())
                                                Text(d.isUsb ? "USB 直连" : "局域网")
                                                    .font(.system(size: 10, weight: .semibold))
                                                    .padding(.horizontal, 6)
                                                    .padding(.vertical, 2)
                                                    .background(LumaTheme.onlineGreen.opacity(0.14), in: Capsule())
                                                    .foregroundStyle(LumaTheme.onlineGreen)
                                            }
                                            Text("\(d.gpuName) · \(d.ip)")
                                                .font(.caption)
                                                .foregroundStyle(.secondary)
                                        }
                                        Spacer()
                                        Button("连接") {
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
                        showToast("正在刷新局域网设备")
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
                    let lanOnline = entry.liveLan != nil || entry.group?.isLanReachable == true
                    let usbOnline = entry.liveLan?.isUsb == true || entry.group?.isUsbReachable == true
                    let isOnline = lanOnline || usbOnline || (entry.group?.online == true)
                    let allowDirect = entry.group?.allowDirect ?? entry.effective.isWindowsHost
                    let wolEligible = !isOnline
                        && allowDirect
                        && entry.effective.isWindowsHost
                        && entry.effective.hasWiredMac
                        && (entry.group?.isWolCapable == true || lanOnline || !(entry.group?.lanIps ?? []).isEmpty || !entry.effective.allCandidateEndpoints.filter { !$0.contains(":") }.isEmpty)
                    DeviceDetailView(
                        host: entry.effective,
                        isLanOnline: lanOnline,
                        isUsbOnline: usbOnline,
                        isGroupOnline: entry.group?.online == true,
                        allowDirect: allowDirect,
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
                        onWakeOnLan: wolEligible ? { triggerWakeOnLan(for: entry.effective) } : nil,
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
            Text("在 Windows 电脑上打开「Strata Remote」，用下方扫码即可 1 秒安全绑定，在家出门全自动高速直连。")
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
            Button {
                StrataHaptics.light()
                showGroupManagerSheet = true
            } label: {
                Label(appState.groupConfiguration != nil ? "管理我的设备空间" : "加入已有设备空间", systemImage: "person.2.badge.key")
                    .font(.subheadline.weight(.semibold))
                    .foregroundStyle(LumaTheme.brandBlue)
            }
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
        for group in appState.groupDevices where !seen.contains(group.id) && group.source != "lan" {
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
                if merged.ed25519Hex == nil { merged.ed25519Hex = group.ed25519Hex }
                if !group.os.isEmpty { merged.osName = group.os }
                if merged.resolutionText == nil, !group.resolution.isEmpty { merged.resolutionText = group.resolution }
                if !group.gpuName.isEmpty, merged.gpuName.isEmpty || merged.gpuName == "Windows PC" {
                    merged.gpuName = group.gpuName
                }
                if let port = group.mediaPort, port > 0, liveLan == nil { merged.mediaPort = port }
                var combined = merged.candidateIps ?? []
                for ep in (group.lanIps ?? []) + (group.ipv6Addrs ?? []) + (group.meshIps ?? []) where !combined.contains(ep) {
                    combined.append(ep)
                }
                if !combined.isEmpty {
                    merged.candidateIps = combined
                    if merged.hostIp.isEmpty { merged.hostIp = combined[0] }
                }
                let isGroupMember = (group.source == "group" || group.source == "both" || group.source == nil)
                if isGroupMember && group.online && group.allowDirect { merged.groupDeviceId = group.id }
            }
            return ResolvedDeviceEntry(id: saved.id, effective: merged, saved: saved, group: group, liveLan: liveLan)
        }
        guard let group else { return nil }
        let groupEndpoints = (group.lanIps ?? []) + (group.ipv6Addrs ?? []) + (group.meshIps ?? [])
        let candidateIps = liveLan?.candidateIps ?? (groupEndpoints.isEmpty ? nil : groupEndpoints)
        let isGroupMember = (group.source == "group" || group.source == "both" || group.source == nil)
        let synthesized = SavedHost(
            id: group.id,
            deviceCode: group.deviceCode.isEmpty ? nil : group.deviceCode,
            name: group.hostName,
            hostIp: liveLan?.ip ?? groupEndpoints.first ?? "",
            candidateIps: candidateIps,
            macAddress: liveLan?.macAddress ?? group.macAddress,
            mediaPort: liveLan?.mediaPort ?? group.mediaPort ?? 47990,
            pinnedIdentityPubB64: group.identityPublicKey,
            gpuName: liveLan?.gpuName ?? (group.gpuName.isEmpty ? (group.os.isEmpty ? "Windows PC" : group.os) : group.gpuName),
            resolutionText: liveLan?.resolution ?? (group.resolution.isEmpty ? nil : group.resolution),
            thumbnailJpegB64: nil,
            groupDeviceId: (isGroupMember && group.online && group.allowDirect) ? group.id : nil,
            osName: liveLan?.os ?? (group.os.isEmpty ? "Windows" : group.os),
            ed25519Hex: liveLan?.ed25519Hex ?? group.ed25519Hex
        )
        return ResolvedDeviceEntry(id: group.id, effective: synthesized, saved: nil, group: group, liveLan: liveLan)
    }

    private func launchResolvedEntry(_ entry: ResolvedDeviceEntry, panel: LaunchPanel) {
        if entry.saved != nil {
            appState.upsertHost(entry.effective)
            appState.launchHost(entry.effective, panel: panel)
            return
        }
        if entry.effective.groupDeviceId != nil || entry.liveLan != nil || entry.group?.isLanReachable == true || entry.group?.isUsbReachable == true {
            appState.upsertHost(entry.effective)
            appState.launchHost(entry.effective, panel: panel)
        } else if let live = entry.liveLan {
            pendingDiscoveredHost = live
            pendingLaunchPanel = panel
        } else {
            showToast("该设备当前离线或未开启同空间直连")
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
        m.osName = live.os
        if let hex = live.ed25519Hex { m.ed25519Hex = hex }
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
                        Text("通过 9 位设备码远程协助")
                            .font(.headline)
                        Text("支持连接电脑与安卓手机，输入 9 位设备码与一次性 PIN 验证码即可快速发起协助")
                            .font(.caption)
                            .foregroundStyle(.secondary)

                        VStack(spacing: 10) {
                            TextField("输入 9 位设备码（如 937 676 976）", text: $assistCode)
                                .font(.system(size: 18, weight: .semibold, design: .monospaced))
                                .keyboardType(.numberPad)
                                .focused($connectNumberFocused)
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

                            TextField("输入 6 位一次性 PIN / 访问密码", text: $assistPin)
                                .font(.system(size: 16, design: .monospaced))
                                .padding(12)
                                .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        }

                        Button {
                            connectByDeviceCode()
                        } label: {
                            Text("立即协助连接")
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

                    VStack(alignment: .leading, spacing: 10) {
                        HStack(spacing: 10) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    .fill(LumaTheme.warnAmber.opacity(0.14))
                                    .frame(width: 36, height: 36)
                                Image(systemName: "iphone.and.arrow.forward")
                                    .font(.subheadline.weight(.semibold))
                                    .foregroundStyle(LumaTheme.warnAmber)
                            }
                            VStack(alignment: .leading, spacing: 2) {
                                HStack(spacing: 6) {
                                    Text("协助手机 / 平板（Android / iOS）")
                                        .font(.headline)
                                    Text("v5.2.0 开放")
                                        .font(.system(size: 10, weight: .semibold))
                                        .padding(.horizontal, 6)
                                        .padding(.vertical, 2)
                                        .background(LumaTheme.warnAmber.opacity(0.16), in: Capsule())
                                        .foregroundStyle(LumaTheme.warnAmber)
                                }
                                Text("跨端移动互助正在升级至 v5 统一握手协议")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }

                        Text("手机控手机跨端协议将在 v5.2.0 统一至 v5 后开放，当前可直接使用本页 9 位码或设备空间连接电脑端。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(18)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 18, style: .continuous).stroke(LumaTheme.border(scheme)))

                    DisclosureGroup("手动 IP / DDNS 直连（高级）", isExpanded: $showAdvancedDirect) {
                        VStack(spacing: 10) {
                            TextField("设备名称（可选）", text: $manualName)
                                .textFieldStyle(.roundedBorder)
                            TextField("IP / 公网 IPv6 / DDNS 域名", text: $manualIp)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                            HStack(spacing: 10) {
                                TextField("端口（默认 47990）", text: $manualPort)
                                    .textFieldStyle(.roundedBorder)
                                    .keyboardType(.numberPad)
                                    .focused($manualPortFocused)
                                TextField("访问密码 / 6 位 PIN", text: $manualPin)
                                    .textFieldStyle(.roundedBorder)
                            }
                            TextField("16 位指纹或 64 位 Ed25519 公钥（跨设备时填）", text: $manualFingerprint)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.characters)
                            Button {
                                let cleanIp = manualIp.trimmingCharacters(in: .whitespacesAndNewlines)
                                let port = UInt16(manualPort) ?? LumaConstants.defaultMediaPort
                                let rawFp = manualFingerprint.trimmingCharacters(in: .whitespacesAndNewlines)
                                let upperFp = rawFp.uppercased()
                                let publicKey = resolveDirectPublicKey(upperFp, host: cleanIp)
                                guard upperFp.isEmpty || publicKey != nil else {
                                    showToast("找不到与指纹匹配的公钥，请使用 64 位 Ed25519 公钥")
                                    return
                                }
                                let endpoint: String
                                if cleanIp.hasPrefix("[") || (cleanIp.contains(":") && cleanIp.filter({ $0 == ":" }).count == 1) {
                                    endpoint = cleanIp
                                } else if cleanIp.contains(":") {
                                    endpoint = "[\(cleanIp)]:\(port)"
                                } else {
                                    endpoint = "\(cleanIp):\(port)"
                                }
                                let matchedSaved = appState.savedHosts.first {
                                    $0.hostIp == cleanIp || ($0.candidateIps ?? []).contains(cleanIp)
                                        || (!upperFp.isEmpty && $0.pinnedIdentityFingerprint == upperFp)
                                }
                                let matchedGroup = appState.groupDevices.first {
                                    ($0.lanIps ?? []).contains(cleanIp) || ($0.ipv6Addrs ?? []).contains(cleanIp)
                                }
                                let id = matchedSaved?.id ?? matchedGroup?.id ?? (upperFp.isEmpty ? "manual-\(cleanIp)-\(port)" : "manual-\(cleanIp)-\(port)-\(upperFp)")
                                let host = SavedHost(
                                    id: id,
                                    deviceCode: matchedSaved?.deviceCode ?? matchedGroup?.deviceCode,
                                    name: manualName.isEmpty ? (matchedSaved?.name ?? matchedGroup?.hostName ?? cleanIp) : manualName,
                                    hostIp: cleanIp,
                                    candidateIps: [cleanIp],
                                    macAddress: matchedSaved?.macAddress ?? matchedGroup?.macAddress,
                                    mediaPort: port,
                                    authToken: matchedSaved?.authToken,
                                    lastPin: manualPin.trimmingCharacters(in: .whitespacesAndNewlines),
                                    pinnedIdentityPubB64: matchedSaved?.pinnedIdentityPubB64 ?? matchedGroup?.identityPublicKey,
                                    pinnedIdentityFingerprint: upperFp.count == 16 ? upperFp : matchedSaved?.pinnedIdentityFingerprint,
                                    gpuName: matchedSaved?.gpuName ?? matchedGroup?.gpuName ?? "Windows PC",
                                    resolutionText: matchedSaved?.resolutionText ?? matchedGroup?.resolution,
                                    thumbnailJpegB64: matchedSaved?.thumbnailJpegB64,
                                    groupDeviceId: matchedGroup?.id ?? matchedSaved?.groupDeviceId,
                                    osName: matchedGroup?.os ?? matchedSaved?.osName ?? "Windows",
                                    ed25519Hex: publicKey ?? matchedSaved?.ed25519Hex ?? matchedGroup?.ed25519Hex,
                                    isManualDirect: true,
                                    manualEndpoint: endpoint
                                )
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

    private static func decodePublicKeyHex(_ hex: String) -> Data? {
        guard hex.utf8.count == 64 else { return nil }
        let bytes = Array(hex.utf8)
        let decoded = stride(from: 0, to: bytes.count, by: 2).compactMap {
            UInt8(String(decoding: bytes[$0..<$0 + 2], as: UTF8.self), radix: 16)
        }
        return decoded.count == 32 ? Data(decoded) : nil
    }

    private func resolveDirectPublicKey(_ value: String, host: String) -> String? {
        if value.count == 64 { return value.lowercased() }
        let candidates = appState.savedHosts.compactMap { saved in
            saved.ed25519Hex ?? saved.pinnedIdentityPubB64.flatMap { Data(base64Encoded: $0)?.hexString }
        } + appState.groupDevices.compactMap { group in
            group.ed25519Hex ?? group.identityPublicKey.flatMap { Data(base64Encoded: $0)?.hexString }
        } + discovery.discoveredHosts.compactMap(\.ed25519Hex)
        if !value.isEmpty {
            return candidates.first { hex in
                guard let key = Self.decodePublicKeyHex(hex), key.count == 32 else { return false }
                return Data(SHA256.hash(data: key).prefix(8)).hexString.uppercased() == value
            }
        }
        return discovery.discoveredHosts.first { $0.ip == host || $0.candidateIps.contains(host) }?.ed25519Hex
    }

    private func cleanDigits(_ s: String) -> String {
        s.filter { $0.isNumber }
    }

    private func connectByDeviceCode() {
        let code = cleanDigits(assistCode)
        let cleanPin = assistPin.trimmingCharacters(in: .whitespacesAndNewlines)
        guard code.count == 9 else {
            showToast("请输入完整的 9 位设备码")
            return
        }
        // Preserve existing TOFU pinned Ed25519 identity & authToken if this host is already locally discovered or paired!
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
                authToken: cleanPin.isEmpty ? existing?.authToken : nil,
                lastPin: cleanPin.isEmpty ? existing?.lastPin : cleanPin,
                pinnedIdentityPubB64: existing?.pinnedIdentityPubB64,
                gpuName: lanMatch.gpuName,
                resolutionText: lanMatch.resolution,
                thumbnailJpegB64: existing?.thumbnailJpegB64,
                osName: lanMatch.os,
                ed25519Hex: lanMatch.ed25519Hex ?? existing?.ed25519Hex
            )
            appState.upsertHost(host)
            appState.launchHost(host, panel: .desktop)
            return
        }
        if var savedMatch = appState.savedHosts.first(where: { $0.deviceCode == code }) {
            if !cleanPin.isEmpty {
                savedMatch.lastPin = cleanPin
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
        guard !cleanPin.isEmpty else {
            showToast("请输入被控端显示的一次性 6 位 PIN 验证码")
            return
        }
        let assistHost = SavedHost(
            id: "assist-\(code)",
            deviceCode: code,
            name: "远程协助 \(LumaTheme.formatDeviceCode(code))",
            hostIp: "",
            candidateIps: nil,
            macAddress: nil,
            mediaPort: LumaConstants.defaultMediaPort,
            authToken: nil,
            lastPin: cleanPin,
            pinnedIdentityPubB64: nil,
            gpuName: "跨网远程协助",
            resolutionText: nil,
            thumbnailJpegB64: nil,
            isManualDirect: false
        )
        assistPin = ""
        appState.launchHost(assistHost, panel: .desktop)
    }

    // MARK: - Page 3: 设置 (Clean 3-Tab UX + 高级网络)

    private func handleScannedPairingQr(_ payload: PairingQrPayload) {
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
        if !payload.isTemporaryAssistOnly,
           let groupCode = payload.groupCode,
           let validCode = StrataCoreBridge.validatedCode(groupCode) {
            let cleanWorker = StrataGroupQrParser.sanitizeWorkerUrl(payload.groupWorker)
            if !cleanWorker.isEmpty || payload.groupWorker != nil {
                groupWorkerInput = cleanWorker
            }
            let joined = appState.requestGroupJoinFromQr(
                code: validCode,
                worker: cleanWorker,
                scannedHost: host
            )
            if !joined && appState.pendingGroupConflict != nil {
                scannedHost = nil
                return
            }
            if joined {
                host.groupDeviceId = payload.hostId
            }
            appState.upsertHost(host)
            scannedHost = host
            return
        }
        // Temporary assist pairing QR: connect one-time only, NEVER join Device Space or persist permanently.
        host.groupDeviceId = nil
        showToast("已识别一次性远程协助二维码，仅本次生效，不会加入设备空间")
        scannedHost = host
    }

    private func joinGroup(_ rawInput: String, scannedWorker: String? = nil) {
        guard let extracted = StrataCoreBridge.extractGroupPayload(rawInput) else {
            groupError = true
            return
        }
        let resolvedWorker = StrataGroupQrParser.sanitizeWorkerUrl(
            scannedWorker ?? extracted.worker ?? groupWorkerInput
        )
        if scannedWorker != nil || extracted.worker != nil {
            groupWorkerInput = resolvedWorker
        }
        if let existing = appState.groupConfiguration, existing.code != extracted.code {
            _ = appState.requestGroupJoinFromQr(code: extracted.code, worker: resolvedWorker)
            groupCodeInput = ""
            return
        }
        groupError = !appState.joinGroup(code: extracted.code, worker: resolvedWorker)
        if !groupError {
            groupCodeInput = ""
            revealGroupCode = false
            showToast("已保存配置，正在连接设备空间")
        }
    }

    private var groupSettings: some View {
        Section("我的设备空间") {
            if let configuration = appState.groupConfiguration {
                Button("管理设备空间（\(appState.groupDevices.count) 台设备）") {
                    showGroupManagerSheet = true
                }
                Button(revealGroupCode ? "隐藏空间恢复码" : "导出空间恢复码") { revealGroupCode.toggle() }
                if revealGroupCode {
                    Text(configuration.code)
                        .font(.footnote.monospaced())
                        .textSelection(.enabled)
                }
                Button("复制恢复码") {
                    UIPasteboard.general.string = configuration.code
                    showToast("已复制设备空间恢复码")
                }
                Button("扫码合并或切换新空间") { showGroupScanner = true }
                Button("退出设备空间", role: .destructive) {
                    groupError = !appState.leaveGroup()
                    if !groupError { revealGroupCode = false }
                }
            } else {
                Button("创建我的设备空间") { joinGroup(StrataCoreBridge.generateCode()) }
                Button("扫一扫二维码一步入组") { showGroupScanner = true }
                SecureField("粘贴恢复码加入空间", text: $groupCodeInput)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                Button("通过恢复码加入") { joinGroup(groupCodeInput) }
                    .disabled(groupCodeInput.isEmpty)
            }
        }
        .onAppear {
            groupWorkerInput = appState.groupConfiguration?.worker ?? ""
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

                Section("网络与连接") {
                    NavigationLink {
                        AdvancedNetworkSettingsView(
                            appState: appState,
                            groupWorkerInput: $groupWorkerInput,
                            showToast: showToast
                        )
                    } label: {
                        HStack(spacing: 10) {
                            Image(systemName: "network.badge.shield.half.filled")
                                .foregroundStyle(LumaTheme.brandBlue)
                            VStack(alignment: .leading, spacing: 2) {
                                Text("高级网络与一键诊断")
                                Text("网络体检、Worker 信令、Cloudflare / 自建 coturn 中继")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                        }
                    }

                    DisclosureGroup("使用前必读 / 常见网络问题", isExpanded: $showNetworkCaveats) {
                        NetworkCaveatsContentView()
                    }
                }

                Section {
                    DisclosureGroup("高级编解码与权限检查", isExpanded: $showAdvancedSettings) {
                        Picker("视频编码", selection: $appState.preferences.codec) {
                            Text("HEVC / H.265（高清省流）").tag("hevc")
                            Text("H.264（极速兼容）").tag("h264")
                        }
                        Toggle(
                            "开启远程声音（Opus 48kHz + RED）",
                            isOn: Binding(
                                get: { appState.preferences.audioCodec != "none" },
                                set: { appState.preferences.audioCodec = $0 ? "opus" : "none" }
                            )
                        )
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
                    let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "5.1.1"
                    Text("Strata 远程 (Strata Remote) v\(ver) · 端到端加密零月费远程桌面")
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
                Text("欢迎使用 Strata 远程")
                    .font(.title2.bold())
                Text("把你的 Windows 电脑装进平板与手机，120Hz 超清低延迟直连")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 24)
            }

            VStack(alignment: .leading, spacing: 14) {
                stepRow(num: "1", title: "电脑打开「Strata Remote」", desc: "自动就绪局域网与外网加密直连，零桌面干扰浮窗")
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
    var isUsbOnline: Bool = false
    let isGroupOnline: Bool
    var allowDirect: Bool = true
    let onEnterDesktop: () -> Void
    let onViewOnly: () -> Void
    let onFiles: () -> Void
    let onTerminal: () -> Void
    let onLaunchApp: (QuickAppInfo) -> Void
    let onWakeOnLan: (() -> Void)?
    let onRename: (() -> Void)?
    let onDelete: (() -> Void)?

    @Environment(\.colorScheme) private var scheme

    private var isOnline: Bool { isLanOnline || isUsbOnline || isGroupOnline }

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
                                    .fill(isOnline ? LumaTheme.onlineGreen : Color.white.opacity(0.45))
                                    .frame(width: 7, height: 7)
                                Text(isUsbOnline ? "USB 高速直连" : isLanOnline ? "局域网高速直连" : isGroupOnline ? "设备空间在线" : "离线")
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
                                Image(systemName: isOnline ? "play.fill" : "moon.zzz.fill")
                                    .font(.system(size: 13, weight: .bold))
                                Text(isOnline ? "进入桌面" : "设备离线")
                                    .font(.system(size: 16, weight: .bold))
                                if isOnline {
                                    Image(systemName: "chevron.right")
                                        .font(.system(size: 12, weight: .bold))
                                }
                            }
                            .foregroundStyle(.white.opacity(isOnline ? 1.0 : 0.68))
                            .padding(.horizontal, 26)
                            .padding(.vertical, 13)
                            .strataCapsuleGlass(
                                tint: (isOnline ? LumaTheme.brandBlue : Color.gray).opacity(0.72),
                                interactive: isOnline,
                                dark: true,
                                shadowRadius: 16
                            )
                        }
                        .buttonStyle(.plain)
                        .disabled(!isOnline || !allowDirect)
                        .opacity((isOnline && allowDirect) ? 1.0 : 0.48)

                        Spacer()

                        HStack {
                            Text(!allowDirect ? "仅控制端（暂不支持被远程控制）" : "\(host.gpuName) · \(host.resolutionText ?? "高清桌面")")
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
                        .disabled(!isOnline || !allowDirect)
                        .opacity((isOnline && allowDirect) ? 1.0 : 0.48)
                    detailActionTile(icon: "eye.fill", title: "仅观看", tint: .teal, action: onViewOnly)
                        .disabled(!isOnline || !allowDirect)
                        .opacity((isOnline && allowDirect) ? 1.0 : 0.48)
                    detailActionTile(icon: "terminal.fill", title: "远程终端", tint: .indigo, action: onTerminal)
                        .disabled(!isOnline || !allowDirect)
                        .opacity((isOnline && allowDirect) ? 1.0 : 0.48)

                    Menu {
                        if let onWakeOnLan = onWakeOnLan, !isOnline, allowDirect {
                            Button("远程开机 (WOL · 需插网线并启用主板唤醒)", systemImage: "power.circle", action: onWakeOnLan)
                        }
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

private struct GroupSpaceManagerSheet: View {
    @ObservedObject var appState: AppState
    @Binding var groupWorkerInput: String
    @Binding var revealGroupCode: Bool
    @Binding var confirmResetGroupSecret: Bool
    @Binding var showGroupScanner: Bool
    let showToast: (String) -> Void

    @Environment(\.dismiss) private var dismiss
    @State private var pasteCode = ""
    @State private var joinErrorMessage: String?

    var body: some View {
        NavigationStack {
            List {
                if let config = appState.groupConfiguration {
                    Section("设备空间恢复码（请妥善保管）") {
                        Button(revealGroupCode ? "隐藏空间恢复码" : "查看空间恢复码") {
                            revealGroupCode.toggle()
                        }
                        if revealGroupCode {
                            Text(config.code)
                                .font(.footnote.monospaced())
                                .textSelection(.enabled)
                        }
                        Button {
                            UIPasteboard.general.string = config.code
                            StrataHaptics.success()
                            showToast("已复制设备空间恢复码")
                        } label: {
                            Label("一键导出并复制恢复码", systemImage: "doc.on.doc")
                        }
                        Button {
                            dismiss()
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                                showGroupScanner = true
                            }
                        } label: {
                            Label("扫码加入或合并其他设备空间", systemImage: "qrcode.viewfinder")
                        }
                    }

                    Section("空间成员（\(appState.groupDevices.count) 台）") {
                        let groupMembers = appState.groupDevices.filter { $0.source != "lan" }
                        if groupMembers.isEmpty {
                            Text("暂未同步到其他设备名片，请保持至少一台电脑同时在线。")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        } else {
                            ForEach(groupMembers) { dev in
                                HStack(spacing: 10) {
                                    Circle()
                                        .fill(dev.online ? LumaTheme.onlineGreen : Color.gray.opacity(0.45))
                                        .frame(width: 8, height: 8)
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text(dev.hostName.isEmpty ? dev.deviceID : dev.hostName)
                                            .font(.subheadline.weight(.semibold))
                                        Text("\(dev.os) · \(dev.online ? "在线" : "离线")")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                    Spacer()
                                    if dev.deviceID != appState.clientId {
                                        Button("踢出", role: .destructive) {
                                            let submitted = appState.removeGroupDevice(deviceId: dev.id)
                                            StrataHaptics.warning()
                                            showToast(submitted ? "已提交移除「\(dev.hostName)」的请求" : "无法提交设备移除请求")
                                        }
                                        .font(.caption.weight(.semibold))
                                        .buttonStyle(.bordered)
                                    } else {
                                        Text("本机")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }
                    }

                    Section("安全维护") {
                        Button("一键重置空间密钥", role: .destructive) {
                            confirmResetGroupSecret = true
                        }
                        Button("退出当前设备空间", role: .destructive) {
                            if appState.leaveGroup() {
                                showToast("已退出设备空间")
                                dismiss()
                            }
                        }
                    }
                } else {
                    Section("加入或创建设备空间") {
                        Button {
                            dismiss()
                            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                                showGroupScanner = true
                            }
                        } label: {
                            Label("扫一扫电脑二维码一步入组（推荐）", systemImage: "qrcode.viewfinder")
                        }
                        Button {
                            let code = StrataCoreBridge.generateCode()
                            if appState.joinGroup(code: code, worker: groupWorkerInput) {
                                showToast("已创建新设备空间")
                            }
                        } label: {
                            Label("创建全新设备空间", systemImage: "plus.circle")
                        }
                        HStack {
                            SecureField("粘贴恢复码、导出 JSON 或配对链接", text: $pasteCode)
                                .textInputAutocapitalization(.never)
                                .autocorrectionDisabled()
                            Button("加入") {
                                submitPasteJoin()
                            }
                            .disabled(pasteCode.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)
                        }
                    }
                }
            }
            .navigationTitle("我的设备空间")
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button("完成") { dismiss() }
                }
            }
            .alert("无法加入设备空间", isPresented: Binding(
                get: { joinErrorMessage != nil },
                set: { if !$0 { joinErrorMessage = nil } }
            )) {
                Button("好", role: .cancel) {}
            } message: {
                Text(joinErrorMessage ?? "")
            }
            .alert("确认重置空间密钥？", isPresented: $confirmResetGroupSecret) {
                Button("确认重置", role: .destructive) {
                    if appState.resetGroupSecret() {
                        revealGroupCode = true
                        showToast("已生成全新密钥，请让其他设备重新扫码入组")
                    }
                }
                Button("取消", role: .cancel) {}
            } message: {
                Text("重置后将生成全新端到端空间密钥，旧恢复码与未重新扫码的设备将自动失效。")
            }
        }
    }

    private func submitPasteJoin() {
        let raw = pasteCode.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let extracted = StrataCoreBridge.extractGroupPayload(raw) else {
            StrataHaptics.warning()
            joinErrorMessage = "无效的空间恢复码、恢复 JSON 或 strata:// 链接，请确认完整复制后重试。"
            return
        }
        let resolvedWorker = StrataGroupQrParser.sanitizeWorkerUrl(extracted.worker ?? groupWorkerInput)
        if extracted.worker != nil {
            groupWorkerInput = resolvedWorker
        }
        let ok = appState.requestGroupJoinFromQr(code: extracted.code, worker: resolvedWorker)
        if ok {
            pasteCode = ""
            StrataHaptics.success()
            showToast("已保存配置，正在连接设备空间")
        } else if appState.pendingGroupConflict == nil {
            StrataHaptics.warning()
            joinErrorMessage = "加入设备空间失败，请检查同步码、Worker 地址或钥匙串权限后重试。"
        }
    }
}

private struct NetworkCaveatsContentView: View {
    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            caveatRow(
                title: "1. 默认公共信令（EMQX）",
                detail: "零配置即用，但受公共服务可用性影响。"
            )
            caveatRow(
                title: "2. 自建 Cloudflare Worker 私人信令",
                detail: "① 国内直连 *.workers.dev 极易被阻断（TLS 重置），国内使用务必在 Cloudflare 绑定自定义域名；② 同一设备空间内的全部设备（电脑/iOS/Android）必须填写完全一致的 Worker 地址，否则互相看不到在线状态。"
            )
            caveatRow(
                title: "3. 无 TURN 纯 P2P 直连",
                detail: "完全免费、延迟最低，支持家用宽带 ↔ 5G 穿透；但双端均为严格对称 NAT（如校园网/公司内网 ↔ 5G）时无法直连，必须配置 TURN 中继。"
            )
            caveatRow(
                title: "4. Cloudflare Calls TURN vs 自建国内 coturn",
                detail: "Cloudflare 每月免费 1TB 但节点在海外、走中继延迟较高；追求低延迟中继需自建国内 VPS coturn。"
            )
        }
        .padding(.vertical, 4)
    }

    private func caveatRow(title: String, detail: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.caption.weight(.semibold))
            Text(detail)
                .font(.caption)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
        }
    }
}

private struct AdvancedNetworkSettingsView: View {
    @ObservedObject var appState: AppState
    @Binding var groupWorkerInput: String
    let showToast: (String) -> Void

    @State private var assistWorkerInput = ""
    @State private var showWorkerGuide = false
    @State private var showCoturnGuide = false
    @State private var showNetworkCaveats = false
    @FocusState private var focusedField: Field?

    private enum Field: Hashable {
        case groupWorker
        case assistWorker
    }

    private let dockerCoturnSample = """
docker run -d --name strata-turn --restart unless-stopped --network host \\
  coturn/coturn -n --log-file=stdout --lt-cred-mech \\
  --user=strata:your-strong-secret \\
  --realm=turn.example.com --listening-port=3478 --tls-listening-port=443
"""

    var body: some View {
        Form {
            Section("一键大白话网络体检") {
                Button {
                    StrataHaptics.light()
                    appState.runOneClickNetworkDiagnostics()
                } label: {
                    HStack {
                        if appState.isRunningDiagnostics {
                            ProgressView()
                                .padding(.trailing, 4)
                            Text("正在检测 STUN / IPv6 / USB / TURN…")
                        } else {
                            Image(systemName: "stethoscope")
                                .foregroundStyle(LumaTheme.brandBlue)
                            Text("一键开始网络诊断")
                        }
                    }
                }
                .disabled(appState.isRunningDiagnostics)

                if let report = appState.diagReport {
                    VStack(alignment: .leading, spacing: 8) {
                        Text(report.summaryZh)
                            .font(.subheadline.weight(.semibold))
                            .fixedSize(horizontal: false, vertical: true)

                        if let err = report.error, !err.isEmpty {
                            Text("诊断提示：\(err)")
                                .font(.caption)
                                .foregroundStyle(.orange)
                        }

                        VStack(alignment: .leading, spacing: 4) {
                            if let nat = report.natMapping {
                                diagMetricRow("NAT 类型", value: nat + (report.portStride.map { " (步长 \($0))" } ?? ""))
                            }
                            if let ipv6 = report.ipv6Ready {
                                diagMetricRow("IPv6 公网直连", value: ipv6 ? "已就绪 ✓" : "未开通")
                            }
                            if let usb = report.usbDetected {
                                diagMetricRow("USB 有线共享", value: usb ? "已连接 ✓" : "未检测到")
                            }
                            if let clat = report.clatDetected, clat {
                                diagMetricRow("5G NAT64 / CLAT", value: "已自动过滤对外通告")
                            }
                            if let proxy = report.proxyDetected, proxy {
                                diagMetricRow("系统代理环境", value: "检测到代理/VPN，已优先直连探测")
                            }
                            if let rcv = report.udpRcvbufBytes, let snd = report.udpSndbufBytes {
                                diagMetricRow("UDP 内核缓冲", value: "收 \(rcv / 1024)KB / 发 \(snd / 1024)KB")
                            }
                        }

                        if let stunList = report.stun, !stunList.isEmpty {
                            Divider()
                            ForEach(stunList) { item in
                                HStack {
                                    Text(item.server)
                                        .font(.caption.monospaced())
                                        .lineLimit(1)
                                    Spacer()
                                    if item.ok {
                                        Text(item.rttMs.map { "\(Int($0.rounded()))ms" } ?? "可用")
                                            .font(.caption.monospaced())
                                            .foregroundStyle(LumaTheme.onlineGreen)
                                    } else {
                                        Text("超时")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                    }
                                }
                            }
                        }

                        if let cf = report.cloudflareTurn {
                            turnReportRow(title: "Cloudflare TURN", report: cf)
                        }
                        if let custom = report.customTurn {
                            turnReportRow(title: "自建 TURN", report: custom)
                        }

                        if !report.recommendationsZh.isEmpty {
                            Divider()
                            ForEach(report.recommendationsZh, id: \.self) { rec in
                                Label(rec, systemImage: "lightbulb.fill")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                                    .fixedSize(horizontal: false, vertical: true)
                            }
                        }
                    }
                    .padding(.vertical, 4)
                }
            }

            Section("私有信令 Worker（可选）") {
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 8) {
                        Circle()
                            .fill(hubStatusColor(appState.hubStatus))
                            .frame(width: 9, height: 9)
                        if let hub = appState.hubStatus {
                            Text(hub.displayTitle)
                                .font(.subheadline.weight(.semibold))
                        } else {
                            Text(appState.groupConfiguration == nil ? "未加入设备空间（默认内置加密信令）" : "信令连接状态等待中")
                                .font(.subheadline.weight(.semibold))
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                    }
                    if let worker = appState.hubStatus?.worker, !worker.isEmpty {
                        Text(worker)
                            .font(.caption2.monospaced())
                            .foregroundStyle(.secondary)
                    }
                    if let detail = appState.hubStatus?.detail, !detail.isEmpty {
                        Text(detail)
                            .font(.caption)
                            .foregroundStyle(LumaTheme.dangerRed)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                .padding(.vertical, 2)

                Text("99% 的用户可以留空，免费使用默认信令服务。")
                    .font(.subheadline)
                Link(destination: URL(string: "https://deploy.workers.cloudflare.com/?url=https://github.com/suuk324/StrataRemote/tree/main/workers/signal-worker")!) {
                    Text("在 Cloudflare 一键部署")
                }
                TextField("设备空间同步 Worker 地址", text: $groupWorkerInput)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focusedField, equals: .groupWorker)
                    .onSubmit { commitNormalizedWorkerUrls() }
                    .onAppear {
                        groupWorkerInput = StrataGroupQrParser.sanitizeWorkerUrl(appState.groupConfiguration?.worker)
                    }

                if let config = appState.groupConfiguration {
                    Button("应用并重连设备空间") {
                        commitNormalizedWorkerUrls()
                        if !appState.joinGroup(code: config.code, worker: groupWorkerInput) {
                            showToast("无法启动设备空间重连")
                        }
                    }
                }

                Button {
                    StrataHaptics.light()
                    commitNormalizedWorkerUrls()
                    appState.testWorkerConnectivity(url: groupWorkerInput)
                } label: {
                    HStack {
                        if appState.isTestingWorker {
                            ProgressView()
                                .padding(.trailing, 4)
                            Text("正在测试 Worker 连通性…")
                        } else {
                            Image(systemName: "bolt.horizontal.circle")
                                .foregroundStyle(LumaTheme.brandBlue)
                            Text("一键测试 Worker 连通性")
                        }
                    }
                }
                .disabled(appState.isTestingWorker)

                if let result = appState.workerTestResult {
                    VStack(alignment: .leading, spacing: 4) {
                        HStack(spacing: 6) {
                            Image(systemName: result.ok ? "checkmark.circle.fill" : "xmark.circle.fill")
                                .foregroundStyle(result.ok ? LumaTheme.onlineGreen : LumaTheme.dangerRed)
                            Text(result.ok ? "连通正常" : "连通失败")
                                .font(.caption.bold())
                                .foregroundStyle(result.ok ? LumaTheme.onlineGreen : LumaTheme.dangerRed)
                            Spacer()
                            if let rtt = result.rttMs {
                                Text("\(Int(rtt.rounded())) ms")
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Text(result.message)
                            .font(.caption)
                            .foregroundStyle(result.ok ? Color.primary : LumaTheme.dangerRed)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(
                        (result.ok ? LumaTheme.onlineGreen : LumaTheme.dangerRed).opacity(0.10),
                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                    )
                }

                TextField("远程协助 9 位码信令地址（留空用默认）", text: $assistWorkerInput)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .focused($focusedField, equals: .assistWorker)
                    .onSubmit { commitNormalizedWorkerUrls() }
                    .onAppear {
                        assistWorkerInput = StrataGroupQrParser.sanitizeWorkerUrl(appState.preferences.assistWorkerUrl)
                    }

                Text("提示：国内直连 *.workers.dev 易被阻断，请绑定自定义域名；且同一设备空间内所有设备须填写完全一致的地址。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)

                DisclosureGroup("3 分钟免费自建私人信令中心（两种零门槛方式）", isExpanded: $showWorkerGuide) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("仅转发端到端加密的握手信令与在线名片，绝不经过桌面视频和文件流量。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Text("方式一：命令行 4 行部署（推荐，需先安装 Node.js）：")
                            .font(.caption.weight(.semibold))
                        Text("git clone https://github.com/suuk324/StrataRemote.git\ncd StrataRemote/workers/signal-worker\nnpm install\nnpx wrangler deploy")
                            .font(.system(size: 10.5, design: .monospaced))
                            .textSelection(.enabled)
                        Button("复制 Worker 部署命令") {
                            UIPasteboard.general.string = "git clone https://github.com/suuk324/StrataRemote.git\ncd StrataRemote/workers/signal-worker\nnpm install\nnpx wrangler deploy"
                            showToast("已复制 Worker 部署命令")
                        }
                        .font(.caption.weight(.semibold))
                        Divider()
                        Text("方式二：零命令行网页一键导入 GitHub：")
                            .font(.caption.weight(.semibold))
                        Text("1. 在 GitHub 将 suuk324/StrataRemote Fork 到自己的账号。\n2. 在 Cloudflare Workers & Pages 导入自己的 Fork，Root directory 填 workers/signal-worker，点击 Deploy。\n3. 国内使用请在 Cloudflare 为该 Worker 绑定自定义域名，再将地址填入上方并保持设备空间内所有设备一致。")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }
                    .padding(.vertical, 4)
                }
            }

            Section("Cloudflare TURN 免费中继（可选 · 每月免费 1TB）") {
                TextField("Cloudflare TURN 域名（默认 turn.cloudflare.com）", text: $appState.preferences.cloudflareTurnHost)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                TextField("TURN 用户名", text: $appState.preferences.cloudflareTurnUsername)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                SecureField("TURN Credential（密钥）", text: $appState.preferences.cloudflareTurnCredential)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()

                Text("大白话申请步骤：登录 dash.cloudflare.com → 左侧 Calls（或 Realtime）→ TURN Keys 创建密钥，把用户名和 Credential 填入上方；平时 P2P 直连不走它，仅双对称 NAT / 公司严格内网保底（Cloudflare 节点在海外、走中继延迟较高，追求低延迟请自建国内 VPS coturn）。")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }

            Section("自建 coturn 中继服务器（可选 · 自有 VPS 专用）") {
                TextField("域名或公网 IP（如 turn.example.com）", text: $appState.preferences.customTurnHost)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                TextField("用户名", text: $appState.preferences.customTurnUsername)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                SecureField("密码", text: $appState.preferences.customTurnCredential)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                HStack {
                    Text("UDP / TCP / TLS 端口")
                    Spacer()
                    Text("\(appState.preferences.customTurnUdpPort) / \(appState.preferences.customTurnTcpPort) / \(appState.preferences.customTurnTlsPort)")
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                }

                DisclosureGroup("自有 VPS 1 行 Docker 启动 coturn 命令", isExpanded: $showCoturnGuide) {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("在公网云服务器安全组放行 UDP/TCP 3478 与 TCP 443 后执行：")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                        Text(dockerCoturnSample)
                            .font(.system(size: 10.5, design: .monospaced))
                            .textSelection(.enabled)
                        Button("复制 Docker 启动命令") {
                            UIPasteboard.general.string = dockerCoturnSample
                            showToast("已复制 coturn 部署命令")
                        }
                        .font(.caption.weight(.semibold))
                    }
                    .padding(.vertical, 4)
                }
            }

            Section {
                DisclosureGroup("使用前必读 / 常见网络问题", isExpanded: $showNetworkCaveats) {
                    NetworkCaveatsContentView()
                }
            }
        }
        .navigationTitle("高级网络与诊断")
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: assistWorkerInput) { newValue in
            let normalized = StrataGroupQrParser.sanitizeWorkerUrl(newValue)
            if appState.preferences.assistWorkerUrl != normalized {
                appState.preferences.assistWorkerUrl = normalized
                appState.savePreferences()
            }
        }
        .onChange(of: focusedField) { newField in
            if newField == nil {
                commitNormalizedWorkerUrls()
            }
        }
        .onDisappear { commitNormalizedWorkerUrls() }
        .onChange(of: appState.preferences.cloudflareTurnHost) { _ in appState.savePreferences() }
        .onChange(of: appState.preferences.cloudflareTurnUsername) { _ in appState.savePreferences() }
        .onChange(of: appState.preferences.cloudflareTurnCredential) { _ in appState.savePreferences() }
        .onChange(of: appState.preferences.customTurnHost) { _ in appState.savePreferences() }
        .onChange(of: appState.preferences.customTurnUsername) { _ in appState.savePreferences() }
        .onChange(of: appState.preferences.customTurnCredential) { _ in appState.savePreferences() }
    }

    private func commitNormalizedWorkerUrls() {
        let normalizedGroup = StrataGroupQrParser.sanitizeWorkerUrl(groupWorkerInput)
        if groupWorkerInput != normalizedGroup {
            groupWorkerInput = normalizedGroup
        }
        let normalizedAssist = StrataGroupQrParser.sanitizeWorkerUrl(assistWorkerInput)
        if assistWorkerInput != normalizedAssist {
            assistWorkerInput = normalizedAssist
        }
        if appState.preferences.assistWorkerUrl != normalizedAssist {
            appState.preferences.assistWorkerUrl = normalizedAssist
            appState.savePreferences()
        }
    }

    private func hubStatusColor(_ status: StrataHubStatus?) -> Color {
        guard let status else { return Color.gray.opacity(0.45) }
        if status.isConnected { return LumaTheme.onlineGreen }
        if status.isError { return LumaTheme.dangerRed }
        return LumaTheme.warnAmber
    }

    private func diagMetricRow(_ label: String, value: String) -> some View {
        HStack {
            Text(label)
                .font(.caption)
                .foregroundStyle(.secondary)
            Spacer()
            Text(value)
                .font(.caption.monospaced())
        }
    }

    private func turnReportRow(title: String, report: StrataV5DiagTurnReport) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            Divider()
            Text("\(title) (\(report.host))")
                .font(.caption.weight(.semibold))
            ForEach(report.protocols) { p in
                HStack {
                    Text(p.protocolName.uppercased())
                        .font(.caption2.monospaced())
                    Spacer()
                    if p.ok {
                        Text(p.rttMs.map { "可用 · \(Int($0.rounded()))ms" } ?? "可用")
                            .font(.caption2.monospaced())
                            .foregroundStyle(LumaTheme.onlineGreen)
                    } else {
                        Text("不可达")
                            .font(.caption2)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        }
    }
}
