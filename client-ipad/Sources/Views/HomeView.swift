import SwiftUI

enum MainTab: String, CaseIterable, Identifiable {
    case devices = "我的设备"
    case assist = "远程协助"
    case files = "文件"
    case settings = "设置"

    var id: String { rawValue }
    var shortTitle: String {
        switch self {
        case .devices: return "设备"
        case .assist: return "协助"
        case .files: return "文件"
        case .settings: return "我的"
        }
    }
    var icon: String {
        switch self {
        case .devices: return "desktopcomputer"
        case .assist: return "link.circle.fill"
        case .files: return "folder.fill"
        case .settings: return "gearshape.fill"
        }
    }
}

struct HomeView: View {
    @ObservedObject var appState: AppState
    @StateObject private var discovery = LanDiscoveryService()

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @Environment(\.colorScheme) private var scheme

    @State private var selectedTab: MainTab = .devices
    @State private var searchQuery = ""
    @State private var showQRScanner = false
    @State private var pendingDiscoveredHost: DiscoveredHost?
    @State private var pinInput = ""
    @State private var comingSoonAlert: String?

    // Manual / Remote Assist Connect inputs
    @State private var manualName = "我的电脑"
    @State private var manualIp = ""
    @State private var manualPort = "47990"
    @State private var manualPin = ""

    var body: some View {
        Group {
            if hSizeClass == .regular {
                // iPad Adaptive Left Sidebar Shell (UU Remote 4.0)
                HStack(spacing: 0) {
                    ipadSidebar
                    Divider()
                    tabContent
                }
            } else {
                // iPhone Native 4-Tab Bottom Shell (UU Remote Mobile)
                TabView(selection: $selectedTab) {
                    devicesPage
                        .tabItem { Label(MainTab.devices.shortTitle, systemImage: MainTab.devices.icon) }
                        .tag(MainTab.devices)
                    assistPage
                        .tabItem { Label(MainTab.assist.shortTitle, systemImage: MainTab.assist.icon) }
                        .tag(MainTab.assist)
                    filesPage
                        .tabItem { Label(MainTab.files.shortTitle, systemImage: MainTab.files.icon) }
                        .tag(MainTab.files)
                    settingsPage
                        .tabItem { Label(MainTab.settings.shortTitle, systemImage: MainTab.settings.icon) }
                        .tag(MainTab.settings)
                }
                .tint(LumaTheme.brandBlue)
            }
        }
        .background(LumaTheme.canvas(scheme).ignoresSafeArea())
        .onAppear { discovery.start() }
        .onDisappear { discovery.stop() }
        .sheet(isPresented: $showQRScanner) {
            QRScannerSheet { payload in
                let ip = payload.ips.first ?? "127.0.0.1"
                let host = SavedHost(
                    id: payload.hostId,
                    deviceCode: payload.deviceCode,
                    name: payload.name,
                    hostIp: ip,
                    candidateIps: payload.ips,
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
                appState.activeHost = host
            }
        }
        .alert("输入电脑端 6 位安全验证码", isPresented: Binding(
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
                    pinInput = ""
                    pendingDiscoveredHost = nil
                    appState.activeHost = host
                }
            }
            Button("取消", role: .cancel) {
                pinInput = ""
                pendingDiscoveredHost = nil
            }
        } message: {
            Text("在电脑端「叠境 (Strata) → 远程协助」查看当前验证码，首次配对后下次一键直连。")
        }
        .alert("功能提示", isPresented: Binding(
            get: { comingSoonAlert != nil },
            set: { if !$0 { comingSoonAlert = nil } }
        )) {
            Button("知道了", role: .cancel) { comingSoonAlert = nil }
        } message: {
            Text(comingSoonAlert ?? "")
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
                    Text("Strata").font(.system(size: 16, weight: .bold))
                    Text("叠境 · 2.1").font(.caption2).foregroundStyle(.secondary)
                }
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 14)

            ForEach(MainTab.allCases) { tab in
                Button {
                    selectedTab = tab
                } label: {
                    HStack(spacing: 11) {
                        Image(systemName: tab.icon)
                            .font(.system(size: 16))
                            .frame(width: 22)
                        Text(tab.rawValue)
                            .font(.system(size: 14, weight: selectedTab == tab ? .semibold : .regular))
                        Spacer()
                    }
                    .padding(.horizontal, 12)
                    .padding(.vertical, 10)
                    .background(
                        selectedTab == tab ? LumaTheme.brandBlue.opacity(0.12) : Color.clear,
                        in: RoundedRectangle(cornerRadius: 10)
                    )
                    .foregroundStyle(selectedTab == tab ? LumaTheme.brandBlue : .primary)
                }
                .buttonStyle(.plain)
            }

            Spacer()

            VStack(alignment: .leading, spacing: 6) {
                HStack(spacing: 6) {
                    Circle().fill(LumaTheme.onlineGreen).frame(width: 8, height: 8)
                    Text("Bonjour 局域网发现运行中")
                        .font(.caption2.bold())
                }
                Text("已发现 \(discovery.discoveredHosts.count) 台电脑 · 已绑定 \(appState.savedHosts.count) 台")
                    .font(.caption2)
                    .foregroundStyle(.secondary)
            }
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(LumaTheme.surfaceSecondary(scheme), in: RoundedRectangle(cornerRadius: 12))
        }
        .padding(12)
        .frame(width: 224)
        .background(LumaTheme.sidebar(scheme))
    }

    @ViewBuilder
    private var tabContent: some View {
        switch selectedTab {
        case .devices: devicesPage
        case .assist: assistPage
        case .files: filesPage
        case .settings: settingsPage
        }
    }

    // MARK: - Page 1: 我的设备
    private var devicesPage: some View {
        let isCompact = hSizeClass == .compact
        let columns = isCompact
            ? [GridItem(.flexible())]
            : [GridItem(.adaptive(minimum: 300, maximum: 420), spacing: 16)]

        let filteredSaved = appState.savedHosts.filter {
            searchQuery.isEmpty || $0.name.localizedCaseInsensitiveContains(searchQuery)
        }

        return NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 20) {
                    // Header Action Bar
                    HStack(spacing: 10) {
                        if !isCompact {
                            HStack(spacing: 8) {
                                Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                                TextField("搜索电脑名称...", text: $searchQuery)
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 8)
                            .frame(maxWidth: 260)
                            .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 10))
                            .overlay(RoundedRectangle(cornerRadius: 10).stroke(LumaTheme.border(scheme)))
                        }

                        Spacer()

                        Button {
                            discovery.probeNow()
                        } label: {
                            Label("刷新", systemImage: "arrow.clockwise")
                                .font(.subheadline.weight(.medium))
                                .padding(.horizontal, 12)
                                .padding(.vertical, 8)
                                .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 10))
                                .overlay(RoundedRectangle(cornerRadius: 10).stroke(LumaTheme.border(scheme)))
                        }
                        .buttonStyle(.plain)

                        Button {
                            showQRScanner = true
                        } label: {
                            Label("扫码连接", systemImage: "qrcode.viewfinder")
                                .font(.subheadline.bold())
                                .padding(.horizontal, 14)
                                .padding(.vertical, 8)
                                .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10))
                                .foregroundStyle(.white)
                        }
                    }

                    // Saved / Paired PCs
                    Text("我的电脑")
                        .font(.headline)

                    if filteredSaved.isEmpty {
                        VStack(spacing: 10) {
                            Image(systemName: "desktopcomputer")
                                .font(.system(size: 32))
                                .foregroundStyle(LumaTheme.brandBlue.opacity(0.6))
                            Text("还没有绑定电脑")
                                .font(.subheadline.bold())
                            Text("点右上角「扫码连接」扫描电脑端二维码，或直接点击下方局域网发现的电脑。")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(28)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16))
                        .overlay(RoundedRectangle(cornerRadius: 16).stroke(LumaTheme.border(scheme)))
                    } else {
                        LazyVGrid(columns: columns, spacing: 16) {
                            ForEach(filteredSaved) { host in
                                let liveLan = discovery.discoveredHosts.first(where: { $0.id == host.id })
                                DeviceCardView(
                                    title: host.name,
                                    subtitle: "\(host.gpuName) · \(liveLan?.resolution ?? host.resolutionText ?? "高清原画")",
                                    deviceCode: host.deviceCode,
                                    ipLabel: liveLan?.ip ?? host.hostIp,
                                    networkBadge: liveLan != nil ? "局域网直连" : (host.isIpv6 ? "IPv6 外网" : "已保存"),
                                    isOnline: liveLan != nil,
                                    thumbnailB64: host.thumbnailJpegB64,
                                    onConnect: {
                                        var target = host
                                        if let lan = liveLan {
                                            target.hostIp = lan.ip
                                            target.mediaPort = lan.mediaPort
                                            appState.upsertHost(target)
                                        }
                                        appState.activeHost = target
                                    },
                                    onFiles: {
                                        var target = host
                                        if let lan = liveLan {
                                            target.hostIp = lan.ip
                                            target.mediaPort = lan.mediaPort
                                            appState.upsertHost(target)
                                        }
                                        appState.activeHost = target
                                    },
                                    onTerminal: {
                                        var target = host
                                        if let lan = liveLan {
                                            target.hostIp = lan.ip
                                            target.mediaPort = lan.mediaPort
                                            appState.upsertHost(target)
                                        }
                                        appState.activeHost = target
                                    },
                                    onDelete: { appState.removeHost(id: host.id) }
                                )
                            }
                        }
                    }

                    // Auto-discovered LAN PCs (Bonjour)
                    HStack {
                        Text("局域网发现的电脑")
                            .font(.headline)
                        Spacer()
                        Text("Bonjour 自动发现")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    if discovery.discoveredHosts.isEmpty {
                        HStack(spacing: 12) {
                            ProgressView()
                            Text("正在搜索同一 Wi-Fi 下运行的「叠境 (Strata)」Windows 电脑端...")
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                        }
                        .padding(18)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 14))
                        .overlay(RoundedRectangle(cornerRadius: 14).stroke(LumaTheme.border(scheme)))
                    } else {
                        LazyVGrid(columns: columns, spacing: 16) {
                            ForEach(discovery.discoveredHosts) { host in
                                let saved = appState.savedHosts.first(where: { $0.id == host.id })
                                DeviceCardView(
                                    title: host.name,
                                    subtitle: "\(host.gpuName) · \(host.resolution)",
                                    deviceCode: host.deviceCode,
                                    ipLabel: host.ip,
                                    networkBadge: "局域网在线",
                                    isOnline: true,
                                    thumbnailB64: saved?.thumbnailJpegB64,
                                    onConnect: {
                                        if let s = saved, s.authToken != nil {
                                            var updated = s
                                            updated.hostIp = host.ip
                                            updated.mediaPort = host.mediaPort
                                            updated.resolutionText = host.resolution
                                            appState.upsertHost(updated)
                                            appState.activeHost = updated
                                        } else {
                                            pendingDiscoveredHost = host
                                        }
                                    },
                                    onFiles: {
                                        if let s = saved, s.authToken != nil {
                                            var updated = s
                                            updated.hostIp = host.ip
                                            updated.mediaPort = host.mediaPort
                                            appState.upsertHost(updated)
                                            appState.activeHost = updated
                                        } else {
                                            pendingDiscoveredHost = host
                                        }
                                    },
                                    onTerminal: {
                                        if let s = saved, s.authToken != nil {
                                            var updated = s
                                            updated.hostIp = host.ip
                                            updated.mediaPort = host.mediaPort
                                            appState.upsertHost(updated)
                                            appState.activeHost = updated
                                        } else {
                                            pendingDiscoveredHost = host
                                        }
                                    },
                                    onDelete: nil
                                )
                            }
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

    // MARK: - Page 2: 远程协助 / 手动连接（支持 IPv4 & IPv6）
    private var assistPage: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 16) {
                    // Quick QR Scan Hero
                    Button {
                        showQRScanner = true
                    } label: {
                        HStack(spacing: 14) {
                            ZStack {
                                RoundedRectangle(cornerRadius: 12)
                                    .fill(LumaTheme.brandBlue.opacity(0.14))
                                    .frame(width: 48, height: 48)
                                Image(systemName: "qrcode.viewfinder")
                                    .font(.title2)
                                    .foregroundStyle(LumaTheme.brandBlue)
                            }
                            VStack(alignment: .leading, spacing: 3) {
                                Text("扫一扫电脑端二维码").font(.headline).foregroundStyle(.primary)
                                Text("自动识别局域网 IP / 公网 IPv6 与验证码，1 秒绑定直连")
                                    .font(.caption).foregroundStyle(.secondary)
                            }
                            Spacer()
                            Image(systemName: "chevron.right").foregroundStyle(.secondary)
                        }
                        .padding(16)
                        .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16))
                        .overlay(RoundedRectangle(cornerRadius: 16).stroke(LumaTheme.border(scheme)))
                    }
                    .buttonStyle(.plain)

                    // Direct IP / IPv6 Connect Card
                    VStack(alignment: .leading, spacing: 14) {
                        Text("通过地址与验证码直连（支持局域网与外网 IPv6）")
                            .font(.headline)

                        VStack(spacing: 10) {
                            TextField("设备备注名称（如：家里台式机）", text: $manualName)
                                .textFieldStyle(.roundedBorder)
                            TextField("IP 地址（如 192.168.1.10 或 240e:... 公网 IPv6）", text: $manualIp)
                                .textFieldStyle(.roundedBorder)
                                .autocorrectionDisabled()
                                .textInputAutocapitalization(.never)
                            HStack(spacing: 10) {
                                TextField("UDP 端口（默认 47990）", text: $manualPort)
                                    .textFieldStyle(.roundedBorder)
                                    .keyboardType(.numberPad)
                                TextField("6 位验证码 / 固定密码", text: $manualPin)
                                    .textFieldStyle(.roundedBorder)
                            }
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
                                mediaPort: port,
                                authToken: nil,
                                lastPin: manualPin,
                                pinnedIdentityPubB64: nil,
                                gpuName: "Windows PC",
                                resolutionText: nil,
                                thumbnailJpegB64: nil
                            )
                            appState.upsertHost(host)
                            appState.activeHost = host
                        } label: {
                            Text("立即发起远程连接")
                                .font(.headline)
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 12)
                                .background(manualIp.trimmingCharacters(in: .whitespaces).isEmpty ? Color.gray.opacity(0.4) : LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 12))
                                .foregroundStyle(.white)
                        }
                        .disabled(manualIp.trimmingCharacters(in: .whitespaces).isEmpty)
                    }
                    .padding(18)
                    .background(LumaTheme.card(scheme), in: RoundedRectangle(cornerRadius: 16))
                    .overlay(RoundedRectangle(cornerRadius: 16).stroke(LumaTheme.border(scheme)))
                }
                .padding(20)
            }
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("远程协助")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    // MARK: - Page 3: 文件中心
    private var filesPage: some View {
        NavigationStack {
            VStack(spacing: 14) {
                Image(systemName: "folder.badge.gearshape")
                    .font(.system(size: 46))
                    .foregroundStyle(LumaTheme.brandBlue.opacity(0.65))
                Text("跨端文件传输中心")
                    .font(.headline)
                Text("连接电脑后可在悬浮球「工具 → 文件传输」中双向高速收发电脑文件、iPad/iPhone 相册照片与文档，不限速不限大小。")
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .multilineTextAlignment(.center)
                    .padding(.horizontal, 36)
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(LumaTheme.canvas(scheme))
            .navigationTitle("文件传输")
            .navigationBarTitleDisplayMode(.inline)
        }
    }

    // MARK: - Page 4: 设置
    private var settingsPage: some View {
        NavigationStack {
            Form {
                Section("外观主题") {
                    Picker("界面主题", selection: $appState.preferences.themeMode) {
                        ForEach(LumaThemeMode.allCases) { m in
                            Text(m.rawValue).tag(m)
                        }
                    }
                }

                Section("画质与帧率（全免费解锁）") {
                    Picker("画质档位", selection: $appState.preferences.qualityPreset) {
                        ForEach(QualityPreset.allCases) { q in
                            Text(q.rawValue).tag(q)
                        }
                    }
                    .onChange(of: appState.preferences.qualityPreset) { preset in
                        appState.preferences.bitrateKbps = preset.defaultBitrateKbps
                        appState.savePreferences()
                    }

                    Picker("视频编码", selection: $appState.preferences.codec) {
                        Text("HEVC / H.265（推荐）").tag("hevc")
                        Text("H.264（极速兼容）").tag("h264")
                    }

                    Picker("目标帧率", selection: $appState.preferences.fps) {
                        Text("144 FPS").tag(UInt32(144))
                        Text("120 FPS（ProMotion）").tag(UInt32(120))
                        Text("90 FPS").tag(UInt32(90))
                        Text("60 FPS").tag(UInt32(60))
                        Text("30 FPS（省流）").tag(UInt32(30))
                    }

                    VStack(alignment: .leading) {
                        HStack {
                            Text("自定义码率上限")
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

                    Toggle("4:4:4 真彩模式（文字锐利）", isOn: $appState.preferences.trueColor444)
                    Toggle("10-bit HDR 高动态范围", isOn: $appState.preferences.hdrEnabled)
                }

                Section("外设与妙控键盘") {
                    Toggle("妙控键盘 fn / 地球仪映射为 Esc", isOn: $appState.preferences.fnMapsToEsc)
                    Toggle("Command 键映射为 Windows 键", isOn: $appState.preferences.cmdMapsToWin)
                    Toggle("全屏远控时自动隐藏悬浮球", isOn: $appState.preferences.hideBallInFullscreen)
                    Toggle("默认显示实时延迟/帧率浮窗", isOn: $appState.preferences.showStatsOverlay)
                }

                Section("声音与抗丢包") {
                    Picker("音频传输", selection: $appState.preferences.audioCodec) {
                        Text("局域网无损 0延迟 PCM").tag("pcm")
                        Text("外网省流压缩 ADPCM").tag("adpcm")
                        Text("关闭声音").tag("none")
                    }
                    Toggle("Reed-Solomon 前向纠错抗丢包", isOn: $appState.preferences.fecEnabled)
                }
            }
            .navigationTitle("设置")
            .navigationBarTitleDisplayMode(.inline)
            .onChange(of: appState.preferences.themeMode) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.codec) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fps) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.audioCodec) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fecEnabled) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.fnMapsToEsc) { _ in appState.savePreferences() }
            .onChange(of: appState.preferences.cmdMapsToWin) { _ in appState.savePreferences() }
        }
    }
}
