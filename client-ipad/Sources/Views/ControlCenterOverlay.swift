import SwiftUI

enum ControlSubpage: String, CaseIterable, Identifiable {
    case operation = "操作"
    case keyboard = "键盘"
    case display = "画质"
    case screen = "屏幕"
    case keymap = "键位"
    case audioSecurity = "声音与安全"
    case tools = "更多"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .operation: return "hand.point.up.left"
        case .keyboard: return "keyboard"
        case .display: return "sparkles.tv"
        case .screen: return "rectangle.landscape.rotate"
        case .keymap: return "gamecontroller"
        case .audioSecurity: return "shield.lefthalf.filled"
        case .tools: return "wrench.and.screwdriver"
        }
    }
}

/// v2.5.0 UU-Remote 4.0 Parity Two-Layer Glassmorphism Floating Menu:
/// Keeps the same operation, keyboard and more pages on iPhone and iPad.
struct ControlCenterOverlay: View {
    let host: SavedHost
    @ObservedObject var session: LumaStreamSession
    @ObservedObject var appState: AppState
    @ObservedObject var profileStore: VirtualProfileStore
    @ObservedObject var orientation: OrientationManager

    @Binding var isPresented: Bool
    @Binding var activeSubpage: ControlSubpage?
    @Binding var controlMode: TouchControlMode
    @Binding var viewOnly: Bool
    @Binding var fillScreen: Bool
    @Binding var zoomScale: CGFloat
    @Binding var showStatsOverlay: Bool
    @Binding var hideBallInFullscreen: Bool
    @Binding var activeKeyboardMode: ActiveKeyboardMode
    @Binding var showPortraitTrackpadDrawer: Bool
    @Binding var showVirtualGamepad: Bool
    @Binding var editVirtualGamepad: Bool
    @Binding var selectedBitrateMbps: Double
    @Binding var selectedFps: UInt32
    @Binding var privacyMode: String
    @Binding var audioMutedLocal: Bool
    @Binding var hostMuteEnabled: Bool
    var anchorOnRight: Bool = false
    let isIphonePortrait: Bool
    let virtualMouseUnavailableReason: String?

    let onDisconnect: () -> Void
    let onOpenFileTransfer: () -> Void
    let onOpenTerminal: () -> Void
    let onTogglePiP: () -> Void
    let onCaptureScreenshot: () -> Void
    let onResetZoom: () -> Void
    let onNotice: (String) -> Void

    @State private var confirmPowerAction: String?
    @State private var confirmDisconnect = false

    var body: some View {
        GeometryReader { geo in
            let isPortrait = geo.size.height > geo.size.width
            let alignment: Alignment = isPortrait ? .bottom : (anchorOnRight ? .trailing : .leading)

            ZStack(alignment: alignment) {
                Color.black.opacity(0.32)
                    .ignoresSafeArea()
                    .contentShape(Rectangle())
                    .onTapGesture { closePanel() }

                floatingCard(geo: geo, isPortrait: isPortrait)
                    .padding(.top, max(10, geo.safeAreaInsets.top + 4))
                    .padding(.bottom, max(10, geo.safeAreaInsets.bottom + 4))
                    .padding(.leading, max(10, geo.safeAreaInsets.leading + 4))
                    .padding(.trailing, max(10, geo.safeAreaInsets.trailing + 4))
                    .transition(
                        isPortrait
                            ? .move(edge: .bottom).combined(with: .opacity)
                            : .move(edge: anchorOnRight ? .trailing : .leading).combined(with: .opacity)
                    )
            }
        }
        .alert("确认退出当前远控？", isPresented: $confirmDisconnect) {
            Button("确认断开连接", role: .destructive) { onDisconnect() }
            Button("取消", role: .cancel) {}
        } message: {
            Text("断开后「\(host.name)」电脑将继续留在设备列表中，下次可一键重连。")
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
        withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
            isPresented = false
        }
    }

    private func floatingCard(geo: GeometryProxy, isPortrait: Bool) -> some View {
        let cardWidth: CGFloat = isPortrait
            ? min(geo.size.width - 20, 384)
            : min(352, max(316, geo.size.width * 0.44))
        let fixedChromeHeight: CGFloat = activeSubpage == nil ? 122 : 174
        let maxBodyHeight: CGFloat = isPortrait
            ? min(geo.size.height * 0.58, 460)
            : max(100, geo.size.height - geo.safeAreaInsets.top - geo.safeAreaInsets.bottom - fixedChromeHeight)

        return VStack(spacing: 0) {
            if isPortrait {
                Capsule()
                    .fill(Color.white.opacity(0.32))
                    .frame(width: 38, height: 4)
                    .padding(.top, 8)
                    .padding(.bottom, 4)
            }

            headerBar
            Divider().overlay(Color.white.opacity(0.1))

            if let sub = activeSubpage {
                subpageNavPills(current: sub)
                Divider().overlay(Color.white.opacity(0.08))
                ScrollView(showsIndicators: false) {
                    subpageContent(sub)
                        .padding(14)
                }
                .frame(maxHeight: maxBodyHeight)
            } else {
                ScrollView(showsIndicators: false) {
                    rootLayer
                        .padding(14)
                }
                .frame(maxHeight: maxBodyHeight)

            }

            Divider().overlay(Color.white.opacity(0.08))
            Button {
                StrataHaptics.medium()
                confirmDisconnect = true
            } label: {
                HStack(spacing: 6) {
                    Image(systemName: "power")
                        .font(.system(size: 13, weight: .bold))
                    Text("断开远程连接")
                        .font(.system(size: 13.5, weight: .bold))
                }
                .frame(maxWidth: .infinity)
                .frame(height: 44)
                .background(LumaTheme.dangerRed.opacity(0.22), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .foregroundStyle(Color(red: 1.0, green: 0.45, blue: 0.45))
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
        }
        .frame(width: cardWidth)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .stroke(Color.white.opacity(0.16), lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.48), radius: 24, y: 8)
    }

    // MARK: - Header
    private var headerBar: some View {
        HStack(spacing: 8) {
            if activeSubpage != nil {
                Button {
                    StrataHaptics.light()
                    withAnimation(.easeInOut(duration: 0.18)) {
                        activeSubpage = nil
                    }
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 14, weight: .bold))
                        .foregroundStyle(.white)
                        .frame(width: 44, height: 36)
                        .background(Color.white.opacity(0.12), in: Capsule())
                }
            } else {
                Circle()
                    .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                    .frame(width: 8, height: 8)
            }

            VStack(alignment: .leading, spacing: 1) {
                Text(activeSubpage?.rawValue ?? host.name)
                    .font(.system(size: 14.5, weight: .bold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                Text("\(session.activeRouteLabel) · \(Int(session.stats.rttMs))ms · \(Int(session.stats.fps)) FPS")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.68))
            }

            Spacer(minLength: 4)

            Button { closePanel() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 12.5, weight: .bold))
                    .foregroundStyle(.white.opacity(0.8))
                    .frame(width: 36, height: 36)
                    .background(Color.white.opacity(0.1), in: Circle())
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    // MARK: - UU-Aligned Layer 1: Top 4 Quick Tiles + Direct Control Mode + Clean Subpage Rows
    private var rootLayer: some View {
        VStack(alignment: .leading, spacing: 14) {
            // 1. UU Top 4 Quick Action Tiles: 退出 / 旋转 / 全屏 / 声音
            HStack(spacing: 8) {
                uuQuickTile(
                    icon: "power",
                    title: "退出",
                    active: false,
                    tint: LumaTheme.dangerRed
                ) {
                    StrataHaptics.medium()
                    confirmDisconnect = true
                }

                uuQuickTile(
                    icon: orientation.isLandscape ? "iphone" : "iphone.landscape",
                    title: "旋转",
                    active: false
                ) {
                    StrataHaptics.light()
                    orientation.toggleLandscapePortrait()
                    isPresented = false
                }

                uuQuickTile(
                    icon: fillScreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                    title: fillScreen ? "原比例" : "全屏",
                    active: fillScreen
                ) {
                    StrataHaptics.selection()
                    fillScreen.toggle()
                    appState.updatePerHostPreference(hostId: host.id) { $0.fillScreen = fillScreen }
                }

                uuQuickTile(
                    icon: audioMutedLocal ? "speaker.slash.fill" : "speaker.wave.2.fill",
                    title: audioMutedLocal ? "已静音" : "声音",
                    active: !audioMutedLocal
                ) {
                    StrataHaptics.light()
                    audioMutedLocal.toggle()
                    session.setLocalAudioMuted(audioMutedLocal)
                }
            }

            // 2. Primary Input Mode (Screen Touch vs Mouse Pointer)
            sectionLabel("触控与操作方式")
            HStack(spacing: 8) {
                visualModeCard(
                    mode: .directTouch,
                    subtitle: "点手指下方的位置",
                    graphic: "hand.tap.fill"
                )
                visualModeCard(
                    mode: .trackpad,
                    subtitle: "滑动移光标，轻点左键",
                    graphic: "cursorarrow.motionlines"
                )
            }

            // 3. Direct Toggles: Tablet Multi-Touch, Virtual Mouse, View-Only
            VStack(spacing: 6) {
                toggleRow("平板触控模式（原生多点）", isOn: Binding(
                    get: { controlMode == .tabletTouch },
                    set: { enabled in
                        StrataHaptics.selection()
                        controlMode = enabled ? .tabletTouch : .directTouch
                        appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = controlMode.rawValue }
                        onNotice(enabled ? "已开启平板原生多点触控（支持最多 10 指）" : "已切回屏幕触控")
                    }
                ))

                toggleRow("虚拟鼠标", isOn: Binding(
                    get: { appState.preferences.showVirtualMouseButtons },
                    set: setVirtualMouseEnabled
                ))

                toggleRow("仅观看（防误触锁定）", isOn: $viewOnly)
            }

            // 4. Clean UU Grouped Menu Rows
            sectionLabel("更多设置与工具")
            VStack(spacing: 1) {
                uuMenuRow(icon: "sparkles.tv", title: "画质与帧率", detail: "\(Int(selectedBitrateMbps))M · \(selectedFps)Hz") {
                    activeSubpage = .display
                }
                uuMenuRow(icon: "rectangle.landscape.rotate", title: "屏幕与缩放", detail: zoomScale > 1.05 ? String(format: "%.1fx", zoomScale) : (fillScreen ? "铺满" : "原比例")) {
                    activeSubpage = .screen
                }
                uuMenuRow(icon: "keyboard", title: "键盘与输入法", detail: activeKeyboardMode == .hidden ? "已收起" : "已打开") {
                    activeSubpage = .keyboard
                }
                uuMenuRow(icon: "gamecontroller", title: "按键映射与手柄", detail: showVirtualGamepad ? "已开启" : "未开启") {
                    activeSubpage = .keymap
                }
                uuMenuRow(icon: "shield.lefthalf.filled", title: "声音与防窥安全", detail: privacyMode == "off" ? "正常" : "防窥中") {
                    activeSubpage = .audioSecurity
                }
                uuMenuRow(icon: "folder.fill", title: "文件传输", detail: "收发文件") {
                    isPresented = false
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { onOpenFileTransfer() }
                }
                uuMenuRow(icon: "wrench.and.screwdriver", title: "更多工具", detail: "小窗 / 截屏 / 终端 / 电源") {
                    activeSubpage = .tools
                }
            }
            .clipShape(RoundedRectangle(cornerRadius: 13, style: .continuous))
        }
    }

    private func uuQuickTile(icon: String, title: String, active: Bool, tint: Color = LumaTheme.brandBlue, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(tint == LumaTheme.dangerRed ? Color(red: 1.0, green: 0.45, blue: 0.45) : (active ? LumaTheme.brandCyan : .white))
                Text(title)
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.92))
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 10)
            .background(
                tint == LumaTheme.dangerRed
                    ? LumaTheme.dangerRed.opacity(0.18)
                    : (active ? LumaTheme.brandBlue.opacity(0.32) : Color.white.opacity(0.08)),
                in: RoundedRectangle(cornerRadius: 13, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 13, style: .continuous)
                    .stroke(active ? LumaTheme.brandCyan.opacity(0.45) : Color.white.opacity(0.08), lineWidth: 0.8)
            )
        }
        .buttonStyle(.plain)
    }

    private func uuMenuRow(icon: String, title: String, detail: String, action: @escaping () -> Void) -> some View {
        Button {
            StrataHaptics.light()
            withAnimation(.easeInOut(duration: 0.16)) { action() }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 13.5, weight: .semibold))
                    .foregroundStyle(LumaTheme.brandCyan)
                    .frame(width: 22)
                Text(title)
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(.white)
                Spacer()
                Text(detail)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.white.opacity(0.58))
                    .lineLimit(1)
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.38))
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 11)
            .background(Color.white.opacity(0.07))
        }
        .buttonStyle(.plain)
    }

    private func categoryTile(_ cat: ControlSubpage, detail: String) -> some View {
        Button {
            StrataHaptics.light()
            withAnimation(.easeInOut(duration: 0.18)) {
                activeSubpage = cat
            }
        } label: {
            HStack(spacing: 10) {
                Image(systemName: cat.icon)
                    .font(.system(size: 16, weight: .semibold))
                    .foregroundStyle(LumaTheme.brandCyan)
                    .frame(width: 34, height: 34)
                    .background(LumaTheme.brandBlue.opacity(0.22), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                VStack(alignment: .leading, spacing: 2) {
                    Text(cat.rawValue)
                        .font(.system(size: 12.5, weight: .bold))
                        .foregroundStyle(.white)
                        .lineLimit(1)
                    Text(detail)
                        .font(.system(size: 10))
                        .foregroundStyle(.white.opacity(0.58))
                        .lineLimit(1)
                }
                Spacer(minLength: 2)
            }
            .padding(.horizontal, 10)
            .frame(minHeight: 54)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .stroke(Color.white.opacity(0.08), lineWidth: 1)
            )
        }
        .buttonStyle(.plain)
    }

    private func miniPill(icon: String, title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: icon).font(.system(size: 11, weight: .semibold))
                Text(title).font(.system(size: 11, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .frame(maxWidth: .infinity)
            .frame(minHeight: 40)
            .padding(.horizontal, 6)
            .background(active ? LumaTheme.brandBlue.opacity(0.38) : Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 11, style: .continuous)
                    .stroke(active ? LumaTheme.brandBlue.opacity(0.7) : Color.clear, lineWidth: 1)
            )
            .foregroundStyle(.white.opacity(0.92))
        }
        .buttonStyle(.plain)
    }

    // MARK: - Layer 2: Horizontal Category Bar
    private func subpageNavPills(current: ControlSubpage) -> some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                ForEach(ControlSubpage.allCases) { page in
                    Button {
                        StrataHaptics.selection()
                        activeSubpage = page
                    } label: {
                        HStack(spacing: 4) {
                            Image(systemName: page.icon).font(.system(size: 11))
                            Text(page.rawValue).font(.system(size: 11.5, weight: .semibold))
                        }
                        .padding(.horizontal, 11)
                        .frame(height: 34)
                        .background(current == page ? LumaTheme.brandBlue : Color.white.opacity(0.08), in: Capsule())
                        .foregroundStyle(.white)
                    }
                    .buttonStyle(.plain)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
        }
    }

    @ViewBuilder
    private func subpageContent(_ sub: ControlSubpage) -> some View {
        switch sub {
        case .operation: operationPane
        case .keyboard: keyboardPane
        case .display: displayPane
        case .screen: screenPane
        case .keymap: keymapPane
        case .audioSecurity: audioSecurityPane
        case .tools: toolsPane
        }
    }

    // MARK: - Category 1: 操控与指针（含图文双模式对比卡）
    private var operationPane: some View {
        VStack(alignment: .leading, spacing: 14) {
            sectionLabel("操作方式")

            HStack(spacing: 8) {
                visualModeCard(
                    mode: .trackpad,
                    subtitle: "移动光标，再点光标所在处",
                    graphic: "cursorarrow.motionlines"
                )
                visualModeCard(
                    mode: .directTouch,
                    subtitle: "点手指下方的位置",
                    graphic: "hand.tap.fill"
                )
            }

            // Module D2: Windows Native Multi-Touch (Tablet Touch Mode)
            VStack(alignment: .leading, spacing: 5) {
                toggleRow("平板触控模式（原生多点）", isOn: Binding(
                    get: { controlMode == .tabletTouch },
                    set: { enabled in
                        StrataHaptics.selection()
                        controlMode = enabled ? .tabletTouch : .directTouch
                        appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = controlMode.rawValue }
                        onNotice(enabled ? "已开启平板原生多点触控（支持最多 10 指）" : "已切回屏幕触控")
                    }
                ))
                Text("原生多指透传（绘图/触屏游戏）；管理员窗口需电脑端以管理员运行")
                    .font(.system(size: 10.5))
                    .foregroundStyle(.white.opacity(0.55))
                    .padding(.horizontal, 4)
            }

            toggleRow("虚拟鼠标", isOn: Binding(
                get: { appState.preferences.showVirtualMouseButtons },
                set: setVirtualMouseEnabled
            ))
            if appState.preferences.showVirtualMouseButtons, let reason = virtualMouseUnavailableReason {
                Text(reason)
                    .font(.caption)
                    .foregroundStyle(.white.opacity(0.65))
            }
            if isIphonePortrait && controlMode == .trackpad {
                toggleRow("竖屏触控板", isOn: Binding(
                    get: { showPortraitTrackpadDrawer },
                    set: { enabled in
                        if enabled { activeKeyboardMode = .hidden }
                        showPortraitTrackpadDrawer = enabled
                        isPresented = false
                    }
                ))
                .disabled(viewOnly)
            }

            Button {
                StrataHaptics.selection()
                controlMode = .gameMouse
                appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = controlMode.rawValue }
                onNotice("已切换为「游戏视角」相对鼠标控制")
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: "scope")
                        .font(.system(size: 14, weight: .semibold))
                    VStack(alignment: .leading, spacing: 1) {
                        Text("游戏视角锁定（FPS 射击适用）")
                            .font(.system(size: 12, weight: .bold))
                        Text("隐藏本地鼠标并 360° 自由转身")
                            .font(.system(size: 10))
                            .foregroundStyle(.white.opacity(0.65))
                    }
                    Spacer()
                    if controlMode == .gameMouse {
                        Image(systemName: "checkmark.circle.fill").foregroundStyle(LumaTheme.brandCyan)
                    }
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 10)
                .background(
                    controlMode == .gameMouse ? LumaTheme.brandBlue.opacity(0.38) : Color.white.opacity(0.08),
                    in: RoundedRectangle(cornerRadius: 12, style: .continuous)
                )
                .foregroundStyle(.white)
            }
            .buttonStyle(.plain)

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("指针滑动灵敏度").font(.caption).foregroundStyle(.white.opacity(0.8))
                    Spacer()
                    Text(String(format: "%.2fx", appState.preferences.pointerSensitivity))
                        .font(.caption.monospacedDigit()).foregroundStyle(LumaTheme.brandCyan)
                }
                Slider(value: $appState.preferences.pointerSensitivity, in: 0.6...3.5, step: 0.05) { editing in
                    if !editing { appState.savePreferences() }
                }
                .tint(LumaTheme.brandBlue)
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("手机端光标大小").font(.caption).foregroundStyle(.white.opacity(0.8))
                    Spacer()
                    Text(String(format: "%.2fx", appState.preferences.cursorScale))
                        .font(.caption.monospacedDigit()).foregroundStyle(LumaTheme.brandCyan)
                }
                Slider(value: $appState.preferences.cursorScale, in: 1.0...2.2, step: 0.05) { editing in
                    if !editing { appState.savePreferences() }
                }
                .tint(LumaTheme.brandCyan)
            }

            toggleRow("仅观看防误触（锁定远程操作）", isOn: $viewOnly)
            toggleRow("双指自然滚动方向", isOn: $appState.preferences.naturalScrolling)
                .onChange(of: appState.preferences.naturalScrolling) { _ in appState.savePreferences() }
            toggleRow("FPS 陀螺仪微调瞄准", isOn: $appState.preferences.gyroAimEnabled)
                .onChange(of: appState.preferences.gyroAimEnabled) { _ in appState.savePreferences() }
            toggleRow("外接键盘 fn 键映射为 Esc", isOn: $appState.preferences.fnMapsToEsc)
                .onChange(of: appState.preferences.fnMapsToEsc) { _ in appState.savePreferences() }
            toggleRow("Command 键映射为 Win 键", isOn: $appState.preferences.cmdMapsToWin)
                .onChange(of: appState.preferences.cmdMapsToWin) { _ in appState.savePreferences() }
        }
    }

    private var keyboardPane: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 8) {
                Button {
                    activeKeyboardMode = .nativeIme
                    isPresented = false
                } label: {
                    Label("系统输入法", systemImage: "character.textbox")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .foregroundStyle(.white)
                }
                Button {
                    activeKeyboardMode = .pcFull
                    isPresented = false
                } label: {
                    Label("Windows 键盘", systemImage: "keyboard")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                        .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
            .disabled(viewOnly || session.state != .streaming)
            if activeKeyboardMode != .hidden {
                Button("收起键盘") {
                    activeKeyboardMode = .hidden
                    isPresented = false
                }
            }
            if viewOnly {
                Text("仅观看期间，远程键盘已停用。")
                    .font(.caption)
                    .foregroundStyle(.white.opacity(0.65))
            }
        }
    }

    private func setVirtualMouseEnabled(_ enabled: Bool) {
        appState.preferences.showVirtualMouseButtons = enabled
        appState.savePreferences()
        if !enabled {
            onNotice("已关闭虚拟鼠标")
        } else if let reason = virtualMouseUnavailableReason {
            onNotice(reason)
        } else {
            isPresented = false
            onNotice("已开启虚拟鼠标")
        }
    }

    private func visualModeCard(mode: TouchControlMode, subtitle: String, graphic: String) -> some View {
        let active = controlMode == mode
        return Button {
            StrataHaptics.selection()
            controlMode = mode
            appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = mode.rawValue }
            onNotice("已切换为「\(mode.displayName)」")
        } label: {
            VStack(alignment: .leading, spacing: 6) {
                HStack {
                    Image(systemName: graphic)
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundStyle(active ? LumaTheme.brandCyan : .white.opacity(0.75))
                    Spacer()
                    if active {
                        Image(systemName: "checkmark.circle.fill")
                            .font(.system(size: 13))
                            .foregroundStyle(LumaTheme.brandCyan)
                    }
                }
                Text(mode.rawValue)
                    .font(.system(size: 12.5, weight: .bold))
                    .foregroundStyle(.white)
                Text(subtitle)
                    .font(.system(size: 9.5))
                    .foregroundStyle(.white.opacity(0.65))
                    .lineLimit(2)
                    .fixedSize(horizontal: false, vertical: true)
            }
            .padding(11)
            .frame(maxWidth: .infinity, minHeight: 92, alignment: .topLeading)
            .background(
                active ? LumaTheme.brandBlue.opacity(0.32) : Color.white.opacity(0.08),
                in: RoundedRectangle(cornerRadius: 13, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 13, style: .continuous)
                    .stroke(active ? LumaTheme.brandCyan.opacity(0.75) : Color.white.opacity(0.08), lineWidth: 1.2)
            )
        }
        .buttonStyle(.plain)
    }

    // MARK: - Category 2: 画质与流畅度
    private var displayPane: some View {
        VStack(alignment: .leading, spacing: 13) {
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
                    .font(.system(size: 11.5, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .frame(height: 38)
                    .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("传输码率上限").font(.caption).foregroundStyle(.white.opacity(0.8))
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
                    .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
                    .frame(maxWidth: .infinity)
                    .frame(height: 38)
                    .background(selectedFps == fps ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            sectionLabel("画面节奏与色彩增强")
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

            toggleRow("原画全彩输出（色彩更饱满）", isOn: $appState.preferences.fullRangeSdr)
                .onChange(of: appState.preferences.fullRangeSdr) { enabled in
                    appState.savePreferences()
                    session.updateFullRangeSdr(enabled)
                    onNotice(enabled ? "已开启原画全彩输出" : "已切回标准色彩范围")
                }

            if session.hostCapabilities?.supportsHdr10 == true {
                toggleRow("HDR 高动态光影（游戏亮部更通透）", isOn: $appState.preferences.hdrEnabled)
                    .onChange(of: appState.preferences.hdrEnabled) { enabled in
                        if enabled { appState.preferences.trueColor444 = false }
                        appState.savePreferences()
                        session.updateColorMode(hdr10: enabled, yuv444: appState.preferences.trueColor444)
                        onNotice(enabled ? "已开启 HDR 高动态光影" : "已切回标准动态范围")
                    }
            }

            if session.hostCapabilities?.supportsYuv444 == true {
                toggleRow("文字超清锐利模式（写代码/办公推荐）", isOn: $appState.preferences.trueColor444)
                    .onChange(of: appState.preferences.trueColor444) { enabled in
                        if enabled { appState.preferences.hdrEnabled = false }
                        appState.savePreferences()
                        session.updateColorMode(hdr10: appState.preferences.hdrEnabled, yuv444: enabled)
                        onNotice(enabled ? "已开启文字超清锐利模式" : "已切回常规流畅编码")
                    }
            }
        }
    }

    // MARK: - Category 3: 屏幕与多显示
    private var screenPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            sectionLabel("画面比例与裁剪")
            HStack(spacing: 8) {
                pillButton(title: "完整显示不裁剪", active: !fillScreen) {
                    fillScreen = false
                    appState.updatePerHostPreference(hostId: host.id) { $0.fillScreen = false }
                }
                pillButton(title: "铺满全屏去黑边", active: fillScreen) {
                    fillScreen = true
                    appState.updatePerHostPreference(hostId: host.id) { $0.fillScreen = true }
                }
            }

            sectionLabel("屏幕旋转与方向锁")
            HStack(spacing: 8) {
                pillButton(
                    title: orientation.isLandscape ? "切竖屏" : "切横屏",
                    active: false
                ) {
                    StrataHaptics.light()
                    orientation.toggleLandscapePortrait()
                    isPresented = false
                }
                pillButton(title: "旋转 180°", active: false) {
                    StrataHaptics.light()
                    orientation.flipLandscape180()
                    onNotice("已翻转横屏方向 180°")
                    isPresented = false
                }
                pillButton(
                    title: orientation.isLocked ? "已锁方向" : "锁定方向",
                    active: orientation.isLocked
                ) {
                    StrataHaptics.selection()
                    orientation.toggleOrientationLock()
                    onNotice(orientation.isLocked ? "已锁定当前屏幕方向" : "已恢复跟随重力旋转")
                }
            }

            if session.displays.count > 1 {
                sectionLabel("切换电脑显示器")
                VStack(spacing: 7) {
                    ForEach(session.displays) { d in
                        pillButton(title: "显示器 \(d.index + 1)（\(d.width)×\(d.height)）", active: session.activeDisplayIndex == d.index) {
                            session.switchDisplay(index: d.index)
                        }
                    }
                }
            } else {
                Text("当前电脑仅接入 1 块显示器")
                    .font(.caption)
                    .foregroundStyle(.white.opacity(0.6))
            }
        }
    }

    // MARK: - Category 4: 游戏键位
    private var keymapPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            toggleRow("显示屏幕虚拟游戏按键", isOn: $showVirtualGamepad)

            sectionLabel("游戏键位方案")
            VStack(spacing: 7) {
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
                        .frame(minHeight: 44)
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
                Label("自定义按键位置、大小与连发", systemImage: "hand.draw.fill")
                    .font(.subheadline.bold())
                    .frame(maxWidth: .infinity)
                    .frame(height: 44)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                    .foregroundStyle(.white)
            }
        }
    }

    // MARK: - Category 5: 声音与安全防窥
    private var audioSecurityPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            sectionLabel("声音开关")
            toggleRow("手机/平板端静音", isOn: $audioMutedLocal)
                .onChange(of: audioMutedLocal) { muted in
                    session.setLocalAudioMuted(muted)
                }
            toggleRow("远控时电脑自动静音不外放", isOn: $hostMuteEnabled)
                .onChange(of: hostMuteEnabled) { mute in
                    session.setHostMute(mute)
                }
            toggleRow("开启麦克风语音发言（实时回传电脑）", isOn: Binding(
                get: { session.micUplinkEnabled },
                set: { enabled in
                    session.setMicUplinkEnabled(enabled)
                    onNotice(enabled ? "已开启麦克风语音回传" : "已关闭麦克风语音回传")
                }
            ))

            sectionLabel("电脑屏幕防窥保护（零黑屏安全）")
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
                        .frame(height: 44)
                        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                }

                Button { confirmPowerAction = "restart" } label: {
                    Label("重启", systemImage: "arrow.clockwise")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                        .background(LumaTheme.warnAmber.opacity(0.25), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(LumaTheme.warnAmber)
                }

                Button { confirmPowerAction = "shutdown" } label: {
                    Label("关机", systemImage: "power")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .frame(height: 44)
                        .background(LumaTheme.dangerRed.opacity(0.25), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(LumaTheme.dangerRed)
                }
            }
        }
    }

    // MARK: - Category 6: 工具与界面偏好
    private var toolsPane: some View {
        VStack(alignment: .leading, spacing: 11) {
            sectionLabel("实用工具")
            toolActionRow(icon: "folder.fill", tint: LumaTheme.brandBlue, title: "跨端文件传输", subtitle: "双向浏览、下载与上传文件") {
                isPresented = false
                onOpenFileTransfer()
            }
            toolActionRow(icon: "terminal.fill", tint: LumaTheme.brandCyan, title: "远程命令行终端", subtitle: "轻流量直连电脑终端") {
                isPresented = false
                onOpenTerminal()
            }
            toolActionRow(icon: "camera.viewfinder", tint: .green, title: "高清截图存相册", subtitle: "抓取纯净电脑画面，不含悬浮球") {
                isPresented = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { onCaptureScreenshot() }
            }
            toolActionRow(icon: "doc.on.clipboard", tint: .orange, title: "立即同步剪贴板", subtitle: "将本机复制的文字与图片传到电脑") {
                guard !viewOnly, session.state == .streaming else { return }
                session.sendClipboardFromiPad()
                onNotice("已将本机剪贴板同步到电脑")
            }
            .disabled(viewOnly || session.state != .streaming)
            toolActionRow(icon: "macwindow.on.rectangle", tint: LumaTheme.brandCyan, title: "显示桌面（Win + D）", subtitle: "快速最小化或恢复所有窗口，不退出远控") {
                guard !viewOnly, session.state == .streaming else { return }
                session.sendShowDesktop()
                isPresented = false
            }
            .disabled(viewOnly || session.state != .streaming)
            toolActionRow(icon: "rectangle.3.group", tint: LumaTheme.brandBlue, title: "展示所有窗口（Win + Tab）", subtitle: "打开 Windows 任务视图切换应用") {
                guard !viewOnly, session.state == .streaming else { return }
                session.sendTaskView()
                isPresented = false
            }
            .disabled(viewOnly || session.state != .streaming)
            toolActionRow(icon: "exclamationmark.shield", tint: LumaTheme.dangerRed, title: "发送 Ctrl + Alt + Del", subtitle: "打开安全选项与任务管理器") {
                guard !viewOnly, session.state == .streaming else { return }
                session.sendCtrlAltDel()
                isPresented = false
            }
            .disabled(viewOnly || session.state != .streaming)

            Divider().overlay(Color.white.opacity(0.1)).padding(.vertical, 2)

            sectionLabel("悬浮球与状态栏")
            toggleRow("顶部实时网速延迟浮窗", isOn: $showStatsOverlay)
                .onChange(of: showStatsOverlay) { val in
                    appState.preferences.showStatsOverlay = val
                    appState.savePreferences()
                }
            toggleRow("悬浮球 3 秒静置自动隐身", isOn: $appState.preferences.autoDimFloatingBall)
                .onChange(of: appState.preferences.autoDimFloatingBall) { _ in appState.savePreferences() }
            toggleRow("全屏时收缩为极细侧边条", isOn: $hideBallInFullscreen)
                .onChange(of: hideBallInFullscreen) { val in
                    appState.preferences.hideBallInFullscreen = val
                    appState.savePreferences()
                }
        }
    }

    // MARK: - Helpers
    private func sectionLabel(_ text: String) -> some View {
        Text(text)
            .font(.system(size: 11.5, weight: .bold))
            .foregroundStyle(.white.opacity(0.62))
    }

    private func pillButton(title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .frame(maxWidth: .infinity)
                .frame(minHeight: 40)
                .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .foregroundStyle(.white)
        }
    }

    private func toggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(title, isOn: isOn)
            .font(.system(size: 13, weight: .medium))
            .foregroundStyle(.white)
            .tint(LumaTheme.brandBlue)
            .frame(minHeight: 38)
    }

    private func toolActionRow(icon: String, tint: Color, title: String, subtitle: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 11) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: 36, height: 36)
                    .background(tint.opacity(0.85), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                    Text(subtitle).font(.system(size: 10.5)).foregroundStyle(.white.opacity(0.62))
                }
                Spacer()
                Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.white.opacity(0.45))
            }
            .padding(9)
            .frame(minHeight: 52)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}
