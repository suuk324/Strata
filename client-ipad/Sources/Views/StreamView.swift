import SwiftUI

struct StreamView: View {
    let host: SavedHost
    @ObservedObject var appState: AppState
    let onExit: () -> Void

    @Environment(\.horizontalSizeClass) private var hSizeClass
    @StateObject private var session = LumaStreamSession()
    @StateObject private var profileStore = VirtualProfileStore()
    @State private var pipManager = LumaPictureInPictureManager()

    @State private var hardwareInput: HardwareInputManager?
    @State private var showFileTransfer = false
    @State private var showRemoteTerminal = false
    @State private var controlMode: TouchControlMode = .trackpad
    @State private var viewOnly = false
    @State private var fillScreen = false
    @State private var zoomScale: CGFloat = 1.0

    @State private var showControlCenter = false
    @State private var showStatsOverlay = true
    @State private var hideBallInFullscreen = false
    @State private var showKeyboardBar = false
    @State private var showVirtualGamepad = false
    @State private var editVirtualGamepad = false

    @State private var ballPosition = CGPoint(x: 34, y: 120)
    @State private var selectedBitrateMbps: Double = 30
    @State private var selectedFps: UInt32 = 120
    @State private var privacyMode: String = "off"
    @State private var audioMutedLocal = false
    @State private var hostMuteEnabled = false

    // iPhone portrait one-hand office deck mode
    @State private var portraitDeckTab: Int = 0 // 0=触控板, 1=键盘
    @State private var portraitPrevDrag: CGPoint?
    @State private var noticeToast: String?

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

                // UU Remote 4.0 Rebuilt First-Level Categorized Control Center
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
                        onOpenFileTransfer: {
                            showFileTransfer = true
                        },
                        onOpenTerminal: {
                            showRemoteTerminal = true
                        },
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
                    .transition(.opacity)
                }

                // Connection / Reconnecting / Error Overlay
                if case .connecting(let msg) = session.state {
                    overlayStatusCard(title: "正在连接 \(host.name)", message: msg, isError: false)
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
                } else if case .failed(let err) = session.state {
                    overlayStatusCard(title: "连接中断", message: err, isError: true)
                }

                if let notice = noticeToast {
                    VStack {
                        Spacer()
                        Text(notice)
                            .font(.caption.bold())
                            .foregroundStyle(.white)
                            .padding(.horizontal, 16)
                            .padding(.vertical, 9)
                            .background(Color.black.opacity(0.78), in: Capsule())
                            .padding(.bottom, 26)
                    }
                    .transition(.opacity)
                }
            }
        }
        .statusBarHidden(true)
        .persistentSystemOverlays(.hidden)
        .onAppear {
            selectedBitrateMbps = Double(appState.preferences.bitrateKbps) / 1000.0
            selectedFps = appState.preferences.fps
            showStatsOverlay = appState.preferences.showStatsOverlay
            hideBallInFullscreen = appState.preferences.hideBallInFullscreen
            startSession()
            let hw = HardwareInputManager { events in
                if !viewOnly { session.sendInput(events) }
            }
            hw.fnMapsToEsc = appState.preferences.fnMapsToEsc
            hw.cmdMapsToWin = appState.preferences.cmdMapsToWin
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
            hardwareInput?.stop()
            session.disconnect()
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
        .onChange(of: session.latestThumbnailB64) { b64 in
            if let b64 = b64 {
                appState.updateThumbnail(hostId: host.id, jpegB64: b64)
            }
        }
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
                pointerSensitivity: appState.preferences.pointerSensitivity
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

            if showStatsOverlay && session.state == .streaming {
                VStack {
                    HStack {
                        Spacer()
                        telemetryPill
                            .padding(.top, 10)
                            .padding(.trailing, 14)
                    }
                    Spacer()
                }
                .allowsHitTesting(false)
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

            // Edge-Snapping Translucent UU-Style Floating Control Ball
            Button {
                withAnimation(.spring(response: 0.25, dampingFraction: 0.85)) {
                    showControlCenter.toggle()
                }
            } label: {
                if hideBallInFullscreen && !showControlCenter {
                    Capsule()
                        .fill(Color.white.opacity(0.32))
                        .frame(width: 8, height: 42)
                        .padding(10)
                } else {
                    ZStack {
                        Circle()
                            .fill(.ultraThinMaterial)
                            .frame(width: 44, height: 44)
                            .overlay(
                                Circle().stroke(
                                    LinearGradient(colors: [LumaTheme.brandBlue, LumaTheme.brandCyan], startPoint: .topLeading, endPoint: .bottomTrailing),
                                    lineWidth: 2
                                )
                            )
                            .shadow(color: .black.opacity(0.42), radius: 8)
                        Image(systemName: "bolt.fill")
                            .font(.system(size: 16, weight: .bold))
                            .foregroundStyle(.white)
                    }
                    .opacity(showControlCenter ? 1.0 : 0.72)
                }
            }
            .position(ballPosition)
            .gesture(
                DragGesture()
                    .onChanged { val in
                        ballPosition = CGPoint(
                            x: max(26, min(geo.size.width - 26, val.location.x)),
                            y: max(36, min(geo.size.height - 36, val.location.y))
                        )
                    }
                    .onEnded { val in
                        // Magnetic snap to nearest left/right edge (just like UU Remote!)
                        let snapX: CGFloat = val.location.x < geo.size.width * 0.5 ? 28 : geo.size.width - 28
                        withAnimation(.spring(response: 0.3, dampingFraction: 0.78)) {
                            ballPosition = CGPoint(x: snapX, y: ballPosition.y)
                        }
                    }
            )
        }
    }

    // MARK: - iPhone Portrait One-Hand Office Layout
    private func iphonePortraitLayout(geo: GeometryProxy) -> some View {
        VStack(spacing: 0) {
            // Compact top bar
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
                    Text("\(Int(session.stats.rttMs))ms · \(Int(session.stats.fps)) FPS · \(session.stats.codecText)")
                        .font(.system(size: 10.5, design: .monospaced))
                        .foregroundStyle(.white.opacity(0.65))
                }
                Spacer()
                Button {
                    withAnimation { showControlCenter = true }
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
            .background(Color(red: 0.08, green: 0.09, blue: 0.12))

            // Top Half: Live Desktop Viewport
            StreamSurfaceView(
                session: session,
                pipManager: pipManager,
                controlMode: $controlMode,
                fillScreen: $fillScreen,
                zoomScale: $zoomScale,
                viewOnly: viewOnly,
                pointerSensitivity: appState.preferences.pointerSensitivity
            )
            .frame(height: geo.size.height * 0.42)
            .clipped()

            // Bottom Half: One-Hand Trackpad / Keyboard Deck
            VStack(spacing: 10) {
                Picker("单手操控区", selection: $portraitDeckTab) {
                    Text("单手触控板").tag(0)
                    Text("快捷键盘与输入").tag(1)
                }
                .pickerStyle(.segmented)
                .padding(.horizontal, 14)
                .padding(.top, 10)

                if portraitDeckTab == 0 {
                    // Dedicated ergonomic thumb trackpad + physical L/R mouse buttons
                    ZStack {
                        RoundedRectangle(cornerRadius: 18)
                            .fill(Color.white.opacity(0.07))
                            .overlay(
                                RoundedRectangle(cornerRadius: 18)
                                    .stroke(Color.white.opacity(0.12), lineWidth: 1)
                            )
                        VStack(spacing: 6) {
                            Image(systemName: "hand.draw")
                                .font(.title2)
                                .foregroundStyle(.white.opacity(0.28))
                            Text("单指滑动移动光标 · 轻点左键 · 旋转横屏全屏游戏")
                                .font(.caption2)
                                .foregroundStyle(.white.opacity(0.35))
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
                        isVisible: .constant(true)
                    )
                    Spacer()
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(Color(red: 0.08, green: 0.09, blue: 0.12))
        }
    }

    private func mouseDeckButton(_ title: String, button: UInt8? = nil, wheel: Int16? = nil) -> some View {
        Button {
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
                .background(Color.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 12))
                .foregroundStyle(.white)
        }
    }

    private var telemetryPill: some View {
        HStack(spacing: 8) {
            Circle()
                .fill(session.stats.rttMs < 25 ? LumaTheme.onlineGreen : LumaTheme.warnAmber)
                .frame(width: 7, height: 7)
            Text(String(format: "%.0fms", session.stats.rttMs))
            Text("·")
            Text(String(format: "%.0f FPS", session.stats.fps))
            Text("·")
            Text(String(format: "%.1fM", session.stats.bitrateMbps))
            Text("·")
            Text(session.stats.codecText)
            if session.stats.lossPct > 0.1 {
                Text(String(format: "丢包%.1f%%", session.stats.lossPct))
                    .foregroundStyle(.yellow)
            }
        }
        .font(.system(size: 11, weight: .semibold, design: .monospaced))
        .foregroundStyle(.white.opacity(0.92))
        .padding(.horizontal, 11)
        .padding(.vertical, 5)
        .background(Color.black.opacity(0.54), in: Capsule())
    }

    private func overlayStatusCard(title: String, message: String, isError: Bool) -> some View {
        VStack(spacing: 14) {
            if isError {
                Image(systemName: "wifi.exclamationmark").font(.largeTitle).foregroundStyle(LumaTheme.warnAmber)
            } else {
                ProgressView().tint(LumaTheme.brandBlue).scaleEffect(1.2)
            }
            Text(title).font(.headline).foregroundStyle(.white)
            Text(message).font(.subheadline).foregroundStyle(.white.opacity(0.75)).multilineTextAlignment(.center)
            HStack(spacing: 12) {
                if isError {
                    Button("重试连接") { startSession() }
                        .buttonStyle(.borderedProminent).tint(LumaTheme.brandBlue)
                }
                Button("返回设备列表") {
                    session.disconnect()
                    onExit()
                }
                .buttonStyle(.bordered)
                .tint(.white)
            }
        }
        .padding(24)
        .frame(maxWidth: 340)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 20))
    }

    private func showToast(_ text: String) {
        withAnimation { noticeToast = text }
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.0) {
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
            fps: appState.preferences.fps,
            bitrateKbps: appState.preferences.bitrateKbps,
            audioCodec: appState.preferences.audioCodec,
            fecEnabled: appState.preferences.fecEnabled,
            fullRangeSdr: appState.preferences.fullRangeSdr,
            hdr10: appState.preferences.hdrEnabled,
            yuv444: appState.preferences.trueColor444,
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
