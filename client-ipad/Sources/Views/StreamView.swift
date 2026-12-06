import Photos
import SwiftUI
import UIKit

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
    @State private var controlMode: TouchControlMode = .trackpad
    @State private var viewOnly = false
    @State private var fillScreen = false
    @State private var zoomScale: CGFloat = 1.0

    @State private var showControlCenter = false
    @State private var controlCenterPage: ControlSubpage?
    @State private var rightRailCollapsed = false
    @State private var showStatsOverlay = true
    @State private var showExpandedMetrics = false
    @State private var hideBallInFullscreen = false
    @State private var ballIsDimmed = false
    @State private var ballDimTask: DispatchWorkItem?

    @State private var activeKeyboardMode: ActiveKeyboardMode = .hidden
    @State private var keyboardInsetHeight: CGFloat = 0
    @State private var showVirtualGamepad = false
    @State private var editVirtualGamepad = false
    @State private var showPortraitTrackpadDrawer = false
    @State private var virtualDragLocked = false
    @State private var virtualMousePosition = CGPoint(x: 240, y: 240)
    @State private var virtualMouseNorm = CGPoint(
        x: UserDefaults.standard.object(forKey: "strata_vmouse_nx") as? Double ?? 0.84,
        y: UserDefaults.standard.object(forKey: "strata_vmouse_ny") as? Double ?? 0.78
    )
    @State private var virtualMousePositioned = false

    @State private var ballPosition = CGPoint(x: 42, y: 120)
    @State private var ballHasBeenPositioned = false
    @State private var selectedBitrateMbps: Double = 30
    @State private var selectedFps: UInt32 = 120
    @State private var privacyMode: String = "off"
    @State private var audioMutedLocal = false
    @State private var hostMuteEnabled = false

    // Real-time RTT sparkline history (last 30 samples)
    @State private var rttHistory: [Double] = []
    @State private var noticeToast: String?
    @State private var showRouteLogs = false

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

    private var virtualMouseUnavailableReason: String? {
        if viewOnly { return "退出仅观看后显示虚拟鼠标" }
        if controlMode == .gameMouse { return "切换到屏幕触控或鼠标指针后显示虚拟鼠标" }
        if controlMode == .tabletTouch { return "退出平板触控模式后显示虚拟鼠标" }
        if activeKeyboardMode != .hidden { return "收起键盘后显示虚拟鼠标" }
        if showPortraitTrackpadDrawer { return "收起竖屏触控板后显示虚拟鼠标" }
        if session.state != .streaming || scenePhase != .active { return "返回远程桌面后显示虚拟鼠标" }
        return nil
    }

    var body: some View {
        GeometryReader { geo in
            let isIphonePortrait = (hSizeClass == .compact && geo.size.height > geo.size.width)
            let safeInsets = geo.safeAreaInsets
            let clampedBall = clampBallPosition(ballPosition, in: geo.size, safe: safeInsets)

            ZStack {
                Color.black.ignoresSafeArea()

                // Invisible zero-delay iOS Native IME Bridge (Mode A)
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

                // Single persistent StreamSurfaceView across portrait <-> landscape rotations (never destroys Metal/PiP)
                unifiedSurfaceAndChrome(geo: geo, isPortrait: isIphonePortrait, clampedBall: clampedBall)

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

                // Draggable Frosted Virtual Mouse Silhouette Widget (UU Remote 4.0 Parity)
                if appState.preferences.showVirtualMouseButtons
                    && virtualMouseUnavailableReason == nil
                    && !showControlCenter
                {
                    VirtualMouseWidget(
                        dragLocked: $virtualDragLocked,
                        position: $virtualMousePosition,
                        bounds: geo.size,
                        safeInsets: safeInsets,
                        pointerSensitivity: appState.preferences.pointerSensitivity,
                        naturalScrolling: appState.preferences.naturalScrolling,
                        onMouseEvent: session.sendInput,
                        onPositionCommit: { pos in
                            guard geo.size.width > 1, geo.size.height > 1 else { return }
                            let nx = max(0.05, min(0.95, Double(pos.x / geo.size.width)))
                            let ny = max(0.08, min(0.92, Double(pos.y / geo.size.height)))
                            virtualMouseNorm = CGPoint(x: nx, y: ny)
                            UserDefaults.standard.set(nx, forKey: "strata_vmouse_nx")
                            UserDefaults.standard.set(ny, forKey: "strata_vmouse_ny")
                        },
                        onClose: {
                            appState.preferences.showVirtualMouseButtons = false
                            appState.savePreferences()
                        }
                    )
                    .onAppear {
                        if !virtualMousePositioned {
                            virtualMousePositioned = true
                            virtualMousePosition = CGPoint(
                                x: max(92, min(geo.size.width - 92, geo.size.width * virtualMouseNorm.x)),
                                y: max(112, min(geo.size.height - (isIphonePortrait ? 180 : 112), geo.size.height * virtualMouseNorm.y))
                            )
                        }
                    }
                    .zIndex(12)
                }

                // Native iPadOS/iOS Edge Gesture Deferral + FPS Pointer Lock bridge
                SystemGestureAndPointerLockBridge(
                    pointerLocked: canControl && controlMode == .gameMouse && !showControlCenter,
                    onStageManagerWarning: {
                        showToast("请将 App 全屏展开以启用 FPS 鼠标锁定（台前调度窗口受系统限制）")
                    }
                )
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)

                // UU-Parity Compact Two-Layer Glassmorphism Floating Menu
                if showControlCenter {
                    ControlCenterOverlay(
                        host: host,
                        session: session,
                        appState: appState,
                        profileStore: profileStore,
                        orientation: orientation,
                        isPresented: $showControlCenter,
                        activeSubpage: $controlCenterPage,
                        controlMode: $controlMode,
                        viewOnly: Binding(
                            get: { viewOnly },
                            set: { enabled in
                                viewOnly = enabled
                                setForegroundInputEnabled(!enabled && scenePhase == .active && session.state == .streaming)
                                if enabled {
                                    releaseVirtualDrag()
                                    selectKeyboard(.hidden)
                                    showPortraitTrackpadDrawer = false
                                }
                            }
                        ),
                        fillScreen: $fillScreen,
                        zoomScale: $zoomScale,
                        showStatsOverlay: $showStatsOverlay,
                        hideBallInFullscreen: $hideBallInFullscreen,
                        activeKeyboardMode: keyboardSelection,
                        showPortraitTrackpadDrawer: $showPortraitTrackpadDrawer,
                        showVirtualGamepad: $showVirtualGamepad,
                        editVirtualGamepad: $editVirtualGamepad,
                        selectedBitrateMbps: $selectedBitrateMbps,
                        selectedFps: $selectedFps,
                        privacyMode: $privacyMode,
                        audioMutedLocal: $audioMutedLocal,
                        hostMuteEnabled: $hostMuteEnabled,
                        anchorOnRight: (geo.size.width >= geo.size.height) || clampedBall.x > geo.size.width * 0.5,
                        isIphonePortrait: isIphonePortrait,
                        virtualMouseUnavailableReason: virtualMouseUnavailableReason,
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
                    .zIndex(20)
                }

                // 4-Step Blurred Connecting Screen / Reconnecting Pill / Actionable Error Diagnostics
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
                        .background(LumaTheme.brandBlue.opacity(0.92), in: Capsule())
                        .padding(.top, max(16, safeInsets.top + 8))
                        Spacer()
                    }
                    .transition(.move(edge: .top).combined(with: .opacity))
                    .zIndex(30)
                } else if case .failed(let err) = session.state {
                    errorDiagnosticCard(message: err)
                        .zIndex(30)
                }

                if let notice = noticeToast {
                    VStack {
                        Spacer()
                        Text(notice)
                            .font(.caption.bold())
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .background(Color.black.opacity(0.84), in: Capsule())
                            .padding(.bottom, max(28, safeInsets.bottom + (isIphonePortrait ? 64 : 18)))
                    }
                    .transition(.opacity)
                    .zIndex(40)
                }
            }
            .onChange(of: geo.size) { newSize in
                orientation.syncCurrentInterfaceOrientation()
                if !ballHasBeenPositioned {
                    ballPosition = CGPoint(x: max(36, safeInsets.leading + 30), y: max(96, safeInsets.top + 70))
                    ballHasBeenPositioned = true
                } else {
                    ballPosition = clampBallPosition(ballPosition, in: newSize, safe: safeInsets)
                }
                if virtualMousePositioned, newSize.width > 1, newSize.height > 1 {
                    virtualMousePosition = CGPoint(
                        x: max(84, min(newSize.width - 84, newSize.width * virtualMouseNorm.x)),
                        y: max(88, min(newSize.height - (newSize.height > newSize.width ? 156 : 96), newSize.height * virtualMouseNorm.y))
                    )
                }
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onAppear {
            orientation.onOrientationDenied = { msg in showToast(msg) }
            orientation.enterStream(preferredMode: appState.preferences.streamOrientationMode)
            restorePerHostPreferences()
            pipManager.onPiPError = { msg in showToast(msg) }
            pipManager.onRestoreInterface = {
                guard appState.activeHost?.id == host.id, session.state == .streaming else { return false }
                selectKeyboard(.hidden)
                releaseVirtualDrag()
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
            scheduleBallAutoDim()
            let hw = HardwareInputManager { [weak session] events in
                session?.sendInput(events)
            }
            hw.fnMapsToEsc = appState.preferences.fnMapsToEsc
            hw.cmdMapsToWin = appState.preferences.cmdMapsToWin
            hw.gyroAimEnabled = appState.preferences.gyroAimEnabled
            hw.gyroSensitivity = appState.preferences.gyroSensitivity
            hw.onToggleControlCenter = {
                StrataHaptics.light()
                openControlCenter()
            }
            hardwareInput = hw
            setForegroundInputEnabled(canControl)
            session.onGamepadHaptics = { [weak hw] l, r in
                hw?.playRumble(leftMotor: l, rightMotor: r)
            }
        }
        .sheet(isPresented: $showFileTransfer) {
            FileTransferSheet(session: session)
        }
        .sheet(isPresented: $showRemoteTerminal) {
            RemoteTerminalSheet(session: session)
        }
        .onDisappear {
            setForegroundInputEnabled(false)
            pipManager.setStreamReady(false)
            pipManager.onRestoreInterface = nil
            pipManager.onPiPError = nil
            pipManager.onPiPStateChanged = nil
            ballDimTask?.cancel()
            selectKeyboard(.hidden)
            releaseVirtualDrag()
            session.disconnect()
            orientation.exitStream()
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
                releaseVirtualDrag()
            }
        }
        .onChange(of: session.state) { newState in
            let inputEnabled = newState == .streaming && !viewOnly && scenePhase == .active
            setForegroundInputEnabled(inputEnabled)
            pipManager.setStreamReady(newState == .streaming)
            if newState == .streaming {
                StrataHaptics.success()
                if inputEnabled && appState.preferences.autoClipboardSync {
                    session.sendClipboardFromiPad()
                }
                session.requestQuickLaunchApps()
                if !initialPanelTriggered {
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
            } else {
                selectKeyboard(.hidden)
                releaseVirtualDrag()
            }
        }
        .onChange(of: orientation.isLandscape) { _ in
            selectKeyboard(.hidden)
            releaseVirtualDrag()
            showPortraitTrackpadDrawer = false
        }
        .onChange(of: session.stats.rttMs) { rtt in
            guard rtt > 0 else { return }
            rttHistory.append(rtt)
            if rttHistory.count > 30 {
                rttHistory.removeFirst(rttHistory.count - 30)
            }
        }
        .onChange(of: session.issuedAuthToken) { newToken in
            if let token = newToken {
                appState.updateAuthToken(hostId: host.id, token: token)
            }
        }
        .onChange(of: session.verifiedIdentityPubB64) { pubB64 in
            if let pubB64 = pubB64 {
                appState.updatePinnedIdentity(hostId: host.id, pubB64: pubB64)
            }
        }
        .onChange(of: session.quickApps) { apps in
            if !apps.isEmpty {
                appState.updateQuickApps(hostId: host.id, apps: apps)
            }
        }
        .onChange(of: session.latestHostNotice) { msg in
            if let msg = msg, !msg.isEmpty {
                showToast(msg)
            }
        }
        .onChange(of: showVirtualGamepad) { enabled in
            if enabled { session.notifyGameModeImeEnglish() }
        }
        .onChange(of: controlMode) { mode in
            if mode == .gameMouse { session.notifyGameModeImeEnglish() }
            releaseVirtualDrag()
            if mode != .trackpad { showPortraitTrackpadDrawer = false }
        }
        .onChange(of: appState.preferences.gyroAimEnabled) { enabled in
            hardwareInput?.gyroAimEnabled = enabled
        }
        .onChange(of: appState.preferences.fnMapsToEsc) { enabled in
            hardwareInput?.fnMapsToEsc = enabled
        }
        .onChange(of: appState.preferences.cmdMapsToWin) { enabled in
            hardwareInput?.cmdMapsToWin = enabled
        }
        .onChange(of: appState.preferences.autoDimFloatingBall) { _ in
            scheduleBallAutoDim()
        }
        .onChange(of: session.latestThumbnailB64) { b64 in
            if let b64 = b64 {
                appState.updateThumbnail(hostId: host.id, jpegB64: b64)
            }
        }
    }

    private func disconnectAndExit() {
        setForegroundInputEnabled(false)
        pipManager.setStreamReady(false)
        selectKeyboard(.hidden)
        releaseVirtualDrag()
        session.disconnect()
        orientation.exitStream()
        onExit()
    }

    private func openControlCenter(_ page: ControlSubpage? = nil) {
        withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
            controlCenterPage = page
            showControlCenter = page != nil || !showControlCenter
        }
    }

    private func selectKeyboard(_ mode: ActiveKeyboardMode) {
        guard mode == .hidden || canControl else { return }
        if mode != .hidden {
            showPortraitTrackpadDrawer = false
            releaseVirtualDrag()
        }
        if mode != .nativeIme { keyboardInsetHeight = 0 }
        hardwareInput?.capturesKeyboard = mode != .nativeIme
        activeKeyboardMode = mode
    }

    private func setForegroundInputEnabled(_ enabled: Bool) {
        session.setLocalInputEnabled(enabled)
        if enabled {
            hardwareInput?.start()
        } else {
            hardwareInput?.stop()
        }
    }

    private func releaseVirtualDrag() {
        guard virtualDragLocked else { return }
        virtualDragLocked = false
        session.sendInput([.mouseButton(button: 1, down: false)])
    }

    private func clampBallPosition(_ raw: CGPoint, in size: CGSize, safe: EdgeInsets) -> CGPoint {
        let minX = max(28, safe.leading + 24)
        let maxX = max(minX, size.width - max(28, safe.trailing + 24))
        let minY = max(36, safe.top + 28)
        let maxY = max(minY, size.height - max(36, safe.bottom + 28))
        return CGPoint(
            x: max(minX, min(maxX, raw.x)),
            y: max(minY, min(maxY, raw.y))
        )
    }

    private func restorePerHostPreferences() {
        let perHost = appState.preferences.perHostPreferences[host.id]
        selectedBitrateMbps = perHost?.bitrateMbps ?? (Double(appState.preferences.bitrateKbps) / 1000.0)
        selectedFps = perHost?.fps ?? appState.preferences.fps
        fillScreen = perHost?.fillScreen ?? false
        if let raw = perHost?.controlModeRaw,
           let matched = TouchControlMode.fromSavedRaw(raw) {
            controlMode = matched
        } else if let def = TouchControlMode.fromSavedRaw(appState.preferences.defaultControlModeRaw) {
            controlMode = def
        }
        if let profName = perHost?.keymapProfileName,
           let idx = profileStore.profiles.firstIndex(where: { $0.name == profName }) {
            profileStore.selectedIndex = idx
        }
        showStatsOverlay = appState.preferences.showStatsOverlay
        hideBallInFullscreen = appState.preferences.hideBallInFullscreen
    }

    private func scheduleBallAutoDim() {
        ballDimTask?.cancel()
        ballIsDimmed = false
        guard appState.preferences.autoDimFloatingBall else { return }
        let work = DispatchWorkItem {
            if !showControlCenter {
                withAnimation(.easeInOut(duration: 0.35)) {
                    ballIsDimmed = true
                }
            }
        }
        ballDimTask = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 3.0, execute: work)
    }

    // MARK: - Unified Persistent Metal Surface + Adaptive Portrait / Fullscreen Chrome
    private func unifiedSurfaceAndChrome(geo: GeometryProxy, isPortrait: Bool, clampedBall: CGPoint) -> some View {
        let safe = geo.safeAreaInsets
        return VStack(spacing: 0) {
            ZStack(alignment: .top) {
                StreamSurfaceView(
                    session: session,
                    pipManager: pipManager,
                    bridge: surfaceBridge,
                    controlMode: $controlMode,
                    fillScreen: $fillScreen,
                    zoomScale: $zoomScale,
                    viewOnly: !canControl || showControlCenter,
                    virtualDragLocked: virtualDragLocked,
                    pointerSensitivity: appState.preferences.pointerSensitivity,
                    cursorScale: appState.preferences.cursorScale,
                    naturalScrolling: appState.preferences.naturalScrolling,
                    smoothPacing: appState.preferences.framePacingMode == .smooth,
                    keyboardInsetHeight: activeKeyboardMode == .nativeIme ? keyboardInsetHeight : 0,
                    onThreeFingerSwipeUp: {
                        withAnimation {
                            selectKeyboard(activeKeyboardMode == .hidden ? .nativeIme : .hidden)
                        }
                    },
                    onThreeFingerSwipeDown: {
                        withAnimation { selectKeyboard(.hidden) }
                    }
                )
                .ignoresSafeArea()

                if isPortrait {
                    // Minimal Translucent Top Status Bar (respects Dynamic Island safe area)
                    HStack(spacing: 8) {
                        Button {
                            disconnectAndExit()
                        } label: {
                            Image(systemName: "power")
                                .font(.system(size: 14, weight: .bold))
                                .foregroundStyle(.white)
                                .frame(width: 34, height: 34)
                                .background(Color.black.opacity(0.55), in: Circle())
                                .frame(width: 44, height: 44)
                                .contentShape(Rectangle())
                        }
                        .accessibilityLabel("断开远程连接")

                        if showStatsOverlay {
                            telemetryPill
                        }

                        Spacer()

                        if zoomScale > 1.05 {
                            Button {
                                StrataHaptics.light()
                                surfaceBridge.resetZoom()
                            } label: {
                                Text(String(format: "%.1fx 复原", zoomScale))
                                    .font(.system(size: 10.5, weight: .bold))
                                    .foregroundStyle(.white)
                                    .padding(.horizontal, 9)
                                    .padding(.vertical, 5)
                                    .background(LumaTheme.brandBlue.opacity(0.85), in: Capsule())
                            }
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.top, max(8, safe.top + 2))
                } else {
                    if showVirtualGamepad && canControl {
                        VirtualGamepadOverlayView(
                            store: profileStore,
                            editMode: $editVirtualGamepad,
                            sensitivity: appState.preferences.pointerSensitivity,
                            sendInput: session.sendInput
                        )
                        .ignoresSafeArea()
                    }

                    if showStatsOverlay && session.state == .streaming {
                        VStack(alignment: .trailing, spacing: 8) {
                            HStack(spacing: 8) {
                                Spacer()
                                if zoomScale > 1.05 {
                                    Button {
                                        StrataHaptics.light()
                                        surfaceBridge.resetZoom()
                                    } label: {
                                        Label(String(format: "%.1fx 复原", zoomScale), systemImage: "arrow.down.right.and.arrow.up.left")
                                            .font(.system(size: 10.5, weight: .bold))
                                            .foregroundStyle(.white)
                                            .padding(.horizontal, 10)
                                            .padding(.vertical, 5.5)
                                            .background(LumaTheme.brandBlue.opacity(0.86), in: Capsule())
                                    }
                                }
                                telemetryPill
                                    .onTapGesture {
                                        StrataHaptics.light()
                                        withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) {
                                            showExpandedMetrics.toggle()
                                        }
                                    }
                            }
                            .padding(.top, max(10, safe.top + 4))
                            .padding(.trailing, max(14, safe.trailing + 8))

                            if showExpandedMetrics {
                                HStack {
                                    Spacer()
                                    expandedSparklineHud
                                        .padding(.trailing, max(14, safe.trailing + 8))
                                }
                                .transition(.opacity.combined(with: .scale(scale: 0.94, anchor: .topTrailing)))
                            }
                            Spacer()
                        }
                    }

                    if isPortrait {
                        floatingControlBall(geo: geo, clampedPos: clampedBall)
                    } else if !showControlCenter {
                        landscapeRightRail(safe: safe)
                    }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .clipped()

            if isPortrait {
                if showPortraitTrackpadDrawer {
                    VStack(spacing: 8) {
                        ZStack {
                            RoundedRectangle(cornerRadius: 16, style: .continuous)
                                .fill(Color.white.opacity(0.08))
                                .overlay(
                                    RoundedRectangle(cornerRadius: 16, style: .continuous)
                                        .stroke(Color.white.opacity(0.14), lineWidth: 1)
                                )
                            VStack(spacing: 4) {
                                Image(systemName: "hand.draw")
                                    .font(.title3)
                                    .foregroundStyle(.white.opacity(0.26))
                                Text("单指滑移加速 · 轻点左键 · 长按拖拽 · 双指右键/滚轮")
                                    .font(.system(size: 10.5))
                                    .foregroundStyle(.white.opacity(0.4))
                            }
                            .allowsHitTesting(false)

                            PortraitTrackpadSurfaceView(
                                session: session,
                                viewOnly: !canControl || showControlCenter,
                                pointerSensitivity: appState.preferences.pointerSensitivity,
                                naturalScrolling: appState.preferences.naturalScrolling
                            )
                            .clipShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
                        }
                        .frame(height: max(180, geo.size.height * 0.28))

                        HStack(spacing: 8) {
                            mouseDeckButton("左键", button: 1)
                            mouseDeckButton("滚轮 ↑", wheel: 120)
                            mouseDeckButton("滚轮 ↓", wheel: -120)
                            mouseDeckButton("右键", button: 2)
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.top, 10)
                    .padding(.bottom, 6)
                    .background(Color(red: 0.07, green: 0.08, blue: 0.12))
                    .transition(.move(edge: .bottom).combined(with: .opacity))
                }

                // Sleek UU-Style Bottom Quick Action Bar (Portrait)
                HStack(spacing: 6) {
                    portraitBarButton(
                        icon: "keyboard",
                        title: "键盘",
                        active: activeKeyboardMode != .hidden
                    ) {
                        StrataHaptics.light()
                        openControlCenter(.keyboard)
                    }

                    portraitBarButton(
                        icon: ControlSubpage.operation.icon,
                        title: ControlSubpage.operation.rawValue,
                        active: showPortraitTrackpadDrawer
                    ) {
                        StrataHaptics.selection()
                        openControlCenter(.operation)
                    }

                    portraitBarButton(
                        icon: "iphone.landscape",
                        title: "横屏",
                        active: false
                    ) {
                        StrataHaptics.light()
                        showPortraitTrackpadDrawer = false
                        orientation.toggleLandscapePortrait()
                    }

                    portraitBarButton(
                        icon: "square.grid.2x2.fill",
                        title: ControlSubpage.tools.rawValue,
                        active: showControlCenter
                    ) {
                        StrataHaptics.light()
                        openControlCenter(.tools)
                    }
                }
                .padding(.horizontal, 10)
                .padding(.top, 8)
                .padding(.bottom, max(10, safe.bottom + 4))
                .background(Color(red: 0.08, green: 0.09, blue: 0.13))
                .overlay(alignment: .top) {
                    Divider().overlay(Color.white.opacity(0.1))
                }
            }
        }
        .ignoresSafeArea(edges: isPortrait ? .bottom : .all)
    }

    private func landscapeRightRail(safe: EdgeInsets) -> some View {
        HStack {
            Spacer()
            if rightRailCollapsed {
                Button {
                    StrataHaptics.light()
                    withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                        rightRailCollapsed = false
                    }
                } label: {
                    Image(systemName: "chevron.compact.left")
                        .font(.system(size: 16, weight: .bold))
                        .foregroundStyle(.white.opacity(0.85))
                        .frame(width: 18, height: 60)
                        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                        .environment(\.colorScheme, .dark)
                        .overlay(
                            RoundedRectangle(cornerRadius: 10, style: .continuous)
                                .stroke(Color.white.opacity(0.18), lineWidth: 0.8)
                        )
                }
                .buttonStyle(.plain)
                .padding(.trailing, max(2, safe.trailing))
                .transition(.move(edge: .trailing).combined(with: .opacity))
            } else {
                VStack(spacing: 6) {
                    railButton(icon: "hand.point.up.left", title: "操作", active: controlMode == .tabletTouch) {
                        openControlCenter(nil)
                    }
                    railButton(icon: "keyboard", title: "键盘", active: activeKeyboardMode != .hidden) {
                        openControlCenter(.keyboard)
                    }
                    railButton(icon: "macwindow.on.rectangle", title: "桌面", active: false) {
                        StrataHaptics.light()
                        session.sendDesktopShortcut()
                        showToast("已显示桌面 (Win+D)")
                    }
                    railButton(icon: "rectangle.3.group", title: "窗口", active: false) {
                        StrataHaptics.light()
                        session.sendTaskViewShortcut()
                        showToast("已展示所有窗口 (Win+Tab)")
                    }
                    railButton(icon: "square.grid.2x2", title: "更多", active: false) {
                        openControlCenter(nil)
                    }

                    Divider()
                        .frame(width: 26)
                        .overlay(Color.white.opacity(0.16))
                        .padding(.vertical, 1)

                    Button {
                        StrataHaptics.light()
                        withAnimation(.spring(response: 0.24, dampingFraction: 0.86)) {
                            rightRailCollapsed = true
                        }
                    } label: {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 11, weight: .bold))
                            .foregroundStyle(.white.opacity(0.65))
                            .frame(width: 38, height: 22)
                    }
                    .buttonStyle(.plain)
                }
                .padding(.vertical, 8)
                .padding(.horizontal, 5)
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 18, style: .continuous))
                .environment(\.colorScheme, .dark)
                .overlay(
                    RoundedRectangle(cornerRadius: 18, style: .continuous)
                        .stroke(Color.white.opacity(0.16), lineWidth: 0.8)
                )
                .shadow(color: .black.opacity(0.4), radius: 14, y: 6)
                .padding(.trailing, max(8, safe.trailing + 4))
                .transition(.move(edge: .trailing).combined(with: .opacity))
            }
        }
    }

    private func railButton(icon: String, title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button {
            StrataHaptics.light()
            action()
        } label: {
            VStack(spacing: 3) {
                Image(systemName: icon)
                    .font(.system(size: 14, weight: .semibold))
                Text(title)
                    .font(.system(size: 9.5, weight: .semibold))
            }
            .foregroundStyle(active ? LumaTheme.brandCyan : .white.opacity(0.9))
            .frame(width: 42, height: 40)
            .background(
                active ? LumaTheme.brandBlue.opacity(0.32) : Color.white.opacity(0.05),
                in: RoundedRectangle(cornerRadius: 11, style: .continuous)
            )
        }
        .buttonStyle(.plain)
    }

    private func floatingControlBall(geo: GeometryProxy, clampedPos: CGPoint) -> some View {
        let safe = geo.safeAreaInsets
        let isSlim = (hideBallInFullscreen || (ballIsDimmed && appState.preferences.autoDimFloatingBall)) && !showControlCenter
        let onLeft = clampedPos.x < geo.size.width * 0.5
        let leftSlimX = max(8, safe.leading + 6)
        let rightSlimX = geo.size.width - max(8, safe.trailing + 6)
        let displayX: CGFloat = isSlim ? (onLeft ? leftSlimX : rightSlimX) : clampedPos.x

        return Group {
            if isSlim {
                Capsule()
                    .fill(Color.white.opacity(0.36))
                    .frame(width: 6.5, height: 46)
                    .padding(14)
            } else {
                ZStack {
                    Circle()
                        .fill(.ultraThinMaterial)
                        .environment(\.colorScheme, .dark)
                        .frame(width: 46, height: 46)
                        .overlay(
                            Circle().stroke(Color.white.opacity(0.28), lineWidth: 1.2)
                        )
                        .shadow(color: .black.opacity(0.45), radius: 10, y: 3)
                    Image("LaunchIcon")
                        .resizable()
                        .aspectRatio(contentMode: .fit)
                        .frame(width: 28, height: 28)
                        .clipShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                }
                .opacity(showControlCenter ? 1.0 : 0.9)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture {
            StrataHaptics.light()
            if ballIsDimmed {
                scheduleBallAutoDim()
            }
            openControlCenter()
        }
        .onLongPressGesture(minimumDuration: 0.45) {
            StrataHaptics.medium()
            scheduleBallAutoDim()
            controlMode = (controlMode == .trackpad) ? .directTouch : .trackpad
            appState.updatePerHostPreference(hostId: host.id) { $0.controlModeRaw = controlMode.rawValue }
            showToast("快捷切换为「\(controlMode.displayName)」")
        }
        .position(x: displayX, y: clampedPos.y)
        .gesture(
            DragGesture()
                .onChanged { val in
                    ballDimTask?.cancel()
                    ballIsDimmed = false
                    ballPosition = clampBallPosition(val.location, in: geo.size, safe: safe)
                }
                .onEnded { val in
                    StrataHaptics.light()
                    let minX = max(28, safe.leading + 24)
                    let maxX = geo.size.width - max(28, safe.trailing + 24)
                    let snapX: CGFloat = val.location.x < geo.size.width * 0.5 ? minX : maxX
                    let snapped = clampBallPosition(CGPoint(x: snapX, y: ballPosition.y), in: geo.size, safe: safe)
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.8)) {
                        ballPosition = snapped
                    }
                    scheduleBallAutoDim()
                }
        )
    }

    private func portraitBarButton(icon: String, title: String, active: Bool, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            VStack(spacing: 3) {
                Image(systemName: icon)
                    .font(.system(size: 15, weight: .semibold))
                Text(title)
                    .font(.system(size: 10, weight: .semibold))
            }
            .frame(maxWidth: .infinity)
            .padding(.vertical, 6)
            .background(active ? LumaTheme.brandBlue.opacity(0.32) : Color.clear, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
            .foregroundStyle(active ? LumaTheme.brandCyan : .white.opacity(0.88))
        }
        .buttonStyle(.plain)
    }

    private func mouseDeckButton(_ title: String, button: UInt8? = nil, wheel: Int16? = nil) -> some View {
        Button {
            guard canControl && !showControlCenter else { return }
            StrataHaptics.light()
            if let b = button {
                session.sendInput([.mouseButton(button: b, down: true), .mouseButton(button: b, down: false)])
            } else if let w = wheel {
                session.sendInput([.mouseWheel(dx: 0, dy: w)])
            }
        } label: {
            Text(title)
                .font(.caption.bold())
                .frame(maxWidth: .infinity)
                .padding(.vertical, 10)
                .background(Color.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 11, style: .continuous))
                .foregroundStyle(.white)
        }
        .disabled(!canControl || showControlCenter)
    }

    // MARK: - Lossless Screenshot Capture to Photos (B9)
    private func saveLosslessScreenshot() {
        guard let img = surfaceBridge.captureScreenshot() else {
            showToast("当前暂无可截取的远端画面")
            return
        }
        PHPhotoLibrary.requestAuthorization(for: .addOnly) { status in
            DispatchQueue.main.async {
                if status == .authorized || status == .limited {
                    PHPhotoLibrary.shared().performChanges({
                        PHAssetChangeRequest.creationRequestForAsset(from: img)
                    }) { ok, err in
                        DispatchQueue.main.async {
                            if ok {
                                StrataHaptics.success()
                                showToast("已保存纯净无损桌面截图到相册")
                            } else {
                                showToast("保存截图失败：\(err?.localizedDescription ?? "未知错误")")
                            }
                        }
                    }
                } else {
                    showToast("请在系统设置中允许「叠境」添加照片权限")
                }
            }
        }
    }

    // MARK: - Telemetry Pill + Sparkline HUD
    private var telemetryPill: some View {
        HStack(spacing: 7) {
            Circle()
                .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                .frame(width: 7, height: 7)
            Text(String(format: "%.0fms", session.stats.rttMs))
            Text("·")
            Text(String(format: "%.0f FPS", session.stats.fps))
            Text("·")
            Text(session.activeRouteLabel)
            if session.stats.lossPct > 0.2 {
                Text(String(format: "丢包%.1f%%", session.stats.lossPct))
                    .foregroundStyle(.yellow)
            }
        }
        .font(.system(size: 11, weight: .semibold, design: .monospaced))
        .foregroundStyle(.white.opacity(0.92))
        .padding(.horizontal, 11)
        .padding(.vertical, 5.5)
        .background(Color.black.opacity(0.58), in: Capsule())
    }

    private var expandedSparklineHud: some View {
        VStack(alignment: .leading, spacing: 8) {
            HStack {
                Text("实时传输监控").font(.caption.bold()).foregroundStyle(.white)
                Spacer()
                Text("\(session.stats.resolutionText) · \(session.stats.codecText)")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(.white.opacity(0.7))
            }

            GeometryReader { g in
                let pts = rttHistory.isEmpty ? [session.stats.rttMs] : rttHistory
                let maxVal = max(30.0, (pts.max() ?? 30.0) * 1.15)
                Path { path in
                    for (i, val) in pts.enumerated() {
                        let x = pts.count > 1 ? g.size.width * CGFloat(i) / CGFloat(pts.count - 1) : g.size.width
                        let y = g.size.height * (1.0 - CGFloat(min(val, maxVal) / maxVal))
                        if i == 0 { path.move(to: CGPoint(x: x, y: y)) }
                        else { path.addLine(to: CGPoint(x: x, y: y)) }
                    }
                }
                .stroke(LumaTheme.brandCyan, style: StrokeStyle(lineWidth: 2, lineCap: .round, lineJoin: .round))
            }
            .frame(height: 36)
            .padding(.vertical, 2)

            HStack(spacing: 12) {
                metricMini("码率", String(format: "%.1fM", session.stats.bitrateMbps))
                metricMini("解码", String(format: "%.1fms", session.stats.decodeMs))
                metricMini("抖动", String(format: "%.1fms", session.stats.jitterMs))
                metricMini("线路", session.activeRouteLabel)
            }
        }
        .padding(12)
        .frame(width: 248)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(RoundedRectangle(cornerRadius: 14, style: .continuous).stroke(Color.white.opacity(0.15)))
    }

    private func metricMini(_ label: String, _ value: String) -> some View {
        VStack(alignment: .leading, spacing: 1) {
            Text(label).font(.system(size: 9.5)).foregroundStyle(.white.opacity(0.55))
            Text(value).font(.system(size: 11, weight: .semibold, design: .monospaced)).foregroundStyle(.white)
        }
    }

    // MARK: - Connection progress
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
                    .frame(width: 58, height: 58)
                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                    .shadow(color: LumaTheme.brandBlue.opacity(0.4), radius: 14)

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
                .foregroundStyle(.white.opacity(0.75))
            }
            .padding(24)
            .frame(maxWidth: 340)
            .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 24, style: .continuous))
            .environment(\.colorScheme, .dark)
            .overlay(RoundedRectangle(cornerRadius: 24, style: .continuous).stroke(Color.white.opacity(0.14)))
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

    // MARK: - Actionable Chinese Error Diagnostics Card (with WAN Beacon Diagnosis!)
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
                .foregroundStyle(.white.opacity(0.8))
                .multilineTextAlignment(.center)

            if let hint = session.wanDiagnosticHint {
                HStack(alignment: .top, spacing: 8) {
                    Image(systemName: "network.badge.shield.half.filled")
                        .foregroundStyle(LumaTheme.warnAmber)
                        .font(.subheadline)
                    Text(hint)
                        .font(.caption2)
                        .foregroundStyle(.white.opacity(0.88))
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
                Text("• 确认电脑端「Strata 叠境」已运行且完成了「一键网络初始化」")
                Text("• 确认本机已在 iOS 设置中允许「本地网络」权限")
                Text("• 外网直连失败时，检查电脑端是否已启用中继兜底")
            }
            .font(.caption2)
            .foregroundStyle(.white.opacity(0.72))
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
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(RoundedRectangle(cornerRadius: 22, style: .continuous).stroke(Color.white.opacity(0.14)))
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
