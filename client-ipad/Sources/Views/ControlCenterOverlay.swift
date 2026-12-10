import SwiftUI
import UIKit

enum ControlSubpage: String, Identifiable {
    case quality = "画质"
    case screen = "屏幕"
    case windows = "窗口全屏"
    case peripherals = "外设"
    case security = "安全"
    case tools = "工具"
    case more = "更多"
    case systemShortcuts = "系统快捷操作"

    var id: String { rawValue }
}

/// Strata v3.0 UU-Aligned Scrollable Operation Drawer & 7 Sub-Drawers:
/// - Exact hierarchy verified from user's 4 real UU screenshots + Figma pages 3 & 6:
///   1. Conditional amber banner: `隐私安全状态需关注` (jumps to `安全`)
///   2. Horizontal-scroll quick tiles: `退出远控 / 旋转屏幕 / 声音 / 麦克风 / 仅观看 / 小窗模式 / 画面铺满 / 窗口全屏`
///   3. `操作` section: `[A] 启用按键映射` + Connected Dual-Tab Card `[ 屏幕触控 | 鼠标指针 ]`
///      - `屏幕触控` (hides desktop cursor): `平板触控模式` + `虚拟鼠标`
///      - `鼠标指针` (shows desktop cursor): `显示鼠标按键`
///   4. Grouped 6-row card: `画质 / 屏幕 / 外设 / 安全 / 工具 / 更多`
///   5. Separate bottom card: `系统快捷操作`
struct ControlCenterOverlay: View {
    @ObservedObject var session: LumaStreamSession
    @ObservedObject var appState: AppState
    @ObservedObject var profileStore: VirtualProfileStore
    @ObservedObject var orientation: OrientationManager

    @Binding var isPresented: Bool
    @Binding var activePage: ControlSubpage?
    @Binding var controlMode: TouchControlMode
    @Binding var viewOnly: Bool
    @Binding var fillScreen: Bool
    @Binding var zoomScale: CGFloat
    @Binding var showStatsOverlay: Bool
    @Binding var activeKeyboardMode: ActiveKeyboardMode
    @Binding var showVirtualGamepad: Bool
    @Binding var editVirtualGamepad: Bool
    @Binding var selectedBitrateMbps: Double
    @Binding var selectedFps: UInt32
    private var privacyMode: String { session.activePrivacyMode }
    private var canChangeHostState: Bool { !viewOnly && session.hostState?.allowInputControl != false }
    @Binding var audioMutedLocal: Bool

    let isPortraitSheet: Bool
    let onDisconnect: () -> Void
    let onOpenFileTransfer: () -> Void
    let onOpenTerminal: () -> Void
    let onTogglePiP: () -> Void
    let onCaptureScreenshot: () -> Void
    let onResetZoom: () -> Void
    let onNotice: (String) -> Void

    @State private var confirmPowerAction: String? = nil

    private var isScreenTouchTabSelected: Bool {
        controlMode.isScreenTouchFamily
    }

    private var tabletTouchEnabled: Bool {
        controlMode == .tabletTouch
    }

    var body: some View {
        VStack(spacing: 0) {
            if let page = activePage {
                subpageHeader(title: page.rawValue)
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(spacing: 12) {
                        switch page {
                        case .quality: qualitySubpage
                        case .screen: screenSubpage
                        case .windows: windowsSubpage
                        case .peripherals: peripheralsSubpage
                        case .security: securitySubpage
                        case .tools: toolsSubpage
                        case .more: moreSubpage
                        case .systemShortcuts: systemShortcutsSubpage
                        }
                    }
                    .padding(.horizontal, 14)
                    .padding(.top, 10)
                    .padding(.bottom, 22)
                }
            } else {
                ScrollView(.vertical, showsIndicators: false) {
                    VStack(alignment: .leading, spacing: 12) {
                        // 1. Conditional Security Alert Banner
                        if privacyMode == "off" {
                            Button {
                                StrataHaptics.light()
                                withAnimation(.easeInOut(duration: 0.18)) {
                                    activePage = .security
                                }
                            } label: {
                                HStack(spacing: 7) {
                                    Image(systemName: "exclamationmark.shield.fill")
                                        .font(.system(size: 14, weight: .semibold))
                                        .foregroundStyle(Color(red: 0.96, green: 0.68, blue: 0.22))
                                    Text("隐私安全状态需关注")
                                        .font(.system(size: 13.5, weight: .semibold))
                                        .foregroundStyle(Color(red: 0.98, green: 0.72, blue: 0.26))
                                    Spacer()
                                    Image(systemName: "chevron.right")
                                        .font(.system(size: 11, weight: .semibold))
                                        .foregroundStyle(Color(red: 0.96, green: 0.68, blue: 0.22).opacity(0.75))
                                }
                                .padding(.horizontal, 10)
                                .padding(.vertical, 8)
                                .background(
                                    Color(red: 0.96, green: 0.64, blue: 0.14).opacity(0.12),
                                    in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                                )
                            }
                            .buttonStyle(.plain)
                        }

                        // 2. Horizontal-Scroll Function Tiles (matches user's UU screenshots 1-3!)
                        topTilesScrollRow

                        // 3. `操作` Section
                        Text("操作")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.62))
                            .padding(.leading, 4)
                            .padding(.top, 2)

                        // 3a. Standalone `[A] 启用按键映射` Card
                        keymapToggleCard

                        // 3b. Connected Dual-Tab Card `[ 屏幕触控 | 鼠标指针 ]`
                        connectedModeTabCard

                        // 4. Grouped 6-Row Menu Card (matches user's UU screenshot 4!)
                        groupedSixRowCard

                        // 5. Separate Bottom Card: `系统快捷操作`
                        systemShortcutsEntryCard
                    }
                    .padding(.horizontal, 14)
                    .padding(.top, isPortraitSheet ? 10 : 14)
                    .padding(.bottom, 24)
                }
            }
        }
        .frame(maxWidth: isPortraitSheet ? .infinity : 306)
        .frame(maxHeight: isPortraitSheet ? 520 : .infinity)
        .strataLiquidGlass(
            cornerRadius: isPortraitSheet ? 22 : 18,
            tint: Color(red: 0.08, green: 0.09, blue: 0.12).opacity(0.35),
            interactive: false,
            dark: true,
            shadowRadius: 20
        )
        .environment(\.colorScheme, .dark)
        .alert("确认执行电脑电源操作？", isPresented: Binding(
            get: { confirmPowerAction != nil },
            set: { if !$0 { confirmPowerAction = nil } }
        )) {
            Button("取消", role: .cancel) { confirmPowerAction = nil }
            Button(confirmPowerAction == "restart" ? "立即重启" : "立即关机", role: .destructive) {
                if let act = confirmPowerAction {
                    session.sendPowerAction(act)
                    onNotice(act == "restart" ? "已发送重启指令（3秒后生效）" : "已发送关机指令（3秒后生效）")
                }
                confirmPowerAction = nil
            }
        } message: {
            Text(confirmPowerAction == "restart" ? "被控 Windows 电脑将在 3 秒后重启，未保存的数据可能丢失。" : "被控 Windows 电脑将在 3 秒后关闭，未保存的数据可能丢失。")
        }
    }

    // MARK: - Top 7 Horizontal Function Tiles

    private var topTilesScrollRow: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 8) {
                quickSquareTile(
                    icon: "rectangle.portrait.and.arrow.right",
                    title: "退出远控",
                    active: false,
                    destructive: true
                ) {
                    StrataHaptics.medium()
                    onDisconnect()
                }

                quickSquareTile(
                    icon: "rotate.right",
                    title: "旋转屏幕",
                    active: false
                ) {
                    StrataHaptics.light()
                    orientation.toggleLandscapePortrait()
                }

                quickSquareTile(
                    icon: audioMutedLocal ? "speaker.slash.fill" : "speaker.wave.2.fill",
                    title: "声音",
                    active: !audioMutedLocal
                ) {
                    StrataHaptics.light()
                    audioMutedLocal.toggle()
                    session.setLocalAudioMuted(audioMutedLocal)
                    onNotice(audioMutedLocal ? "已静音本机声音" : "已恢复远端声音")
                }

                // Real Bidirectional Microphone Tile (with live animated voice level!)
                Button {
                    StrataHaptics.light()
                    let target = !session.microphoneStatus.isRequested
                    session.setMicUplinkEnabled(target)
                    if !target {
                        onNotice("已关闭麦克风")
                    }
                } label: {
                    VStack(spacing: 6) {
                        ZStack {
                            if session.microphoneStatus.showsLocalLevel {
                                Circle()
                                    .fill(Color.white.opacity(0.22))
                                    .frame(width: 28 + CGFloat(session.micInputLevel) * 14, height: 28 + CGFloat(session.micInputLevel) * 14)
                                    .animation(.easeOut(duration: 0.08), value: session.micInputLevel)
                            }
                            Image(systemName: session.microphoneStatus.isRequested ? "mic.fill" : "mic.slash.fill")
                                .font(.system(size: 19, weight: .semibold))
                        }
                        .frame(height: 24)
                        Text(session.microphoneStatus.label)
                            .font(.system(size: 11, weight: .medium))
                            .lineLimit(1)
                    }
                    .frame(width: 66, height: 64)
                    .background(
                        session.microphoneStatus == .receiving
                            ? Color(red: 0.16, green: 0.49, blue: 1.0)
                            : Color.white.opacity(0.14),
                        in: RoundedRectangle(cornerRadius: 13, style: .continuous)
                    )
                    .foregroundStyle(.white)
                }
                .buttonStyle(.plain)
                .accessibilityLabel("麦克风")
                .accessibilityValue(session.microphoneStatus.detail)

                quickSquareTile(
                    icon: viewOnly ? "eye.fill" : "eye",
                    title: "仅观看",
                    active: viewOnly
                ) {
                    StrataHaptics.light()
                    viewOnly.toggle()
                    onNotice(viewOnly ? "已开启仅观看（防误触锁定输入）" : "已恢复远程操控")
                }

                quickSquareTile(
                    icon: "pip.enter",
                    title: "小窗模式",
                    active: false
                ) {
                    StrataHaptics.light()
                    isPresented = false
                    onTogglePiP()
                }

                quickSquareTile(
                    icon: fillScreen ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right",
                    title: fillScreen ? "原始比例" : "画面铺满",
                    active: fillScreen
                ) {
                    StrataHaptics.light()
                    fillScreen.toggle()
                    onNotice(fillScreen ? "已铺满屏幕显示" : "已恢复原始比例")
                }
                if session.hostCapabilities?.supportsWindowCapture == true {
                    quickSquareTile(
                        icon: "macwindow",
                        title: "窗口全屏",
                        active: session.activeCaptureWindow != nil
                    ) {
                        StrataHaptics.light()
                        session.requestCaptureWindows()
                        activePage = .windows
                    }
                }
            }
            .padding(.horizontal, 1)
        }
    }

    private func quickSquareTile(
        icon: String,
        title: String,
        active: Bool,
        destructive: Bool = false,
        action: @escaping () -> Void
    ) -> some View {
        Button(action: action) {
            VStack(spacing: 6) {
                Image(systemName: icon)
                    .font(.system(size: 19, weight: .semibold))
                    .frame(height: 24)
                Text(title)
                    .font(.system(size: 11, weight: .medium))
                    .lineLimit(1)
            }
            .frame(width: 66, height: 64)
            .background(
                active
                    ? Color(red: 0.16, green: 0.49, blue: 1.0)
                    : (destructive ? Color(red: 0.85, green: 0.24, blue: 0.24).opacity(0.32) : Color.white.opacity(0.14)),
                in: RoundedRectangle(cornerRadius: 13, style: .continuous)
            )
            .foregroundStyle(destructive ? Color(red: 1.0, green: 0.52, blue: 0.52) : .white)
        }
        .buttonStyle(.plain)
    }

    // MARK: - Keymap Card

    private var keymapToggleCard: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                ZStack {
                    RoundedRectangle(cornerRadius: 6, style: .continuous)
                        .stroke(Color.white.opacity(0.72), lineWidth: 1.4)
                        .frame(width: 22, height: 22)
                    Text("A")
                        .font(.system(size: 12, weight: .bold, design: .rounded))
                        .foregroundStyle(.white)
                }

                Text("启用按键映射")
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundStyle(.white)

                Spacer()

                Toggle("", isOn: Binding(
                    get: { showVirtualGamepad },
                    set: { enabled in
                        StrataHaptics.selection()
                        showVirtualGamepad = enabled
                        if enabled && controlMode == .tabletTouch {
                            // Mutually exclusive with tablet native multi-touch (matches UU)
                            controlMode = .directTouch
                            onNotice("已开启按键映射（自动关闭平板触控模式）")
                        } else if !enabled {
                            editVirtualGamepad = false
                        }
                    }
                ))
                .labelsHidden()
                .disabled(!canChangeHostState)
                .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 11)

            if showVirtualGamepad {
                Divider().overlay(Color.white.opacity(0.10))
                HStack {
                    Menu {
                        Picker("键位方案", selection: $profileStore.selectedIndex) {
                            ForEach(profileStore.profiles.indices, id: \.self) { index in
                                Text(profileStore.profiles[index].name).tag(index)
                            }
                        }
                    } label: {
                        Label(profileStore.currentProfile.name, systemImage: "chevron.up.chevron.down")
                            .font(.system(size: 12))
                    }
                    Spacer()
                    if !viewOnly && session.hostState?.allowInputControl != false {
                        Button {
                            StrataHaptics.light()
                            editVirtualGamepad = true
                            isPresented = false
                        } label: {
                            Text("编辑键位 ›")
                                .font(.system(size: 12, weight: .semibold))
                                .foregroundStyle(Color(red: 0.32, green: 0.65, blue: 1.0))
                        }
                    }
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 8)
            }
        }
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    // MARK: - Connected Dual-Tab Card `[ 屏幕触控 | 鼠标指针 ]`

    private var connectedModeTabCard: some View {
        VStack(spacing: 0) {
            // Top Connected Dual-Tab Header
            HStack(spacing: 0) {
                modeTabHeaderButton(
                    title: "屏幕触控",
                    selected: isScreenTouchTabSelected
                ) {
                    StrataHaptics.selection()
                    if !isScreenTouchTabSelected {
                        controlMode = .directTouch
                        onNotice("已切换至屏幕触控（隐藏桌面指针）")
                    }
                }

                modeTabHeaderButton(
                    title: "鼠标指针",
                    selected: !isScreenTouchTabSelected
                ) {
                    StrataHaptics.selection()
                    if isScreenTouchTabSelected || controlMode == .gameMouse {
                        controlMode = .trackpad
                        onNotice("已切换至鼠标指针（显示桌面指针）")
                    }
                }
            }
            .padding(3)
            .background(Color.black.opacity(0.24))

            // Nested Body Swaps Dynamically Based on Active Tab
            if isScreenTouchTabSelected {
                VStack(spacing: 0) {
                    // Nested Row 1: 平板触控模式
                    HStack(alignment: .center, spacing: 10) {
                        VStack(alignment: .leading, spacing: 4) {
                            Text("平板触控模式")
                                .font(.system(size: 14.5, weight: .medium))
                                .foregroundStyle(.white)
                            Text("支持多点触控，建议玩原神、杀戮尖塔等游戏触屏版时开启。")
                                .font(.system(size: 11.5))
                                .foregroundStyle(.white.opacity(0.56))
                                .fixedSize(horizontal: false, vertical: true)
                        }
                        Spacer(minLength: 6)
                        Toggle("", isOn: Binding(
                            get: { tabletTouchEnabled },
                            set: { on in
                                StrataHaptics.selection()
                                if on {
                                    if showVirtualGamepad {
                                        showVirtualGamepad = false
                                        editVirtualGamepad = false
                                    }
                                    controlMode = .tabletTouch
                                    onNotice("已开启平板原生 10 指触控")
                                } else {
                                    controlMode = .directTouch
                                }
                            }
                        ))
                        .labelsHidden()
                        .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 12)

                    Divider()
                        .overlay(Color.white.opacity(0.10))
                        .padding(.horizontal, 14)

                    // Nested Row 2: 虚拟鼠标 (Silhouette Mouse with attached top white arrow)
                    HStack(spacing: 10) {
                        VStack(alignment: .leading, spacing: 2) {
                            Text("虚拟鼠标")
                                .font(.system(size: 14.5, weight: .medium))
                                .foregroundStyle(.white)
                            Text("悬浮透明鼠标轮廓，拖动即精准指点与滚动")
                                .font(.system(size: 11))
                                .foregroundStyle(.white.opacity(0.50))
                        }
                        Spacer(minLength: 6)
                        Toggle("", isOn: Binding(
                            get: { appState.preferences.showVirtualMouseButtons },
                            set: { on in
                                StrataHaptics.selection()
                                appState.preferences.showVirtualMouseButtons = on
                                appState.savePreferences()
                                if on && controlMode == .tabletTouch {
                                    controlMode = .directTouch
                                }
                            }
                        ))
                        .labelsHidden()
                        .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                    }
                    .padding(.horizontal, 14)
                    .padding(.vertical, 12)
                }
            } else {
                // `鼠标指针` Tab Nested Body: `显示鼠标按键` (renders 2 floating circular L/R buttons)
                HStack(spacing: 10) {
                    VStack(alignment: .leading, spacing: 3) {
                        Text("显示鼠标按键")
                            .font(.system(size: 14.5, weight: .medium))
                            .foregroundStyle(.white)
                        Text("屏幕悬浮双圆形左右键，支持左手按住左键、右手滑屏框选")
                            .font(.system(size: 11))
                            .foregroundStyle(.white.opacity(0.54))
                            .fixedSize(horizontal: false, vertical: true)
                    }
                    Spacer(minLength: 6)
                    Toggle("", isOn: Binding(
                        get: { appState.preferences.showFloatingMouseButtons },
                        set: { on in
                            StrataHaptics.selection()
                            appState.preferences.showFloatingMouseButtons = on
                            appState.savePreferences()
                        }
                    ))
                    .labelsHidden()
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                }
                .padding(.horizontal, 14)
                .padding(.vertical, 14)
            }
        }
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private func modeTabHeaderButton(title: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 3) {
                Text(title)
                    .font(.system(size: 13.5, weight: selected ? .bold : .medium))
                    .foregroundStyle(selected ? .white : .white.opacity(0.66))
                Capsule()
                    .fill(selected ? Color.white : Color.clear)
                    .frame(width: 14, height: 2.2)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 40)
            .background(
                selected ? Color(red: 0.16, green: 0.49, blue: 1.0) : Color.clear,
                in: RoundedRectangle(cornerRadius: 10, style: .continuous)
            )
        }
        .buttonStyle(.plain)
    }

    // MARK: - Grouped 6-Row Menu Card & Separate System Shortcuts Card (User Screenshot #4)

    private var groupedSixRowCard: some View {
        VStack(spacing: 0) {
            menuNavRow(icon: "photo.on.rectangle.angled", title: "画质", badge: "\(selectedFps)Hz", page: .quality)
            rowDivider
            menuNavRow(icon: "rectangle.on.rectangle", title: "屏幕", badge: session.displays.count > 1 ? "\(session.displays.count)屏" : nil, page: .screen)
            rowDivider
            menuNavRow(icon: "cable.connector", title: "外设", badge: appState.preferences.applePencilPenEnabled ? "笔压感" : nil, page: .peripherals)
            rowDivider
            menuNavRow(
                icon: "shield.lefthalf.filled",
                title: "安全",
                badge: privacyMode == "off" ? "需关注" : "已防护",
                tint: privacyMode == "off" ? Color(red: 0.96, green: 0.68, blue: 0.22) : .white,
                page: .security
            )
            rowDivider
            menuNavRow(icon: "shippingbox", title: "工具", badge: nil, page: .tools)
            rowDivider
            menuNavRow(icon: "square.grid.2x2", title: "更多", badge: nil, page: .more)
        }
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private var systemShortcutsEntryCard: some View {
        menuNavRow(
            icon: "square.grid.2x2.fill",
            title: "系统快捷操作",
            badge: nil,
            page: .systemShortcuts
        )
        .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private var rowDivider: some View {
        Divider()
            .overlay(Color.white.opacity(0.10))
            .padding(.leading, 44)
            .padding(.trailing, 14)
    }

    private func menuNavRow(
        icon: String,
        title: String,
        badge: String?,
        tint: Color = .white,
        page: ControlSubpage
    ) -> some View {
        Button {
            StrataHaptics.light()
            withAnimation(.easeInOut(duration: 0.18)) {
                activePage = page
            }
        } label: {
            HStack(spacing: 12) {
                Image(systemName: icon)
                    .font(.system(size: 16, weight: .medium))
                    .foregroundStyle(tint)
                    .frame(width: 22)
                Text(title)
                    .font(.system(size: 14.5, weight: .medium))
                    .foregroundStyle(tint)
                Spacer()
                if let badge = badge {
                    Text(badge)
                        .font(.system(size: 11.5, weight: .medium))
                        .foregroundStyle(tint == .white ? .white.opacity(0.55) : tint)
                }
                Image(systemName: "chevron.right")
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.38))
            }
            .padding(.horizontal, 14)
            .frame(height: 48)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Subpage Header

    private func subpageHeader(title: String) -> some View {
        HStack(spacing: 8) {
            Button {
                StrataHaptics.light()
                withAnimation(.easeInOut(duration: 0.18)) {
                    activePage = nil
                }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 13, weight: .bold))
                    Text("返回")
                        .font(.system(size: 13, weight: .semibold))
                }
                .foregroundStyle(Color(red: 0.36, green: 0.68, blue: 1.0))
                .padding(.vertical, 6)
                .padding(.trailing, 6)
            }
            .buttonStyle(.plain)

            Spacer()
            Text(title)
                .font(.system(size: 15, weight: .bold))
                .foregroundStyle(.white)
            Spacer()
            Color.clear.frame(width: 48, height: 1)
        }
        .padding(.horizontal, 14)
        .padding(.vertical, 10)
        .overlay(alignment: .bottom) {
            Divider().overlay(Color.white.opacity(0.12))
        }
    }

    // MARK: - Subpage 1: 画质

    private var qualitySubpage: some View {
        VStack(spacing: 12) {
            subCard("一键场景模式（再点可关闭）") {
                VStack(spacing: 8) {
                    HStack(spacing: 6) {
                        scenePresetButton(
                            title: "办公 4:4:4",
                            icon: "doc.text.magnifyingglass",
                            selected: session.activeScenePreset == "office_444"
                        ) {
                            session.toggleScenePreset("office_444") { active in
                                if active == "office_444" {
                                    selectedFps = 60
                                    selectedBitrateMbps = 20
                                    appState.preferences.codec = "hevc"
                                    appState.preferences.fps = 60
                                    appState.preferences.bitrateKbps = 20_000
                                    appState.preferences.trueColor444 = true
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = true
                                    onNotice("已开启 办公 4:4:4 模式")
                                } else {
                                    selectedFps = 60
                                    selectedBitrateMbps = 15
                                    appState.preferences.codec = "hevc"
                                    appState.preferences.fps = 60
                                    appState.preferences.bitrateKbps = 15_000
                                    appState.preferences.trueColor444 = false
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = true
                                    onNotice("已关闭场景，恢复标准均衡画质")
                                }
                                appState.savePreferences()
                            }
                        }
                        scenePresetButton(
                            title: "游戏 120Hz",
                            icon: "gamecontroller",
                            selected: session.activeScenePreset == "game_120hz"
                        ) {
                            session.toggleScenePreset("game_120hz") { active in
                                if active == "game_120hz" {
                                    selectedFps = 120
                                    selectedBitrateMbps = 35
                                    appState.preferences.codec = "hevc"
                                    appState.preferences.fps = 120
                                    appState.preferences.bitrateKbps = 35_000
                                    appState.preferences.trueColor444 = false
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = true
                                    onNotice("已开启 游戏 120Hz 低延迟模式")
                                } else {
                                    selectedFps = 60
                                    selectedBitrateMbps = 15
                                    appState.preferences.codec = "hevc"
                                    appState.preferences.fps = 60
                                    appState.preferences.bitrateKbps = 15_000
                                    appState.preferences.trueColor444 = false
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = true
                                    onNotice("已关闭场景，恢复标准均衡画质")
                                }
                                appState.savePreferences()
                            }
                        }
                        scenePresetButton(
                            title: "5G 省流",
                            icon: "antenna.radiowaves.left.and.right",
                            selected: session.activeScenePreset == "5g_saver"
                        ) {
                            session.toggleScenePreset("5g_saver") { active in
                                if active == "5g_saver" {
                                    selectedFps = 30
                                    selectedBitrateMbps = 4.5
                                    appState.preferences.codec = "h264"
                                    appState.preferences.fps = 30
                                    appState.preferences.bitrateKbps = 4_500
                                    appState.preferences.trueColor444 = false
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = false
                                    onNotice("已开启 5G 省流模式")
                                } else {
                                    selectedFps = 60
                                    selectedBitrateMbps = 15
                                    appState.preferences.codec = "hevc"
                                    appState.preferences.fps = 60
                                    appState.preferences.bitrateKbps = 15_000
                                    appState.preferences.trueColor444 = false
                                    appState.preferences.hdrEnabled = false
                                    appState.preferences.fullRangeSdr = true
                                    onNotice("已关闭场景，恢复标准均衡画质")
                                }
                                appState.savePreferences()
                            }
                        }
                        scenePresetButton(
                            title: "标准(默认)",
                            icon: "arrow.uturn.backward.circle",
                            selected: session.activeScenePreset == nil
                        ) {
                            session.toggleScenePreset("balanced") { _ in
                                selectedFps = 60
                                selectedBitrateMbps = 15
                                appState.preferences.codec = "hevc"
                                appState.preferences.fps = 60
                                appState.preferences.bitrateKbps = 15_000
                                appState.preferences.trueColor444 = false
                                appState.preferences.hdrEnabled = false
                                appState.preferences.fullRangeSdr = true
                                appState.savePreferences()
                                onNotice("已恢复标准均衡（原生分辨率 / 60fps / HEVC 4:2:0）")
                            }
                        }
                    }
                }
            }

            subCard("画质预设") {
                HStack(spacing: 6) {
                    ForEach(QualityPreset.allCases) { preset in
                        let mbps = Double(preset.defaultBitrateKbps) / 1000.0
                        let selected = appState.preferences.qualityPreset == preset
                        Button(preset.rawValue) {
                            StrataHaptics.selection()
                            selectedBitrateMbps = mbps
                            appState.preferences.qualityPreset = preset
                            appState.preferences.bitrateKbps = preset.defaultBitrateKbps
                            appState.savePreferences()
                            let limit = preset.resolutionLimit
                            session.updateQuality(width: limit.width, height: limit.height, bitrateKbps: preset.defaultBitrateKbps)
                        }
                        .font(.system(size: 11.5, weight: .semibold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 32)
                        .background(selected ? Color(red: 0.16, green: 0.49, blue: 1.0) : Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
            }

            subCard("帧率上限") {
                HStack(spacing: 6) {
                    ForEach(QualityPreset.frameRates, id: \.self) { fps in
                        Button("\(fps)fps") {
                            StrataHaptics.selection()
                            selectedFps = fps
                            appState.preferences.fps = fps
                            appState.savePreferences()
                            session.updateQuality(fps: fps)
                        }
                        .font(.system(size: 12, weight: .semibold, design: .monospaced))
                        .frame(maxWidth: .infinity)
                        .frame(height: 32)
                        .background(selectedFps == fps ? Color(red: 0.16, green: 0.49, blue: 1.0) : Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .foregroundStyle(.white)
                    }
                }
            }

            subCard("目标码率：\(Int(selectedBitrateMbps)) Mbps") {
                Slider(value: $selectedBitrateMbps, in: QualityPreset.bitrateRange, step: 1) { editing in
                    if !editing {
                        let kbps = UInt32(selectedBitrateMbps * 1000)
                        appState.preferences.bitrateKbps = kbps
                        appState.savePreferences()
                        session.updateQuality(bitrateKbps: kbps)
                    }
                }
                .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
            }

            subCard("编码") {
                Picker("编码", selection: Binding(
                    get: { session.actualCodec ?? appState.preferences.codec },
                    set: { codec in
                        appState.preferences.codec = codec
                        appState.savePreferences()
                        session.updateQuality(codec: codec)
                    }
                )) {
                    Text("HEVC").tag("hevc")
                    Text("H.264").tag("h264")
                }
                .pickerStyle(.segmented)
            }

            subCard("色彩与解码") {
                VStack(spacing: 10) {
                    Toggle("HDR10 10-bit 广色域", isOn: Binding(
                        get: { session.actualHdr10 },
                        set: { on in
                            appState.preferences.hdrEnabled = on
                            if on { appState.preferences.trueColor444 = false }
                            appState.savePreferences()
                            session.updateColorMode(hdr10: on, yuv444: appState.preferences.trueColor444)
                        }
                    ))
                    .disabled(session.hostCapabilities?.supportsHdr10 != true)
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("真 4:4:4 无损文字色彩", isOn: Binding(
                        get: { session.actualYuv444 },
                        set: { on in
                            appState.preferences.trueColor444 = on
                            if on { appState.preferences.hdrEnabled = false }
                            appState.savePreferences()
                            session.updateColorMode(hdr10: appState.preferences.hdrEnabled, yuv444: on)
                        }
                    ))
                    .disabled(session.hostCapabilities?.supportsYuv444 != true)
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("全范围 SDR（防灰蒙）", isOn: Binding(
                        get: { !session.actualHdr10 && session.actualFullRange },
                        set: { on in
                            appState.preferences.fullRangeSdr = on
                            appState.savePreferences()
                            session.updateFullRangeSdr(on)
                        }
                    ))
                    .disabled(session.actualHdr10)
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    if session.actualHdr10 {
                        Text("HDR10 生效时无法调整 SDR 色彩范围")
                            .font(.caption)
                            .foregroundStyle(.secondary)
                    }

                    Toggle("丝滑防抖帧 pacing", isOn: Binding(
                        get: { appState.preferences.framePacingMode == .smooth },
                        set: { on in
                            appState.preferences.framePacingMode = on ? .smooth : .ultraLowLatency
                            appState.savePreferences()
                        }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                }
            }
        }
    }

    // MARK: - Subpage 2: 屏幕

    private var windowsSubpage: some View {
        subCard("采集来源") {
            VStack(alignment: .leading, spacing: 12) {
                Button {
                    session.selectCaptureWindow(nil)
                    isPresented = false
                } label: {
                    Label("恢复整个桌面", systemImage: session.activeCaptureWindow == nil ? "checkmark.circle.fill" : "display")
                }
                Divider()
                if session.isLoadingCaptureWindows {
                    ProgressView("正在读取电脑窗口…")
                } else if let error = session.captureWindowListError {
                    Text(error).foregroundStyle(.secondary)
                } else if session.captureWindows.isEmpty {
                    Text("电脑当前没有可采集的窗口").foregroundStyle(.secondary)
                }
                ForEach(session.captureWindows) { window in
                    Button {
                        session.selectCaptureWindow(window.hwnd)
                        isPresented = false
                    } label: {
                        HStack {
                            VStack(alignment: .leading, spacing: 3) {
                                Text(window.title).lineLimit(2)
                                Text(window.width > 0 && window.height > 0 ? "\(window.processName) · \(window.width) × \(window.height)" : window.processName)
                                    .font(.caption)
                                    .foregroundStyle(.secondary)
                            }
                            Spacer()
                            if session.activeCaptureWindow == window.hwnd {
                                Image(systemName: "checkmark.circle.fill")
                            }
                        }
                    }
                }
                Button {
                    session.requestCaptureWindows()
                } label: {
                    Label("刷新窗口列表", systemImage: "arrow.clockwise")
                }
                .disabled(session.isLoadingCaptureWindows)
            }
        }
    }

    private var screenSubpage: some View {
        VStack(spacing: 12) {
            if !session.displays.isEmpty {
                subCard("切换显示器") {
                    VStack(spacing: 8) {
                        ForEach(session.displays) { d in
                            VStack(spacing: 6) {
                                Button {
                                    StrataHaptics.selection()
                                    session.switchDisplay(index: d.index)
                                    onNotice("正在切换至 \(d.name)")
                                } label: {
                                    HStack {
                                        Image(systemName: d.isVirtualDisplay ? "ipad.landscape" : "display")
                                        VStack(alignment: .leading, spacing: 2) {
                                            HStack(spacing: 5) {
                                                Text(d.name).font(.system(size: 13, weight: .semibold))
                                                if d.isVirtualDisplay {
                                                    Text("扩展副屏 VDD")
                                                        .font(.system(size: 9.5, weight: .bold))
                                                        .padding(.horizontal, 5)
                                                        .padding(.vertical, 2)
                                                        .background(Color(red: 0.24, green: 0.58, blue: 1.0).opacity(0.28), in: Capsule())
                                                        .foregroundStyle(Color(red: 0.52, green: 0.80, blue: 1.0))
                                                }
                                            }
                                            Text("\(d.width)×\(d.height) @\(d.refreshHz)Hz\(d.primary ? " · 主屏" : "")")
                                                .font(.system(size: 11, design: .monospaced))
                                                .foregroundStyle(.white.opacity(0.6))
                                        }
                                        Spacer()
                                        if session.activeDisplayIndex == d.index {
                                            Image(systemName: "checkmark.circle.fill")
                                                .foregroundStyle(Color(red: 0.24, green: 0.58, blue: 1.0))
                                        }
                                    }
                                    .padding(10)
                                    .background(
                                        session.activeDisplayIndex == d.index ? Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.24) : Color.white.opacity(0.08),
                                        in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                                    )
                                    .foregroundStyle(.white)
                                }
                                .buttonStyle(.plain)

                                if d.isVirtualDisplay {
                                    Button {
                                        StrataHaptics.medium()
                                        session.switchToExtendedVirtualDisplay120Hz(displayIndex: d.index)
                                        selectedFps = 120
                                        selectedBitrateMbps = 35
                                        onNotice("已启用 iPad 120Hz 无线扩展副屏：\(d.name)")
                                    } label: {
                                        HStack(spacing: 5) {
                                            Image(systemName: "sparkles.tv")
                                            Text("一键切到 120Hz 无线扩展副屏")
                                        }
                                        .font(.system(size: 11.5, weight: .semibold))
                                        .frame(maxWidth: .infinity)
                                        .frame(height: 30)
                                        .background(Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.32), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                                        .foregroundStyle(.white)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                        }
                    }
                }
            }

            subCard("画面与方向") {
                VStack(spacing: 8) {
                    actionSubRow(icon: "rotate.left", title: "横屏 180° 翻转（换充电口方向）") {
                        orientation.flipLandscape180()
                    }
                    actionSubRow(
                        icon: orientation.isLocked ? "lock.rotation" : "lock.open.rotation",
                        title: orientation.isLocked ? "方向锁：已锁定（点此解锁）" : "方向锁：跟随重力（点此锁定）"
                    ) {
                        let nowLocked = orientation.toggleOrientationLock()
                        onNotice(nowLocked ? "已锁定当前屏幕方向" : "已恢复跟随重力旋转")
                    }
                    actionSubRow(icon: "arrow.up.left.and.down.right.magnifyingglass", title: "重置画面缩放（当前 \(String(format: "%.1fx", zoomScale))）") {
                        onResetZoom()
                        onNotice("已重置缩放至 1.0x")
                    }
                    actionSubRow(icon: "camera.viewfinder", title: "无损截图保存至相册") {
                        isPresented = false
                        onCaptureScreenshot()
                    }
                }
            }
        }
    }

    // MARK: - Subpage 3: 外设

    private var peripheralsSubpage: some View {
        VStack(spacing: 12) {
            subCard("指针与滚轮") {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        Text("指针灵敏度").font(.system(size: 13))
                        Spacer()
                        Text(String(format: "%.2fx", appState.preferences.pointerSensitivity))
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.7))
                    }
                    Slider(value: Binding(
                        get: { appState.preferences.pointerSensitivity },
                        set: { appState.preferences.pointerSensitivity = $0; appState.savePreferences() }
                    ), in: 0.5...3.5, step: 0.1)
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    HStack {
                        Text("鼠标指针大小").font(.system(size: 13))
                        Spacer()
                        Text(String(format: "%.2fx", appState.preferences.cursorScale))
                            .font(.system(size: 12, design: .monospaced))
                            .foregroundStyle(.white.opacity(0.7))
                    }
                    Slider(value: Binding(
                        get: { appState.preferences.cursorScale },
                        set: { appState.preferences.cursorScale = $0; appState.savePreferences() }
                    ), in: 0.8...2.4, step: 0.1)
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("自然滚动方向", isOn: Binding(
                        get: { appState.preferences.naturalScrolling },
                        set: { appState.preferences.naturalScrolling = $0; appState.savePreferences() }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                }
            }

            subCard("妙控键盘") {
                VStack(spacing: 10) {
                    Toggle("fn 映射为 Esc", isOn: Binding(
                        get: { appState.preferences.fnMapsToEsc },
                        set: { appState.preferences.fnMapsToEsc = $0; appState.savePreferences() }
                    ))
                    Toggle("Command 映射为 Windows 键", isOn: Binding(
                        get: { appState.preferences.cmdMapsToWin },
                        set: { appState.preferences.cmdMapsToWin = $0; appState.savePreferences() }
                    ))
                }
                .font(.system(size: 13.5))
            }

            subCard("触控笔与游戏外设") {
                VStack(spacing: 10) {
                    Toggle("Apple Pencil 原生压感/倾斜", isOn: Binding(
                        get: { appState.preferences.applePencilPenEnabled },
                        set: { appState.preferences.applePencilPenEnabled = $0; appState.savePreferences() }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("FPS 3D 相对视角模式", isOn: Binding(
                        get: { controlMode == .gameMouse },
                        set: { on in
                            controlMode = on ? .gameMouse : .trackpad
                            onNotice(on ? "已进入 FPS 相对视角模式" : "已切回普通指针模式")
                        }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("体感陀螺仪辅助瞄准", isOn: Binding(
                        get: { appState.preferences.gyroAimEnabled },
                        set: { appState.preferences.gyroAimEnabled = $0; appState.savePreferences() }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                }
            }

            subCard("双向语音麦克风") {
                VStack(alignment: .leading, spacing: 6) {
                    let ready = session.hostState?.virtualMicReady ?? session.hostCapabilities?.virtualMicReady ?? false
                    let name = session.hostState?.virtualMicName ?? session.hostCapabilities?.virtualMicName
                    HStack(spacing: 6) {
                        Circle()
                            .fill(ready ? Color.green : Color.orange)
                            .frame(width: 8, height: 8)
                        Text(ready ? "电脑端检测到虚拟麦：\(name ?? "可用设备")" : "电脑端尚未就绪虚拟麦克风")
                            .font(.system(size: 12.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.9))
                    }
                    Text(session.microphoneStatus.detail)
                        .font(.system(size: 12.5))
                        .foregroundStyle(.white.opacity(0.85))
                    Text(ready
                         ? "微信 / Discord / 游戏内将录音设备选为该虚拟声卡，点击顶栏「麦克风」即可实时说话。"
                         : "请在电脑端「音频与外设」设置中开启麦克风穿透并安装免费官方 VB-Cable 驱动。")
                        .font(.system(size: 11.5))
                        .foregroundStyle(.white.opacity(0.58))
                }
            }
        }
    }

    // MARK: - Subpage 4: 安全

    private var securitySubpage: some View {
        VStack(spacing: 12) {
            subCard("防窥隐私屏（仅遮挡电脑物理屏幕）") {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 8) {
                        privacyChip("关闭", value: "off")
                        privacyChip("纯黑防窥", value: "black")
                        privacyChip("壁纸防窥", value: "wallpaper")
                    }
                    Text("提示：Windows UAC 管理员提权弹窗位于系统安全桌面，应用级隐私幕布无法遮挡 UAC 弹窗。")
                        .font(.system(size: 11))
                        .foregroundStyle(.white.opacity(0.60))
                        .fixedSize(horizontal: false, vertical: true)
                }
            }

            subCard("电脑端外放与锁屏") {
                VStack(spacing: 10) {
                    Toggle("静音被控电脑外放", isOn: Binding(
                        get: { session.activeHostMute },
                        set: { session.setHostMute($0) }
                    ))
                    .disabled(!canChangeHostState)
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    actionSubRow(icon: "lock.desktopcomputer", title: "立即锁定电脑屏幕 (Win+L)") {
                        session.lockRemotePC()
                        onNotice("已发送锁屏指令")
                    }
                }
            }
        }
    }

    private func privacyChip(_ label: String, value: String) -> some View {
        let active = privacyMode == value
        return Button(label) {
            StrataHaptics.selection()
            session.setPrivacyMode(value)
        }
        .font(.system(size: 12.5, weight: .semibold))
        .frame(maxWidth: .infinity)
        .frame(height: 36)
        .background(active ? Color(red: 0.16, green: 0.49, blue: 1.0) : Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .foregroundStyle(.white)
        .buttonStyle(.plain)
        .disabled(!canChangeHostState)
    }

    // MARK: - Subpage 5: 工具

    private var toolsSubpage: some View {
        VStack(spacing: 12) {
            subCard("实用远控工具") {
                VStack(spacing: 8) {
                    actionSubRow(icon: "folder.fill", title: "文件双向传输") {
                        isPresented = false
                        onOpenFileTransfer()
                    }
                    actionSubRow(icon: "terminal.fill", title: "远程命令行终端 (ConPTY)") {
                        isPresented = false
                        onOpenTerminal()
                    }
                    actionSubRow(icon: "doc.on.clipboard.fill", title: "立即发送本机剪贴板到电脑") {
                        session.sendClipboardFromiPad()
                        onNotice("已同步剪贴板（文字/图片）")
                    }
                    actionSubRow(icon: "arrow.triangle.2.circlepath", title: "强制刷新关键帧（解决花屏）") {
                        session.requestKeyframe()
                        onNotice("已请求电脑重发关键帧")
                    }
                }
            }

            if !session.quickApps.isEmpty {
                subCard("快捷启动电脑应用") {
                    LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                        ForEach(session.quickApps.prefix(9)) { app in
                            Button {
                                StrataHaptics.light()
                                session.launchQuickApp(app)
                                onNotice("正在启动「\(app.name)」")
                                isPresented = false
                            } label: {
                                VStack(spacing: 5) {
                                    QuickAppIconThumb(app: app, size: 34)
                                    Text(app.name)
                                        .font(.system(size: 10.5, weight: .medium))
                                        .lineLimit(1)
                                        .foregroundStyle(.white.opacity(0.88))
                                }
                                .frame(maxWidth: .infinity)
                                .padding(.vertical, 8)
                                .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                            }
                            .buttonStyle(.plain)
                        }
                    }
                }
            }
        }
    }

    // MARK: - Subpage 6: 更多

    private var moreSubpage: some View {
        VStack(spacing: 12) {
            subCard("界面显示") {
                VStack(spacing: 10) {
                    Toggle("左侧极简传输数据 HUD", isOn: Binding(
                        get: { showStatsOverlay },
                        set: {
                            showStatsOverlay = $0
                            appState.savePreferences()
                        }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("自动收起右侧窄栏", isOn: Binding(
                        get: { appState.preferences.autoCollapseRightRail },
                        set: { appState.preferences.autoCollapseRightRail = $0; appState.savePreferences() }
                    ))
                        .font(.system(size: 13.5))
                        .tint(Color(red: 0.16, green: 0.49, blue: 1.0))

                    Toggle("自动双向同步剪贴板", isOn: Binding(
                        get: { appState.preferences.autoClipboardSync },
                        set: { appState.preferences.autoClipboardSync = $0; appState.savePreferences() }
                    ))
                    .font(.system(size: 13.5))
                    .tint(Color(red: 0.16, green: 0.49, blue: 1.0))
                }
            }

            subCard("连接线路信息") {
                let bitrateText = session.stats.bitrateMbps >= 1.0
                    ? String(format: "%.1f Mbps", session.stats.bitrateMbps)
                    : String(format: "%.0f Kbps", session.stats.bitrateMbps * 1000.0)
                VStack(alignment: .leading, spacing: 6) {
                    HStack(spacing: 6) {
                        Text("当前线路：\(session.activeRouteLabel)")
                            .font(.system(size: 12.5, weight: .semibold))
                        if session.stats.upgrading {
                            Text("↗探测直连中")
                                .font(.system(size: 10, weight: .semibold))
                                .padding(.horizontal, 6)
                                .padding(.vertical, 2)
                                .background(Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.32), in: Capsule())
                        }
                    }
                    Text("分辨率：\(session.stats.resolutionText) · \(session.stats.codecText)")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.75))
                    Text("实时速率：\(Int(session.stats.fps.rounded())) fps · \(bitrateText) · RTT \(Int(session.stats.rttMs.rounded()))ms · 抖动 \(String(format: "%.1f", session.stats.jitterMs))ms")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.75))
                    Text("丢包与纠错：丢包 \(String(format: "%.1f", session.stats.lossPct))% · FEC 恢复 \(session.stats.fecRecovered) 包 · 重传 \(session.stats.nackRetransmits) 次")
                        .font(.system(size: 11.5, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.68))
                    if !session.routeProbeLog.isEmpty {
                        Button("复制线路探测日志") {
                            UIPasteboard.general.string = session.routeProbeLog.joined(separator: "\n")
                            onNotice("已复制线路日志")
                        }
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Color(red: 0.34, green: 0.66, blue: 1.0))
                        .padding(.top, 2)
                    }
                }
            }
        }
    }

    // MARK: - Subpage 7: 系统快捷操作

    private var systemShortcutsSubpage: some View {
        VStack(spacing: 12) {
            subCard("常用编辑与窗口") {
                LazyVGrid(columns: [GridItem(.flexible()), GridItem(.flexible())], spacing: 8) {
                    shortcutTile("复制 Ctrl+C", icon: "doc.on.doc") { sendCombo([(0x1D, false), (0x2E, false)]) }
                    shortcutTile("粘贴 Ctrl+V", icon: "doc.on.clipboard") { sendCombo([(0x1D, false), (0x2F, false)]) }
                    shortcutTile("撤销 Ctrl+Z", icon: "arrow.uturn.backward") { sendCombo([(0x1D, false), (0x2C, false)]) }
                    shortcutTile("全选 Ctrl+A", icon: "checkmark.square") { sendCombo([(0x1D, false), (0x1E, false)]) }
                    shortcutTile("切换窗口 Alt+Tab", icon: "rectangle.stack") { sendCombo([(0x38, false), (0x0F, false)]) }
                    shortcutTile("显示桌面 Win+D", icon: "macwindow") { session.sendShowDesktop() }
                }
            }

            subCard("Windows 系统与电源") {
                VStack(spacing: 8) {
                    actionSubRow(icon: "lock.fill", title: "锁定电脑 (Win+L)") {
                        session.lockRemotePC()
                        onNotice("已发送锁屏指令")
                    }
                    actionSubRow(icon: "gauge.with.dots.needle.67percent", title: "任务管理器 (Ctrl+Shift+Esc)") {
                        sendCombo([(0x1D, false), (0x2A, false), (0x01, false)])
                        isPresented = false
                    }
                    actionSubRow(icon: "exclamationmark.triangle.fill", title: "安全注意键 (Ctrl+Alt+Del)") {
                        session.sendCtrlAltDel()
                        isPresented = false
                    }
                    HStack(spacing: 8) {
                        Button {
                            StrataHaptics.warning()
                            confirmPowerAction = "restart"
                        } label: {
                            Label("重启电脑", systemImage: "arrow.clockwise")
                                .font(.system(size: 13, weight: .semibold))
                                .frame(maxWidth: .infinity)
                                .frame(height: 40)
                                .background(Color.orange.opacity(0.24), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                .foregroundStyle(Color(red: 1.0, green: 0.72, blue: 0.34))
                        }
                        .buttonStyle(.plain)

                        Button {
                            StrataHaptics.warning()
                            confirmPowerAction = "shutdown"
                        } label: {
                            Label("关闭电脑", systemImage: "power")
                                .font(.system(size: 13, weight: .semibold))
                                .frame(maxWidth: .infinity)
                                .frame(height: 40)
                                .background(Color.red.opacity(0.24), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                                .foregroundStyle(Color(red: 1.0, green: 0.48, blue: 0.48))
                        }
                        .buttonStyle(.plain)
                    }
                }
            }
        }
    }

    private func sendCombo(_ keys: [(UInt16, Bool)]) {
        StrataHaptics.light()
        var evs: [InputEvent] = []
        for k in keys { evs.append(.keyEvent(vk: 0, scancode: k.0, down: true, extended: k.1)) }
        for k in keys.reversed() { evs.append(.keyEvent(vk: 0, scancode: k.0, down: false, extended: k.1)) }
        session.sendInput(evs)
    }

    private func subCard<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(title)
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white.opacity(0.62))
            content()
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 14, style: .continuous))
    }

    private func actionSubRow(icon: String, title: String, action: @escaping () -> Void) -> some View {
        Button {
            StrataHaptics.light()
            action()
        } label: {
            HStack(spacing: 10) {
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .semibold))
                    .frame(width: 22)
                    .foregroundStyle(Color(red: 0.36, green: 0.68, blue: 1.0))
                Text(title)
                    .font(.system(size: 13, weight: .medium))
                    .foregroundStyle(.white)
                Spacer()
                Image(systemName: "chevron.right")
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(.white.opacity(0.35))
            }
            .padding(.horizontal, 10)
            .frame(height: 40)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        }
        .buttonStyle(.plain)
    }

    private func shortcutTile(_ title: String, icon: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                Text(title)
                    .font(.system(size: 11.5, weight: .medium))
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 52)
            .background(Color.white.opacity(0.10), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
    }

    private func scenePresetButton(title: String, icon: String, selected: Bool, action: @escaping () -> Void) -> some View {
        Button {
            StrataHaptics.selection()
            action()
        } label: {
            VStack(spacing: 4) {
                Image(systemName: icon)
                    .font(.system(size: 13, weight: .semibold))
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 44)
            .background(
                selected ? Color(red: 0.16, green: 0.49, blue: 1.0) : Color.white.opacity(0.10),
                in: RoundedRectangle(cornerRadius: 9, style: .continuous)
            )
            .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
    }
}

/// Shared crisp app icon thumbnail rendering real Windows 64×64 PNGs extracted via `IShellItemImageFactory`,
/// with a refined gradient initial badge fallback when no icon is available.
struct QuickAppIconThumb: View {
    let app: QuickAppInfo
    var size: CGFloat = 44

    var body: some View {
        if let b64 = app.iconPngB64,
           let data = Data(base64Encoded: b64),
           let uiImage = UIImage(data: data) {
            Image(uiImage: uiImage)
                .resizable()
                .interpolation(.high)
                .scaledToFit()
                .frame(width: size, height: size)
                .clipShape(RoundedRectangle(cornerRadius: size * 0.24, style: .continuous))
        } else {
            let initial = String(app.name.prefix(1)).uppercased()
            let hue = Double(abs(app.id.hashValue) % 360) / 360.0
            ZStack {
                RoundedRectangle(cornerRadius: size * 0.24, style: .continuous)
                    .fill(
                        LinearGradient(
                            colors: [
                                Color(hue: hue, saturation: 0.62, brightness: 0.78),
                                Color(hue: (hue + 0.08).truncatingRemainder(dividingBy: 1.0), saturation: 0.72, brightness: 0.54)
                            ],
                            startPoint: .topLeading,
                            endPoint: .bottomTrailing
                        )
                    )
                Text(initial.isEmpty ? "A" : initial)
                    .font(.system(size: size * 0.44, weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
            }
            .frame(width: size, height: size)
        }
    }
}
