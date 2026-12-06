import SwiftUI
import UIKit

/// Clean 3-Tab Information Architecture (zero dead placeholder tabs!)
enum MainTab: String, CaseIterable, Identifiable {
    case devices = "我的设备"
    case connect = "连接电脑"
    case settings = "我的"

    var id: String { rawValue }
    var shortTitle: String {
        switch self {
        case .devices: return "设备"
        case .connect: return "连接"
        case .settings: return "我的"
        }
    }
    var icon: String {
        switch self {
        case .devices: return "desktopcomputer"
        case .connect: return "qrcode.viewfinder"
        case .settings: return "person.crop.circle"
        }
    }
}

struct HomeView: View {
    @ObservedObject var appState: AppState
    @StateObject private var discovery = LanDiscoveryService()

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @Environment(\.colorScheme) private var scheme

    @State private var selectedTab: MainTab = .devices
    @State private var searchText = ""
    @State private var showQRScanner = false
    @State private var showOnboarding = false

    // Pin prompt for newly discovered LAN host
    @State private var pendingDiscoveredHost: DiscoveredHost?
    @State private var pendingLaunchPanel: LaunchPanel = .desktop
    @State private var pinInput = ""

    // Rename, MAC & Device Detail sheets
    @State private var detailHost: SavedHost?
    @State private var renameTarget: SavedHost?
    @State private var renameText = ""
    @State private var macTarget: SavedHost?
    @State private var macText = ""

    // Connect page (9-digit device code + collapsible advanced IP)
    @State private var assistCode = ""
    @State private var assistPin = ""
    @State private var showAdvancedDirect = false
    @State private var manualName = ""
    @State private var manualIp = ""
    @State private var manualPort = "47990"
    @State private var manualPin = ""

    // Settings collapsible advanced section
    @State private var showAdvancedSettings = false
    @State private var toastMessage: String?

    private var isCompact: Bool { hSizeClass == .compact }

    var body: some View {
        ZStack {
            Group {
                if !isCompact {
                    HStack(spacing: 0) {
                        ipadSidebar
                        Divider()
                        tabContent
                            .frame(maxWidth: .infinity, maxHeight: .infinity)
                    }
                } else {
                    TabView(selection: $selectedTab) {
                        devicesPage
                            .tabItem { Label(MainTab.devices.shortTitle, systemImage: MainTab.devices.icon) }
                            .tag(MainTab.devices)
                        connectPage
                            .tabItem { Label(MainTab.connect.shortTitle, systemImage: MainTab.connect.icon) }
                            .tag(MainTab.connect)
                        settingsPage
                            .tabItem { Label(MainTab.settings.shortTitle, systemImage: MainTab.settings.icon) }
                            .tag(MainTab.settings)
                    }
                    .tint(LumaTheme.brandBlue)
                }
            }

            if let toast = toastMessage {
                VStack {
                    Spacer()
                    Text(toast)
                        .font(.subheadline.weight(.medium))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 18)
                        .padding(.vertical, 11)
                        .background(Color.black.opacity(0.84), in: Capsule())
                        .shadow(color: .black.opacity(0.25), radius: 12, y: 4)
                        .padding(.bottom, 30)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                }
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
        .sheet(item: $detailHost) { target in
            let liveLan = discovery.discoveredHosts.first(where: { $0.id == target.id })
            let effective = mergeLiveHost(saved: appState.savedHosts.first(where: { $0.id == target.id }) ?? target, live: liveLan)
            DeviceDetailSheet(
                host: effective,
                isLanOnline: liveLan != nil,
                onEnterDesktop: {
                    detailHost = nil
                    appState.upsertHost(effective)
                    appState.launchHost(effective, panel: .desktop)
                },
                onViewOnly: {
                    detailHost = nil
                    appState.upsertHost(effective)
                    appState.launchHost(effective, panel: .viewOnly)
                },
                onFiles: {
                    detailHost = nil
                    appState.upsertHost(effective)
                    appState.launchHost(effective, panel: .files)
                },
                onTerminal: {
                    detailHost = nil
                    appState.upsertHost(effective)
                    appState.launchHost(effective, panel: .terminal)
                },
                onLaunchApp: { app in
                    detailHost = nil
                    appState.upsertHost(effective)
                    appState.launchHost(effective, panel: .launchApp(app))
                },
                onWakeOnLan: {
                    if let mac = effective.macAddress, !mac.isEmpty {
                        WolSender.sendMagicPacket(macString: mac, lastKnownIp: effective.hostIp) { _, msg in
                            showToast(msg)
                        }
                    } else {
                        detailHost = nil
                        macText = ""
                        macTarget = effective
                    }
                },
                onRename: {
                    detailHost = nil
                    renameText = effective.name
                    renameTarget = effective
                },
                onDelete: {
                    detailHost = nil
                    appState.removeHost(id: effective.id)
                    showToast("已移除「\(effective.name)」")
                }
            )
        }
        .sheet(isPresented: $showQRScanner) {
            QRScannerSheet { payload in
                let candidates = payload.ips.filter { $0 != payload.turnRelay }
                let ip = candidates.first ?? ""
                let host = SavedHost(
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
                appState.upsertHost(host)
                appState.launchHost(host, panel: .desktop)
            }
        }
        .alert("输入电脑端 6 位验证码", isPresented: Binding(
            get: { pendingDiscoveredHost != nil },
            set: { if !$0 { pendingDiscoveredHost = nil } }
        )) {
            TextField("6 位验证码或固定密码", text: $pinInput)
                .keyboardType(.asciiCapable)
            Button("立即连接") {
                if let d = pendingDiscoveredHost {
                    let host = SavedHost(
                        id: d.id,
                        deviceCode: d.deviceCode,
                        name: d.name,
                        hostIp: d.ip,
                        candidateIps: d.candidateIps,
                        macAddress: d.macAddress,
                        mediaPort: d.mediaPort,
                        authToken: nil,
                        lastPin: pinInput,
                        pinnedIdentityPubB64: nil,
                        gpuName: d.gpuName,
                        resolutionText: d.resolution,
                        thumbnailJpegB64: nil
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
            Text("在电脑端「叠境 (Strata) → 远程协助」查看验证码，首次配对后下次一键秒连。")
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
            Text("扫码绑定会自动同步电脑网卡 MAC；也可在此手动录入，支持局域网一键 WOL 远程开机。")
        }
    }

    // MARK: - iPad Left Sidebar
    private var ipadSidebar: some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 10) {
                Image("LaunchIcon")
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .frame(width: 36, height: 36)
                    .clipShape(RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .shadow(color: Color.black.opacity(0.18), radius: 6, y: 2)
                VStack(alignment: .leading, spacing: 1) {
                    Text("Strata").font(.system(size: 16.5, weight: .bold))
                    Text("叠境 · 2.1").font(.caption2).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 16)

            ForEach(MainTab.allCases) { tab in
                Button {
                    selectedTab = tab
                } label: {
                    HStack(spacing: 11) {
                        Image(systemName: tab.icon)
                            .font(.system(size: 16))
                            .frame(width: 22)
                        Text(tab.rawValue)
                            .font(.system(size: 14.5, weight: selectedTab == tab ? .semibold : .regular))
                        Spacer()
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(
                        selectedTab == tab ? LumaTheme.brandBlue.opacity(0.12) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 11, style: .continuous)
                    )
                    .foregroundStyle(selectedTab == tab ? LumaTheme.brandBlue : .secondary)
                }
                .buttonStyle(.plain)
            }

            Spacer()

            HStack(spacing: 8) {
                Circle()
                    .fill(discovery.localNetworkDeniedHint ? LumaTheme.warnAmber : LumaTheme.onlineGreen)
                    .frame(width: 8, height: 8)
                Text(discovery.localNetworkDeniedHint ? "本地网络未授权" : "局域网发现就绪")
                    .font(.caption)
                    .foregroundStyle(.secondary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .padding(.horizontal, 12)
        .padding(.bottom, 16)
        .frame(width: 214)
        .background(LumaTheme.sidebar(scheme))
    }

    @ViewBuilder
    private var tabContent: some View {
        switch selectedTab {
        case .devices: devicesPage
        case .connect: connectPage
        case .settings: settingsPage
        }
    }

    // MARK: - Page 1: 设备 (Deduplicated Single-Card Grid + Nearby New Banner)
    private var devicesPage: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    // Header Action Bar
                    HStack(spacing: 10) {
                        HStack(spacing: 8) {
                            Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                            TextField("搜索我的电脑...", text: $searchText)
                                .textFieldStyle(.plain)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 9)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(LumaTheme.border(scheme)))

                        Button {
                            StrataHaptics.light()
                            showQRScanner = true
                        } label: {
                            Label(isCompact ? "扫码" : "扫码绑定电脑", systemImage: "qrcode.viewfinder")
                                .font(.system(size: 13.5, weight: .semibold))
                                .padding(.horizontal, 14)
                                .padding(.vertical, 9.5)
                                .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .foregroundStyle(.white)
                        }

                        Button {
                            StrataHaptics.light()
                            discovery.probeNow()
                            showToast("正在刷新附近设备...")
                        } label: {
                            Image(systemName: "arrow.clockwise")
                                .font(.system(size: 15, weight: .semibold))
                                .frame(width: 44, height: 44)
                                .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 12, style: .continuous).stroke(LumaTheme.border(scheme)))
                        }
                    }

                    // Local Network Permission Health Banner (only shown if denied!)
                    if discovery.localNetworkDeniedHint {
                        HStack(spacing: 12) {
                            Image(systemName: "exclamationmark.triangle.fill")
                                .foregroundStyle(LumaTheme.warnAmber)
                                .font(.title3)
                            VStack(alignment: .leading, spacing: 2) {
                                Text("未开启「本地网络」权限")
                                    .font(.subheadline.bold())
                                Text("无法自动发现同一 Wi-Fi 下的电脑，请前往系统设置开启。")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            Button("去开启") {
                                if let url = URL(string: UIApplication.openSettingsURLString) {
                                    UIApplication.shared.open(url)
                                }
                            }
                            .font(.caption.bold())
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7)
                            .background(LumaTheme.brandBlue, in: Capsule())
                            .foregroundStyle(.white)
                        }
                        .padding(14)
                        .background(LumaTheme.warnAmber.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(LumaTheme.warnAmber.opacity(0.35)))
                    }

                    // Unbound Nearby Hosts Banner (only shows hosts NOT already in savedHosts -> zero duplicates!)
                    let unboundNearby = discovery.discoveredHosts.filter { d in
                        !appState.savedHosts.contains(where: { $0.id == d.id })
                    }
                    if !unboundNearby.isEmpty {
                        VStack(alignment: .leading, spacing: 8) {
                            ForEach(unboundNearby) { d in
                                HStack(spacing: 12) {
                                    Image(systemName: "laptopcomputer.and.iphone")
                                        .font(.title3)
                                        .foregroundStyle(LumaTheme.brandBlue)
                                        .frame(width: 36, height: 36)
                                        .background(LumaTheme.brandBlue.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                    VStack(alignment: .leading, spacing: 2) {
                                        Text("发现附近电脑：\(d.name)")
                                            .font(.subheadline.bold())
                                        Text("\(d.gpuName) · 局域网直连")
                                            .font(.caption)
                                            .foregroundStyle(.secondary)
                                            .lineLimit(1)
                                    }
                                    Spacer()
                                    Button("1 秒配对") {
                                        StrataHaptics.light()
                                        pendingLaunchPanel = .desktop
                                        pendingDiscoveredHost = d
                                    }
                                    .font(.caption.bold())
                                    .padding(.horizontal, 13)
                                    .padding(.vertical, 7)
                                    .background(LumaTheme.brandBlue, in: Capsule())
                                    .foregroundStyle(.white)
                                }
                                .padding(13)
                                .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 15, style: .continuous))
                                .overlay(RoundedRectangle(cornerRadius: 15, style: .continuous).stroke(LumaTheme.brandBlue.opacity(0.28)))
                            }
                        }
                    }

                    // Deduplicated Saved Hosts Grid
                    let columns = isCompact
                        ? [GridItem(.flexible())]
                        : [GridItem(.adaptive(minimum: 310), spacing: 18)]

                    let filteredSaved = appState.savedHosts.filter {
                        searchText.isEmpty || $0.name.localizedCaseInsensitiveContains(searchText)
                    }
                    let onlineHosts = filteredSaved.filter { h in
                        discovery.discoveredHosts.contains(where: { $0.id == h.id })
                    }
                    let offlineHosts = filteredSaved.filter { h in
                        !discovery.discoveredHosts.contains(where: { $0.id == h.id })
                    }

                    if filteredSaved.isEmpty && unboundNearby.isEmpty {
                        emptyDeviceHero
                    } else if !filteredSaved.isEmpty {
                        if !onlineHosts.isEmpty {
                            HStack {
                                HStack(spacing: 6) {
                                    Circle().fill(LumaTheme.onlineGreen).frame(width: 7, height: 7)
                                    Text("在线设备")
                                        .font(.system(size: 15, weight: .bold))
                                }
                                Spacer()
                                Text("\(onlineHosts.count) 台")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            deviceCardGrid(hosts: onlineHosts, columns: columns)
                        }

                        if !offlineHosts.isEmpty {
                            HStack {
                                Text(onlineHosts.isEmpty ? "我的设备" : "已绑定 / 离线设备")
                                    .font(.system(size: 15, weight: .bold))
                                    .foregroundStyle(onlineHosts.isEmpty ? .primary : .secondary)
                                Spacer()
                                Text("\(offlineHosts.count) 台")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            .padding(.top, onlineHosts.isEmpty ? 0 : 6)
                            deviceCardGrid(hosts: offlineHosts, columns: columns)
                        }
                    }
                }
                .padding(isCompact ? 16 : 24)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle(isCompact ? "叠境" : "")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private func deviceCardGrid(hosts: [SavedHost], columns: [GridItem]) -> some View {
        LazyVGrid(columns: columns, spacing: 14) {
            ForEach(hosts) { host in
                let liveLan = discovery.discoveredHosts.first(where: { $0.id == host.id })
                let effectiveHost = mergeLiveHost(saved: host, live: liveLan)
                let isOnline = (liveLan != nil)
                let badge = isOnline
                    ? "局域网直连"
                    : (effectiveHost.isIpv6 ? "公网 IPv6" : "等待唤醒")

                DeviceCardView(
                    title: effectiveHost.name,
                    subtitle: "\(effectiveHost.gpuName) · \(effectiveHost.resolutionText ?? "高清桌面")",
                    deviceCode: effectiveHost.deviceCode,
                    routeBadge: badge,
                    isLanOnline: isOnline,
                    hasMac: effectiveHost.macAddress != nil,
                    thumbnailB64: effectiveHost.thumbnailJpegB64,
                    onConnect: {
                        appState.upsertHost(effectiveHost)
                        appState.launchHost(effectiveHost, panel: .desktop)
                    },
                    onOpenDetail: {
                        detailHost = effectiveHost
                    },
                    onFiles: {
                        appState.upsertHost(effectiveHost)
                        appState.launchHost(effectiveHost, panel: .files)
                    },
                    onTerminal: {
                        appState.upsertHost(effectiveHost)
                        appState.launchHost(effectiveHost, panel: .terminal)
                    },
                    onWakeOnLan: {
                        if let mac = effectiveHost.macAddress, !mac.isEmpty {
                            WolSender.sendMagicPacket(macString: mac, lastKnownIp: effectiveHost.hostIp) { _, msg in
                                showToast(msg)
                            }
                        } else {
                            macText = ""
                            macTarget = effectiveHost
                        }
                    },
                    onRename: {
                        renameText = effectiveHost.name
                        renameTarget = effectiveHost
                    },
                    onEditMac: {
                        macText = effectiveHost.macAddress ?? ""
                        macTarget = effectiveHost
                    },
                    onDelete: {
                        appState.removeHost(id: host.id)
                        showToast("已移除「\(host.name)」")
                    }
                )
            }
        }
    }

    private var emptyDeviceHero: some View {
        VStack(spacing: 16) {
            Image("LaunchIcon")
                .resizable()
                .aspectRatio(contentMode: .fit)
                .frame(width: 68, height: 68)
                .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                .shadow(color: .black.opacity(0.18), radius: 12, y: 4)
            Text("还没有绑定的电脑")
                .font(.title3.bold())
            Text("在 Windows 电脑上双击打开「Strata 叠境」，用下方扫码即可 1 秒安全绑定，在家出门全自动高速直连。")
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 20)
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

    private func mergeLiveHost(saved: SavedHost, live: DiscoveredHost?) -> SavedHost {
        guard let live = live else { return saved }
        var m = saved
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

    // MARK: - Page 2: 连接电脑 (QR Hero + 9-Digit Device Code + Collapsible Advanced Direct)
    private var connectPage: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 18) {
                    // Primary Hero: Scan QR Code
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
                                Text("自动同步局域网、公网 IPv6、安全指纹与远程开机 MAC，1 秒绑定")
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

                    // UU-Style 9-Digit Device Code + 6-Digit PIN Card
                    VStack(alignment: .leading, spacing: 14) {
                        Text("通过 9 位设备码快速连接")
                            .font(.headline)
                        Text("输入电脑端「远程协助」显示的 9 位设备码与 6 位安全验证码")
                            .font(.caption)
                            .foregroundStyle(.secondary)

                        VStack(spacing: 10) {
                            TextField("输入 9 位设备码（如 937 676 976）", text: $assistCode)
                                .font(.system(size: 18, weight: .semibold, design: .monospaced))
                                .keyboardType(.numberPad)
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

                    // Collapsible Advanced Direct IP / IPv6 / Domain
                    DisclosureGroup("高级直连（手动输入 IP / IPv6 / 域名）", isExpanded: $showAdvancedDirect) {
                        VStack(spacing: 10) {
                            TextField("设备名称（可选，如：书房台式机）", text: $manualName)
                                .textFieldStyle(.roundedBorder)
                            TextField("IP / 公网 IPv6 / 域名", text: $manualIp)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                            HStack(spacing: 10) {
                                TextField("端口（默认 47990）", text: $manualPort)
                                    .textFieldStyle(.roundedBorder)
                                    .keyboardType(.numberPad)
                                TextField("6 位验证码 / 固定密码", text: $manualPin)
                                    .textFieldStyle(.roundedBorder)
                            }
                            Button {
                                let cleanIp = manualIp.trimmingCharacters(in: .whitespacesAndNewlines)
                                    .replacingOccurrences(of: "[", with: "")
                                    .replacingOccurrences(of: "]", with: "")
                                let port = UInt16(manualPort) ?? LumaConstants.defaultMediaPort
                                let host = SavedHost(
                                    id: "manual-\(cleanIp)-\(port)",
                                    deviceCode: nil,
                                    name: manualName.isEmpty ? cleanIp : manualName,
                                    hostIp: cleanIp,
                                    candidateIps: [cleanIp],
                                    macAddress: nil,
                                    mediaPort: port,
                                    authToken: nil,
                                    lastPin: manualPin,
                                    pinnedIdentityPubB64: nil,
                                    gpuName: "Windows PC",
                                    resolutionText: nil,
                                    thumbnailJpegB64: nil
                                )
                                appState.upsertHost(host)
                                appState.launchHost(host, panel: .desktop)
                            } label: {
                                Text("通过指定地址直连")
                                    .font(.subheadline.bold())
                                    .frame(maxWidth: .infinity)
                                    .padding(.vertical, 10)
                                    .background(manualIp.trimmingCharacters(in: .whitespaces).isEmpty ? Color.gray.opacity(0.35) : LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10))
                                    .foregroundStyle(.white)
                            }
                            .disabled(manualIp.trimmingCharacters(in: .whitespaces).isEmpty)
                        }
                        .padding(.top, 10)
                    }
                    .padding(16)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
                    .overlay(RoundedRectangle(cornerRadius: 16, style: .continuous).stroke(LumaTheme.border(scheme)))
                }
                .padding(isCompact ? 16 : 24)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("连接电脑")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    private func cleanDigits(_ s: String) -> String {
        s.filter { $0.isNumber }
    }

    private func connectByDeviceCode() {
        let code = cleanDigits(assistCode)
        if let lanMatch = discovery.discoveredHosts.first(where: { $0.deviceCode == code }) {
            let host = SavedHost(
                id: lanMatch.id,
                deviceCode: lanMatch.deviceCode,
                name: lanMatch.name,
                hostIp: lanMatch.ip,
                candidateIps: lanMatch.candidateIps,
                macAddress: lanMatch.macAddress,
                mediaPort: lanMatch.mediaPort,
                authToken: nil,
                lastPin: assistPin,
                pinnedIdentityPubB64: nil,
                gpuName: lanMatch.gpuName,
                resolutionText: lanMatch.resolution,
                thumbnailJpegB64: nil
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
        showToast("首次连接异地新电脑请先扫一次二维码以安全交换身份密钥")
    }

    // MARK: - Page 3: 我的 / 设置 (Consumer Copy + Collapsed Advanced + Zero Fake Switches)
    private var settingsPage: some View {
        NavigationStack {
            Form {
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
                        Text("144 FPS").tag(UInt32(144))
                        Text("120 FPS（推荐）").tag(UInt32(120))
                        Text("90 FPS").tag(UInt32(90))
                        Text("60 FPS").tag(UInt32(60))
                        Text("30 FPS（省流）").tag(UInt32(30))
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
                            in: 4...100,
                            step: 2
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
                    Toggle("指针模式显示虚拟左/右/拖键", isOn: $appState.preferences.showVirtualMouseButtons)
                    Toggle("切回 App 自动同步剪贴板", isOn: $appState.preferences.autoClipboardSync)
                    Toggle("双指自然滚动方向", isOn: $appState.preferences.naturalScrolling)
                    Toggle("妙控键盘 fn / 地球仪映射为 Esc", isOn: $appState.preferences.fnMapsToEsc)
                    Toggle("Command 键映射为 Windows 键", isOn: $appState.preferences.cmdMapsToWin)
                    Toggle("FPS 陀螺仪微调瞄准", isOn: $appState.preferences.gyroAimEnabled)
                }

                Section("外观与体验") {
                    Picker("界面主题", selection: $appState.preferences.themeMode) {
                        ForEach(LumaThemeMode.allCases) { m in
                            Text(m.rawValue).tag(m)
                        }
                    }
                    Toggle("悬浮球静置 3 秒自动隐身", isOn: $appState.preferences.autoDimFloatingBall)
                    Toggle("远控顶部显示延迟胶囊", isOn: $appState.preferences.showStatsOverlay)
                }

                Section {
                    DisclosureGroup("高级设置与网络诊断", isExpanded: $showAdvancedSettings) {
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
                        Toggle("弱网抗丢包优化", isOn: $appState.preferences.fecEnabled)
                        Toggle("全色域原画色彩（BT.709）", isOn: $appState.preferences.fullRangeSdr)

                        Button("检查系统本地网络与相机权限") {
                            if let url = URL(string: UIApplication.openSettingsURLString) {
                                UIApplication.shared.open(url)
                            }
                        }

                        Button("重新查看新手引导") {
                            showOnboarding = true
                        }
                    }
                } footer: {
                    let ver = Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "2.5.0"
                    Text("Strata 叠境 v\(ver) · 端到端加密零月费远程桌面")
                }
            }
            .navigationTitle("我的")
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
            .onChange(of: appState.preferences.autoDimFloatingBall) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.showStatsOverlay) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.autoClipboardSync) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.naturalScrolling) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.gyroAimEnabled) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.streamOrientationMode) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.showVirtualMouseButtons) { _ in appState.savePreferences() }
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

/// First-Launch 2-Step Minimal Onboarding Sheet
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
                stepRow(num: "1", title: "电脑双击打开「Strata.exe」", desc: "自动就绪局域网与外网加密直连，零黑屏风险")
                stepRow(num: "2", title: "扫码 1 秒安全绑定", desc: "首次扫码自动记住身份指纹与多线路，下次一键秒连")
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

/// Module C1 + D1 (M03): Clean UU-Style Device Detail Sheet
/// Desktop preview + centered「进入桌面」+「文件传输 / 仅观看 / 更多」+ Quick Launch Apps Grid
private struct DeviceDetailSheet: View {
    let host: SavedHost
    let isLanOnline: Bool
    let onEnterDesktop: () -> Void
    let onViewOnly: () -> Void
    let onFiles: () -> Void
    let onTerminal: () -> Void
    let onLaunchApp: (QuickAppInfo) -> Void
    let onWakeOnLan: () -> Void
    let onRename: () -> Void
    let onDelete: () -> Void

    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var scheme

    private var quickApps: [QuickAppInfo] {
        host.cachedQuickApps ?? []
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    // Hero 16:9 Desktop Preview with centered primary CTA
                    ZStack {
                        previewBackdrop
                        Color.black.opacity(0.32)

                        VStack(spacing: 12) {
                            HStack {
                                HStack(spacing: 6) {
                                    Circle()
                                        .fill(isLanOnline ? LumaTheme.onlineGreen : Color.white.opacity(0.5))
                                        .frame(width: 7, height: 7)
                                    Text(isLanOnline ? "局域网在线" : "已绑定设备")
                                        .font(.caption.bold())
                                        .foregroundStyle(.white)
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 4)
                                .background(.ultraThinMaterial, in: Capsule())
                                .environment(\.colorScheme, .dark)
                                Spacer()
                            }

                            Spacer()

                            Button {
                                StrataHaptics.medium()
                                onEnterDesktop()
                            } label: {
                                Label("进入桌面", systemImage: "play.fill")
                                    .font(.system(size: 15, weight: .bold))
                                    .padding(.horizontal, 26)
                                    .padding(.vertical, 12)
                                    .background(LumaTheme.brandBlue, in: Capsule())
                                    .foregroundStyle(.white)
                                    .shadow(color: LumaTheme.brandBlue.opacity(0.45), radius: 12, y: 4)
                            }
                            .buttonStyle(.plain)

                            Spacer()

                            HStack {
                                Text("\(host.gpuName) · \(host.resolutionText ?? "高清桌面")")
                                    .font(.caption)
                                    .foregroundStyle(.white.opacity(0.88))
                                    .lineLimit(1)
                                Spacer()
                            }
                        }
                        .padding(14)
                    }
                    .aspectRatio(16.0 / 9.0, contentMode: .fit)
                    .clipShape(RoundedRectangle(cornerRadius: 18, style: .continuous))

                    // Primary Action Strip: 文件传输 / 仅观看 / 更多
                    HStack(spacing: 10) {
                        detailActionTile(icon: "folder.fill", title: "文件传输", tint: LumaTheme.brandBlue, action: onFiles)
                        detailActionTile(icon: "eye.fill", title: "仅观看", tint: .teal, action: onViewOnly)

                        Menu {
                            Button("远程终端", systemImage: "terminal", action: onTerminal)
                            Button("远程开机 (WOL)", systemImage: "power.circle", action: onWakeOnLan)
                            Divider()
                            Button("修改备注名称", systemImage: "pencil", action: onRename)
                            Divider()
                            Button("解绑此设备", systemImage: "trash", role: .destructive, action: onDelete)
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
                        }
                    }

                    // Module D1: Quick Launch Apps Section
                    VStack(alignment: .leading, spacing: 10) {
                        HStack {
                            Label("快速启动应用", systemImage: "app.badge.checkmark")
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
                                Text("进入桌面一次后将自动同步此电脑常用应用，下次点击即可一键启动。")
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            .padding(14)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
                        } else {
                            let cols = [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)]
                            LazyVGrid(columns: cols, spacing: 10) {
                                ForEach(quickApps) { app in
                                    Button {
                                        StrataHaptics.light()
                                        onLaunchApp(app)
                                    } label: {
                                        HStack(spacing: 10) {
                                            Image(systemName: iconForApp(app.name))
                                                .font(.system(size: 16, weight: .semibold))
                                                .foregroundStyle(.white)
                                                .frame(width: 34, height: 34)
                                                .background(tintForApp(app.name), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                                            Text(app.name)
                                                .font(.subheadline.weight(.medium))
                                                .foregroundStyle(.primary)
                                                .lineLimit(1)
                                            Spacer()
                                        }
                                        .padding(10)
                                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 13, style: .continuous))
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }
                    }
                }
                .padding(16)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle(host.name)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button("关闭") { dismiss() }
                }
            }
        }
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
        }
        .buttonStyle(.plain)
    }

    private func iconForApp(_ name: String) -> String {
        let lower = name.lowercased()
        if lower.contains("steam") || lower.contains("game") || lower.contains("wegame") || lower.contains("epic") {
            return "gamecontroller.fill"
        }
        if lower.contains("chrome") || lower.contains("edge") || lower.contains("firefox") || lower.contains("浏览器") {
            return "globe"
        }
        if lower.contains("code") || lower.contains("studio") || lower.contains("idea") || lower.contains("cursor") {
            return "chevron.left.forwardslash.chevron.right"
        }
        if lower.contains("wechat") || lower.contains("微信") || lower.contains("qq") || lower.contains("discord") {
            return "message.fill"
        }
        if lower.contains("word") || lower.contains("excel") || lower.contains("powerpoint") || lower.contains("wps") {
            return "doc.text.fill"
        }
        if lower.contains("music") || lower.contains("音乐") || lower.contains("potplayer") || lower.contains("vlc") {
            return "play.rectangle.fill"
        }
        return "app.fill"
    }

    private func tintForApp(_ name: String) -> Color {
        let palette: [Color] = [LumaTheme.brandBlue, .indigo, .teal, .orange, .purple, .mint]
        let hash = name.unicodeScalars.reduce(0) { ($0 &* 31) &+ Int($1.value) }
        return palette[abs(hash) % palette.count]
    }
}
