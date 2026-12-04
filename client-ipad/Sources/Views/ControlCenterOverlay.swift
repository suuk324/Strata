import SwiftUI

enum ControlSubpage: String, CaseIterable, Identifiable {
    case display = "画质"
    case operation = "操控"
    case keymap = "映射"
    case audioSecurity = "声安"
    case tools = "工具"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .display: return "sparkles.tv"
        case .operation: return "hand.point.up.left"
        case .keymap: return "gamecontroller"
        case .audioSecurity: return "speaker.wave.2"
        case .tools: return "wrench.and.screwdriver"
        }
    }
}

/// v2.3.0 UU-Remote 4.0 Parity Compact Two-Layer Glassmorphism Floating Menu:
/// - Layer 1 (Root): Compact 324pt floating quick card with 4x2 high-frequency grid
///   (Keyboard, Touch/Pointer, Rotate, Quality, PiP, Multi-Display/Screenshot, Files/Terminal, More)
///   + quick Flip-180° / Lock-Orientation / Reset-Zoom mini strip — 90% actions in 1 tap!
/// - Layer 2 (Subpages): Smooth drill-down with horizontal pill switching, leaving the live PC desktop visible beside it.
struct ControlCenterOverlay: View {
    let host: SavedHost
    @ObservedObject var session: LumaStreamSession
    @ObservedObject var appState: AppState
    @ObservedObject var profileStore: VirtualProfileStore
    @ObservedObject var orientation: OrientationManager

    @Binding var isPresented: Bool
    @Binding var controlMode: TouchControlMode
    @Binding var viewOnly: Bool
    @Binding var fillScreen: Bool
    @Binding var zoomScale: CGFloat
    @Binding var showStatsOverlay: Bool
    @Binding var hideBallInFullscreen: Bool
    @Binding var activeKeyboardMode: ActiveKeyboardMode
    @Binding var showVirtualGamepad: Bool
    @Binding var editVirtualGamepad: Bool
    @Binding var selectedBitrateMbps: Double
    @Binding var selectedFps: UInt32
    @Binding var privacyMode: String
    @Binding var audioMutedLocal: Bool
    @Binding var hostMuteEnabled: Bool
    var anchorOnRight: Bool = false

    let onDisconnect: () -> Void
    let onOpenFileTransfer: () -> Void
    let onOpenTerminal: () -> Void
    let onTogglePiP: () -> Void
    let onCaptureScreenshot: () -> Void
    let onResetZoom: () -> Void
    let onNotice: (String) -> Void

    @State private var activeSubpage: ControlSubpage? = nil
    @State private var confirmPowerAction: String?

    var body: some View {
        GeometryReader { geo in
            let isPortrait = geo.size.height > geo.size.width
            let alignment: Alignment = isPortrait ? .bottom : (anchorOnRight ? .trailing : .leading)

            ZStack(alignment: alignment) {
                Color.black.opacity(0.32)
                    .ignoresSafeArea()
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
            ? min(geo.size.width - 20, 380)
            : min(338, max(306, geo.size.width * 0.42))
        let maxBodyHeight: CGFloat = isPortrait
            ? min(geo.size.height * 0.56, 440)
            : max(220, geo.size.height - geo.safeAreaInsets.top - geo.safeAreaInsets.bottom - 96)

        return VStack(spacing: 0) {
            if isPortrait {
                Capsule()
                    .fill(Color.white.opacity(0.3))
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
                    quickGridLayer
                        .padding(14)
                }
                .frame(maxHeight: maxBodyHeight)
            }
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

    // MARK: - Compact Header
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
                        .font(.system(size: 13, weight: .bold))
                        .foregroundStyle(.white)
                        .frame(width: 28, height: 28)
                        .background(Color.white.opacity(0.12), in: Circle())
                }
            } else {
                Circle()
                    .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                    .frame(width: 8, height: 8)
            }

            VStack(alignment: .leading, spacing: 1) {
                Text(activeSubpage?.rawValue ?? host.name)
                    .font(.system(size: 14, weight: .bold))
                    .foregroundStyle(.white)
                    .lineLimit(1)
                Text("\(session.activeRouteLabel) · \(Int(session.stats.rttMs))ms · \(Int(session.stats.fps)) FPS")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.66))
            }

            Spacer(minLength: 4)

            // Disconnect Pill (cleanly separated from Close button)
            Button {
                StrataHaptics.medium()
                onDisconnect()
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "power")
                        .font(.system(size: 10.5, weight: .bold))
                    Text("断开")
                        .font(.system(size: 11.5, weight: .bold))
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(LumaTheme.dangerRed.opacity(0.88), in: Capsule())
                .foregroundStyle(.white)
            }

            Button { closePanel() } label: {
                Image(systemName: "xmark")
                    .font(.system(size: 11.5, weight: .bold))
                    .foregroundStyle(.white.opacity(0.75))
                    .frame(width: 28, height: 28)
                    .background(Color.white.opacity(0.1), in: Circle())
            }
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
    }

    // MARK: - Layer 1: UU-Parity 4x2 Quick Grid + Orientation/Zoom Mini Strip
    private var quickGridLayer: some View {
        let cols = Array(repeating: GridItem(.flexible(), spacing: 8), count: 4)
        return VStack(spacing: 12) {
            LazyVGrid(columns: cols, spacing: 10) {
                // 1. 键盘 (Dual-mode)
                quickTile(
                    icon: "keyboard",
                    title: "键盘",
                    badge: activeKeyboardMode == .hidden ? nil : (activeKeyboardMode == .nativeIme ? "直输" : "PC"),
                    highlighted: activeKeyboardMode != .hidden
                ) {
                    StrataHaptics.light()
                    activeKeyboardMode = (activeKeyboardMode == .hidden) ? .nativeIme : .hidden
                    isPresented = false
                }

                // 2. 触控 / 指针 1-tap cycle
                quickTile(
                    icon: controlMode.icon,
                    title: controlMode.shortLabel,
                    badge: nil,
                    highlighted: true
                ) {
                    StrataHaptics.selection()
                    let all = TouchControlMode.allCases
                    let nextIdx = ((all.firstIndex(of: controlMode) ?? 0) + 1) % all.count
                    controlMode = all[nextIdx]
                    appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = controlMode.rawValue }
                    onNotice("已切换为「\(controlMode.rawValue)」")
                }

                // 3. 横竖屏切换
                quickTile(
                    icon: orientation.isLandscape ? "iphone" : "iphone.landscape",
                    title: orientation.isLandscape ? "切竖屏" : "切横屏",
                    badge: orientation.isLocked ? "锁" : nil,
                    highlighted: false
                ) {
                    StrataHaptics.light()
                    orientation.toggleLandscapePortrait()
                    isPresented = false
                }

                // 4. 画质与帧率
                quickTile(
                    icon: "sparkles.tv",
                    title: "画质",
                    badge: "\(selectedFps)",
                    highlighted: false
                ) {
                    StrataHaptics.light()
                    withAnimation(.easeInOut(duration: 0.18)) { activeSubpage = .display }
                }

                // 5. 画中画小窗
                quickTile(
                    icon: "pip.enter",
                    title: "小窗",
                    badge: nil,
                    highlighted: false
                ) {
                    StrataHaptics.light()
                    isPresented = false
                    DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
                        onTogglePiP()
                    }
                }

                // 6. 多屏切换 (or 无损截屏 on single display)
                if session.displays.count > 1 {
                    quickTile(
                        icon: "display.2",
                        title: "切屏",
                        badge: "屏\(session.activeDisplayIndex + 1)",
                        highlighted: false
                    ) {
                        StrataHaptics.selection()
                        let next = (Int(session.activeDisplayIndex) + 1) % session.displays.count
                        session.switchDisplay(index: session.displays[next].index)
                        onNotice("已切换到显示器 \(next + 1)")
                    }
                } else {
                    quickTile(
                        icon: "camera.viewfinder",
                        title: "截屏",
                        badge: nil,
                        highlighted: false
                    ) {
                        StrataHaptics.light()
                        isPresented = false
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) {
                            onCaptureScreenshot()
                        }
                    }
                }

                // 7. 文件与终端
                quickTile(
                    icon: "folder.fill",
                    title: "文件终端",
                    badge: nil,
                    highlighted: false
                ) {
                    StrataHaptics.light()
                    withAnimation(.easeInOut(duration: 0.18)) { activeSubpage = .tools }
                }

                // 8. 更多设置
                quickTile(
                    icon: "slider.horizontal.3",
                    title: "更多设置",
                    badge: nil,
                    highlighted: false
                ) {
                    StrataHaptics.light()
                    withAnimation(.easeInOut(duration: 0.18)) { activeSubpage = .operation }
                }
            }

            // Secondary Quick Strip: Flip 180°, Orientation Lock, Mute, Virtual Mouse, Reset Zoom
            HStack(spacing: 6) {
                miniPill(icon: "arrow.triangle.2.circlepath", title: "翻转180°", active: false) {
                    StrataHaptics.light()
                    orientation.flipLandscape180()
                    onNotice("已翻转横屏方向 180°")
                    isPresented = false
                }
                miniPill(
                    icon: orientation.isLocked ? "lock.rotation" : "lock.open.rotation",
                    title: orientation.isLocked ? "已锁方向" : "锁方向",
                    active: orientation.isLocked
                ) {
                    StrataHaptics.selection()
                    orientation.toggleOrientationLock()
                    onNotice(orientation.isLocked ? "已锁定当前屏幕方向" : "已恢复跟随重力旋转")
                }
                miniPill(
                    icon: audioMutedLocal ? "speaker.slash.fill" : "speaker.wave.2.fill",
                    title: audioMutedLocal ? "已静音" : "声音",
                    active: audioMutedLocal
                ) {
                    StrataHaptics.light()
                    audioMutedLocal.toggle()
                    if audioMutedLocal { session.audioPlayer.stop() } else { session.audioPlayer.start() }
                }
                if zoomScale > 1.05 {
                    miniPill(icon: "arrow.down.right.and.arrow.up.left", title: "还原缩放", active: true) {
                        StrataHaptics.light()
                        onResetZoom()
                        isPresented = false
                    }
                } else {
                    miniPill(
                        icon: "computermouse.fill",
                        title: "虚拟鼠标",
                        active: appState.preferences.showVirtualMouseButtons
                    ) {
                        StrataHaptics.selection()
                        appState.preferences.showVirtualMouseButtons.toggle()
                        appState.savePreferences()
                        onNotice(appState.preferences.showVirtualMouseButtons ? "已开启虚拟左/右/拖辅助键" : "已关闭虚拟鼠标辅助键")
                    }
                }
            }
        }
    }

    private func quickTile(icon: String, title: String, badge: String?, highlighted: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            ZStack(alignment: .topTrailing) {
                VStack(spacing: 6) {
                    Image(systemName: icon)
                        .font(.system(size: 18, weight: .semibold))
                        .foregroundStyle(highlighted ? LumaTheme.brandCyan : .white)
                        .frame(height: 22)
                    Text(title)
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(.white.opacity(0.92))
                        .lineLimit(1)
                        .minimumScaleFactor(0.85)
                }
                .frame(maxWidth: .infinity)
                .padding(.vertical, 11)
                .background(
                    highlighted ? LumaTheme.brandBlue.opacity(0.28) : Color.white.opacity(0.09),
                    in: RoundedRectangle(cornerRadius: 13, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 13, style: .continuous)
                        .stroke(highlighted ? LumaTheme.brandBlue.opacity(0.65) : Color.white.opacity(0.08), lineWidth: 1)
                )

                if let badge = badge {
                    Text(badge)
                        .font(.system(size: 8.5, weight: .bold, design: .monospaced))
                        .foregroundStyle(.white)
                        .padding(.horizontal, 5)
                        .padding(.vertical, 2)
                        .background(LumaTheme.brandBlue, in: Capsule())
                        .offset(x: -4, y: 4)
                }
            }
        }
        .buttonStyle(.plain)
    }

    private func miniPill(icon: String, title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 4) {
                Image(systemName: icon).font(.system(size: 10.5, weight: .semibold))
                Text(title).font(.system(size: 10.5, weight: .semibold)).lineLimit(1).minimumScaleFactor(0.8)
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 7.5)
            .padding(.horizontal, 4)
            .background(active ? LumaTheme.brandBlue.opacity(0.38) : Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .stroke(active ? LumaTheme.brandBlue.opacity(0.7) : Color.clear, lineWidth: 1)
            )
            .foregroundStyle(.white.opacity(0.92))
        }
        .buttonStyle(.plain)
    }

    // MARK: - Layer 2: Subpage Navigation Pills & Content
    private func subpageNavPills(current: ControlSubpage) -> some View {
        HStack(spacing: 5) {
            ForEach(ControlSubpage.allCases) { page in
                Button {
                    StrataHaptics.selection()
                    activeSubpage = page
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: page.icon).font(.system(size: 11))
                        Text(page.rawValue).font(.system(size: 11.5, weight: .semibold))
                    }
                    .frame(maxWidth: .infinity)
                    .padding(.vertical, 6.5)
                    .background(current == page ? LumaTheme.brandBlue : Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
                .buttonStyle(.plain)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 8)
    }

    @ViewBuilder
    private func subpageContent(_ sub: ControlSubpage) -> some View {
        switch sub {
        case .display: displayPane
        case .operation: operationPane
        case .keymap: keymapPane
        case .audioSecurity: audioSecurityPane
        case .tools: toolsPane
        }
    }

    // MARK: - Subpage 1: 画质与显示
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
                    .padding(.vertical, 7.5)
                    .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("自定义码率").font(.caption).foregroundStyle(.white.opacity(0.78))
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
                    .padding(.vertical, 7.5)
                    .background(selectedFps == fps ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                    .foregroundStyle(.white)
                }
            }

            sectionLabel("画面节奏与比例")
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
                sectionLabel("多显示器切换")
                HStack(spacing: 8) {
                    ForEach(session.displays) { d in
                        pillButton(title: "显示器 \(d.index + 1)", active: session.activeDisplayIndex == d.index) {
                            session.switchDisplay(index: d.index)
                        }
                    }
                }
            }

            toggleRow("原画全色域（BT.709）", isOn: $appState.preferences.fullRangeSdr)
                .onChange(of: appState.preferences.fullRangeSdr) { enabled in
                    appState.savePreferences()
                    session.updateFullRangeSdr(enabled)
                    onNotice(enabled ? "已开启 BT.709 原画全色域" : "已切回标准色域")
                }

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

    // MARK: - Subpage 2: 操控与光标
    private var operationPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            sectionLabel("触控模式")
            HStack(spacing: 8) {
                ForEach(TouchControlMode.allCases) { mode in
                    Button {
                        StrataHaptics.selection()
                        controlMode = mode
                        appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = mode.rawValue }
                    } label: {
                        VStack(spacing: 4) {
                            Image(systemName: mode.icon).font(.system(size: 14))
                            Text(mode.rawValue).font(.system(size: 11, weight: .semibold))
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 9)
                        .background(controlMode == mode ? LumaTheme.brandBlue : Color.white.opacity(0.09), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
            }

            VStack(alignment: .leading, spacing: 4) {
                HStack {
                    Text("指针灵敏度").font(.caption).foregroundStyle(.white.opacity(0.78))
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
                    Text("移动端光标放大倍率").font(.caption).foregroundStyle(.white.opacity(0.78))
                    Spacer()
                    Text(String(format: "%.2fx", appState.preferences.cursorScale))
                        .font(.caption.monospacedDigit()).foregroundStyle(LumaTheme.brandCyan)
                }
                Slider(value: $appState.preferences.cursorScale, in: 1.0...2.2, step: 0.05) { editing in
                    if !editing { appState.savePreferences() }
                }
                .tint(LumaTheme.brandCyan)
            }

            toggleRow("指针模式显示「左/拖/右」虚拟鼠标键", isOn: $appState.preferences.showVirtualMouseButtons)
                .onChange(of: appState.preferences.showVirtualMouseButtons) { _ in appState.savePreferences() }
            toggleRow("仅观看模式（防误触）", isOn: $viewOnly)
            toggleRow("双指自然滚动", isOn: $appState.preferences.naturalScrolling)
                .onChange(of: appState.preferences.naturalScrolling) { _ in appState.savePreferences() }
            toggleRow("FPS 陀螺仪瞄准", isOn: $appState.preferences.gyroAimEnabled)
                .onChange(of: appState.preferences.gyroAimEnabled) { _ in appState.savePreferences() }
            toggleRow("妙控键盘 fn → Esc", isOn: $appState.preferences.fnMapsToEsc)
                .onChange(of: appState.preferences.fnMapsToEsc) { _ in appState.savePreferences() }
            toggleRow("Command 映射为 Win", isOn: $appState.preferences.cmdMapsToWin)
                .onChange(of: appState.preferences.cmdMapsToWin) { _ in appState.savePreferences() }

            HStack(spacing: 8) {
                Button {
                    activeKeyboardMode = .nativeIme
                    isPresented = false
                } label: {
                    Label("系统输入法直输", systemImage: "character.textbox")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                }
                Button {
                    activeKeyboardMode = .pcFull
                    isPresented = false
                } label: {
                    Label("PC 实体全键盘", systemImage: "keyboard")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
        }
    }

    // MARK: - Subpage 3: 按键映射
    private var keymapPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            toggleRow("启用屏幕虚拟游戏按键", isOn: $showVirtualGamepad)

            sectionLabel("预设键位方案")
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
                        .padding(.vertical, 9)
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

    // MARK: - Subpage 4: 声音与安全防窥
    private var audioSecurityPane: some View {
        VStack(alignment: .leading, spacing: 13) {
            sectionLabel("音频控制")
            toggleRow("关闭本机播放声音（静音）", isOn: $audioMutedLocal)
                .onChange(of: audioMutedLocal) { muted in
                    if muted { session.audioPlayer.stop() } else { session.audioPlayer.start() }
                }
            toggleRow("电脑端静音不外放", isOn: $hostMuteEnabled)
                .onChange(of: hostMuteEnabled) { mute in
                    session.setHostMute(mute)
                }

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

                Button { confirmPowerAction = "restart" } label: {
                    Label("重启", systemImage: "arrow.clockwise")
                        .font(.caption.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                        .background(LumaTheme.warnAmber.opacity(0.25), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .foregroundStyle(LumaTheme.warnAmber)
                }

                Button { confirmPowerAction = "shutdown" } label: {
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

    // MARK: - Subpage 5: 工具与界面偏好
    private var toolsPane: some View {
        VStack(alignment: .leading, spacing: 11) {
            sectionLabel("高效远程工具")
            toolActionRow(icon: "folder.fill", tint: LumaTheme.brandBlue, title: "高速文件互传", subtitle: "双向浏览、下载与上传文件") {
                isPresented = false
                onOpenFileTransfer()
            }
            toolActionRow(icon: "terminal.fill", tint: LumaTheme.brandCyan, title: "远程命令行终端", subtitle: "直连 Windows PowerShell / CMD") {
                isPresented = false
                onOpenTerminal()
            }
            toolActionRow(icon: "camera.viewfinder", tint: .green, title: "无损截屏存相册", subtitle: "直接抓取纯净电脑画面，不含悬浮球") {
                isPresented = false
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.12) { onCaptureScreenshot() }
            }
            toolActionRow(icon: "doc.on.clipboard", tint: .orange, title: "立即同步剪贴板到电脑", subtitle: "一键把手机/平板复制的文本传给电脑") {
                session.sendClipboardFromiPad()
                onNotice("已将本机剪贴板同步到电脑")
            }
            toolActionRow(icon: "exclamationmark.shield", tint: LumaTheme.dangerRed, title: "发送 Ctrl + Alt + Del", subtitle: "唤起 Windows 安全选项与任务管理器") {
                session.sendCtrlAltDel()
                isPresented = false
            }

            Divider().overlay(Color.white.opacity(0.1)).padding(.vertical, 2)

            sectionLabel("悬浮球与 HUD 显示")
            toggleRow("顶部实时延迟胶囊", isOn: $showStatsOverlay)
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
                .padding(.vertical, 8)
                .background(active ? LumaTheme.brandBlue : Color.white.opacity(0.1), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                .foregroundStyle(.white)
        }
    }

    private func toggleRow(_ title: String, isOn: Binding<Bool>) -> some View {
        Toggle(title, isOn: isOn)
            .font(.system(size: 13, weight: .medium))
            .foregroundStyle(.white)
            .tint(LumaTheme.brandBlue)
    }

    private func toolActionRow(icon: String, tint: Color, title: String, subtitle: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            HStack(spacing: 11) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                    .foregroundStyle(.white)
                    .frame(width: 34, height: 34)
                    .background(tint.opacity(0.85), in: RoundedRectangle(cornerRadius: 9, style: .continuous))
                VStack(alignment: .leading, spacing: 1) {
                    Text(title).font(.system(size: 13, weight: .semibold)).foregroundStyle(.white)
                    Text(subtitle).font(.system(size: 10.5)).foregroundStyle(.white.opacity(0.62))
                }
                Spacer()
                Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.white.opacity(0.45))
            }
            .padding(9)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
        }
        .buttonStyle(.plain)
    }
}
