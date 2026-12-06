import MetalKit
import SwiftUI
import UIKit

enum TouchControlMode: String, CaseIterable, Identifiable {
    case trackpad = "指针模式"
    case directTouch = "屏幕直触"
    case tabletTouch = "平板触控"
    case gameMouse = "游戏视角"

    var id: String { rawValue }
    var displayName: String {
        switch self {
        case .trackpad: return "鼠标指针"
        case .directTouch: return "屏幕触控"
        case .tabletTouch: return "平板多点"
        case .gameMouse: return rawValue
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
        case .directTouch: return "直触"
        case .tabletTouch: return "多点"
        case .gameMouse: return "视角"
        }
    }

    static func fromSavedRaw(_ raw: String) -> TouchControlMode? {
        if let exact = Self.allCases.first(where: { $0.rawValue == raw }) { return exact }
        // Backward compatibility with v2.2 saved labels
        switch raw {
        case "触控板": return .trackpad
        case "直接触屏": return .directTouch
        default: return nil
        }
    }
}

/// Bridge allowing SwiftUI (`StreamView`) to invoke imperative operations on `StreamMTKContainerView`
/// such as lossless desktop screenshot capture or 1-tap zoom reset without triggering view rebuilds.
final class StreamSurfaceBridge: ObservableObject {
    weak var container: StreamMTKContainerView?

    func captureScreenshot() -> UIImage? {
        container?.renderer?.captureCurrentFrameImage()
    }

    func resetZoom() {
        container?.resetZoom()
    }
}

/// Shared non-linear pointer acceleration (MacBook / UU Remote ergonomics) with sub-pixel remainder tracking.
struct PointerAccelerator {
    private var remX: CGFloat = 0
    private var remY: CGFloat = 0

    mutating func reset() {
        remX = 0
        remY = 0
    }

    mutating func step(dx: CGFloat, dy: CGFloat, dt: CFTimeInterval, sensitivity: CGFloat) -> (Int16, Int16) {
        let safeDt = max(dt, 1.0 / 240.0)
        let speed = hypot(dx, dy) / CGFloat(safeDt) // pt/s
        let accel: CGFloat
        if speed < 120 {
            accel = 0.75
        } else if speed < 600 {
            let t = (speed - 120) / 480.0
            accel = 0.75 + t * 0.75 // smooth 0.75 -> 1.50
        } else {
            let t = min(1.0, (speed - 600) / 900.0)
            accel = 1.50 + t * 1.10 // flick across 2K/4K screen up to 2.60
        }
        let fx = dx * sensitivity * accel + remX
        let fy = dy * sensitivity * accel + remY
        let ix = Int(fx.rounded(.towardZero))
        let iy = Int(fy.rounded(.towardZero))
        remX = fx - CGFloat(ix)
        remY = fy - CGFloat(iy)
        return (Int16(clamping: ix), Int16(clamping: iy))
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
        context.coordinator.attach(container: container)
        return container
    }

    func updateUIView(_ uiView: StreamMTKContainerView, context: Context) {
        bridge.container = uiView
        uiView.controlMode = controlMode
        uiView.viewOnly = viewOnly
        uiView.virtualDragLocked = virtualDragLocked
        uiView.pointerSensitivity = CGFloat(pointerSensitivity)
        uiView.naturalScrolling = naturalScrolling
        uiView.onThreeFingerSwipeUp = onThreeFingerSwipeUp
        uiView.onThreeFingerSwipeDown = onThreeFingerSwipeDown
        uiView.onZoomChanged = { [zoomBinding = $zoomScale] newZ in
            DispatchQueue.main.async {
                if abs(zoomBinding.wrappedValue - CGFloat(newZ)) > 0.01 {
                    zoomBinding.wrappedValue = CGFloat(newZ)
                }
            }
        }
        uiView.renderer?.fillScreen = fillScreen
        uiView.renderer?.smoothPacing = smoothPacing
        uiView.renderer?.cursorScale = Float(cursorScale)
        uiView.updateKeyboardAvoidance(insetHeight: keyboardInsetHeight)
    }

    final class Coordinator {
        let session: LumaStreamSession
        let pipManager: LumaPictureInPictureManager
        init(session: LumaStreamSession, pipManager: LumaPictureInPictureManager) {
            self.session = session
            self.pipManager = pipManager
        }
        func attach(container: StreamMTKContainerView) {
            container.renderer?.onFirstPresentedFrame = { [weak session] generation, time in
                session?.recordFirstPresentation(generation: generation, at: time)
            }
            session.videoDecoder.onDecodedFrame = { [weak container, weak session] pb, ms, fullRange, hdr10, generation in
                container?.renderer?.enqueue(pb, isFullRange: fullRange, isHdr10: hdr10, connectionGeneration: generation)
                session?.recordDecodeLatency(ms)
            }
            session.videoDecoder.onSampleBuffer = { [weak pipManager] sb, isIdr in
                pipManager?.enqueueSampleBuffer(sb, isIdr: isIdr)
            }
            pipManager.onRequestKeyframe = { [weak session] in
                session?.requestKeyframe()
            }
            session.onCursorShape = { [weak container] shapeId, w, h, hx, hy, rgba in
                container?.renderer?.updateCursorShape(
                    shapeId: shapeId,
                    width: w,
                    height: h,
                    hotspotX: hx,
                    hotspotY: hy,
                    rgbaData: rgba
                )
            }
            session.onCursorPos = { [weak container] shapeId, xNorm, yNorm in
                container?.renderer?.updateCursorPosition(shapeId: shapeId, xNorm: xNorm, yNorm: yNorm)
            }
        }
    }
}

/// v2.3.0 UU-Parity Touch & Gesture Surface:
/// - Deterministic 2-finger mutual-exclusion arbiter (Pinch-Zoom vs Scroll/Pan NEVER fight!)
/// - Non-linear MacBook/UU pointer acceleration curve with sub-pixel remainder tracking
/// - Direct Touch: deferred click (zero accidental clicks before pinch/scroll) + 0.42s Long-Press Ring Right-Click!
/// - Pointer Mode: single tap left-click, tap-and-hold OR 0.42s long-press drag lock, 2-finger tap right-click,
///   2-finger vertical + horizontal inertial scroll, pinch-to-zoom (1.0x~4.0x) with anchored pan!
/// - Automatic keyboard-avoidance viewport shift so typed text is never hidden behind iOS keyboard.
final class StreamMTKContainerView: UIView, UIGestureRecognizerDelegate, UIPencilInteractionDelegate {
    let mtkView = MTKView()
    var renderer: MetalVideoRenderer?
    let session: LumaStreamSession
    private weak var pipManager: LumaPictureInPictureManager?

    var controlMode: TouchControlMode = .trackpad {
        didSet { if oldValue != controlMode { cancelActiveTouch() } }
    }
    var viewOnly: Bool = false {
        didSet { if !oldValue && viewOnly { cancelActiveTouch() } }
    }
    var virtualDragLocked = false {
        didSet {
            guard oldValue != virtualDragLocked else { return }
            // The virtual mouse owns the button while its drag lock is enabled.
            cancelLongPressTimers()
            touchPhase = .idle
            lastTapEndTime = 0
        }
    }
    var pointerSensitivity: CGFloat = 1.65
    var naturalScrolling: Bool = true
    var onThreeFingerSwipeUp: (() -> Void)?
    var onThreeFingerSwipeDown: (() -> Void)?
    var onZoomChanged: ((Float) -> Void)?

    private enum SingleTouchPhase {
        case idle
        case pending       // finger down, waiting to distinguish tap / drag / long-press / multi-touch
        case moving        // trackpad cursor move or game mouse look
        case draggingLeft  // left mouse button held down
        case rightClickFired
    }

    private enum TwoFingerArbiterMode {
        case undecided
        case pinchZoom
        case scrollOrPan
    }

    private var touchPhase: SingleTouchPhase = .idle
    private var activeTouchStartPt: CGPoint = .zero
    private var activeTouchPrevPt: CGPoint = .zero
    private var activeTouchPrevTime: CFTimeInterval = 0
    private var touchStartTime: CFTimeInterval = 0
    private var lastTapEndTime: CFTimeInterval = 0
    private var touchMovedDist: CGFloat = 0
    private var pointerAccel = PointerAccelerator()

    // Long-press right-click (Direct Touch) / drag-lock (Trackpad) timer & ring UI
    private var longPressShowRingWork: DispatchWorkItem?
    private var longPressTriggerWork: DispatchWorkItem?
    private weak var activeRingLayer: CAShapeLayer?

    // Two-finger mutual-exclusion arbiter & inertia state
    private var twoFingerMode: TwoFingerArbiterMode = .undecided
    private var twoFingerPrevCenter: CGPoint = .zero
    private var twoFingerStartCenter: CGPoint = .zero
    private var twoFingerAccumSpread: CGFloat = 0
    private var twoFingerAccumTrans: CGFloat = 0
    private var scrollVelocityX: CGFloat = 0
    private var scrollVelocityY: CGFloat = 0
    private var inertiaTimer: Timer?

    // Module D2: Windows native multi-touch contact tracking (up to 10 simultaneous fingers)
    private var nativeTouchIds: [ObjectIdentifier: (id: UInt32, xNorm: UInt16, yNorm: UInt16)] = [:]
    private var nextNativeTouchId: UInt32 = 1

    init(session: LumaStreamSession, pipManager: LumaPictureInPictureManager) {
        self.session = session
        self.pipManager = pipManager
        super.init(frame: .zero)
        backgroundColor = .black
        isMultipleTouchEnabled = true

        mtkView.translatesAutoresizingMaskIntoConstraints = false
        mtkView.isUserInteractionEnabled = false
        addSubview(mtkView)
        NSLayoutConstraint.activate([
            mtkView.leadingAnchor.constraint(equalTo: leadingAnchor),
            mtkView.trailingAnchor.constraint(equalTo: trailingAnchor),
            mtkView.topAnchor.constraint(equalTo: topAnchor),
            mtkView.bottomAnchor.constraint(equalTo: bottomAnchor)
        ])

        self.renderer = MetalVideoRenderer(mtkView: mtkView)
        setupGestures()

        let pencil = UIPencilInteraction()
        pencil.delegate = self
        addInteraction(pencil)
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        inertiaTimer?.invalidate()
        cancelLongPressTimers()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        pipManager?.updateLayout(bounds: bounds)
    }

    func resetZoom() {
        renderer?.resetZoomAndPan()
        onZoomChanged?(1.0)
    }

    func updateKeyboardAvoidance(insetHeight: CGFloat) {
        guard let r = renderer else { return }
        let h = max(bounds.height, 1)
        guard insetHeight > 20 else {
            if abs(r.keyboardShiftNdcY) > 0.001 {
                r.keyboardShiftNdcY = 0
            }
            return
        }
        // Shift video upward smoothly when keyboard covers the lower portion of the screen
        // Weighted toward keeping the current remote cursor / lower desktop visible above keyboard
        let coveredFrac = min(0.55, Float(insetHeight / h))
        let cursorY = r.currentCursorNormalizedY
        let targetShift: Float
        if cursorY > 0.48 {
            targetShift = coveredFrac * 1.15
        } else {
            targetShift = coveredFrac * 0.45
        }
        if abs(r.keyboardShiftNdcY - targetShift) > 0.01 {
            r.keyboardShiftNdcY = targetShift
        }
    }

    private func setupGestures() {
        let twoTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap(_:)))
        twoTap.numberOfTouchesRequired = 2
        twoTap.delegate = self
        addGestureRecognizer(twoTap)

        let twoPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
        twoPan.minimumNumberOfTouches = 2
        twoPan.maximumNumberOfTouches = 2
        twoPan.delegate = self
        addGestureRecognizer(twoPan)

        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinch.delegate = self
        addGestureRecognizer(pinch)

        let threeUp = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerUp))
        threeUp.numberOfTouchesRequired = 3
        threeUp.direction = .up
        threeUp.delegate = self
        addGestureRecognizer(threeUp)

        let threeDown = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerDown))
        threeDown.numberOfTouchesRequired = 3
        threeDown.direction = .down
        threeDown.delegate = self
        addGestureRecognizer(threeDown)

        let threeLeft = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerAltTab))
        threeLeft.numberOfTouchesRequired = 3
        threeLeft.direction = .left
        threeLeft.delegate = self
        addGestureRecognizer(threeLeft)

        let threeRight = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerAltTab))
        threeRight.numberOfTouchesRequired = 3
        threeRight.direction = .right
        threeRight.delegate = self
        addGestureRecognizer(threeRight)

        let hover = UIHoverGestureRecognizer(target: self, action: #selector(handleHover(_:)))
        addGestureRecognizer(hover)
    }

    override func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
        if controlMode == .tabletTouch {
            if gestureRecognizer is UITapGestureRecognizer
                || gestureRecognizer is UIPanGestureRecognizer
                || gestureRecognizer is UIPinchGestureRecognizer
                || gestureRecognizer is UISwipeGestureRecognizer {
                return false
            }
        }
        return true
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        // Allow twoPan + pinch to coexist so our deterministic arbiter can lock one cleanly after 8pt
        let isTwoPanOrPinchA = (gestureRecognizer is UIPanGestureRecognizer || gestureRecognizer is UIPinchGestureRecognizer)
        let isTwoPanOrPinchB = (other is UIPanGestureRecognizer || other is UIPinchGestureRecognizer)
        if isTwoPanOrPinchA && isTwoPanOrPinchB { return true }
        return false
    }

    // Apple Pencil double-tap -> Right Click
    func pencilInteractionDidTap(_ interaction: UIPencilInteraction) {
        guard !viewOnly else { return }
        StrataHaptics.light()
        session.sendInput([
            .mouseButton(button: 2, down: true),
            .mouseButton(button: 2, down: false)
        ])
    }

    @objc private func handleTwoFingerTap(_ gr: UITapGestureRecognizer) {
        guard !viewOnly, !virtualDragLocked else { return }
        cancelLongPressTimers()
        StrataHaptics.light()
        let pt = gr.location(in: self)
        showRightClickBadge(at: pt)
        if controlMode == .directTouch {
            let norm = normalizedPoint(for: pt)
            session.sendInput([
                .mouseMoveAbs(xNorm: norm.x, yNorm: norm.y),
                .mouseButton(button: 2, down: true),
                .mouseButton(button: 2, down: false)
            ])
        } else {
            session.sendInput([
                .mouseButton(button: 2, down: true),
                .mouseButton(button: 2, down: false)
            ])
        }
    }

    @objc private func handleThreeFingerUp() {
        cancelLongPressTimers()
        StrataHaptics.light()
        onThreeFingerSwipeUp?()
    }

    @objc private func handleThreeFingerDown() {
        cancelLongPressTimers()
        StrataHaptics.light()
        onThreeFingerSwipeDown?()
    }

    @objc private func handleThreeFingerAltTab() {
        guard !viewOnly else { return }
        cancelLongPressTimers()
        StrataHaptics.light()
        session.sendInput([
            .keyEvent(vk: 0, scancode: 0x38, down: true, extended: false),
            .keyEvent(vk: 0, scancode: 0x0F, down: true, extended: false),
            .keyEvent(vk: 0, scancode: 0x0F, down: false, extended: false),
            .keyEvent(vk: 0, scancode: 0x38, down: false, extended: false)
        ])
    }

    @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
        let loc = gr.location(in: self)
        switch gr.state {
        case .began:
            cancelLongPressTimers()
            inertiaTimer?.invalidate()
            inertiaTimer = nil
            twoFingerPrevCenter = loc
            twoFingerStartCenter = loc
            twoFingerAccumTrans = 0
            if twoFingerMode != .pinchZoom {
                twoFingerMode = .undecided
            }
        case .changed:
            let dx = loc.x - twoFingerPrevCenter.x
            let dy = loc.y - twoFingerPrevCenter.y
            twoFingerPrevCenter = loc

            if twoFingerMode == .undecided {
                twoFingerAccumTrans = hypot(loc.x - twoFingerStartCenter.x, loc.y - twoFingerStartCenter.y)
                if twoFingerAccumTrans > 10 && twoFingerAccumTrans > twoFingerAccumSpread * 1.15 {
                    twoFingerMode = .scrollOrPan
                } else {
                    return
                }
            }

            if twoFingerMode == .pinchZoom {
                // Allow smooth viewport panning while pinching zoomed desktop
                panViewport(dx: dx, dy: dy)
                return
            }

            // Locked to .scrollOrPan:
            // If zoomed in (>1.05x) in Direct Touch (or viewOnly), two-finger pan glides smoothly across the desktop!
            if (controlMode == .directTouch || viewOnly), (renderer?.zoomScale ?? 1.0) > 1.05 {
                panViewport(dx: dx, dy: dy)
                return
            }

            guard !viewOnly else { return }
            let sign: CGFloat = naturalScrolling ? 1.0 : -1.0
            let wheelX = Int16(clamping: Int(-dx * sign * 4.2))
            let wheelY = Int16(clamping: Int(dy * sign * 5.6))
            if wheelX != 0 || wheelY != 0 {
                session.sendInput([.mouseWheel(dx: wheelX, dy: wheelY)])
            }
        case .ended, .cancelled:
            if twoFingerMode == .scrollOrPan, !viewOnly, !((controlMode == .directTouch) && (renderer?.zoomScale ?? 1.0) > 1.05) {
                let sign: CGFloat = naturalScrolling ? 1.0 : -1.0
                let vel = gr.velocity(in: self)
                let vx = -vel.x * sign
                let vy = vel.y * sign
                if hypot(vx, vy) > 220 {
                    startScrollInertia(vx: vx, vy: vy)
                }
            }
            resetArbiterSoon()
        default:
            break
        }
    }

    @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
        guard let r = renderer else { return }
        switch gr.state {
        case .began:
            cancelLongPressTimers()
            twoFingerAccumSpread = 0
            if twoFingerMode != .scrollOrPan {
                twoFingerMode = .undecided
            }
        case .changed:
            let spreadDelta = abs(gr.scale - 1.0) * 180.0
            if twoFingerMode == .undecided {
                twoFingerAccumSpread += spreadDelta
                if twoFingerAccumSpread > 11 && twoFingerAccumSpread >= twoFingerAccumTrans * 0.9 {
                    twoFingerMode = .pinchZoom
                } else {
                    gr.scale = 1.0
                    return
                }
            }
            guard twoFingerMode == .pinchZoom else {
                gr.scale = 1.0
                return
            }
            let oldZoom = r.zoomScale
            let nextZoom = max(1.0, min(4.0, oldZoom * Float(gr.scale)))
            if nextZoom <= 1.04 {
                r.zoomScale = 1.0
                r.panOffset = .zero
                onZoomChanged?(1.0)
            } else {
                // Anchor zoom around the user's two-finger midpoint (iOS Photos / UU Remote feel)
                let center = gr.location(in: self)
                let w = max(Float(bounds.width), 1)
                let h = max(Float(bounds.height), 1)
                let anchorNdcX = (Float(center.x) / w) * 2.0 - 1.0
                let anchorNdcY = 1.0 - (Float(center.y) / h) * 2.0
                let ratio = nextZoom / max(oldZoom, 0.001)
                let newPanX = anchorNdcX - (anchorNdcX - r.panOffset.x) * ratio
                let newPanY = anchorNdcY - (anchorNdcY - r.panOffset.y) * ratio
                r.zoomScale = nextZoom
                r.panOffset = r.clampPanOffset(SIMD2<Float>(newPanX, newPanY), forZoom: nextZoom)
                onZoomChanged?(nextZoom)
            }
            gr.scale = 1.0
        case .ended, .cancelled:
            resetArbiterSoon()
        default:
            break
        }
    }

    private func resetArbiterSoon() {
        twoFingerMode = .undecided
        twoFingerAccumSpread = 0
        twoFingerAccumTrans = 0
    }

    private func panViewport(dx: CGFloat, dy: CGFloat) {
        guard let r = renderer, r.zoomScale > 1.03 else { return }
        let w = max(Float(bounds.width), 1)
        let h = max(Float(bounds.height), 1)
        let ndcDx = (Float(dx) / w) * 2.0
        let ndcDy = -(Float(dy) / h) * 2.0
        r.panOffset = r.clampPanOffset(SIMD2<Float>(r.panOffset.x + ndcDx, r.panOffset.y + ndcDy))
    }

    private func startScrollInertia(vx: CGFloat, vy: CGFloat) {
        inertiaTimer?.invalidate()
        scrollVelocityX = max(-1600, min(1600, vx))
        scrollVelocityY = max(-1800, min(1800, vy))
        inertiaTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] timer in
            guard let self = self else { timer.invalidate(); return }
            let dx = Int16(clamping: Int(self.scrollVelocityX * (1.0 / 60.0) * 2.6))
            let dy = Int16(clamping: Int(self.scrollVelocityY * (1.0 / 60.0) * 3.5))
            if dx != 0 || dy != 0 {
                self.session.sendInput([.mouseWheel(dx: dx, dy: dy)])
            }
            self.scrollVelocityX *= 0.87
            self.scrollVelocityY *= 0.88
            if hypot(self.scrollVelocityX, self.scrollVelocityY) < 42 {
                timer.invalidate()
                self.inertiaTimer = nil
            }
        }
    }

    @objc private func handleHover(_ gr: UIHoverGestureRecognizer) {
        guard controlMode != .gameMouse, controlMode != .tabletTouch, !viewOnly else { return }
        let pt = gr.location(in: self)
        let norm = normalizedPoint(for: pt)
        session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
    }

    private func isInsideVideoRect(_ pt: CGPoint) -> Bool {
        let w = max(bounds.width, 1)
        let h = max(bounds.height, 1)
        let rect = renderer?.renderedRectNormalized ?? CGRect(x: 0, y: 0, width: 1, height: 1)
        let nx = pt.x / w
        let ny = pt.y / h
        return nx >= rect.minX && nx <= rect.maxX && ny >= rect.minY && ny <= rect.maxY
    }

    private func normalizedPoint(for pt: CGPoint) -> (x: UInt16, y: UInt16) {
        let w = max(bounds.width, 1)
        let h = max(bounds.height, 1)
        let rect = renderer?.renderedRectNormalized ?? CGRect(x: 0, y: 0, width: 1, height: 1)
        let vx = (pt.x / w - rect.minX) / max(rect.width, 0.001)
        let vy = (pt.y / h - rect.minY) / max(rect.height, 0.001)
        let cx = max(0, min(1, vx))
        let cy = max(0, min(1, vy))
        return (UInt16(cx * 65535.0), UInt16(cy * 65535.0))
    }

    // MARK: - Subtle Visual Feedback Layers (Tap Ripple, Long-Press Ring, Right-Click Badge)

    private func cancelLongPressTimers() {
        longPressShowRingWork?.cancel()
        longPressShowRingWork = nil
        longPressTriggerWork?.cancel()
        longPressTriggerWork = nil
        activeRingLayer?.removeFromSuperlayer()
        activeRingLayer = nil
    }

    private func showLongPressRing(at point: CGPoint, duration: CFTimeInterval, tint: UIColor) {
        activeRingLayer?.removeFromSuperlayer()
        let ring = CAShapeLayer()
        let r: CGFloat = 22
        let path = UIBezierPath(
            arcCenter: .zero,
            radius: r,
            startAngle: -.pi / 2,
            endAngle: .pi * 1.5,
            clockwise: true
        )
        ring.path = path.cgPath
        ring.position = point
        ring.fillColor = tint.withAlphaComponent(0.12).cgColor
        ring.strokeColor = tint.cgColor
        ring.lineWidth = 3.0
        ring.lineCap = .round
        ring.strokeEnd = 0
        layer.addSublayer(ring)
        activeRingLayer = ring

        let anim = CABasicAnimation(keyPath: "strokeEnd")
        anim.fromValue = 0.0
        anim.toValue = 1.0
        anim.duration = duration
        anim.timingFunction = CAMediaTimingFunction(name: .easeInEaseOut)
        anim.fillMode = .forwards
        anim.isRemovedOnCompletion = false
        ring.add(anim, forKey: "progress")
    }

    private func showTapRipple(at point: CGPoint, tint: UIColor = .systemBlue) {
        let ripple = CAShapeLayer()
        let r: CGFloat = 14
        ripple.path = UIBezierPath(ovalIn: CGRect(x: -r, y: -r, width: r * 2, height: r * 2)).cgPath
        ripple.position = point
        ripple.fillColor = tint.withAlphaComponent(0.22).cgColor
        ripple.strokeColor = UIColor.white.withAlphaComponent(0.82).cgColor
        ripple.lineWidth = 1.6
        layer.addSublayer(ripple)

        let scale = CABasicAnimation(keyPath: "transform.scale")
        scale.fromValue = 0.45
        scale.toValue = 1.65
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = 0.92
        fade.toValue = 0.0
        let group = CAAnimationGroup()
        group.animations = [scale, fade]
        group.duration = 0.26
        group.timingFunction = CAMediaTimingFunction(name: .easeOut)
        group.isRemovedOnCompletion = false
        group.fillMode = .forwards
        ripple.add(group, forKey: "ripple")

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.28) {
            ripple.removeFromSuperlayer()
        }
    }

    private func showRightClickBadge(at point: CGPoint) {
        showTapRipple(at: point, tint: .systemCyan)
        let label = CATextLayer()
        label.string = "右键"
        label.fontSize = 11
        label.alignmentMode = .center
        label.foregroundColor = UIColor.white.cgColor
        label.backgroundColor = UIColor.black.withAlphaComponent(0.72).cgColor
        label.cornerRadius = 7
        label.contentsScale = UIScreen.main.scale
        label.frame = CGRect(x: point.x - 20, y: max(12, point.y - 40), width: 40, height: 19)
        layer.addSublayer(label)

        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = 1.0
        fade.toValue = 0.0
        fade.beginTime = CACurrentMediaTime() + 0.28
        fade.duration = 0.22
        fade.isRemovedOnCompletion = false
        fade.fillMode = .forwards
        label.add(fade, forKey: "fade")

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.52) {
            label.removeFromSuperlayer()
        }
    }

    // MARK: - Unified Single-Finger Touch State Machine

    private func cancelActiveTouch() {
        cancelLongPressTimers()
        inertiaTimer?.invalidate()
        inertiaTimer = nil
        if touchPhase == .draggingLeft {
            session.sendInput([.mouseButton(button: 1, down: false)])
        }
        if !nativeTouchIds.isEmpty {
            let cancelEvents = nativeTouchIds.values.map {
                InputEvent.touchContact(id: $0.id, phase: 3, xNorm: $0.xNorm, yNorm: $0.yNorm)
            }
            nativeTouchIds.removeAll()
            session.sendInput(cancelEvents)
        }
        touchPhase = .idle
        lastTapEndTime = 0
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        inertiaTimer?.invalidate()
        inertiaTimer = nil

        if controlMode == .tabletTouch {
            guard !viewOnly else { return }
            var events: [InputEvent] = []
            for t in touches {
                let pt = t.location(in: self)
                guard isInsideVideoRect(pt) else { continue }
                guard nativeTouchIds.count < 10 else { continue }
                let id = nextNativeTouchId
                nextNativeTouchId &+= 1
                if nextNativeTouchId == 0 { nextNativeTouchId = 1 }
                let norm = normalizedPoint(for: pt)
                nativeTouchIds[ObjectIdentifier(t)] = (id, norm.x, norm.y)
                events.append(.touchContact(id: id, phase: 0, xNorm: norm.x, yNorm: norm.y))
            }
            if !events.isEmpty {
                session.sendInput(events)
            }
            return
        }

        let totalTouches = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled }.count ?? touches.count
        if totalTouches > 1 {
            // Multi-touch arrived: immediately abort any pending single-finger tap/long-press so zero stray clicks fire!
            cancelLongPressTimers()
            if touchPhase == .draggingLeft {
                session.sendInput([.mouseButton(button: 1, down: false)])
            }
            touchPhase = .idle
            return
        }

        guard !viewOnly, let t = touches.first else { return }
        let pt = t.location(in: self)
        let now = CACurrentMediaTime()
        activeTouchStartPt = pt
        activeTouchPrevPt = pt
        activeTouchPrevTime = now
        touchStartTime = now
        touchMovedDist = 0
        pointerAccel.reset()
        cancelLongPressTimers()

        if virtualDragLocked {
            touchPhase = .moving
            if controlMode == .directTouch || t.type == .pencil {
                let norm = normalizedPoint(for: pt)
                session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
            }
            return
        }

        // Apple Pencil always uses instant direct precision touch
        if t.type == .pencil {
            let norm = normalizedPoint(for: pt)
            touchPhase = .draggingLeft
            session.sendInput([
                .mouseMoveAbs(xNorm: norm.x, yNorm: norm.y),
                .mouseButton(button: 1, down: true)
            ])
            return
        }

        switch controlMode {
        case .directTouch:
            // Module B2: Ignore taps starting in letterbox/pillarbox black bars outside the rendered video rect
            guard isInsideVideoRect(pt) else {
                touchPhase = .idle
                return
            }
            // Defer Left-Down! Allows clean pinch/scroll without stray clicks & enables 0.42s Long-Press Right-Click
            touchPhase = .pending
            let ringWork = DispatchWorkItem { [weak self] in
                guard let self = self, self.touchPhase == .pending else { return }
                self.showLongPressRing(at: pt, duration: 0.28, tint: .systemCyan)
            }
            let fireWork = DispatchWorkItem { [weak self] in
                guard let self = self, self.touchPhase == .pending else { return }
                self.touchPhase = .rightClickFired
                self.activeRingLayer?.removeFromSuperlayer()
                self.activeRingLayer = nil
                StrataHaptics.medium()
                self.showRightClickBadge(at: pt)
                let norm = self.normalizedPoint(for: pt)
                self.session.sendInput([
                    .mouseMoveAbs(xNorm: norm.x, yNorm: norm.y),
                    .mouseButton(button: 2, down: true),
                    .mouseButton(button: 2, down: false)
                ])
            }
            longPressShowRingWork = ringWork
            longPressTriggerWork = fireWork
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.14, execute: ringWork)
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: fireWork)

        case .trackpad:
            if (now - lastTapEndTime) < 0.26 {
                // Classic tap-and-hold drag lock
                touchPhase = .draggingLeft
                StrataHaptics.light()
                session.sendInput([.mouseButton(button: 1, down: true)])
            } else {
                touchPhase = .pending
                // Also support UU-style long-press 0.42s -> drag lock (holds Left Mouse down while dragging)
                let ringWork = DispatchWorkItem { [weak self] in
                    guard let self = self, self.touchPhase == .pending else { return }
                    self.showLongPressRing(at: pt, duration: 0.28, tint: .systemBlue)
                }
                let dragLockWork = DispatchWorkItem { [weak self] in
                    guard let self = self, self.touchPhase == .pending else { return }
                    self.touchPhase = .draggingLeft
                    self.activeRingLayer?.removeFromSuperlayer()
                    self.activeRingLayer = nil
                    StrataHaptics.medium()
                    self.showTapRipple(at: pt, tint: .systemBlue)
                    self.session.sendInput([.mouseButton(button: 1, down: true)])
                }
                longPressShowRingWork = ringWork
                longPressTriggerWork = dragLockWork
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.14, execute: ringWork)
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: dragLockWork)
            }

        case .tabletTouch:
            break

        case .gameMouse:
            touchPhase = .moving
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        if controlMode == .tabletTouch {
            guard !viewOnly else { return }
            var events: [InputEvent] = []
            for t in touches {
                let key = ObjectIdentifier(t)
                guard let info = nativeTouchIds[key] else { continue }
                let norm = normalizedPoint(for: t.location(in: self))
                nativeTouchIds[key] = (info.id, norm.x, norm.y)
                events.append(.touchContact(id: info.id, phase: 1, xNorm: norm.x, yNorm: norm.y))
            }
            if !events.isEmpty {
                session.sendInput(events)
            }
            return
        }
        let totalTouches = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled }.count ?? touches.count
        guard !viewOnly, totalTouches == 1, let t = touches.first else { return }
        let pt = t.location(in: self)
        let now = CACurrentMediaTime()
        let dt = now - activeTouchPrevTime
        let dx = pt.x - activeTouchPrevPt.x
        let dy = pt.y - activeTouchPrevPt.y
        activeTouchPrevPt = pt
        activeTouchPrevTime = now
        touchMovedDist += hypot(dx, dy)

        if t.type == .pencil {
            let norm = normalizedPoint(for: pt)
            session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
            return
        }

        switch controlMode {
        case .directTouch:
            if touchPhase == .rightClickFired { return }
            if touchPhase == .pending && touchMovedDist > 5 {
                cancelLongPressTimers()
                touchPhase = .draggingLeft
                let startNorm = normalizedPoint(for: activeTouchStartPt)
                let curNorm = normalizedPoint(for: pt)
                session.sendInput([
                    .mouseMoveAbs(xNorm: startNorm.x, yNorm: startNorm.y),
                    .mouseButton(button: 1, down: true),
                    .mouseMoveAbs(xNorm: curNorm.x, yNorm: curNorm.y)
                ])
            } else if touchPhase == .draggingLeft || (virtualDragLocked && touchPhase == .moving) {
                let norm = normalizedPoint(for: pt)
                session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
            }

        case .trackpad:
            if touchPhase == .pending && touchMovedDist > 6 {
                cancelLongPressTimers()
                touchPhase = .moving
            }
            if touchPhase == .moving || touchPhase == .draggingLeft {
                let (ix, iy) = pointerAccel.step(dx: dx, dy: dy, dt: dt, sensitivity: pointerSensitivity)
                if ix != 0 || iy != 0 {
                    session.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
                }
            }

        case .tabletTouch:
            break

        case .gameMouse:
            let s = pointerSensitivity * 1.35
            let ix = Int16(clamping: Int((dx * s).rounded()))
            let iy = Int16(clamping: Int((dy * s).rounded()))
            if ix != 0 || iy != 0 {
                session.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
            }
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        if controlMode == .tabletTouch {
            var events: [InputEvent] = []
            for t in touches {
                let key = ObjectIdentifier(t)
                guard let info = nativeTouchIds.removeValue(forKey: key) else { continue }
                let norm = normalizedPoint(for: t.location(in: self))
                events.append(.touchContact(id: info.id, phase: 2, xNorm: norm.x, yNorm: norm.y))
            }
            if !events.isEmpty {
                session.sendInput(events)
            }
            return
        }
        cancelLongPressTimers()
        guard !viewOnly else {
            touchPhase = .idle
            return
        }

        let dt = CACurrentMediaTime() - touchStartTime
        switch touchPhase {
        case .draggingLeft:
            session.sendInput([.mouseButton(button: 1, down: false)])
            lastTapEndTime = 0
        case .pending:
            if dt < 0.40 && touchMovedDist < 14 {
                if controlMode == .directTouch {
                    let pt = touches.first?.location(in: self) ?? activeTouchStartPt
                    let norm = normalizedPoint(for: pt)
                    showTapRipple(at: pt)
                    session.sendInput([
                        .mouseMoveAbs(xNorm: norm.x, yNorm: norm.y),
                        .mouseButton(button: 1, down: true),
                        .mouseButton(button: 1, down: false)
                    ])
                } else if controlMode == .trackpad {
                    lastTapEndTime = CACurrentMediaTime()
                    session.sendInput([
                        .mouseButton(button: 1, down: true),
                        .mouseButton(button: 1, down: false)
                    ])
                }
            }
        case .moving:
            if controlMode == .gameMouse && dt < 0.22 && touchMovedDist < 8 {
                session.sendInput([
                    .mouseButton(button: 1, down: true),
                    .mouseButton(button: 1, down: false)
                ])
            }
        case .rightClickFired, .idle:
            break
        }
        touchPhase = .idle
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        if controlMode == .tabletTouch {
            var events: [InputEvent] = []
            for t in touches {
                let key = ObjectIdentifier(t)
                guard let info = nativeTouchIds.removeValue(forKey: key) else { continue }
                events.append(.touchContact(id: info.id, phase: 3, xNorm: info.xNorm, yNorm: info.yNorm))
            }
            if !events.isEmpty {
                session.sendInput(events)
            }
            return
        }
        cancelActiveTouch()
    }
}

/// Full-featured UIKit One-Hand Trackpad surface for iPhone Portrait on-demand touchpad drawer:
/// Supports non-linear pointer acceleration, tap left-click, tap-and-hold / 0.42s long-press drag,
/// two-finger tap right-click, and two-finger vertical + horizontal inertial scroll!
struct PortraitTrackpadSurfaceView: UIViewRepresentable {
    let session: LumaStreamSession
    var viewOnly: Bool
    var pointerSensitivity: Double
    var naturalScrolling: Bool

    func makeUIView(context: Context) -> PortraitTrackpadUIView {
        PortraitTrackpadUIView(session: session)
    }

    func updateUIView(_ uiView: PortraitTrackpadUIView, context: Context) {
        uiView.viewOnly = viewOnly
        uiView.pointerSensitivity = CGFloat(pointerSensitivity)
        uiView.naturalScrolling = naturalScrolling
    }

    static func dismantleUIView(_ uiView: PortraitTrackpadUIView, coordinator: ()) {
        uiView.cancelActiveInteraction()
    }
}

final class PortraitTrackpadUIView: UIView, UIGestureRecognizerDelegate {
    private let session: LumaStreamSession
    var viewOnly: Bool = false {
        didSet { if !oldValue && viewOnly { cancelActiveInteraction() } }
    }
    var pointerSensitivity: CGFloat = 1.65
    var naturalScrolling: Bool = true

    private var prevPt: CGPoint = .zero
    private var prevTime: CFTimeInterval = 0
    private var startTime: CFTimeInterval = 0
    private var lastTapEndTime: CFTimeInterval = 0
    private var movedDist: CGFloat = 0
    private var isDraggingLeft = false
    private var accel = PointerAccelerator()
    private var longPressWork: DispatchWorkItem?
    private var twoPrev: CGPoint = .zero
    private var velX: CGFloat = 0
    private var velY: CGFloat = 0
    private var inertiaTimer: Timer?

    init(session: LumaStreamSession) {
        self.session = session
        super.init(frame: .zero)
        backgroundColor = .clear
        isMultipleTouchEnabled = true

        let twoTap = UITapGestureRecognizer(target: self, action: #selector(onTwoTap))
        twoTap.numberOfTouchesRequired = 2
        twoTap.delegate = self
        addGestureRecognizer(twoTap)

        let twoPan = UIPanGestureRecognizer(target: self, action: #selector(onTwoPan(_:)))
        twoPan.minimumNumberOfTouches = 2
        twoPan.maximumNumberOfTouches = 2
        twoPan.delegate = self
        addGestureRecognizer(twoPan)
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        inertiaTimer?.invalidate()
        longPressWork?.cancel()
    }

    func cancelActiveInteraction() {
        longPressWork?.cancel()
        longPressWork = nil
        inertiaTimer?.invalidate()
        inertiaTimer = nil
        startTime = 0
        lastTapEndTime = 0
        if isDraggingLeft {
            isDraggingLeft = false
            session.sendInput([.mouseButton(button: 1, down: false)])
        }
    }

    @objc private func onTwoTap() {
        guard !viewOnly else { return }
        longPressWork?.cancel()
        StrataHaptics.light()
        session.sendInput([
            .mouseButton(button: 2, down: true),
            .mouseButton(button: 2, down: false)
        ])
    }

    @objc private func onTwoPan(_ gr: UIPanGestureRecognizer) {
        guard !viewOnly else { return }
        let loc = gr.location(in: self)
        let sign: CGFloat = naturalScrolling ? 1.0 : -1.0
        switch gr.state {
        case .began:
            longPressWork?.cancel()
            inertiaTimer?.invalidate()
            twoPrev = loc
        case .changed:
            let dx = loc.x - twoPrev.x
            let dy = loc.y - twoPrev.y
            twoPrev = loc
            let wx = Int16(clamping: Int(-dx * sign * 4.2))
            let wy = Int16(clamping: Int(dy * sign * 5.6))
            if wx != 0 || wy != 0 {
                session.sendInput([.mouseWheel(dx: wx, dy: wy)])
            }
        case .ended:
            let v = gr.velocity(in: self)
            velX = max(-1500, min(1500, -v.x * sign))
            velY = max(-1700, min(1700, v.y * sign))
            if hypot(velX, velY) > 220 {
                inertiaTimer?.invalidate()
                inertiaTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] t in
                    guard let self = self else { t.invalidate(); return }
                    let wx = Int16(clamping: Int(self.velX * (1.0 / 60.0) * 2.5))
                    let wy = Int16(clamping: Int(self.velY * (1.0 / 60.0) * 3.4))
                    if wx != 0 || wy != 0 {
                        self.session.sendInput([.mouseWheel(dx: wx, dy: wy)])
                    }
                    self.velX *= 0.87
                    self.velY *= 0.88
                    if hypot(self.velX, self.velY) < 42 {
                        t.invalidate()
                        self.inertiaTimer = nil
                    }
                }
            }
        default:
            break
        }
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        inertiaTimer?.invalidate()
        longPressWork?.cancel()
        let count = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled }.count ?? touches.count
        guard !viewOnly, count == 1, let t = touches.first else {
            cancelActiveInteraction()
            return
        }
        let now = CACurrentMediaTime()
        prevPt = t.location(in: self)
        prevTime = now
        startTime = now
        movedDist = 0
        accel.reset()

        if (now - lastTapEndTime) < 0.26 {
            isDraggingLeft = true
            StrataHaptics.light()
            session.sendInput([.mouseButton(button: 1, down: true)])
        } else {
            let work = DispatchWorkItem { [weak self] in
                guard let self = self, !self.viewOnly, self.startTime > 0, self.movedDist < 8 else { return }
                self.isDraggingLeft = true
                StrataHaptics.medium()
                self.session.sendInput([.mouseButton(button: 1, down: true)])
            }
            longPressWork = work
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.42, execute: work)
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        let count = event?.allTouches?.filter { $0.phase != .ended && $0.phase != .cancelled }.count ?? touches.count
        guard !viewOnly, startTime > 0, count == 1, let t = touches.first else { return }
        let pt = t.location(in: self)
        let now = CACurrentMediaTime()
        let dx = pt.x - prevPt.x
        let dy = pt.y - prevPt.y
        let dt = now - prevTime
        prevPt = pt
        prevTime = now
        movedDist += hypot(dx, dy)
        if movedDist > 8 { longPressWork?.cancel() }

        let (ix, iy) = accel.step(dx: dx, dy: dy, dt: dt, sensitivity: pointerSensitivity * 1.15)
        if ix != 0 || iy != 0 {
            session.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        longPressWork?.cancel()
        guard !viewOnly, startTime > 0 else { return }
        defer { startTime = 0 }
        if isDraggingLeft {
            isDraggingLeft = false
            session.sendInput([.mouseButton(button: 1, down: false)])
            lastTapEndTime = 0
            return
        }
        if (CACurrentMediaTime() - startTime) < 0.28 && movedDist < 10 {
            lastTapEndTime = CACurrentMediaTime()
            session.sendInput([
                .mouseButton(button: 1, down: true),
                .mouseButton(button: 1, down: false)
            ])
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        cancelActiveInteraction()
    }
}
