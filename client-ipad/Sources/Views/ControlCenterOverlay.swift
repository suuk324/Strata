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

/// 1:1 UU Remote 4.0 Rebuilt First-Level Categorized Glassmorphism Control Center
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
        ZStack {
            Color.black.opacity(0.45)
                .ignoresSafeArea()
                .onTapGesture {
                    withAnimation(.spring(response: 0.25, dampingFraction: 0.88)) {
                        isPresented = false
                    }
                }

            VStack(spacing: 0) {
                // Header
                HStack {
                    HStack(spacing: 8) {
                        Circle()
                            .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                            .frame(width: 8, height: 8)
                        Text(host.name)
                            .font(.system(size: 15, weight: .bold))
                            .foregroundStyle(.white)
                        Text("\(session.stats.resolutionText) · \(session.stats.codecText) · \(Int(session.stats.rttMs))ms")
                            .font(.system(size: 11.5, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.68))
                    }
                    Spacer()
                    Button {
                        withAnimation { isPresented = false }
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.title3)
                            .foregroundStyle(.white.opacity(0.65))
                    }
                }
                .padding(.horizontal, 18)
                .padding(.vertical, 13)
                .background(Color.white.opacity(0.05))

                Divider().overlay(Color.white.opacity(0.1))

                // Body: Left UU 4.0 Category Rail + Right Detail Pane
                HStack(spacing: 0) {
                    // Left Category Rail
                    VStack(spacing: 4) {
                        ForEach(ControlCenterCategory.allCases) { cat in
                            Button {
                                activeTab = cat
                            } label: {
                                HStack(spacing: 8) {
                                    Image(systemName: cat.icon)
                                        .font(.system(size: 13.5))
                                        .frame(width: 18)
                                    Text(cat.rawValue)
                                        .font(.system(size: 13, weight: activeTab == cat ? .bold : .medium))
                                    Spacer()
                                }
                                .padding(.horizontal, 11)
                                .padding(.vertical, 9)
                                .background(
                                    activeTab == cat ? LumaTheme.brandBlue : Color.clear,
                                    in: RoundedRectangle(cornerRadius: 10)
                                )
                                .foregroundStyle(activeTab == cat ? .white : .white.opacity(0.75))
                            }
                            .buttonStyle(.plain)
                        }

                        Spacer()

                        Button {
                            onDisconnect()
                        } label: {
                            HStack(spacing: 6) {
                                Image(systemName: "power")
                                    .font(.system(size: 12.5, weight: .bold))
                                Text("退出")
                                    .font(.system(size: 13, weight: .bold))
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 9)
                            .background(LumaTheme.dangerRed.opacity(0.85), in: RoundedRectangle(cornerRadius: 10))
                            .foregroundStyle(.white)
                        }
                    }
                    .padding(10)
                    .frame(width: 118)
                    .background(Color.black.opacity(0.24))

                    Divider().overlay(Color.white.opacity(0.1))

                    // Right Detail ScrollView
                    ScrollView {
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
                        .padding(16)
                    }
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            }
            .frame(maxWidth: 540, maxHeight: 410)
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 22, style: .continuous)
                    .stroke(Color.white.opacity(0.14), lineWidth: 1)
            )
            .shadow(color: .black.opacity(0.45), radius: 28)
            .padding(16)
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

    // MARK: - 1. 显示
    private var displayPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("画质档位（全免费原画）")
            HStack(spacing: 6) {
                ForEach(QualityPreset.allCases) { q in
                    let active = appState.preferences.qualityPreset == q
                    Button(q.rawValue) {
                        appState.preferences.qualityPreset = q
                        selectedBitrateMbps = Double(q.defaultBitrateKbps) / 1000.0
                        session.updateQuality(bitrateKbps: q.defaultBitrateKbps)
                        appState.savePreferences()
                    }
                    .font(.system(size: 12, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7)
                    .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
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
                    }
                }
                .tint(LumaTheme.brandBlue)
            }

            sectionLabel("帧率上限")
            HStack(spacing: 6) {
                ForEach([UInt32(30), 60, 90, 120, 144], id: \.self) { fps in
                    Button("\(fps)") {
                        selectedFps = fps
                        session.updateQuality(fps: fps)
                    }
                    .font(.system(size: 12, weight: .semibold, design: .monospaced))
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 7)
                    .background(selectedFps == fps ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 8))
                    .foregroundStyle(.white)
                }
            }

            sectionLabel("画面适配与多屏切换")
            HStack(spacing: 8) {
                pillButton(title: "原比例适配", active: !fillScreen) { fillScreen = false }
                pillButton(title: "铺满去黑边", active: fillScreen) { fillScreen = true }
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

            toggleRow("4:4:4 真彩模式", isOn: $appState.preferences.trueColor444)
                .onChange(of: appState.preferences.trueColor444) { v in
                    session.updateQuality(yuv444: v)
                    appState.savePreferences()
                }
            toggleRow("10-bit HDR", isOn: $appState.preferences.hdrEnabled)
                .onChange(of: appState.preferences.hdrEnabled) { v in
                    session.updateQuality(hdr10: v)
                    appState.savePreferences()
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
                        controlMode = mode
                    } label: {
                        VStack(spacing: 5) {
                            Image(systemName: mode.icon).font(.system(size: 15))
                            Text(mode.rawValue).font(.system(size: 11.5, weight: .semibold))
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(controlMode == mode ? LumaTheme.brandBlue : Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 10))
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
                Slider(value: $appState.preferences.pointerSensitivity, in: 0.6...3.5, step: 0.05)
                    .tint(LumaTheme.brandBlue)
            }

            toggleRow("仅观看模式（防误触锁定输入）", isOn: $viewOnly)
            toggleRow("妙控键盘 fn → Esc 映射", isOn: $appState.preferences.fnMapsToEsc)
            toggleRow("Command 映射为 Win 键", isOn: $appState.preferences.cmdMapsToWin)

            Button {
                showKeyboardBar = true
                isPresented = false
            } label: {
                Label("呼出 PC 虚拟键盘与组合键栏", systemImage: "keyboard")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10))
                    .foregroundStyle(.white)
            }
        }
    }

    // MARK: - 3. 按键映射
    private var keymapPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            toggleRow("启用屏幕虚拟按键映射", isOn: $showVirtualGamepad)

            sectionLabel("当前键位方案")
            VStack(spacing: 8) {
                ForEach(profileStore.profiles.indices, id: \.self) { idx in
                    let p = profileStore.profiles[idx]
                    Button {
                        profileStore.selectedIndex = idx
                        showVirtualGamepad = true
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
                        .background(Color.white.opacity(profileStore.selectedIndex == idx ? 0.16 : 0.08), in: RoundedRectangle(cornerRadius: 10))
                        .foregroundStyle(.white)
                    }
                }
            }

            Button {
                showVirtualGamepad = true
                editVirtualGamepad = true
                isPresented = false
            } label: {
                Label("进入可视化键位编辑器", systemImage: "hand.draw.fill")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10))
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
            toggleRow("被控端电脑静音（不外放）", isOn: $hostMuteEnabled)
                .onChange(of: hostMuteEnabled) { mute in
                    session.setHostMute(mute)
                }
            Text("声音模式：48kHz 立体声零延迟直传；开启“被控端静音”将自动通过系统 COM 路由至 Steam Streaming Speakers / VB-Cable，且 AirPods 始终保持 A2DP 高清音质。")
                .font(.caption)
                .foregroundStyle(.white.opacity(0.62))
        }
    }

    // MARK: - 5. 安全
    private var securityPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("被控端防窥模式（零黑屏风险）")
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
                    Label("锁定电脑", systemImage: "lock.fill")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 10))
                        .foregroundStyle(.white)
                }

                Button {
                    confirmPowerAction = "restart"
                } label: {
                    Label("重启", systemImage: "arrow.clockwise")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.warnAmber.opacity(0.25), in: RoundedRectangle(cornerRadius: 10))
                        .foregroundStyle(LumaTheme.warnAmber)
                }

                Button {
                    confirmPowerAction = "shutdown"
                } label: {
                    Label("关机", systemImage: "power")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.dangerRed.opacity(0.25), in: RoundedRectangle(cornerRadius: 10))
                        .foregroundStyle(LumaTheme.dangerRed)
                }
            }
        }
    }

    // MARK: - 6. 工具
    private var toolsPane: some View {
        VStack(alignment: .leading, spacing: 10) {
            toolRow(icon: "doc.on.clipboard.fill", title: "发送本机剪贴板到电脑", desc: "一键同步文字内容") {
                session.sendClipboardFromiPad()
                isPresented = false
                onNotice("已将剪贴板同步到电脑")
            }
            toolRow(icon: "folder.fill", title: "双向高速文件传输", desc: "单 UDP ARQ 断点续传 · SHA-256 校验") {
                isPresented = false
                onOpenFileTransfer()
            }
            toolRow(icon: "terminal.fill", title: "远程终端（PowerShell）", desc: "弱网直连命令行 · Job Object 自动清理") {
                isPresented = false
                onOpenTerminal()
            }
            toolRow(icon: "pip.enter", title: "画中画小窗模式（PiP）", desc: "原生 iOS 悬浮小窗 · 挂机办公两不误") {
                isPresented = false
                onTogglePiP()
            }
        }
    }

    // MARK: - 7. 更多
    private var morePane: some View {
        VStack(alignment: .leading, spacing: 14) {
            toggleRow("显示实时延迟 / 帧率 / 码率浮窗", isOn: $showStatsOverlay)
            toggleRow("全屏时自动隐藏悬浮球", isOn: $hideBallInFullscreen)
            Button {
                session.requestKeyframe()
                isPresented = false
                onNotice("已向电脑端请求刷新高清关键帧")
            } label: {
                Label("强制刷新画面（消除花屏）", systemImage: "sparkles")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 10)
                    .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10))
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
            .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9))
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
                    .background(Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9))
                VStack(alignment: .leading, spacing: 2) {
                    Text(title).font(.subheadline.bold()).foregroundStyle(.white)
                    Text(desc).font(.caption2).foregroundStyle(.white.opacity(0.65))
                }
                Spacer()
                Image(systemName: "chevron.right").font(.caption).foregroundStyle(.white.opacity(0.45))
            }
            .padding(11)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12))
        }
        .buttonStyle(.plain)
    }
}
