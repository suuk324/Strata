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
    @State private var showStatsOverlay = true
    @State private var showExpandedMetrics = false
    @State private var hideBallInFullscreen = false
    @State private var ballIsDimmed = false
    @State private var ballDimTask: DispatchWorkItem?
    @State private var showKeyboardBar = false
    @State private var showVirtualGamepad = false
    @State private var editVirtualGamepad = false

    @State private var ballPosition = CGPoint(x: 34, y: 120)
    @State private var selectedBitrateMbps: Double = 30
    @State private var selectedFps: UInt32 = 120
    @State private var privacyMode: String = "off"
    @State private var audioMutedLocal = false
    @State private var hostMuteEnabled = false

    // Real-time RTT sparkline history (last 30 samples)
    @State private var rttHistory: [Double] = []

    // iPhone portrait one-hand office deck mode
    @State private var portraitDeckTab: Int = 0 // 0=触控板, 1=键盘
    @State private var portraitPrevDrag: CGPoint?
    @State private var noticeToast: String?

    init(host: SavedHost, initialPanel: LaunchPanel = .desktop, appState: AppState, onExit: @escaping () -> Void) {
        self.host = host
        self.initialPanel = initialPanel
        self.appState = appState
        self.onExit = onExit
    }

    var body: some View {
        GeometryReader { geo in
            let isIphonePortrait = (hSizeClass == .compact && geo.size.height > geo.size.width)

            ZStack {
                Color.black.ignoresSafeArea()

                if isIphonePortrait {
                    iphonePortraitLayout(geo: geo)
                } else {
                    immersiveFullscreenLayout(geo: geo)
                }

                // Native iPadOS/iOS Edge Gesture Deferral + FPS Pointer Lock bridge
                SystemGestureAndPointerLockBridge(
                    pointerLocked: controlMode == .gameMouse && !showControlCenter,
                    onStageManagerWarning: {
                        showToast("请将 App 全屏展开以启用 FPS 鼠标锁定（台前调度窗口受系统限制）")
                    }
                )
                .frame(width: 0, height: 0)
                .allowsHitTesting(false)

                // Adaptive Glassmorphism Control Center (Slide-Over Drawer / Portrait Bottom Sheet)
                if showControlCenter {
                    ControlCenterOverlay(
                        host: host,
                        session: session,
                        appState: appState,
                        profileStore: profileStore,
                        isPresented: $showControlCenter,
                        controlMode: $controlMode,
                        viewOnly: $viewOnly,
                        fillScreen: $fillScreen,
                        showStatsOverlay: $showStatsOverlay,
                        hideBallInFullscreen: $hideBallInFullscreen,
                        showKeyboardBar: $showKeyboardBar,
                        showVirtualGamepad: $showVirtualGamepad,
                        editVirtualGamepad: $editVirtualGamepad,
                        selectedBitrateMbps: $selectedBitrateMbps,
                        selectedFps: $selectedFps,
                        privacyMode: $privacyMode,
                        audioMutedLocal: $audioMutedLocal,
                        hostMuteEnabled: $hostMuteEnabled,
                        onDisconnect: {
                            session.disconnect()
                            onExit()
                        },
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
                        .padding(.top, 16)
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
                            .background(Color.black.opacity(0.82), in: Capsule())
                            .padding(.bottom, 26)
                    }
                    .transition(.opacity)
                    .zIndex(40)
                }
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onAppear {
            restorePerHostPreferences()
            startSession()
            scheduleBallAutoDim()
            let hw = HardwareInputManager { events in
                if !viewOnly { session.sendInput(events) }
            }
            hw.fnMapsToEsc = appState.preferences.fnMapsToEsc
            hw.cmdMapsToWin = appState.preferences.cmdMapsToWin
            hw.gyroAimEnabled = appState.preferences.gyroAimEnabled
            hw.gyroSensitivity = appState.preferences.gyroSensitivity
            hw.onToggleControlCenter = {
                StrataHaptics.light()
                withAnimation(.spring(response: 0.26, dampingFraction: 0.88)) {
                    showControlCenter.toggle()
                }
            }
            hw.start()
            hardwareInput = hw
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
            ballDimTask?.cancel()
            hardwareInput?.stop()
            session.disconnect()
        }
        .onChange(of: scenePhase) { phase in
            // Foreground auto-clipboard sync (Parsec / UU signature workflow)
            if phase == .active && session.state == .streaming && appState.preferences.autoClipboardSync {
                session.sendClipboardFromiPad()
            }
        }
        .onChange(of: session.state) { newState in
            if newState == .streaming {
                StrataHaptics.success()
                if !initialPanelTriggered {
                    initialPanelTriggered = true
                    if initialPanel == .files {
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { showFileTransfer = true }
                    } else if initialPanel == .terminal {
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { showRemoteTerminal = true }
                    }
                }
            }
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
        }
        .onChange(of: appState.preferences.gyroAimEnabled) { enabled in
            hardwareInput?.gyroAimEnabled = enabled
        }
        .onChange(of: session.latestThumbnailB64) { b64 in
            if let b64 = b64 {
                appState.updateThumbnail(hostId: host.id, jpegB64: b64)
            }
        }
    }

    private func restorePerHostPreferences() {
        let perHost = appState.preferences.perHostPreferences[host.id]
        selectedBitrateMbps = perHost?.bitrateMbps ?? (Double(appState.preferences.bitrateKbps) / 1000.0)
        selectedFps = perHost?.fps ?? appState.preferences.fps
        fillScreen = perHost?.fillScreen ?? false
        if let raw = perHost?.controlModeRaw,
           let matched = TouchControlMode.allCases.first(where: { $0.rawValue == raw }) {
            controlMode = matched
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

    // MARK: - iPad & Landscape Fullscreen Immersive Mode
    private func immersiveFullscreenLayout(geo: GeometryProxy) -> some View {
        ZStack {
            StreamSurfaceView(
                session: session,
                pipManager: pipManager,
                controlMode: $controlMode,
                fillScreen: $fillScreen,
                zoomScale: $zoomScale,
                viewOnly: viewOnly,
                pointerSensitivity: appState.preferences.pointerSensitivity,
                naturalScrolling: appState.preferences.naturalScrolling,
                smoothPacing: appState.preferences.framePacingMode == .smooth,
                onThreeFingerSwipeUp: {
                    withAnimation { showKeyboardBar.toggle() }
                }
            )
            .ignoresSafeArea()

            if showVirtualGamepad {
                VirtualGamepadOverlayView(
                    store: profileStore,
                    editMode: $editVirtualGamepad,
                    sensitivity: appState.preferences.pointerSensitivity,
                    sendInput: { if !viewOnly { session.sendInput($0) } }
                )
                .ignoresSafeArea()
            }

            // Tappable Telemetry Capsule + Expandable Real-Time Sparkline HUD
            if showStatsOverlay && session.state == .streaming {
                VStack(alignment: .trailing, spacing: 8) {
                    HStack {
                        Spacer()
                        telemetryPill
                            .onTapGesture {
                                StrataHaptics.light()
                                withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) {
                                    showExpandedMetrics.toggle()
                                }
                            }
                            .padding(.top, 10)
                            .padding(.trailing, 14)
                    }
                    if showExpandedMetrics {
                        HStack {
                            Spacer()
                            expandedSparklineHud
                                .padding(.trailing, 14)
                        }
                        .transition(.opacity.combined(with: .scale(scale: 0.94, anchor: .topTrailing)))
                    }
                    Spacer()
                }
            }

            if showKeyboardBar {
                VStack {
                    Spacer()
                    KeyboardShortcutBarView(
                        sendInput: { if !viewOnly { session.sendInput($0) } },
                        onSendClipboard: { session.sendClipboardFromiPad() },
                        onSendCtrlAltDel: { session.sendCtrlAltDel() },
                        isVisible: $showKeyboardBar
                    )
                    .padding(.bottom, 10)
                }
            }

            // Auto-Dimming Magnetic Strata Floating Ball 2.0
            floatingControlBall(geo: geo)
        }
    }

    private func floatingControlBall(geo: GeometryProxy) -> some View {
        let isSlim = (hideBallInFullscreen || (ballIsDimmed && appState.preferences.autoDimFloatingBall)) && !showControlCenter
        let onLeft = ballPosition.x < geo.size.width * 0.5
        let displayX: CGFloat = isSlim ? (onLeft ? 7 : geo.size.width - 7) : ballPosition.x

        return Group {
            if isSlim {
                Capsule()
                    .fill(Color.white.opacity(0.32))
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
                .opacity(showControlCenter ? 1.0 : 0.88)
            }
        }
        .contentShape(Rectangle())
        .onTapGesture {
            StrataHaptics.light()
            if ballIsDimmed {
                scheduleBallAutoDim()
            }
            withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                showControlCenter.toggle()
            }
        }
        .onLongPressGesture(minimumDuration: 0.45) {
            StrataHaptics.medium()
            scheduleBallAutoDim()
            controlMode = (controlMode == .trackpad) ? .directTouch : .trackpad
            showToast("快捷切换为「\(controlMode.rawValue)」模式")
        }
        .position(x: displayX, y: ballPosition.y)
        .gesture(
            DragGesture()
                .onChanged { val in
                    ballDimTask?.cancel()
                    ballIsDimmed = false
                    ballPosition = CGPoint(
                        x: max(26, min(geo.size.width - 26, val.location.x)),
                        y: max(36, min(geo.size.height - 36, val.location.y))
                    )
                }
                .onEnded { val in
                    StrataHaptics.light()
                    let snapX: CGFloat = val.location.x < geo.size.width * 0.5 ? 28 : geo.size.width - 28
                    withAnimation(.spring(response: 0.3, dampingFraction: 0.78)) {
                        ballPosition = CGPoint(x: snapX, y: ballPosition.y)
                    }
                    scheduleBallAutoDim()
                }
        )
    }

    // MARK: - iPhone Portrait One-Hand Office Layout
    private func iphonePortraitLayout(geo: GeometryProxy) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                Button {
                    session.disconnect()
                    onExit()
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 15, weight: .bold))
                        .foregroundStyle(.white)
                        .frame(width: 32, height: 32)
                        .background(Color.white.opacity(0.12), in: Circle())
                }

                VStack(alignment: .leading, spacing: 1) {
                    Text(host.name).font(.subheadline.bold()).foregroundStyle(.white).lineLimit(1)
                    Text("\(session.activeRouteLabel) · \(Int(session.stats.rttMs))ms · \(Int(session.stats.fps)) FPS")
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.68))
                }
                Spacer()
                Button {
                    StrataHaptics.light()
                    withAnimation(.spring(response: 0.26, dampingFraction: 0.88)) {
                        showControlCenter = true
                    }
                } label: {
                    Label("控制中心", systemImage: "slider.horizontal.3")
                        .font(.caption.bold())
                        .padding(.horizontal, 11)
                        .padding(.vertical, 7)
                        .background(LumaTheme.brandBlue, in: Capsule())
                        .foregroundStyle(.white)
                }
            }
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .background(Color(red: 0.07, green: 0.08, blue: 0.12))

            StreamSurfaceView(
                session: session,
                pipManager: pipManager,
                controlMode: $controlMode,
                fillScreen: $fillScreen,
                zoomScale: $zoomScale,
                viewOnly: viewOnly,
                pointerSensitivity: appState.preferences.pointerSensitivity,
                naturalScrolling: appState.preferences.naturalScrolling,
                smoothPacing: appState.preferences.framePacingMode == .smooth,
                onThreeFingerSwipeUp: {
                    withAnimation { showKeyboardBar.toggle() }
                }
            )
            .frame(height: geo.size.height * 0.42)
            .clipped()

            VStack(spacing: 10) {
                Picker("单手操控区", selection: $portraitDeckTab) {
                    Text("单手触控板").tag(0)
                    Text("快捷键盘与输入").tag(1)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 14)
                .padding(.top, 10)

                if portraitDeckTab == 0 {
                    ZStack {
                        RoundedRectangle(cornerRadius: 18, style: .continuous)
                            .fill(Color.white.opacity(0.07))
                            .overlay(
                                RoundedRectangle(cornerRadius: 18, style: .continuous)
                                    .stroke(Color.white.opacity(0.12), lineWidth: 1)
                            )
                        VStack(spacing: 6) {
                            Image(systemName: "hand.draw")
                                .font(.title2)
                                .foregroundStyle(.white.opacity(0.28))
                            Text("单指滑动移动光标 · 轻点左键 · 横屏自动进入全屏沉浸")
                                .font(.caption2)
                                .foregroundStyle(.white.opacity(0.38))
                        }
                    }
                    .padding(.horizontal, 14)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { val in
                                if let prev = portraitPrevDrag {
                                    let s = appState.preferences.pointerSensitivity * 1.4
                                    let dx = Int16(clamping: Int((val.location.x - prev.x) * s))
                                    let dy = Int16(clamping: Int((val.location.y - prev.y) * s))
                                    if dx != 0 || dy != 0 {
                                        session.sendInput([.mouseMoveRel(dx: dx, dy: dy)])
                                    }
                                }
                                portraitPrevDrag = val.location
                            }
                            .onEnded { val in
                                portraitPrevDrag = nil
                                if hypot(val.translation.width, val.translation.height) < 6 {
                                    session.sendInput([
                                        .mouseButton(button: 1, down: true),
                                        .mouseButton(button: 1, down: false)
                                    ])
                                }
                            }
                    )

                    HStack(spacing: 10) {
                        mouseDeckButton("鼠标左键", button: 1)
                        mouseDeckButton("滚轮 ↑", wheel: 120)
                        mouseDeckButton("滚轮 ↓", wheel: -120)
                        mouseDeckButton("鼠标右键", button: 2)
                    }
                    .padding(.horizontal, 14)
                    .padding(.bottom, 14)
                } else {
                    KeyboardShortcutBarView(
                        sendInput: { if !viewOnly { session.sendInput($0) } },
                        onSendClipboard: { session.sendClipboardFromiPad() },
                        onSendCtrlAltDel: { session.sendCtrlAltDel() },
                        isVisible: .constant(true)
                    )
                    Spacer()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(red: 0.07, green: 0.08, blue: 0.12))
        }
    }

    private func mouseDeckButton(_ title: String, button: UInt8? = nil, wheel: Int16? = nil) -> some View {
        Button {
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
                .padding(.vertical, 12)
                .background(Color.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 12, style: .continuous))
                .foregroundStyle(.white)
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
        .background(Color.black.opacity(0.56), in: Capsule())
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

            // Real-time RTT Sparkline Curve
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

    // MARK: - 4-Step Blurred Connecting Transition
    private func connectingTransitionView(statusMessage: String) -> some View {
        ZStack {
            // Gaussian-blurred cached desktop thumbnail backdrop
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
                    connectStepRow(stage: .startingStream, title: "启动 120Hz 超清桌面画面")
                }
                .padding(14)
                .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 14, style: .continuous))

                Button("取消连接") {
                    session.disconnect()
                    onExit()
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

    // MARK: - Actionable Chinese Error Diagnostics Card
    private func errorDiagnosticCard(message: String) -> some View {
        VStack(spacing: 16) {
            Image(systemName: "wifi.exclamationmark")
                .font(.system(size: 38))
                .foregroundStyle(LumaTheme.warnAmber)

            Text("未能连接到 \(host.name)")
                .font(.headline)
                .foregroundStyle(.white)

            Text(message)
                .font(.caption)
                .foregroundStyle(.white.opacity(0.78))
                .multilineTextAlignment(.center)

            VStack(alignment: .leading, spacing: 7) {
                Text("快速排查建议：")
                    .font(.caption.bold())
                    .foregroundStyle(.white.opacity(0.9))
                Text("• 确认电脑端「Strata 叠境」已运行且点击了「一键放行防火墙」")
                Text("• 确认本机已在 iOS 设置中允许「本地网络」权限")
                Text("• 若电脑开启了代理 VPN，建议将 Strata 加入直连白名单或开启电脑 IPv6")
            }
            .font(.caption2)
            .foregroundStyle(.white.opacity(0.72))
            .padding(12)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Color.white.opacity(0.08), in: RoundedRectangle(cornerRadius: 12, style: .continuous))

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
                        session.disconnect()
                        onExit()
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
            hdr10: false, // Disabled until Stage 4 native nvEncodeAPI
            yuv444: false,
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
