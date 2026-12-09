import MetalKit
import SwiftUI
import UIKit

enum TouchControlMode: String, CaseIterable, Identifiable {
    case trackpad = "指针模式"
    case directTouch = "屏幕直触"
    case tabletTouch = "平板触控"
    case gameMouse = "游戏视角"

    var id: String { rawValue }

    /// UU Mode Rule: `屏幕触控` hides remote Windows pointer; `鼠标指针` shows remote Windows pointer.
    var showsRemoteDesktopCursor: Bool {
        switch self {
        case .trackpad, .gameMouse: return true
        case .directTouch, .tabletTouch: return false
        }
    }

    var isScreenTouchFamily: Bool {
        self == .directTouch || self == .tabletTouch
    }

    var displayName: String {
        switch self {
        case .trackpad: return "鼠标指针"
        case .directTouch: return "屏幕触控"
        case .tabletTouch: return "平板触控"
        case .gameMouse: return "游戏视角"
        }
    }

    var icon: String {
        switch self {
        case .trackpad: return "cursorarrow.motionlines"
        case .directTouch: return "hand.tap.fill"
        case .tabletTouch: return "hand.draw.fill"
        case .gameMouse: return "scope"
        }
    }

    var shortLabel: String {
        switch self {
        case .trackpad: return "指针"
        case .directTouch: return "触控"
        case .tabletTouch: return "多点"
        case .gameMouse: return "视角"
        }
    }

    static func fromSavedRaw(_ raw: String) -> TouchControlMode? {
        if let exact = Self.allCases.first(where: { $0.rawValue == raw }) { return exact }
        switch raw {
        case "触控板": return .trackpad
        case "直接触屏": return .directTouch
        default: return nil
        }
    }
}

/// Bridge allowing SwiftUI (`StreamView`) to invoke imperative operations on `StreamMTKContainerView`
/// such as lossless desktop screenshot capture, 1-tap zoom reset, or reliable release-all.
final class StreamSurfaceBridge: ObservableObject {
    weak var container: StreamMTKContainerView?

    func captureScreenshot() -> UIImage? {
        container?.renderer?.captureCurrentFrameImage()
    }

    func resetZoom() {
        container?.resetZoom()
    }

    func releaseAllActiveInputs() {
        container?.releaseAllActiveInputs()
    }

    /// Maps a point in the stream container's coordinate space to Windows normalized `[0, 65535]` coordinates.
    func mapContainerPointToDesktop(_ point: CGPoint) -> (UInt16, UInt16)? {
        container?.mapPointToDesktop(point)
    }
}

struct StreamSurfaceView: UIViewRepresentable {
    @ObservedObject var session: LumaStreamSession
    let pipManager: LumaPictureInPictureManager
    let bridge: StreamSurfaceBridge
    @Binding var controlMode: TouchControlMode
    @Binding var fillScreen: Bool
    @Binding var zoomScale: CGFloat
    var viewOnly: Bool = false
    var virtualDragLocked = false
    var applePencilPenEnabled: Bool = true
    var pointerSensitivity: Double = 1.65
    var cursorScale: Double = 1.65
    var naturalScrolling: Bool = true
    var smoothPacing: Bool = false
    var keyboardInsetHeight: CGFloat = 0
    var onThreeFingerSwipeUp: (() -> Void)? = nil
    var onThreeFingerSwipeDown: (() -> Void)? = nil

    func makeCoordinator() -> Coordinator {
        Coordinator(session: session, pipManager: pipManager)
    }

    func makeUIView(context: Context) -> StreamMTKContainerView {
        let container = StreamMTKContainerView(session: session, pipManager: pipManager)
        bridge.container = container
        pipManager.attach(to: container)
        container.onZoomChanged = { z in
            DispatchQueue.main.async {
                if abs(self.zoomScale - z) > 0.005 {
                    self.zoomScale = z
                }
            }
        }
        return container
    }

    func updateUIView(_ uiView: StreamMTKContainerView, context: Context) {
        bridge.container = uiView
        uiView.updateConfiguration(
            controlMode: controlMode,
            viewOnly: viewOnly,
            virtualDragLocked: virtualDragLocked,
            applePencilPenEnabled: applePencilPenEnabled,
            fillScreen: fillScreen,
            pointerSensitivity: CGFloat(pointerSensitivity),
            cursorScale: Float(cursorScale),
            naturalScrolling: naturalScrolling,
            smoothPacing: smoothPacing,
            keyboardInsetHeight: keyboardInsetHeight,
            onThreeFingerSwipeUp: onThreeFingerSwipeUp,
            onThreeFingerSwipeDown: onThreeFingerSwipeDown
        )
        if abs(CGFloat(uiView.currentZoomScale) - zoomScale) > 0.02 {
            uiView.setZoomFromSwiftUI(Float(zoomScale))
        }
    }

    static func dismantleUIView(_ uiView: StreamMTKContainerView, coordinator: Coordinator) {
        uiView.releaseAllActiveInputs()
        uiView.teardown()
    }

    final class Coordinator {
        let session: LumaStreamSession
        let pipManager: LumaPictureInPictureManager
        init(session: LumaStreamSession, pipManager: LumaPictureInPictureManager) {
            self.session = session
            self.pipManager = pipManager
        }
    }
}

/// Strata v3.0 Deterministic 120Hz Touch & Stylus Surface Container:
/// - 4 strictly isolated touch engines (`directTouch`, `trackpad`, `tabletTouch`, `gameMouse`) + native Apple Pencil `PT_PEN`.
/// - Zero UIKit gesture recognizer conflicts: unified `touchesBegan/Moved/Ended/Cancelled` pipeline for all fingers.
/// - Anchored cumulative pinch-zoom (120Hz ProMotion smooth 1.0x–5.0x, zero 1.0x deadlock).
/// - Sub-pixel fractional two-finger scrolling + smart pinch/scroll cosine arbiter.
/// - Instant UU cursor visibility sync (`屏幕触控` hides remote cursor; `鼠标指针` shows remote cursor).
final class StreamMTKContainerView: UIView, UIPointerInteractionDelegate, UIPencilInteractionDelegate {
    let mtkView: MTKView
    let renderer: MetalVideoRenderer?
    private weak var session: LumaStreamSession?
    private weak var pipManager: LumaPictureInPictureManager?

    var onZoomChanged: ((CGFloat) -> Void)?
    var onThreeFingerSwipeUp: (() -> Void)?
    var onThreeFingerSwipeDown: (() -> Void)?

    private(set) var controlMode: TouchControlMode = .directTouch
    private var viewOnly: Bool = false
    private var virtualDragLocked: Bool = false
    private var applePencilPenEnabled: Bool = true
    private var pointerSensitivity: CGFloat = 1.65
    private var naturalScrolling: Bool = true
    private var keyboardInsetHeight: CGFloat = 0

    var currentZoomScale: Float { renderer?.zoomScale ?? 1.0 }

    // Active finger tracking
    private var fingerTouches: [ObjectIdentifier: UITouch] = [:]
    private var fingerStartPoints: [ObjectIdentifier: CGPoint] = [:]
    private var fingerLastPoints: [ObjectIdentifier: CGPoint] = [:]
    private var fingerStartTime: CFTimeInterval = 0
    private var lastMoveTime: CFTimeInterval = 0

    // Native multi-touch ID mapping (1...10)
    private var nativeTouchIdMap: [ObjectIdentifier: UInt32] = [:]
    private var nativeTouchLastNorm: [UInt32: (UInt16, UInt16)] = [:]
    private var nextNativeTouchId: UInt32 = 1

    // Apple Pencil PT_PEN state
    private var activePencilId: ObjectIdentifier?
    private var lastPencilPosition: (UInt16, UInt16)?
    private var pencilEraser = false

    // Single-finger state (DirectTouch & Trackpad)
    private enum SingleFingerPhase {
        case none
        case pendingTap
        case trackpadMoving
        case draggingLeft
        case rightClicked
    }
    private var singlePhase: SingleFingerPhase = .none
    private var longPressTimer: DispatchWorkItem?
    private var lastTrackpadTapUpTime: CFTimeInterval = 0
    private var lastTrackpadTapUpPoint: CGPoint = .zero
    private var leftButtonHeldByTouch: Bool = false

    // Two-finger state (PinchZoomPan vs TwoFingerScroll vs TwoFingerRightTap)
    private var twoFingerArbiter: TwoFingerGestureArbiter?
    private var twoFingerIntent: TwoFingerIntent = .undecided
    private var pinchAnchor: PinchZoomAnchor?
    private var twoFingerInitialDistance: CGFloat = 1
    private var twoFingerLastCentroid: CGPoint = .zero
    private var twoFingerStartTime: CFTimeInterval = 0
    private var twoFingerMovedExceedTap: Bool = false

    // Three-finger swipe state
    private var threeFingerStartY: CGFloat?
    private var threeFingerTriggered: Bool = false

    // Shared deterministic math engines
    private var pointerAccel = PointerAccelerator()
    private var scrollAccum = SubpixelScrollAccumulator()
    private var coordMapper = DesktopCoordinateMapper()

    // External mouse/trackpad hover & scroll gestures (iPadOS Magic Keyboard / BT mouse)
    private var hoverRecognizer: UIHoverGestureRecognizer?
    private var usingIndirectPointer = false
    private var indirectButtons = Set<UInt8>()
    private var pointerStyleInteraction: UIPointerInteraction?
    private var indirectScrollRecognizer: UIPanGestureRecognizer?

    init(session: LumaStreamSession, pipManager: LumaPictureInPictureManager) {
        self.session = session
        self.pipManager = pipManager
        self.mtkView = MTKView(frame: .zero, device: MTLCreateSystemDefaultDevice())
        self.renderer = MetalVideoRenderer(mtkView: self.mtkView)
        super.init(frame: .zero)

        backgroundColor = .black
        isMultipleTouchEnabled = true
        isExclusiveTouch = false

        mtkView.translatesAutoresizingMaskIntoConstraints = false
        mtkView.isUserInteractionEnabled = false
        addSubview(mtkView)
        NSLayoutConstraint.activate([
            mtkView.leadingAnchor.constraint(equalTo: leadingAnchor),
            mtkView.trailingAnchor.constraint(equalTo: trailingAnchor),
            mtkView.topAnchor.constraint(equalTo: topAnchor),
            mtkView.bottomAnchor.constraint(equalTo: bottomAnchor)
        ])

        bindSessionCallbacks(session)
        installIndirectPointerRecognizers()
        let pencil = UIPencilInteraction()
        pencil.delegate = self
        addInteraction(pencil)
    }

    required init?(coder: NSCoder) {
        fatalError("init(coder:) not supported")
    }

    private func bindSessionCallbacks(_ session: LumaStreamSession) {
        session.onVideoRecovery = { [weak self] in self?.renderer?.awaitNextVideoPresentation() }
        renderer?.onFirstPresentedFrame = { [weak session] generation, presentedTime in
            session?.recordFirstPresentation(generation: generation, at: presentedTime)
        }
        session.videoDecoder.onDecodedFrame = { [weak self, weak session] pb, decodeMs, fullRange, hdr10, generation in
            self?.renderer?.enqueue(pb, isFullRange: fullRange, isHdr10: hdr10, connectionGeneration: generation)
            session?.recordDecodeLatency(decodeMs)
        }
        session.videoDecoder.onSampleBuffer = { [weak self] sampleBuffer, isIdr in
            self?.pipManager?.enqueueSampleBuffer(sampleBuffer, isIdr: isIdr)
        }
        session.videoDecoder.onYuv444Fallback = { [weak session] in
            session?.handleDecoderYuv444Fallback()
        }
        pipManager?.onRequestKeyframe = { [weak session] in
            session?.requestKeyframe()
        }
        session.onCursorShape = { [weak self] shapeId, w, h, hx, hy, rgba in
            self?.renderer?.updateCursorShape(shapeId: shapeId, width: w, height: h, hotspotX: hx, hotspotY: hy, rgbaData: rgba)
        }
        session.onCursorPos = { [weak self] shapeId, xNorm, yNorm in
            self?.renderer?.updateCursorPosition(shapeId: shapeId, xNorm: xNorm, yNorm: yNorm)
            DispatchQueue.main.async { [weak self] in self?.updateKeyboardAvoidanceShift() }
        }
        session.onStreamNativeSize = { [weak self] size in
            self?.renderer?.updateNativeDesktopSize(size)
        }
    }

    private func installIndirectPointerRecognizers() {
        let pointer = UIPointerInteraction(delegate: self)
        addInteraction(pointer)
        pointerStyleInteraction = pointer

        if #available(iOS 16.1, *) {
            let pencilHover = UIHoverGestureRecognizer(target: self, action: #selector(handlePencilHover(_:)))
            pencilHover.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.pencil.rawValue)]
            addGestureRecognizer(pencilHover)
        }
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(handleHardwareHover(_:)))
        hover.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        addGestureRecognizer(hover)
        self.hoverRecognizer = hover

        if #available(iOS 13.4, *) {
            let scroll = UIPanGestureRecognizer(target: self, action: #selector(handleIndirectScroll(_:)))
            scroll.allowedScrollTypesMask = [.continuous, .discrete]
            scroll.allowedTouchTypes = [] // Only indirect trackpad/mouse wheel; never competes with screen touches!
            addGestureRecognizer(scroll)
            self.indirectScrollRecognizer = scroll
        }
    }

    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        viewOnly ? nil : .hidden()
    }

    @objc private func handleHardwareHover(_ gr: UIHoverGestureRecognizer) {
        guard !viewOnly, controlMode != .gameMouse else { return }
        usingIndirectPointer = gr.state == .began || gr.state == .changed
        updateRemoteCursorVisibility()
        if usingIndirectPointer, let (xNorm, yNorm) = mapPointToDesktop(gr.location(in: self)) {
            session?.sendInput([.mouseMoveAbs(xNorm: xNorm, yNorm: yNorm)])
        }
    }

    private func updateRemoteCursorVisibility() {
        renderer?.showRemoteCursor = controlMode.showsRemoteDesktopCursor || usingIndirectPointer
    }

    private func handleIndirectPointer(_ touches: Set<UITouch>, event: UIEvent?, phase: UITouch.Phase) {
        guard !viewOnly, controlMode != .gameMouse,
              let pointer = touches.first(where: { $0.type == .indirectPointer }) else { return }
        usingIndirectPointer = true
        updateRemoteCursorVisibility()
        let position = mapPointToDesktop(pointer.location(in: self))
        let mask = event?.buttonMask ?? []
        let mappedButtons: [(UIEvent.ButtonMask, UInt8)] = [
            (.primary, 1), (.secondary, 2), (.button(3), 3), (.button(4), 4), (.button(5), 5),
        ]
        var next = Set(mappedButtons.compactMap { mask.contains($0.0) ? $0.1 : nil })
        if phase == .cancelled || (phase == .ended && pointer.phase == .ended && event == nil) {
            next.removeAll()
        } else if phase == .moved && event == nil {
            next = indirectButtons
        }
        if position == nil && indirectButtons.isEmpty { return }

        var batch: [InputEvent] = []
        if let (x, y) = position { batch.append(.mouseMoveAbs(xNorm: x, yNorm: y)) }
        batch += indirectButtons.subtracting(next).sorted().map { .mouseButton(button: $0, down: false) }
        batch += next.subtracting(indirectButtons).sorted().map { .mouseButton(button: $0, down: true) }
        indirectButtons = next
        if !batch.isEmpty { session?.sendInput(batch) }
    }

    @objc private func handleIndirectScroll(_ gr: UIPanGestureRecognizer) {
        guard !viewOnly, controlMode != .gameMouse, gr.state == .changed else {
            if gr.state == .ended || gr.state == .cancelled { scrollAccum.reset() }
            return
        }
        let delta = gr.translation(in: self)
        gr.setTranslation(.zero, in: self)
        let (wx, wy) = scrollAccum.step(dx: delta.x, dy: delta.y, naturalScrolling: naturalScrolling, gain: 3.5)
        if wx != 0 || wy != 0 {
            session?.sendInput([.mouseWheel(dx: wx, dy: wy)])
        }
    }

    func updateConfiguration(
        controlMode: TouchControlMode,
        viewOnly: Bool,
        virtualDragLocked: Bool,
        applePencilPenEnabled: Bool,
        fillScreen: Bool,
        pointerSensitivity: CGFloat,
        cursorScale: Float,
        naturalScrolling: Bool,
        smoothPacing: Bool,
        keyboardInsetHeight: CGFloat,
        onThreeFingerSwipeUp: (() -> Void)?,
        onThreeFingerSwipeDown: (() -> Void)?
    ) {
        let modeChanged = (self.controlMode != controlMode)
        let viewOnlyChanged = self.viewOnly != viewOnly
        let viewOnlyTurnedOn = viewOnlyChanged && viewOnly
        let penTurnedOff = self.applePencilPenEnabled && !applePencilPenEnabled

        self.controlMode = controlMode
        self.viewOnly = viewOnly
        self.virtualDragLocked = virtualDragLocked
        self.applePencilPenEnabled = applePencilPenEnabled
        self.pointerSensitivity = pointerSensitivity
        self.naturalScrolling = naturalScrolling
        self.onThreeFingerSwipeUp = onThreeFingerSwipeUp
        self.onThreeFingerSwipeDown = onThreeFingerSwipeDown

        // UU Mode Rule: instant 0ms cursor hide/show synced to mode!
        updateRemoteCursorVisibility()
        renderer?.fillScreen = fillScreen
        renderer?.cursorScale = cursorScale
        renderer?.smoothPacing = smoothPacing

        if abs(self.keyboardInsetHeight - keyboardInsetHeight) > 0.5 {
            self.keyboardInsetHeight = keyboardInsetHeight
            updateKeyboardAvoidanceShift()
        }

        if viewOnlyChanged { pointerStyleInteraction?.invalidate() }
        if modeChanged || viewOnlyTurnedOn || penTurnedOff {
            usingIndirectPointer = false
            updateRemoteCursorVisibility()
            releaseAllActiveInputs()
        }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        pipManager?.updateLayout(bounds: bounds)
        updateKeyboardAvoidanceShift()
    }

    private func updateKeyboardAvoidanceShift() {
        guard let renderer = renderer, bounds.height > 1 else { return }
        guard keyboardInsetHeight > 1 else {
            if renderer.keyboardShiftNdcY != 0 { renderer.keyboardShiftNdcY = 0 }
            return
        }
        let rect = renderer.renderedRectNormalized
        let cursorY = CGFloat(renderer.currentCursorNormalizedY)
        let unshiftedCursorY = (rect.minY + CGFloat(renderer.renderedKeyboardShiftNdcY) * 0.5
                              + rect.height * cursorY) * bounds.height
        let visibleBottom = max(0, bounds.height - keyboardInsetHeight)
        let shift = unshiftedCursorY >= visibleBottom
            ? Float(min(2, (unshiftedCursorY - visibleBottom + 16) * 2 / bounds.height))
            : 0
        if abs(renderer.keyboardShiftNdcY - shift) > 0.002 {
            renderer.keyboardShiftNdcY = shift
        }
    }

    func setZoomFromSwiftUI(_ z: Float) {
        let clamped = max(1.0, min(5.0, z))
        renderer?.zoomScale = clamped
        if clamped <= 1.001 {
            renderer?.panOffset = .zero
        }
    }

    func resetZoom() {
        renderer?.zoomScale = 1.0
        renderer?.panOffset = .zero
        onZoomChanged?(1.0)
    }

    func mapPointToDesktop(_ point: CGPoint, clampForDrag: Bool = false) -> (UInt16, UInt16)? {
        guard let renderer = renderer else { return nil }
        let rect = renderer.renderedRectNormalized
        guard bounds.width > 0, bounds.height > 0 else { return nil }
        let normalized = CGPoint(x: point.x / bounds.width, y: point.y / bounds.height)
        guard clampForDrag || rect.contains(normalized) else { return nil }
        return DesktopCoordinateMapper.mapViewPoint(
            point,
            in: bounds.size,
            renderedRectNormalized: rect
        )
    }

    func teardown() {
        longPressTimer?.cancel()
        longPressTimer = nil
        mtkView.isPaused = true
        session?.videoDecoder.onDecodedFrame = nil
        session?.videoDecoder.onSampleBuffer = nil
        session?.onVideoRecovery = nil
        session?.onCursorShape = nil
        session?.onCursorPos = nil
        session?.onStreamNativeSize = nil
        pipManager?.onRequestKeyframe = nil
    }

    /// Reliably releases active inputs over ARQ. Palm rejection can keep the pen active.
    func releaseAllActiveInputs(includePencil: Bool = true) {
        longPressTimer?.cancel()
        longPressTimer = nil

        var releases: [InputEvent] = indirectButtons.map { .mouseButton(button: $0, down: false) }
        indirectButtons.removeAll()
        if usingIndirectPointer {
            usingIndirectPointer = false
            updateRemoteCursorVisibility()
        }
        if leftButtonHeldByTouch {
            leftButtonHeldByTouch = false
            releases.append(.mouseButton(button: 1, down: false))
        }
        if !nativeTouchIdMap.isEmpty {
            for (_, tid) in nativeTouchIdMap {
                let (x, y) = nativeTouchLastNorm[tid] ?? (0, 0)
                releases.append(.touchContact(id: tid, phase: 3, xNorm: x, yNorm: y))
            }
            nativeTouchIdMap.removeAll()
            nativeTouchLastNorm.removeAll()
        }
        if includePencil && activePencilId != nil {
            activePencilId = nil
            let (x, y) = lastPencilPosition ?? (0, 0)
            lastPencilPosition = nil
            releases.append(.penContact(phase: 3, xNorm: x, yNorm: y, pressure: 0, tiltX: 0, tiltY: 0, buttons: 0))
        }
        if !releases.isEmpty {
            session?.sendInput(releases)
            session?.sendReliableReleases(releases)
        }

        fingerTouches.removeAll()
        fingerStartPoints.removeAll()
        fingerLastPoints.removeAll()
        lastTrackpadTapUpTime = 0
        lastTrackpadTapUpPoint = .zero
        resetTransientGestureState()
    }

    // MARK: - Unified 120Hz Touch & Apple Pencil Pipeline

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        handleIndirectPointer(touches, event: event, phase: .began)
        // 1. Apple Pencil PT_PEN fast path (independent of finger touch mode)
        let pencilTouches = touches.filter { $0.type == .pencil && applePencilPenEnabled }
        if !pencilTouches.isEmpty {
            handlePencilTouches(pencilTouches, event: event, phase: 0)
        }
        let regularTouches = touches.filter { $0.type != .indirectPointer && !($0.type == .pencil && applePencilPenEnabled) }
        guard !regularTouches.isEmpty else { return }

        // 2. Native 10-finger Windows multi-touch mode (`平板触控模式`)
        if controlMode == .tabletTouch && !viewOnly {
            handleNativeMultiTouch(regularTouches, phase: 0)
            return
        }

        let now = CACurrentMediaTime()
        for t in regularTouches {
            let key = ObjectIdentifier(t)
            let pt = t.location(in: self)
            fingerTouches[key] = t
            fingerStartPoints[key] = pt
            fingerLastPoints[key] = pt
        }

        let count = fingerTouches.count
        if count == 1 {
            startSingleFinger(now: now)
        } else if count == 2 {
            cancelSingleFingerToMulti()
            startTwoFinger(now: now)
        } else if count >= 3 {
            cancelSingleFingerToMulti()
            twoFingerArbiter = nil
            twoFingerIntent = .undecided
            pinchAnchor = nil
            let avgY = fingerTouches.values.map { $0.location(in: self).y }.reduce(0, +) / CGFloat(count)
            threeFingerStartY = avgY
            threeFingerTriggered = false
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        handleIndirectPointer(touches, event: event, phase: .moved)
        let pencilTouches = touches.filter { $0.type == .pencil && applePencilPenEnabled }
        if !pencilTouches.isEmpty {
            handlePencilTouches(pencilTouches, event: event, phase: 1)
        }
        let regularTouches = touches.filter { $0.type != .indirectPointer && !($0.type == .pencil && applePencilPenEnabled) }
        guard !regularTouches.isEmpty else { return }

        if controlMode == .tabletTouch && !viewOnly {
            handleNativeMultiTouch(regularTouches, phase: 1)
            return
        }

        let now = CACurrentMediaTime()
        let count = fingerTouches.count

        if count == 1, let onlyTouch = fingerTouches.values.first {
            moveSingleFinger(touch: onlyTouch, now: now)
        } else if count == 2 {
            moveTwoFingers()
        } else if count >= 3 {
            moveThreeFingers()
        }

        for t in regularTouches {
            let key = ObjectIdentifier(t)
            if fingerTouches[key] != nil {
                fingerLastPoints[key] = t.location(in: self)
            }
        }
        lastMoveTime = now
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        handleIndirectPointer(touches, event: event, phase: .ended)
        let pencilTouches = touches.filter { $0.type == .pencil && applePencilPenEnabled }
        if !pencilTouches.isEmpty {
            handlePencilTouches(pencilTouches, event: event, phase: 2)
        }
        let regularTouches = touches.filter { $0.type != .indirectPointer && !($0.type == .pencil && applePencilPenEnabled) }
        guard !regularTouches.isEmpty else { return }

        if controlMode == .tabletTouch && !viewOnly {
            handleNativeMultiTouch(regularTouches, phase: 2)
            return
        }

        let now = CACurrentMediaTime()
        let countBefore = fingerTouches.count

        if countBefore == 1, let onlyTouch = regularTouches.first {
            endSingleFinger(touch: onlyTouch, now: now)
        } else if countBefore == 2 {
            endTwoFingerIfTap(now: now)
        }

        for t in regularTouches {
            let key = ObjectIdentifier(t)
            fingerTouches.removeValue(forKey: key)
            fingerStartPoints.removeValue(forKey: key)
            fingerLastPoints.removeValue(forKey: key)
        }

        if fingerTouches.isEmpty {
            resetTransientGestureState()
        } else if fingerTouches.count == 1 {
            // Remaining finger after pinch/scroll does NOT accidentally click
            twoFingerArbiter = nil
            twoFingerIntent = .undecided
            pinchAnchor = nil
            singlePhase = .trackpadMoving
            if let rem = fingerTouches.values.first {
                let k = ObjectIdentifier(rem)
                fingerLastPoints[k] = rem.location(in: self)
            }
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        releaseAllActiveInputs()
    }

    // MARK: - Apple Pencil PT_PEN Handler

    private func handlePencilTouches(_ touches: Set<UITouch>, event: UIEvent?, phase: UInt8) {
        guard !viewOnly else { return }
        var batch: [InputEvent] = []
        for touch in touches {
            let key = ObjectIdentifier(touch)
            if phase == 2 || phase == 3 {
                guard activePencilId == key else { continue }
                activePencilId = nil
                let (x, y) = mapPointToDesktop(touch.location(in: self)) ?? lastPencilPosition ?? (0, 0)
                lastPencilPosition = nil
                batch.append(.penContact(phase: phase, xNorm: x, yNorm: y, pressure: 0,
                                         tiltX: 0, tiltY: 0, buttons: pencilEraser ? 0x02 : 0))
                continue
            }
            let samples = phase == 1 ? (event?.coalescedTouches(for: touch) ?? [touch]) : [touch]
            for sample in samples {
                guard let (x, y) = mapPointToDesktop(sample.preciseLocation(in: self)) else { continue }
                let nextPhase: UInt8 = activePencilId == key ? 1 : 0
                activePencilId = key
                lastPencilPosition = (x, y)
                let pressure = ApplePencilMath.mapPressure(force: sample.force, maxForce: sample.maximumPossibleForce)
                let azimuth = sample.azimuthUnitVector(in: self)
                let (tiltX, tiltY) = ApplePencilMath.mapTiltDegrees(altitudeRad: sample.altitudeAngle, azimuthUnitVector: azimuth)
                batch.append(.penContact(phase: nextPhase, xNorm: x, yNorm: y, pressure: pressure,
                                         tiltX: tiltX, tiltY: tiltY, buttons: pencilEraser ? 0x02 : 0))
            }
        }
        if !batch.isEmpty { session?.sendInput(batch) }
    }

    @available(iOS 16.1, *)
    @objc private func handlePencilHover(_ gesture: UIHoverGestureRecognizer) {
        guard !viewOnly, applePencilPenEnabled, activePencilId == nil,
              gesture.state == .began || gesture.state == .changed,
              let (x, y) = mapPointToDesktop(gesture.location(in: self)) else { return }
        var tiltX: Int8 = 0
        var tiltY: Int8 = 0
        if #available(iOS 16.4, *) {
            (tiltX, tiltY) = ApplePencilMath.mapTiltDegrees(
                altitudeRad: gesture.altitudeAngle,
                azimuthUnitVector: gesture.azimuthUnitVector(in: self)
            )
        }
        session?.sendInput([.penContact(phase: 4, xNorm: x, yNorm: y, pressure: 0,
                                        tiltX: tiltX, tiltY: tiltY, buttons: pencilEraser ? 0x02 : 0)])
    }

    func pencilInteractionDidTap(_ interaction: UIPencilInteraction) {
        if !viewOnly && applePencilPenEnabled { pencilEraser.toggle() }
    }

    @available(iOS 17.5, *)
    func pencilInteraction(_ interaction: UIPencilInteraction, didReceiveSqueeze squeeze: UIPencilInteraction.Squeeze) {
        if !viewOnly && applePencilPenEnabled && squeeze.phase == .ended { pencilEraser.toggle() }
    }

    // MARK: - Native 10-Finger Multi-Touch Handler (`平板触控模式`)

    private func handleNativeMultiTouch(_ touches: Set<UITouch>, phase: UInt8) {
        var batch: [InputEvent] = []
        var updated = Set<UInt32>()
        for touch in touches {
            let key = ObjectIdentifier(touch)
            let position = mapPointToDesktop(touch.location(in: self), clampForDrag: phase == 1)
            let id: UInt32
            if let existing = nativeTouchIdMap[key] {
                id = existing
            } else {
                guard phase == 0, position != nil, nativeTouchIdMap.count < 10 else { continue }
                id = nextNativeTouchId
                // Delayed reliable releases must never release a subsequent contact.
                nextNativeTouchId = id == UInt32.max ? 1 : id + 1
                nativeTouchIdMap[key] = id
            }

            let (x, y) = position ?? nativeTouchLastNorm[id] ?? (0, 0)
            if phase == 2 || phase == 3 {
                nativeTouchIdMap.removeValue(forKey: key)
                nativeTouchLastNorm.removeValue(forKey: id)
            } else {
                nativeTouchLastNorm[id] = (x, y)
            }
            updated.insert(id)
            batch.append(.touchContact(id: id, phase: phase, xNorm: x, yNorm: y))
        }
        guard !batch.isEmpty else { return }
        let releases = batch.filter { $0.isRelease }
        for (id, position) in nativeTouchLastNorm where !updated.contains(id) {
            batch.append(.touchContact(id: id, phase: 1, xNorm: position.0, yNorm: position.1))
        }
        session?.sendInput(batch)
        session?.sendReliableReleases(releases)
    }

    // MARK: - Single-Finger Isolated Handlers (DirectTouch / Trackpad / GameMouse)

    private func startSingleFinger(now: CFTimeInterval) {
        fingerStartTime = now
        lastMoveTime = now
        pointerAccel.reset()
        longPressTimer?.cancel()
        longPressTimer = nil

        guard let touch = fingerTouches.values.first else { return }
        let pt = touch.location(in: self)

        if viewOnly {
            singlePhase = .trackpadMoving
            return
        }

        switch controlMode {
        case .gameMouse:
            // Pure relative FPS camera — NEVER sends MouseMoveAbs!
            singlePhase = .trackpadMoving

        case .trackpad:
            // Double-tap-and-hold drag on trackpad (MacBook ergonomic drag)
            if !virtualDragLocked && (now - lastTrackpadTapUpTime) <= 0.28 && hypot(pt.x - lastTrackpadTapUpPoint.x, pt.y - lastTrackpadTapUpPoint.y) <= 28.0 {
                singlePhase = .draggingLeft
                leftButtonHeldByTouch = true
                session?.sendInput([.mouseButton(button: 1, down: true)])
                UIImpactFeedbackGenerator(style: .light).impactOccurred()
            } else {
                singlePhase = .pendingTap
            }

        case .directTouch:
            singlePhase = .pendingTap
            guard !virtualDragLocked else { return }
            // 420ms stationary long-press -> Windows Right Click with crisp haptic feedback
            let work = DispatchWorkItem { [weak self] in
                guard let self = self, !self.virtualDragLocked, self.singlePhase == .pendingTap, self.fingerTouches.count == 1,
                      let t = self.fingerTouches.values.first,
                      let start = self.fingerStartPoints[ObjectIdentifier(t)],
                      self.mapPointToDesktop(start) != nil else { return }
                let curPt = t.location(in: self)
                guard let (xNorm, yNorm) = self.mapPointToDesktop(curPt) else { return }
                self.singlePhase = .rightClicked
                UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                self.session?.sendInput([
                    .mouseMoveAbs(xNorm: xNorm, yNorm: yNorm),
                    .mouseButton(button: 2, down: true),
                    .mouseButton(button: 2, down: false)
                ])
            }
            longPressTimer = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: work)

        case .tabletTouch:
            break
        }
    }

    private func moveSingleFinger(touch: UITouch, now: CFTimeInterval) {
        let key = ObjectIdentifier(touch)
        let pt = touch.location(in: self)
        let startPt = fingerStartPoints[key] ?? pt
        let prevPt = fingerLastPoints[key] ?? pt
        let dx = pt.x - prevPt.x
        let dy = pt.y - prevPt.y
        let distFromStart = hypot(pt.x - startPt.x, pt.y - startPt.y)

        if viewOnly {
            // In View-Only mode, single-finger drag pans smoothly when zoomed in
            if let renderer = renderer, renderer.zoomScale > 1.01, bounds.width > 0, bounds.height > 0 {
                let dNdcX = Float(dx / bounds.width) * 2.0
                let dNdcY = Float(-dy / bounds.height) * 2.0
                renderer.panOffset = renderer.clampPanOffset(
                    SIMD2<Float>(renderer.panOffset.x + dNdcX, renderer.panOffset.y + dNdcY)
                )
            }
            return
        }

        switch controlMode {
        case .gameMouse:
            let (rx, ry) = pointerAccel.stepLinear(dx: dx, dy: dy, sensitivity: pointerSensitivity)
            if rx != 0 || ry != 0 {
                session?.sendInput([.mouseMoveRel(dx: rx, dy: ry)])
            }

        case .trackpad:
            if singlePhase == .pendingTap && distFromStart > 5.0 {
                singlePhase = .trackpadMoving
            }
            let dt = max(now - lastMoveTime, 1.0 / 240.0)
            let (rx, ry) = pointerAccel.step(dx: dx, dy: dy, dt: dt, sensitivity: pointerSensitivity)
            if rx != 0 || ry != 0 {
                session?.sendInput([.mouseMoveRel(dx: rx, dy: ry)])
            }

        case .directTouch:
            if virtualDragLocked {
                if let (x, y) = mapPointToDesktop(pt, clampForDrag: true) {
                    session?.sendInput([.mouseMoveAbs(xNorm: x, yNorm: y)])
                }
                return
            }
            guard singlePhase != .rightClicked else { return }
            if singlePhase == .pendingTap && distFromStart > 8.0 {
                longPressTimer?.cancel()
                longPressTimer = nil
                singlePhase = .draggingLeft
                if let (sx, sy) = mapPointToDesktop(startPt), let (cx, cy) = mapPointToDesktop(pt, clampForDrag: true) {
                    leftButtonHeldByTouch = true
                    session?.sendInput([
                        .mouseMoveAbs(xNorm: sx, yNorm: sy),
                        .mouseButton(button: 1, down: true),
                        .mouseMoveAbs(xNorm: cx, yNorm: cy)
                    ])
                }
            } else if singlePhase == .draggingLeft && leftButtonHeldByTouch {
                if let (cx, cy) = mapPointToDesktop(pt, clampForDrag: true) {
                    session?.sendInput([.mouseMoveAbs(xNorm: cx, yNorm: cy)])
                }
            }

        case .tabletTouch:
            break
        }
    }

    private func endSingleFinger(touch: UITouch, now: CFTimeInterval) {
        longPressTimer?.cancel()
        longPressTimer = nil
        guard !viewOnly else { return }

        let pt = touch.location(in: self)

        switch controlMode {
        case .gameMouse:
            break

        case .trackpad:
            if leftButtonHeldByTouch {
                leftButtonHeldByTouch = false
                session?.sendInput([.mouseButton(button: 1, down: false)])
            } else if singlePhase == .pendingTap && (now - fingerStartTime) < 0.30 {
                lastTrackpadTapUpTime = now
                lastTrackpadTapUpPoint = pt
                if !virtualDragLocked {
                    session?.sendInput([
                        .mouseButton(button: 1, down: true),
                        .mouseButton(button: 1, down: false)
                    ])
                }
            }

        case .directTouch:
            if virtualDragLocked {
                leftButtonHeldByTouch = false
                if let (x, y) = mapPointToDesktop(pt, clampForDrag: true) {
                    session?.sendInput([.mouseMoveAbs(xNorm: x, yNorm: y)])
                }
                return
            }
            if leftButtonHeldByTouch {
                leftButtonHeldByTouch = false
                if let (cx, cy) = mapPointToDesktop(pt, clampForDrag: true) {
                    session?.sendInput([
                        .mouseMoveAbs(xNorm: cx, yNorm: cy),
                        .mouseButton(button: 1, down: false)
                    ])
                } else {
                    session?.sendInput([.mouseButton(button: 1, down: false)])
                }
            } else if singlePhase == .pendingTap, let renderer = renderer,
                      let start = fingerStartPoints[ObjectIdentifier(touch)],
                      mapPointToDesktop(start) != nil, mapPointToDesktop(pt) != nil {
                let (nx, ny) = coordMapper.mapTapWithDoubleTapLock(
                    pt,
                    now: now,
                    in: bounds.size,
                    renderedRectNormalized: renderer.renderedRectNormalized
                )
                session?.sendInput([
                    .mouseMoveAbs(xNorm: nx, yNorm: ny),
                    .mouseButton(button: 1, down: true),
                    .mouseButton(button: 1, down: false)
                ])
            }

        case .tabletTouch:
            break
        }
    }

    private func cancelSingleFingerToMulti() {
        longPressTimer?.cancel()
        longPressTimer = nil
        if leftButtonHeldByTouch {
            leftButtonHeldByTouch = false
            session?.sendInput([.mouseButton(button: 1, down: false)])
        }
        singlePhase = .none
    }

    // MARK: - Two-Finger Arbitrated Engine (120Hz Pinch Zoom + Sub-pixel Scroll + 2-Finger Right Tap)

    private func startTwoFinger(now: CFTimeInterval) {
        let pts = fingerTouches.values.map { $0.location(in: self) }
        guard pts.count == 2 else { return }
        let a = pts[0], b = pts[1]
        twoFingerArbiter = TwoFingerGestureArbiter(pointA: a, pointB: b)
        twoFingerIntent = .undecided
        twoFingerInitialDistance = max(hypot(a.x - b.x, a.y - b.y), 1.0)
        twoFingerLastCentroid = CGPoint(x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5)
        twoFingerStartTime = now
        twoFingerMovedExceedTap = false
        scrollAccum.reset()

        if let renderer = renderer, bounds.width > 0, bounds.height > 0 {
            let centroidNorm = CGPoint(
                x: twoFingerLastCentroid.x / bounds.width,
                y: twoFingerLastCentroid.y / bounds.height
            )
            pinchAnchor = PinchZoomAnchor(
                startZoom: renderer.zoomScale,
                startPan: renderer.panOffset,
                startCentroidNorm: centroidNorm,
                startKeyboardShift: renderer.keyboardShiftNdcY
            )
        }
    }

    private func moveTwoFingers() {
        let pts = fingerTouches.values.map { $0.location(in: self) }
        guard pts.count == 2 else { return }
        let a = pts[0], b = pts[1]
        let centroid = CGPoint(x: (a.x + b.x) * 0.5, y: (a.y + b.y) * 0.5)
        let curDist = max(hypot(a.x - b.x, a.y - b.y), 1.0)

        if twoFingerIntent == .undecided, let arbiter = twoFingerArbiter {
            let next = arbiter.classify(currentA: a, currentB: b)
            if next != .undecided {
                twoFingerIntent = next
                twoFingerMovedExceedTap = true
            }
        }

        switch twoFingerIntent {
        case .pinchZoomPan:
            guard let renderer = renderer, let anchor = pinchAnchor,
                  bounds.width > 0, bounds.height > 0 else { break }
            let cumulativeScale = curDist / twoFingerInitialDistance
            let curCentroidNorm = CGPoint(x: centroid.x / bounds.width, y: centroid.y / bounds.height)
            let baseScale = computeCurrentBaseScale(renderer: renderer)
            let (nextZoom, nextPan) = anchor.evaluate(
                cumulativeScale: cumulativeScale,
                currentCentroidNorm: curCentroidNorm,
                baseScale: baseScale,
                keyboardShift: renderer.keyboardShiftNdcY
            )
            renderer.zoomScale = nextZoom
            renderer.panOffset = nextPan
            onZoomChanged?(CGFloat(nextZoom))

        case .scroll:
            guard !viewOnly else { break }
            let dx = centroid.x - twoFingerLastCentroid.x
            let dy = centroid.y - twoFingerLastCentroid.y
            let (wx, wy) = scrollAccum.step(dx: dx, dy: dy, naturalScrolling: naturalScrolling)
            if wx != 0 || wy != 0 {
                session?.sendInput([.mouseWheel(dx: wx, dy: wy)])
            }

        case .undecided:
            if hypot(centroid.x - twoFingerLastCentroid.x, centroid.y - twoFingerLastCentroid.y) > 8.0 {
                twoFingerMovedExceedTap = true
            }
        }

        twoFingerLastCentroid = centroid
    }

    private func endTwoFingerIfTap(now: CFTimeInterval) {
        guard !viewOnly, !twoFingerMovedExceedTap, twoFingerIntent == .undecided,
              (now - twoFingerStartTime) <= 0.28 else { return }
        UIImpactFeedbackGenerator(style: .light).impactOccurred()
        if controlMode == .directTouch, let (nx, ny) = mapPointToDesktop(twoFingerLastCentroid) {
            session?.sendInput([
                .mouseMoveAbs(xNorm: nx, yNorm: ny),
                .mouseButton(button: 2, down: true),
                .mouseButton(button: 2, down: false)
            ])
        } else {
            session?.sendInput([
                .mouseButton(button: 2, down: true),
                .mouseButton(button: 2, down: false)
            ])
        }
    }

    private func computeCurrentBaseScale(renderer: MetalVideoRenderer) -> SIMD2<Float> {
        let rect = renderer.renderedRectNormalized
        let z = max(renderer.zoomScale, 1.0)
        return SIMD2<Float>(
            max(Float(rect.width) / z, 0.2),
            max(Float(rect.height) / z, 0.2)
        )
    }

    // MARK: - Three-Finger Quick Gestures

    private func moveThreeFingers() {
        guard !threeFingerTriggered, let startY = threeFingerStartY, fingerTouches.count >= 3 else { return }
        let avgY = fingerTouches.values.map { $0.location(in: self).y }.reduce(0, +) / CGFloat(fingerTouches.count)
        let dy = avgY - startY
        if dy < -56 {
            threeFingerTriggered = true
            onThreeFingerSwipeUp?()
        } else if dy > 56 {
            threeFingerTriggered = true
            onThreeFingerSwipeDown?()
        }
    }

    private func resetTransientGestureState() {
        longPressTimer?.cancel()
        longPressTimer = nil
        singlePhase = .none
        twoFingerArbiter = nil
        twoFingerIntent = .undecided
        pinchAnchor = nil
        twoFingerInitialDistance = 1
        twoFingerLastCentroid = .zero
        twoFingerStartTime = 0
        twoFingerMovedExceedTap = false
        threeFingerStartY = nil
        threeFingerTriggered = false
        fingerStartTime = 0
        lastMoveTime = 0
        pointerAccel.reset()
        scrollAccum.reset()
    }
}
