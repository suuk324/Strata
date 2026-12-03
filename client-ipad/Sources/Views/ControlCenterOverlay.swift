import SwiftUI

enum ControlCenterCategory: String, CaseIterable, Identifiable {
    case display = "显示"
    case operation = "操作"
    case keymap = "按键映射"
    case audio = "声音"
    case security = "安全"
    case tools = "工具"
    case more = "更多"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .display: return "display"
        case .operation: return "hand.point.up.left"
        case .keymap: return "gamecontroller"
        case .audio: return "speaker.wave.2"
        case .security: return "shield.lefthalf.filled"
        case .tools: return "wrench.and.screwdriver"
        case .more: return "ellipsis.circle"
        }
    }
}

/// Adaptive Glassmorphism Control Center (Stage 2):
/// - iPad & iPhone Landscape: Sleek 372pt left slide-over drawer leaving the desktop live & visible on the right.
/// - iPhone Portrait: Ergonomic bottom sheet drawer with top scrollable category pills for effortless one-hand reach.
/// - Strictly zero fake/unwired toggles (unimplemented HDR10 & 4:4:4 hidden until native nvEncodeAPI ships).
struct ControlCenterOverlay: View {
    let host: SavedHost
    @ObservedObject var session: LumaStreamSession
    @ObservedObject var appState: AppState
    @ObservedObject var profileStore: VirtualProfileStore

    @Binding var isPresented: Bool
    @Binding var controlMode: TouchControlMode
    @Binding var viewOnly: Bool
    @Binding var fillScreen: Bool
    @Binding var showStatsOverlay: Bool
    @Binding var hideBallInFullscreen: Bool
    @Binding var showKeyboardBar: Bool
    @Binding var showVirtualGamepad: Bool
    @Binding var editVirtualGamepad: Bool
    @Binding var selectedBitrateMbps: Double
    @Binding var selectedFps: UInt32
    @Binding var privacyMode: String
    @Binding var audioMutedLocal: Bool
    @Binding var hostMuteEnabled: Bool

    let onDisconnect: () -> Void
    let onOpenFileTransfer: () -> Void
    let onOpenTerminal: () -> Void
    let onTogglePiP: () -> Void
    let onNotice: (String) -> Void

    @State private var activeTab: ControlCenterCategory = .display
    @State private var confirmPowerAction: String?

    var body: some View {
        GeometryReader { geo in
            let isPortrait = geo.size.height > geo.size.width

            ZStack(alignment: isPortrait ? .bottom : .leading) {
                Color.black.opacity(0.42)
                    .ignoresSafeArea()
                    .onTapGesture { closePanel() }

                if isPortrait {
                    portraitBottomSheet(geo: geo)
                        .transition(.move(edge: .bottom).combined(with: .opacity))
                } else {
                    landscapeSideDrawer(geo: geo)
                        .transition(.move(edge: .leading).combined(with: .opacity))
                }
            }
        }
        .alert("确认执行远程电源操作？", isPresented: Binding(
            get: { confirmPowerAction != nil },
            set: { if !$0 { confirmPowerAction = nil } }
        )) {
            Button("确认执行", role: .destructive) {
                if let act = confirmPowerAction {
                    session.sendPowerAction(act)
                    confirmPowerAction = nil
                    isPresented = false
                }
            }
            Button("取消", role: .cancel) { confirmPowerAction = nil }
        } message: {
            Text(confirmPowerAction == "shutdown" ? "将立即关闭远程 Windows 电脑。" : "将立即重启远程 Windows 电脑。")
        }
    }

    private func closePanel() {
        StrataHaptics.light()
        withAnimation(.spring(response: 0.26, dampingFraction: 0.88)) {
            isPresented = false
        }
    }

    // MARK: - iPad & Landscape Left Slide-Over Drawer
    private func landscapeSideDrawer(geo: GeometryProxy) -> some View {
        let drawerWidth = min(388, max(332, geo.size.width * 0.42))
        return VStack(spacing: 0) {
            drawerHeader
            Divider().overlay(Color.white.opacity(0.1))

            HStack(spacing: 0) {
                // Left Category Rail
                VStack(spacing: 4) {
                    ForEach(ControlCenterCategory.allCases) { cat in
                        Button {
                            StrataHaptics.selection()
                            activeTab = cat
                        } label: {
                            HStack(spacing: 7) {
                                Image(systemName: cat.icon)
                                    .font(.system(size: 13))
                                    .frame(width: 17)
                                Text(cat.rawValue)
                                    .font(.system(size: 12.5, weight: activeTab == cat ? .bold : .medium))
                                Spacer()
                            }
                            .padding(.horizontal, 10)
                            .padding(.vertical, 9)
                            .background(
                                activeTab == cat ? LumaTheme.brandBlue : Color.clear,
                                in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                            )
                            .foregroundStyle(activeTab == cat ? .white : .white.opacity(0.75))
                        }
                        .buttonStyle(.plain)
                    }

                    Spacer()

                    Button {
                        StrataHaptics.medium()
                        onDisconnect()
                    } label: {
                        HStack(spacing: 6) {
                            Image(systemName: "power").font(.system(size: 12, weight: .bold))
                            Text("断开").font(.system(size: 12.5, weight: .bold))
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .background(LumaTheme.dangerRed.opacity(0.86), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
                .padding(9)
                .frame(width: 108)
                .background(Color.black.opacity(0.22))

                Divider().overlay(Color.white.opacity(0.1))

                ScrollView {
                    detailPaneContent
                        .padding(15)
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .frame(width: drawerWidth)
        .frame(maxHeight: geo.size.height - 24)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .stroke(Color.white.opacity(0.14), lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.45), radius: 24, x: 6, y: 0)
        .padding(.leading, 12)
        .padding(.vertical, 12)
    }

    // MARK: - iPhone Portrait Ergonomic Bottom Sheet
    private func portraitBottomSheet(geo: GeometryProxy) -> some View {
        VStack(spacing: 0) {
            Capsule()
                .fill(Color.white.opacity(0.32))
                .frame(width: 40, height: 4.5)
                .padding(.top, 9)
                .padding(.bottom, 6)

            drawerHeader

            // Horizontal Scrollable Category Pills
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 8) {
                    ForEach(ControlCenterCategory.allCases) { cat in
                        Button {
                            StrataHaptics.selection()
                            activeTab = cat
                        } label: {
                            HStack(spacing: 5) {
                                Image(systemName: cat.icon).font(.system(size: 12))
                                Text(cat.rawValue).font(.system(size: 12.5, weight: .semibold))
                            }
                            .padding(.horizontal, 12)
                            .padding(.vertical, 7.5)
                            .background(
                                activeTab == cat ? LumaTheme.brandBlue : Color.white.opacity(0.1),
                                in: Capsule()
                            )
                            .foregroundStyle(.white)
                        }
                        .buttonStyle(.plain)
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
            }

            Divider().overlay(Color.white.opacity(0.1))

            ScrollView {
                detailPaneContent
                    .padding(16)
            }
            .frame(maxHeight: geo.size.height * 0.48)

            // Bottom Quick Disconnect Bar
            HStack(spacing: 10) {
                Button {
                    closePanel()
                } label: {
                    Text("收起")
                        .font(.subheadline.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 11)
                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .foregroundStyle(.white)
                }
                Button {
                    StrataHaptics.medium()
                    onDisconnect()
                } label: {
                    Label("断开远控", systemImage: "power")
                        .font(.subheadline.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 11)
                        .background(LumaTheme.dangerRed.opacity(0.88), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
            .padding(.horizontal, 16)
            .padding(.top, 8)
            .padding(.bottom, 18)
        }
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 24, style: .continuous)
                .stroke(Color.white.opacity(0.14), lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.5), radius: 26, y: -6)
        .padding(.horizontal, 8)
        .padding(.bottom, 4)
    }

    private var drawerHeader: some View {
        HStack {
            HStack(spacing: 8) {
                Circle()
                    .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                    .frame(width: 8, height: 8)
                VStack(alignment: .leading, spacing: 1) {
                    Text(host.name)
                        .font(.system(size: 14.5, weight: .bold))
                        .foregroundStyle(.white)
                        .lineLimit(1)
                    Text("\(session.activeRouteLabel) · \(Int(session.stats.rttMs))ms · \(Int(session.stats.fps)) FPS")
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.68))
                }
            }
            Spacer()
            Button { closePanel() } label: {
                Image(systemName: "xmark.circle.fill")
                    .font(.title3)
                    .foregroundStyle(.white.opacity(0.62))
            }
        }
        .padding(.horizontal, 16)
        .padding(.vertical, 11)
    }

    @ViewBuilder
    private var detailPaneContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            switch activeTab {
            case .display: displayPane
            case .operation: operationPane
            case .keymap: keymapPane
            case .audio: audioPane
            case .security: securityPane
            case .tools: toolsPane
            case .more: morePane
            }
        }
    }

    // MARK: - 1. 显示 (Real working controls only!)
    private var displayPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("画质档位")
            HStack(spacing: 6) {
                ForEach(QualityPreset.allCases) { q in
                    let active = appState.preferences.qualityPreset == q
                    Button(q.rawValue) {
                        StrataHaptics.selection()
                        appState.preferences.qualityPreset = q
                        selectedBitrateMbps = Double(q.defaultBitrateKbps) / 1000.0
                        session.updateQuality(bitrateKbps: q.defaultBitrateKbps)
                        appState.savePreferences()
                        appState.updatePerHostPreference(hostId: host.id) { $0.bitrateMbps = selectedBitrateMbps }
                    }
                    .font(.system(size: 12, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7.5)
                    .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("自定义码率").font(.caption).foregroundStyle(.white.opacity(0.75))
                    Spacer()
                    Text("\(Int(selectedBitrateMbps)) Mbps").font(.caption.monospacedDigit()).foregroundStyle(LumaTheme.brandCyan)
                }
                Slider(value: $selectedBitrateMbps, in: 3...100, step: 1) { editing in
                    if !editing {
                        session.updateQuality(bitrateKbps: UInt32(selectedBitrateMbps * 1000))
                        appState.updatePerHostPreference(hostId: host.id) { $0.bitrateMbps = selectedBitrateMbps }
                    }
                }
                .tint(LumaTheme.brandBlue)
            }

            sectionLabel("帧率上限")
            HStack(spacing: 6) {
                ForEach([UInt32(30), 60, 90, 120, 144], id: \.self) { fps in
                    Button("\(fps)") {
                        StrataHaptics.selection()
                        selectedFps = fps
                        session.updateQuality(fps: fps)
                        appState.updatePerHostPreference(hostId: host.id) { $0.fps = fps }
                    }
                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7.5)
                    .background(selectedFps == fps ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            sectionLabel("画面节奏")
            HStack(spacing: 8) {
                ForEach(FramePacingMode.allCases) { mode in
                    pillButton(title: mode.rawValue, active: appState.preferences.framePacingMode == mode) {
                        StrataHaptics.selection()
                        appState.preferences.framePacingMode = mode
                        appState.savePreferences()
                        onNotice("已切换为「\(mode.rawValue)」")
                    }
                }
            }

            sectionLabel("画面比例与多屏")
            HStack(spacing: 8) {
                pillButton(title: "原比例完整", active: !fillScreen) {
                    fillScreen = false
                    appState.updatePerHostPreference(hostId: host.id) { $0.fillScreen = false }
                }
                pillButton(title: "铺满去黑边", active: fillScreen) {
                    fillScreen = true
                    appState.updatePerHostPreference(hostId: host.id) { $0.fillScreen = true }
                }
            }

            if session.displays.count > 1 {
                HStack(spacing: 8) {
                    ForEach(session.displays) { d in
                        pillButton(title: "显示器 \(d.index + 1)", active: session.activeDisplayIndex == d.index) {
                            session.switchDisplay(index: d.index)
                        }
                    }
                }
            }

            toggleRow("原画全色域（BT.709）", isOn: $appState.preferences.fullRangeSdr)
                .onChange(of: appState.preferences.fullRangeSdr) { _ in
                    appState.savePreferences()
                }

            // Stage 4: Honest hardware-gated 10-bit HDR10 (Metal EDR) & True 4:4:4 switches
            if session.hostCapabilities?.supportsHdr10 == true {
                toggleRow("10-bit HDR10 广色域（Metal EDR）", isOn: $appState.preferences.hdrEnabled)
                    .onChange(of: appState.preferences.hdrEnabled) { enabled in
                        if enabled { appState.preferences.trueColor444 = false }
                        appState.savePreferences()
                        session.updateColorMode(hdr10: enabled, yuv444: appState.preferences.trueColor444)
                        onNotice(enabled ? "已切换为真 10-bit HDR10 广色域" : "已切回 BT.709 原画色彩")
                    }
            }

            if session.hostCapabilities?.supportsYuv444 == true {
                toggleRow("4:4:4 文本锐利模式（无色度抽样）", isOn: $appState.preferences.trueColor444)
                    .onChange(of: appState.preferences.trueColor444) { enabled in
                        if enabled { appState.preferences.hdrEnabled = false }
                        appState.savePreferences()
                        session.updateColorMode(hdr10: appState.preferences.hdrEnabled, yuv444: enabled)
                        onNotice(enabled ? "已开启真 4:4:4 文本锐利模式" : "已切回标准 4:2:0 编码")
                    }
            }
        }
    }

    // MARK: - 2. 操作
    private var operationPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("操控模式")
            HStack(spacing: 8) {
                ForEach(TouchControlMode.allCases) { mode in
                    Button {
                        StrataHaptics.selection()
                        controlMode = mode
                        appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = mode.rawValue }
                    } label: {
                        VStack(spacing: 5) {
                            Image(systemName: mode.icon).font(.system(size: 15))
                            Text(mode.rawValue).font(.system(size: 11.5, weight: .semibold))
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(controlMode == mode ? LumaTheme.brandBlue : Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("指针灵敏度").font(.caption).foregroundStyle(.white.opacity(0.75))
                    Spacer()
                    Text(String(format: "%.2fx", appState.preferences.pointerSensitivity))
                        .font(.caption.monospacedDigit()).foregroundStyle(LumaTheme.brandCyan)
                }
                Slider(value: $appState.preferences.pointerSensitivity, in: 0.6...3.5, step: 0.05) { editing in
                    if !editing { appState.savePreferences() }
                }
                .tint(LumaTheme.brandBlue)
            }

            toggleRow("仅观看模式（防误触）", isOn: $viewOnly)
            toggleRow("双指自然滚动", isOn: $appState.preferences.naturalScrolling)
                .onChange(of: appState.preferences.naturalScrolling) { _ in appState.savePreferences() }
            toggleRow("FPS 陀螺仪瞄准", isOn: $appState.preferences.gyroAimEnabled)
                .onChange(of: appState.preferences.gyroAimEnabled) { _ in appState.savePreferences() }
            toggleRow("妙控键盘 fn → Esc", isOn: $appState.preferences.fnMapsToEsc)
                .onChange(of: appState.preferences.fnMapsToEsc) { _ in appState.savePreferences() }
            toggleRow("Command 映射为 Win", isOn: $appState.preferences.cmdMapsToWin)
                .onChange(of: appState.preferences.cmdMapsToWin) { _ in appState.savePreferences() }

            Button {
                showKeyboardBar = true
                isPresented = false
            } label: {
                Label("呼出 PC 虚拟键盘与组合键", systemImage: "keyboard")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .foregroundStyle(.white)
            }
        }
    }

    // MARK: - 3. 按键映射
    private var keymapPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            toggleRow("启用屏幕虚拟按键映射", isOn: $showVirtualGamepad)

            sectionLabel("预设键位方案")
            VStack(spacing: 8) {
                ForEach(profileStore.profiles.indices, id: \.self) { idx in
                    let p = profileStore.profiles[idx]
                    Button {
                        StrataHaptics.selection()
                        profileStore.selectedIndex = idx
                        showVirtualGamepad = true
                        appState.updatePerHostPreference(hostId: host.id) { $0.keymapProfileName = p.name }
                    } label: {
                        HStack {
                            Text(p.name).font(.subheadline.weight(.semibold))
                            Spacer()
                            if profileStore.selectedIndex == idx {
                                Image(systemName: "checkmark.circle.fill").foregroundStyle(LumaTheme.brandCyan)
                            }
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 10)
                        .background(Color.white.opacity(profileStore.selectedIndex == idx ? 0.16 : 0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
            }

            Button {
                showVirtualGamepad = true
                editVirtualGamepad = true
                isPresented = false
            } label: {
                Label("编辑按键位置、大小与连发", systemImage: "hand.draw.fill")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .foregroundStyle(.white)
            }
        }
    }

    // MARK: - 4. 声音
    private var audioPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            toggleRow("关闭本机播放声音（静音）", isOn: $audioMutedLocal)
                .onChange(of: audioMutedLocal) { muted in
                    if muted { session.audioPlayer.stop() } else { session.audioPlayer.start() }
                }
            toggleRow("电脑端静音不外放", isOn: $hostMuteEnabled)
                .onChange(of: hostMuteEnabled) { mute in
                    session.setHostMute(mute)
                }
            Text("默认采用 48kHz 低延迟 Opus 立体声传输，连接 AirPods 时自动保护立体声高清音质不降频。")
                .font(.caption)
                .foregroundStyle(.white.opacity(0.65))
        }
    }

    // MARK: - 5. 安全
    private var securityPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("电脑防窥保护（零黑屏风险）")
            HStack(spacing: 8) {
                pillButton(title: "不启用", active: privacyMode == "off") {
                    privacyMode = "off"
                    session.setPrivacyMode("off")
                }
                pillButton(title: "纯黑防窥", active: privacyMode == "black") {
                    privacyMode = "black"
                    session.setPrivacyMode("black")
                }
                pillButton(title: "隐私屏保", active: privacyMode == "wallpaper") {
                    privacyMode = "wallpaper"
                    session.setPrivacyMode("wallpaper")
                }
            }

            sectionLabel("远程电源管理")
            HStack(spacing: 8) {
                Button {
                    session.lockRemotePC()
                    isPresented = false
                } label: {
                    Label("锁屏", systemImage: "lock.fill")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                }

                Button {
                    confirmPowerAction = "restart"
                } label: {
                    Label("重启", systemImage: "arrow.clockwise")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.warnAmber.opacity(0.25), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(LumaTheme.warnAmber)
                }

                Button {
                    confirmPowerAction = "shutdown"
                } label: {
                    Label("关机", systemImage: "power")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.dangerRed.opacity(0.25), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(LumaTheme.dangerRed)
                }
            }
        }
    }

    // MARK: - 6. 工具
    private var toolsPane: some View {
        VStack(alignment: .leading, spacing: 10) {
            toolRow(icon: "doc.on.clipboard.fill", title: "同步本机剪贴板到电脑", desc: "立刻发送当前已复制文字") {
                session.sendClipboardFromiPad()
                isPresented = false
                onNotice("已同步剪贴板到电脑")
            }
            toolRow(icon: "folder.fill", title: "双向高速文件传输", desc: "浏览电脑磁盘、上传相册与断点续传") {
                isPresented = false
                onOpenFileTransfer()
            }
            toolRow(icon: "terminal.fill", title: "远程命令行终端", desc: "弱网也能流畅执行 PowerShell 命令") {
                isPresented = false
                onOpenTerminal()
            }
            toolRow(icon: "pip.enter", title: "画中画悬浮小窗（PiP）", desc: "切微信回消息也能盯电脑画面") {
                isPresented = false
                onTogglePiP()
            }
        }
    }

    // MARK: - 7. 更多
    private var morePane: some View {
        VStack(alignment: .leading, spacing: 14) {
            toggleRow("显示顶部实时延迟胶囊", isOn: $showStatsOverlay)
            toggleRow("悬浮球静置自动隐身", isOn: $appState.preferences.autoDimFloatingBall)
                .onChange(of: appState.preferences.autoDimFloatingBall) { _ in appState.savePreferences() }
            toggleRow("全屏时收起为细边缘条", isOn: $hideBallInFullscreen)
            Button {
                session.requestKeyframe()
                isPresented = false
                onNotice("已请求电脑刷新高清画面")
            } label: {
                Label("强制刷新画面（修复花屏）", systemImage: "sparkles")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .foregroundStyle(.white)
            }
        }
    }

    // MARK: - Helpers
    private func sectionLabel(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 12, weight: .semibold))
            .foregroundStyle(.white.opacity(0.65))
    }

    private func pillButton(title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .font(.system(size: 12, weight: .semibold))
            .frame(maxWidth: .infinity)
            .padding(.vertical, 8)
            .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
            .foregroundStyle(.white)
    }

    private func toggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(title, isOn: isOn)
            .font(.system(size: 13.5, weight: .medium))
            .foregroundStyle(.white)
            .tint(LumaTheme.brandBlue)
    }

    private func toolRow(icon: String, title: String, desc: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 16))
                    .foregroundStyle(LumaTheme.brandCyan)
                    .frame(width: 34, height: 34)
                    .background(Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.subheadline.bold()).foregroundStyle(.white)
                    Text(desc).font(.caption2).foregroundStyle(.white.opacity(0.65))
                }
                Spacer()
                Image(systemName: "chevron.right").font(.caption).foregroundStyle(.white.opacity(0.45))
            }
            .padding(11)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}
