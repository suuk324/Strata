import Photos
import SwiftUI
import UIKit

/// Strata v3.0 Remote Desktop Stream Session Screen:
/// - Zero legacy floatingControlBall dead code.
/// - Landscape / iPad: 4-item Liquid Glass Right Rail (`操作 / 键盘 / 显示桌面 / 展开所有窗口`) with 1-tap direct keyboard.
/// - Portrait: Floating Liquid Glass Bottom Dock (`R01b`) + bottom sheet Operation Drawer.
/// - Far-left minimal vertical translucent HUD (never overlaps right rail or keyboard).
/// - Mode-linked cursor visibility & dual mouse helpers (`屏幕触控` -> silhouette virtual mouse; `鼠标指针` -> floating circular L/R buttons).
struct StreamView: View {
    let host: SavedHost
    let initialPanel: LaunchPanel
    @ObservedObject var appState: AppState
    let onExit: () -> Void

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @Environment(\.scenePhase) private var scenePhase
    @StateObject private var session = LumaStreamSession()
    @StateObject private var profileStore = VirtualProfileStore()
    @StateObject private var surfaceBridge = StreamSurfaceBridge()
    @ObservedObject private var orientation = OrientationManager.shared
    @State private var pipManager = LumaPictureInPictureManager()

    @State private var hardwareInput: HardwareInputManager?
    @State private var showFileTransfer = false
    @State private var showRemoteTerminal = false
    @State private var initialPanelTriggered = false

    @State private var controlMode: TouchControlMode = .directTouch
    @State private var viewOnly = false
    @State private var fillScreen = false
    @State private var zoomScale: CGFloat = 1.0

    @State private var showControlCenter = false
    @State private var controlCenterPage: ControlSubpage? = nil
    @State private var rightRailCollapsed = false
    @State private var showStatsOverlay = true

    @State private var activeKeyboardMode: ActiveKeyboardMode = .hidden
    @State private var keyboardInsetHeight: CGFloat = 0
    @State private var showVirtualGamepad = false
    @State private var editVirtualGamepad = false
    @State private var virtualDragLocked = false

    @State private var selectedBitrateMbps: Double = 30
    @State private var selectedFps: UInt32 = 120
    @State private var privacyMode: String = "off"
    @State private var audioMutedLocal = false
    @State private var hostMuteEnabled = false

    @State private var sessionStartDate: Date? = nil
    @State private var elapsedSeconds: Int = 0
    @State private var noticeToast: String? = nil
    @State private var showRouteLogs = false

    private let hudClock = Timer.publish(every: 1.0, on: .main, in: .common).autoconnect()

    init(host: SavedHost, initialPanel: LaunchPanel = .desktop, appState: AppState, onExit: @escaping () -> Void) {
        self.host = host
        self.initialPanel = initialPanel
        self.appState = appState
        self.onExit = onExit
    }

    private var canControl: Bool {
        !viewOnly && scenePhase == .active && session.state == .streaming
    }

    private var keyboardSelection: Binding<ActiveKeyboardMode> {
        Binding(get: { activeKeyboardMode }, set: selectKeyboard)
    }

    private var effectiveKeyboardAvoidanceHeight: CGFloat {
        if activeKeyboardMode == .pcFull {
            return 248
        }
        return keyboardInsetHeight
    }

    private var shouldShowSilhouetteVirtualMouse: Bool {
        appState.preferences.showVirtualMouseButtons
            && controlMode == .directTouch
            && canControl
            && activeKeyboardMode == .hidden
            && !showControlCenter
            && !showVirtualGamepad
    }

    private var shouldShowFloatingMouseButtons: Bool {
        appState.preferences.showFloatingMouseButtons
            && controlMode == .trackpad
            && canControl
            && activeKeyboardMode == .hidden
            && !showControlCenter
            && !showVirtualGamepad
    }

    var body: some View {
        GeometryReader { geo in
            let isIphonePortrait = (hSizeClass == .compact && geo.size.height > geo.size.width)
            let safeInsets = geo.safeAreaInsets

            ZStack {
                Color.black.ignoresSafeArea()

                // System edge gesture deferral, home bar auto-hide & iPadOS FPS Pointer Lock
                SystemGestureAndPointerLockBridge(
                    pointerLocked: controlMode == .gameMouse
                        && canControl
                        && !showControlCenter
                        && activeKeyboardMode == .hidden,
                    onStageManagerWarning: {
                        showToast("台前调度小窗模式下系统限制鼠标锁定，请全屏使用游戏鼠标")
                    }
                )
                .frame(width: 1, height: 1)
                .allowsHitTesting(false)

                // Invisible Zero-Delay Native iOS IME Bridge (Mode A)
                NativeKeyboardBridgeView(
                    mode: keyboardSelection,
                    sendInput: session.sendInput,
                    onSendClipboard: {
                        guard canControl else { return }
                        session.sendClipboardFromiPad()
                        showToast("已将本机剪贴板同步到电脑")
                    },
                    onSendCtrlAltDel: { if canControl { session.sendCtrlAltDel() } },
                    onKeyboardHeightChanged: { h in
                        withAnimation(.easeOut(duration: 0.2)) {
                            keyboardInsetHeight = h
                        }
                    }
                )
                .frame(width: 1, height: 1)
                .allowsHitTesting(false)

                // Single persistent Metal Stream Surface across portrait <-> landscape rotations
                StreamSurfaceView(
                    session: session,
                    pipManager: pipManager,
                    bridge: surfaceBridge,
                    controlMode: $controlMode,
                    fillScreen: $fillScreen,
                    zoomScale: $zoomScale,
                    viewOnly: viewOnly || showControlCenter,
                    virtualDragLocked: virtualDragLocked,
                    applePencilPenEnabled: appState.preferences.applePencilPenEnabled,
                    pointerSensitivity: appState.preferences.pointerSensitivity,
                    cursorScale: appState.preferences.cursorScale,
                    naturalScrolling: appState.preferences.naturalScrolling,
                    smoothPacing: appState.preferences.framePacingMode == .smooth,
                    keyboardInsetHeight: effectiveKeyboardAvoidanceHeight,
                    onThreeFingerSwipeUp: {
                        StrataHaptics.light()
                        toggleDirectKeyboard()
                    },
                    onThreeFingerSwipeDown: {
                        StrataHaptics.light()
                        selectKeyboard(.hidden)
                    }
                )
                .ignoresSafeArea()

                // Far-Left Minimal Translucent Vertical HUD (matches UU screenshots 1-4)
                if showStatsOverlay && session.state == .streaming {
                    minimalVerticalHud
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .topLeading)
                        .padding(.leading, max(12, safeInsets.leading + 8))
                        .padding(.top, max(12, safeInsets.top + 8))
                        .allowsHitTesting(false)
                        .zIndex(5)
                }

                // Multi-Touch Game Keymap Overlay (`启用按键映射`)
                if showVirtualGamepad && session.state == .streaming && !viewOnly {
                    VirtualGamepadOverlayView(
                        store: profileStore,
                        editMode: $editVirtualGamepad,
                        sensitivity: appState.preferences.pointerSensitivity,
                        sendInput: session.sendInput
                    )
                    .zIndex(8)
                }

                // Dual Mouse Helper A: Silhouette Virtual Mouse (ONLY in `屏幕触控` mode)
                if shouldShowSilhouetteVirtualMouse {
                    VirtualMouseWidget(
                        session: session,
                        surfaceBridge: surfaceBridge,
                        canvasSize: geo.size,
                        onDragLockChanged: { locked in
                            virtualDragLocked = locked
                        }
                    )
                    .zIndex(10)
                }

                // Dual Mouse Helper B: Floating Circular Left/Right Buttons (ONLY in `鼠标指针` mode, UU Screenshot #3)
                if shouldShowFloatingMouseButtons {
                    FloatingMouseButtonsOverlay(
                        session: session,
                        canvasSize: geo.size,
                        onLeftHoldChanged: { held in
                            virtualDragLocked = held
                        }
                    )
                    .zIndex(10)
                }

                // Mode B: Professional Frosted Multi-Touch PC Full Keyboard
                if activeKeyboardMode == .pcFull {
                    VStack {
                        Spacer()
                        KeyboardShortcutBarView(
                            sendInput: session.sendInput,
                            onSendClipboard: {
                                guard canControl else { return }
                                session.sendClipboardFromiPad()
                                showToast("已同步剪贴板")
                            },
                            onSendCtrlAltDel: { if canControl { session.sendCtrlAltDel() } },
                            onSwitchToNativeIme: {
                                withAnimation(.easeInOut(duration: 0.16)) {
                                    selectKeyboard(.nativeIme)
                                }
                            },
                            onDismiss: {
                                withAnimation(.easeInOut(duration: 0.16)) {
                                    selectKeyboard(.hidden)
                                }
                            },
                            opacity: Binding(
                                get: { appState.preferences.pcKeyboardOpacity },
                                set: {
                                    appState.preferences.pcKeyboardOpacity = $0
                                    appState.savePreferences()
                                }
                            )
                        )
                        .padding(.bottom, max(8, safeInsets.bottom + 2))
                    }
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                    .zIndex(15)
                }

                // Non-Passthrough Backdrop Dimmer when Operation Drawer is expanded (tap closes drawer without clicking PC!)
                if showControlCenter {
                    Color.black.opacity(0.28)
                        .ignoresSafeArea()
                        .contentShape(Rectangle())
                        .onTapGesture {
                            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                                showControlCenter = false
                                controlCenterPage = nil
                            }
                        }
                        .zIndex(18)
                }

                // Streaming Chrome: Landscape Right Rail + Drawer OR Portrait Floating Bottom Dock + Sheet
                if session.state == .streaming {
                    if isIphonePortrait {
                        portraitChrome(safeInsets: safeInsets)
                            .zIndex(20)
                    } else {
                        landscapeChrome(safeInsets: safeInsets)
                            .zIndex(20)
                    }
                }

                // Connecting / Reconnecting / Failure Diagnostics
                if case .connecting(let msg) = session.state {
                    connectingTransitionView(statusMessage: msg)
                        .zIndex(30)
                } else if case .reconnecting(_, let msg) = session.state {
                    VStack {
                        HStack(spacing: 8) {
                            ProgressView().tint(.white).scaleEffect(0.8)
                            Text(msg).font(.caption.bold()).foregroundStyle(.white)
                        }
                        .padding(.horizontal, 16)
                        .padding(.vertical, 9)
                        .strataCapsuleGlass(tint: LumaTheme.brandBlue.opacity(0.65), dark: true)
                        .padding(.top, max(16, safeInsets.top + 8))
                        Spacer()
                    }
                    .transition(.move(edge: .top).combined(with: .opacity))
                    .zIndex(30)
                } else if case .failed(let err) = session.state {
                    errorDiagnosticCard(message: err)
                        .zIndex(30)
                }

                // Crisp Status Toast
                if let notice = noticeToast {
                    VStack {
                        Spacer()
                        Text(notice)
                            .font(.caption.bold())
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .strataCapsuleGlass(tint: Color.black.opacity(0.55), dark: true)
                            .padding(.bottom, max(26, safeInsets.bottom + (isIphonePortrait ? 78 : 18)))
                    }
                    .transition(.opacity)
                    .allowsHitTesting(false)
                    .zIndex(40)
                }
            }
            .onChange(of: geo.size) { _ in
                orientation.syncCurrentInterfaceOrientation()
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onReceive(hudClock) { _ in
            if session.state == .streaming, let start = sessionStartDate {
                elapsedSeconds = max(0, Int(Date().timeIntervalSince(start)))
            }
        }
        .onAppear {
            setupOnAppear()
        }
        .sheet(isPresented: $showFileTransfer) {
            FileTransferSheet(session: session)
        }
        .sheet(isPresented: $showRemoteTerminal) {
            RemoteTerminalSheet(session: session)
        }
        .onDisappear {
            cleanupOnDisappear()
        }
        .onChange(of: scenePhase) { phase in
            let inputEnabled = phase == .active && !viewOnly && session.state == .streaming
            setForegroundInputEnabled(inputEnabled)
            if phase == .active {
                session.handleForegroundResume()
                if inputEnabled && appState.preferences.autoClipboardSync {
                    session.sendClipboardFromiPad()
                }
            } else {
                selectKeyboard(.hidden)
                releaseAllControlState()
            }
        }
        .onChange(of: session.state) { newState in
            let inputEnabled = newState == .streaming && !viewOnly && scenePhase == .active
            setForegroundInputEnabled(inputEnabled)
            pipManager.setStreamReady(newState == .streaming)
            if newState == .streaming {
                if sessionStartDate == nil {
                    sessionStartDate = Date()
                    elapsedSeconds = 0
                }
                StrataHaptics.success()
                if inputEnabled && appState.preferences.autoClipboardSync {
                    session.sendClipboardFromiPad()
                }
                session.requestQuickLaunchApps()
                triggerInitialPanelIfNeeded()
            } else {
                selectKeyboard(.hidden)
                releaseAllControlState()
            }
        }
        .onChange(of: viewOnly) { locked in
            setForegroundInputEnabled(!locked && scenePhase == .active && session.state == .streaming)
            if locked {
                selectKeyboard(.hidden)
                releaseAllControlState()
            }
        }
        .onChange(of: controlMode) { mode in
            persistPerHostPreferences()
            if mode == .gameMouse {
                session.notifyGameModeImeEnglish()
            }
        }
        .onChange(of: fillScreen) { _ in persistPerHostPreferences() }
        .onChange(of: selectedBitrateMbps) { _ in persistPerHostPreferences() }
        .onChange(of: selectedFps) { _ in persistPerHostPreferences() }
        .onReceive(session.$issuedAuthToken.compactMap { $0 }) { token in
            appState.updateAuthToken(hostId: host.id, token: token)
        }
        .onReceive(session.$verifiedIdentityPubB64.compactMap { $0 }) { pub in
            appState.updatePinnedIdentity(hostId: host.id, pubB64: pub)
        }
        .onReceive(session.$latestThumbnailB64.compactMap { $0 }) { thumb in
            appState.updateThumbnail(hostId: host.id, jpegB64: thumb)
        }
        .onReceive(session.$quickApps) { apps in
            if !apps.isEmpty {
                appState.updateQuickApps(hostId: host.id, apps: apps)
            }
        }
        .onReceive(session.$latestHostNotice.compactMap { $0 }) { notice in
            showToast(notice)
        }
    }

    // MARK: - Landscape & iPad Chrome (Right 4-Item Rail + Left-Docked Scrollable Drawer)

    private func landscapeChrome(safeInsets: EdgeInsets) -> some View {
        HStack(spacing: 8) {
            Spacer(minLength: 0)

            // Scrollable Operation Drawer (docked seamlessly left of the Right Rail)
            if showControlCenter {
                operationDrawer(isPortraitSheet: false)
                    .padding(.vertical, max(10, safeInsets.top + 6))
                    .transition(.move(edge: .trailing).combined(with: .opacity))
            }

            // Right Narrow Rail (STRICTLY 4 ITEMS, NO EXTRA "收起" BUTTON — matches UU screenshots!)
            if rightRailCollapsed && !showControlCenter {
                Button {
                    StrataHaptics.light()
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.85)) {
                        rightRailCollapsed = false
                    }
                } label: {
                    Capsule()
                        .fill(Color.white.opacity(0.65))
                        .frame(width: 4.5, height: 54)
                        .padding(.horizontal, 8)
                        .padding(.vertical, 20)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .padding(.trailing, max(2, safeInsets.trailing))
            } else {
                VStack(spacing: 4) {
                    railActionButton(
                        icon: "slider.horizontal.3",
                        label: "操作",
                        active: showControlCenter
                    ) {
                        StrataHaptics.light()
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                            showControlCenter.toggle()
                            if !showControlCenter { controlCenterPage = nil }
                        }
                    }

                    // 1-TAP DIRECT KEYBOARD (NEVER opens a settings subpage!)
                    railActionButton(
                        icon: "keyboard",
                        label: "键盘",
                        active: activeKeyboardMode != .hidden
                    ) {
                        StrataHaptics.light()
                        if showControlCenter {
                            showControlCenter = false
                            controlCenterPage = nil
                        }
                        toggleDirectKeyboard()
                    }

                    railActionButton(
                        icon: "macwindow.on.rectangle",
                        label: "显示桌面",
                        active: false
                    ) {
                        StrataHaptics.light()
                        guard canControl else {
                            showToast("当前为仅观看模式")
                            return
                        }
                        session.sendShowDesktop()
                        showToast("已发送显示桌面 (Win+D)")
                    }

                    railActionButton(
                        icon: "square.grid.2x2",
                        label: "展开所有\n窗口",
                        active: false
                    ) {
                        StrataHaptics.light()
                        guard canControl else {
                            showToast("当前为仅观看模式")
                            return
                        }
                        session.sendTaskView()
                    }
                }
                .padding(.vertical, 10)
                .padding(.horizontal, 5)
                .frame(width: 64)
                .strataLiquidGlass(cornerRadius: 18, tint: Color.black.opacity(0.32), dark: true, shadowRadius: 14)
                .gesture(
                    DragGesture(minimumDistance: 24)
                        .onEnded { val in
                            if val.translation.width > 26 && !showControlCenter {
                                StrataHaptics.light()
                                withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                                    rightRailCollapsed = true
                                }
                            }
                        }
                )
                .padding(.trailing, max(8, safeInsets.trailing + 2))
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    private func railActionButton(icon: String, label: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 4) {
                Image(systemName: icon)
                    .font(.system(size: 18, weight: .semibold))
                Text(label)
                    .font(.system(size: 10, weight: .medium))
                    .multilineTextAlignment(.center)
                    .lineLimit(2)
                    .minimumScaleFactor(0.8)
            }
            .frame(width: 54, height: 58)
            .background(
                active ? Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.88) : Color.clear,
                in: RoundedRectangle(cornerRadius: 12, style: .continuous)
            )
            .foregroundStyle(active ? .white : .white.opacity(0.88))
        }
        .buttonStyle(.plain)
    }

    // MARK: - Portrait Chrome (`R01b` Floating Liquid Glass Bottom Dock + Sheet Drawer)

    private func portraitChrome(safeInsets: EdgeInsets) -> some View {
        VStack(spacing: 10) {
            Spacer(minLength: 0)

            if showControlCenter {
                operationDrawer(isPortraitSheet: true)
                    .padding(.horizontal, 10)
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            if activeKeyboardMode == .hidden {
                HStack(spacing: 6) {
                    dockButton(icon: "slider.horizontal.3", title: "操作", active: showControlCenter) {
                        StrataHaptics.light()
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                            showControlCenter.toggle()
                            if !showControlCenter { controlCenterPage = nil }
                        }
                    }
                    dockButton(icon: "keyboard", title: "键盘", active: activeKeyboardMode != .hidden) {
                        StrataHaptics.light()
                        showControlCenter = false
                        controlCenterPage = nil
                        toggleDirectKeyboard()
                    }
                    dockButton(icon: "macwindow.on.rectangle", title: "显示桌面", active: false) {
                        StrataHaptics.light()
                        if canControl {
                            session.sendShowDesktop()
                            showToast("已发送显示桌面 (Win+D)")
                        }
                    }
                    dockButton(icon: "square.grid.2x2", title: "所有窗口", active: false) {
                        StrataHaptics.light()
                        if canControl { session.sendTaskView() }
                    }
                }
                .padding(.horizontal, 10)
                .padding(.vertical, 7)
                .strataCapsuleGlass(tint: Color.black.opacity(0.36), dark: true, shadowRadius: 14)
                .padding(.horizontal, 16)
                .padding(.bottom, max(10, safeInsets.bottom + 2))
            }
        }
    }

    private func dockButton(icon: String, title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 3) {
                Image(systemName: icon)
                    .font(.system(size: 16, weight: .semibold))
                Text(title)
                    .font(.system(size: 10, weight: .medium))
                    .lineLimit(1)
            }
            .frame(maxWidth: .infinity)
            .frame(height: 44)
            .background(active ? Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.88) : Color.clear, in: Capsule())
            .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
    }

    private func operationDrawer(isPortraitSheet: Bool) -> some View {
        ControlCenterOverlay(
            session: session,
            appState: appState,
            profileStore: profileStore,
            orientation: orientation,
            isPresented: $showControlCenter,
            activePage: $controlCenterPage,
            controlMode: $controlMode,
            viewOnly: $viewOnly,
            fillScreen: $fillScreen,
            zoomScale: $zoomScale,
            showStatsOverlay: $showStatsOverlay,
            rightRailCollapsed: $rightRailCollapsed,
            activeKeyboardMode: keyboardSelection,
            showVirtualGamepad: $showVirtualGamepad,
            editVirtualGamepad: $editVirtualGamepad,
            selectedBitrateMbps: $selectedBitrateMbps,
            selectedFps: $selectedFps,
            privacyMode: $privacyMode,
            audioMutedLocal: $audioMutedLocal,
            hostMuteEnabled: $hostMuteEnabled,
            isPortraitSheet: isPortraitSheet,
            onDisconnect: { disconnectAndExit() },
            onOpenFileTransfer: { showFileTransfer = true },
            onOpenTerminal: { showRemoteTerminal = true },
            onTogglePiP: {
                if pipManager.isActive {
                    pipManager.stopPiP()
                } else if pipManager.isSupported {
                    pipManager.startPiP()
                } else {
                    showToast("当前设备不支持画中画小窗模式")
                }
            },
            onCaptureScreenshot: { saveLosslessScreenshot() },
            onResetZoom: { surfaceBridge.resetZoom() },
            onNotice: { showToast($0) }
        )
    }

    // MARK: - Far-Left Minimal Translucent Vertical HUD (Matches UU Screenshots 1-4)

    private var minimalVerticalHud: some View {
        let hrs = elapsedSeconds / 3600
        let mins = (elapsedSeconds % 3600) / 60
        let secs = elapsedSeconds % 60
        let clockStr = String(format: "%02d:%02d:%02d", hrs, mins, secs)
        let routeTag = session.activeRouteLabel.contains("中继") || session.activeRouteLabel.contains("TURN")
            ? "TURN 中继"
            : "UDP P2P"
        let bitrateStr = session.stats.bitrateMbps >= 1.0
            ? String(format: "%.1f Mbps", session.stats.bitrateMbps)
            : String(format: "%.1f Kbps", session.stats.bitrateMbps * 1000.0)
        let resShort: String = {
            let parts = session.stats.resolutionText.split(separator: "x")
            if parts.count == 2, let h = Int(parts[1]) {
                if h >= 2100 { return "4K" }
                if h >= 1400 { return "2K" }
                return "\(h)P"
            }
            return session.stats.resolutionText
        }()

        return VStack(alignment: .leading, spacing: 2) {
            Text(clockStr)
            Text(routeTag)
            Text("\(Int(session.stats.fps.rounded())) fps")
            Text(bitrateStr)
            Text("\(Int(session.stats.rttMs.rounded())) ms")
            Text(String(format: "%.1f ms dec", session.stats.decodeMs))
            Text(String(format: "%.1f%% loss", session.stats.lossPct))
            Text(resShort)
        }
        .font(.system(size: 10.5, weight: .medium, design: .monospaced))
        .foregroundStyle(.white.opacity(0.76))
        .padding(.horizontal, 8)
        .padding(.vertical, 6)
        .background(Color.black.opacity(0.32), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
    }

    // MARK: - Connecting & Failure Recovery Cards (Figma M04a / M04b)

    private func connectingTransitionView(statusMessage: String) -> some View {
        ZStack {
            if let b64 = host.thumbnailJpegB64,
               let data = Data(base64Encoded: b64),
               let uiImg = UIImage(data: data) {
                Image(uiImage: uiImg)
                    .resizable()
                    .scaledToFill()
                    .blur(radius: 26)
                    .overlay(Color.black.opacity(0.58))
                    .ignoresSafeArea()
            } else {
                Color(red: 0.06, green: 0.08, blue: 0.13).ignoresSafeArea()
            }

            VStack(spacing: 18) {
                Image("LaunchIcon")
                    .resizable()
                    .aspectRatio(contentMode: .fit)
                    .frame(width: 56, height: 56)
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .shadow(color: LumaTheme.brandBlue.opacity(0.45), radius: 14)

                VStack(spacing: 4) {
                    Text("正在连接 \(host.name)")
                        .font(.headline)
                        .foregroundStyle(.white)
                    Text(statusMessage)
                        .font(.caption)
                        .foregroundStyle(.white.opacity(0.72))
                        .multilineTextAlignment(.center)
                }

                VStack(alignment: .leading, spacing: 9) {
                    connectStepRow(stage: .routeDiscovery, title: "探测局域网 / IPv6 / 外网最佳线路")
                    connectStepRow(stage: .handshake, title: "建立端到端加密安全通道")
                    connectStepRow(stage: .verifying, title: "校验电脑身份指纹与授权")
                    connectStepRow(stage: .startingStream, title: "已授权，等待电脑启动串流")
                    connectStepRow(stage: .waitingForFirstFrame, title: "等待首帧画面")
                }
                .padding(14)
                .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 14, style: .continuous))

                if !session.routeProbeLog.isEmpty {
                    VStack(alignment: .leading, spacing: 3) {
                        ForEach(Array(session.routeProbeLog.suffix(3)), id: \.self) { line in
                            Text(line)
                                .font(.system(size: 10.5, design: .monospaced))
                                .foregroundStyle(.white.opacity(0.66))
                                .lineLimit(1)
                                .truncationMode(.tail)
                                .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                    .padding(.horizontal, 10)
                    .padding(.vertical, 7)
                    .background(Color.white.opacity(0.05), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                }

                Button("取消连接") {
                    disconnectAndExit()
                }
                .font(.subheadline.weight(.medium))
                .foregroundStyle(.white.opacity(0.78))
            }
            .padding(24)
            .frame(maxWidth: 340)
            .strataLiquidGlass(cornerRadius: 24, tint: Color.black.opacity(0.28), dark: true, shadowRadius: 24)
            .environment(\.colorScheme, .dark)
        }
    }

    private func connectStepRow(stage: ConnectStage, title: String) -> some View {
        let cur = session.connectStage.rawValue
        let mine = stage.rawValue
        return HStack(spacing: 10) {
            if cur > mine {
                Image(systemName: "checkmark.circle.fill")
                    .foregroundStyle(LumaTheme.onlineGreen)
                    .font(.system(size: 14))
            } else if cur == mine {
                ProgressView()
                    .tint(LumaTheme.brandCyan)
                    .scaleEffect(0.75)
                    .frame(width: 14, height: 14)
            } else {
                Circle()
                    .stroke(Color.white.opacity(0.28), lineWidth: 1.5)
                    .frame(width: 13, height: 13)
            }
            Text(title)
                .font(.caption)
                .foregroundStyle(cur >= mine ? .white : .white.opacity(0.45))
        }
    }

    private func errorDiagnosticCard(message: String) -> some View {
        VStack(spacing: 15) {
            Image(systemName: "wifi.exclamationmark")
                .font(.system(size: 36))
                .foregroundStyle(LumaTheme.warnAmber)

            Text("未能连接到 \(host.name)")
                .font(.headline)
                .foregroundStyle(.white)

            Text(message)
                .font(.caption)
                .foregroundStyle(.white.opacity(0.82))
                .multilineTextAlignment(.center)

            if let hint = session.wanDiagnosticHint {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "network.badge.shield.half.filled")
                        .foregroundStyle(LumaTheme.warnAmber)
                        .font(.subheadline)
                    Text(hint)
                        .font(.caption2)
                        .foregroundStyle(.white.opacity(0.9))
                        .multilineTextAlignment(.leading)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(LumaTheme.warnAmber.opacity(0.16), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
            }

            VStack(alignment: .leading, spacing: 6) {
                Text("快速排查建议：")
                    .font(.caption.bold())
                    .foregroundStyle(.white.opacity(0.9))
                Text("• 确认电脑端「Strata 叠境」已运行且处于在线状态")
                Text("• 确认本机已在 iOS 设置中允许「本地网络」权限")
                Text("• 外网直连受限时，请检查电脑端是否已配置自定义 TURN 中继")
            }
            .font(.caption2)
            .foregroundStyle(.white.opacity(0.74))
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

            if !session.routeProbeLog.isEmpty {
                DisclosureGroup("查看线路探测明细（\(session.routeProbeLog.count) 条）", isExpanded: $showRouteLogs) {
                    ScrollView {
                        VStack(alignment: .leading, spacing: 3) {
                            ForEach(session.routeProbeLog, id: \.self) { line in
                                Text(line)
                                    .font(.system(size: 10, design: .monospaced))
                                    .foregroundStyle(.white.opacity(0.75))
                                    .frame(maxWidth: .infinity, alignment: .leading)
                            }
                        }
                    }
                    .frame(maxHeight: 92)
                    Button("复制线路诊断") {
                        UIPasteboard.general.string = session.routeProbeLog.joined(separator: "\n")
                        StrataHaptics.success()
                        showToast("已复制线路诊断")
                    }
                    .padding(.top, 4)
                }
                .font(.caption2)
                .foregroundStyle(.white.opacity(0.85))
                .padding(.horizontal, 10)
                .padding(.vertical, 6)
                .background(Color.white.opacity(0.06), in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            }

            VStack(spacing: 8) {
                Button {
                    StrataHaptics.light()
                    startSession()
                } label: {
                    Text("重试连接")
                        .font(.subheadline.bold())
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 11)
                        .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                        .foregroundStyle(.white)
                }

                HStack(spacing: 8) {
                    Button {
                        if let url = URL(string: UIApplication.openSettingsURLString) {
                            UIApplication.shared.open(url)
                        }
                    } label: {
                        Text("去系统设置")
                            .font(.caption.bold())
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                            .foregroundStyle(.white)
                    }

                    Button {
                        disconnectAndExit()
                    } label: {
                        Text("返回设备列表")
                            .font(.caption.bold())
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 10)
                            .background(Color.white.opacity(0.12), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                            .foregroundStyle(.white)
                    }
                }
            }
        }
        .padding(22)
        .frame(maxWidth: 356)
        .strataLiquidGlass(cornerRadius: 22, tint: Color.black.opacity(0.32), dark: true, shadowRadius: 24)
        .environment(\.colorScheme, .dark)
    }

    // MARK: - Session Lifecycle & Helpers

    private func setupOnAppear() {
        orientation.onOrientationDenied = { msg in showToast(msg) }
        orientation.enterStream(preferredMode: appState.preferences.streamOrientationMode)
        restorePerHostPreferences()

        pipManager.onPiPError = { msg in showToast(msg) }
        pipManager.onRestoreInterface = {
            guard appState.activeHost?.id == host.id, session.state == .streaming else { return false }
            selectKeyboard(.hidden)
            releaseAllControlState()
            showControlCenter = false
            showFileTransfer = false
            showRemoteTerminal = false
            orientation.syncCurrentInterfaceOrientation()
            return true
        }
        pipManager.onPiPStateChanged = { active in
            if active { showToast("已进入系统画中画小窗") }
        }
        if initialPanel == .viewOnly {
            viewOnly = true
        }
        startSession()

        let hw = HardwareInputManager { [weak session] events in
            session?.sendInput(events)
        }
        hw.fnMapsToEsc = appState.preferences.fnMapsToEsc
        hw.cmdMapsToWin = appState.preferences.cmdMapsToWin
        hw.gyroAimEnabled = appState.preferences.gyroAimEnabled
        hw.gyroSensitivity = appState.preferences.gyroSensitivity
        hw.onToggleControlCenter = {
            StrataHaptics.light()
            withAnimation(.spring(response: 0.24, dampingFraction: 0.88)) {
                showControlCenter.toggle()
            }
        }
        hardwareInput = hw
        setForegroundInputEnabled(canControl)
        session.onGamepadHaptics = { [weak hw] l, r in
            hw?.playRumble(leftMotor: l, rightMotor: r)
        }
    }

    private func cleanupOnDisappear() {
        setForegroundInputEnabled(false)
        pipManager.setStreamReady(false)
        pipManager.onRestoreInterface = nil
        pipManager.onPiPError = nil
        pipManager.onPiPStateChanged = nil
        selectKeyboard(.hidden)
        releaseAllControlState()
        session.setMicUplinkEnabled(false)
        session.disconnect()
        orientation.exitStream()
    }

    private func triggerInitialPanelIfNeeded() {
        guard !initialPanelTriggered else { return }
        initialPanelTriggered = true
        switch initialPanel {
        case .files:
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { showFileTransfer = true }
        case .terminal:
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { showRemoteTerminal = true }
        case .launchApp(let app):
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) {
                session.launchQuickApp(app)
                showToast("正在启动「\(app.name)」")
            }
        case .viewOnly:
            showToast("已进入仅观看防误触模式")
        case .desktop:
            break
        }
    }

    private func toggleDirectKeyboard() {
        guard canControl else {
            showToast("当前为仅观看模式，无法输入键盘")
            return
        }
        withAnimation(.easeInOut(duration: 0.16)) {
            if activeKeyboardMode == .hidden {
                selectKeyboard(.nativeIme)
            } else {
                selectKeyboard(.hidden)
            }
        }
    }

    private func selectKeyboard(_ next: ActiveKeyboardMode) {
        let target = canControl ? next : .hidden
        activeKeyboardMode = target
        if target == .hidden {
            keyboardInsetHeight = 0
        }
    }

    private func setForegroundInputEnabled(_ enabled: Bool) {
        session.setLocalInputEnabled(enabled)
        if enabled {
            hardwareInput?.start()
        } else {
            hardwareInput?.stop()
        }
    }

    private func releaseAllControlState() {
        surfaceBridge.releaseAllActiveInputs()
        if virtualDragLocked {
            virtualDragLocked = false
            session.sendReliableReleases([.mouseButton(button: 1, down: false)])
        }
    }

    private func restorePerHostPreferences() {
        showStatsOverlay = appState.preferences.showStatsOverlay
        selectedBitrateMbps = max(2, Double(appState.preferences.bitrateKbps) / 1000.0)
        selectedFps = appState.preferences.fps
        if let savedDefault = TouchControlMode.fromSavedRaw(appState.preferences.defaultControlModeRaw) {
            controlMode = savedDefault
        }
        if let perHost = appState.preferences.perHostPreferences[host.id] {
            if let raw = perHost.controlModeRaw, let m = TouchControlMode.fromSavedRaw(raw) {
                controlMode = m
            }
            if let br = perHost.bitrateMbps { selectedBitrateMbps = br }
            if let fps = perHost.fps { selectedFps = fps }
            if let fill = perHost.fillScreen { fillScreen = fill }
        }
    }

    private func persistPerHostPreferences() {
        appState.updatePerHostPreference(hostId: host.id) { pref in
            pref.controlModeRaw = controlMode.rawValue
            pref.bitrateMbps = selectedBitrateMbps
            pref.fps = selectedFps
            pref.fillScreen = fillScreen
        }
    }

    private func saveLosslessScreenshot() {
        guard let img = surfaceBridge.captureScreenshot() else {
            showToast("当前暂无画面可截取")
            return
        }
        PHPhotoLibrary.requestAuthorization(for: .addOnly) { status in
            guard status == .authorized || status == .limited else {
                DispatchQueue.main.async { showToast("请在系统设置中允许「添加照片」权限") }
                return
            }
            PHPhotoLibrary.shared().performChanges({
                PHAssetChangeRequest.creationRequestForAsset(from: img)
            }) { ok, _ in
                DispatchQueue.main.async {
                    if ok {
                        StrataHaptics.success()
                        showToast("无损远程桌面截图已保存到相册")
                    } else {
                        showToast("保存截图失败，请重试")
                    }
                }
            }
        }
    }

    private func disconnectAndExit() {
        setForegroundInputEnabled(false)
        releaseAllControlState()
        session.setMicUplinkEnabled(false)
        session.disconnect()
        onExit()
    }

    private func showToast(_ text: String) {
        withAnimation { noticeToast = text }
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.2) {
            withAnimation {
                if noticeToast == text { noticeToast = nil }
            }
        }
    }

    private func startSession() {
        let req = StartStreamRequest(
            displayIndex: 0,
            codec: appState.preferences.codec,
            width: 0,
            height: 0,
            fps: selectedFps,
            bitrateKbps: UInt32(selectedBitrateMbps * 1000),
            audioCodec: appState.preferences.audioCodec,
            fecEnabled: appState.preferences.fecEnabled,
            fullRangeSdr: appState.preferences.fullRangeSdr,
            hdr10: appState.preferences.hdrEnabled,
            yuv444: appState.preferences.trueColor444 && !appState.preferences.hdrEnabled,
            hardwareCursor: appState.preferences.hardwareCursor
        )
        session.connect(
            hostIp: host.hostIp,
            port: host.mediaPort,
            candidateIps: host.allCandidateEndpoints,
            deviceCode: host.deviceCode,
            clientId: appState.clientId,
            clientName: appState.clientName,
            platform: appState.platformName,
            pin: host.lastPin,
            authToken: host.authToken,
            pinnedIdentityPubB64: host.pinnedIdentityPubB64,
            streamConfig: req
        )
    }
}
