import MetalKit
import SwiftUI
import UIKit

enum TouchControlMode: String, CaseIterable, Identifiable {
    case trackpad = "触控板"
    case directTouch = "直接触屏"
    case gameMouse = "游戏视角"

    var id: String { rawValue }
    var icon: String {
        switch self {
        case .trackpad: return "hand.point.up.left.fill"
        case .directTouch: return "hand.tap.fill"
        case .gameMouse: return "scope"
        }
    }
}

struct StreamSurfaceView: UIViewRepresentable {
    @ObservedObject var session: LumaStreamSession
    let pipManager: LumaPictureInPictureManager
    @Binding var controlMode: TouchControlMode
    @Binding var fillScreen: Bool
    @Binding var zoomScale: CGFloat
    var viewOnly: Bool = false
    var pointerSensitivity: Double = 1.65
    var naturalScrolling: Bool = true
    var smoothPacing: Bool = false
    var onThreeFingerSwipeUp: (() -> Void)? = nil

    func makeCoordinator() -> Coordinator {
        Coordinator(session: session, pipManager: pipManager)
    }

    func makeUIView(context: Context) -> StreamMTKContainerView {
        let container = StreamMTKContainerView(session: session)
        pipManager.attach(to: container)
        context.coordinator.attach(container: container)
        return container
    }

    func updateUIView(_ uiView: StreamMTKContainerView, context: Context) {
        uiView.controlMode = controlMode
        uiView.viewOnly = viewOnly
        uiView.pointerSensitivity = CGFloat(pointerSensitivity)
        uiView.naturalScrolling = naturalScrolling
        uiView.onThreeFingerSwipeUp = onThreeFingerSwipeUp
        uiView.renderer?.fillScreen = fillScreen
        uiView.renderer?.smoothPacing = smoothPacing
        uiView.renderer?.zoomScale = Float(zoomScale)
    }

    final class Coordinator {
        let session: LumaStreamSession
        let pipManager: LumaPictureInPictureManager
        init(session: LumaStreamSession, pipManager: LumaPictureInPictureManager) {
            self.session = session
            self.pipManager = pipManager
        }
        func attach(container: StreamMTKContainerView) {
            session.videoDecoder.onDecodedFrame = { [weak container, weak session] pb, ms, fullRange, hdr10 in
                container?.renderer?.enqueue(pb, isFullRange: fullRange, isHdr10: hdr10)
                session?.recordDecodeLatency(ms)
            }
            session.videoDecoder.onSampleBuffer = { [weak pipManager] sb in
                pipManager?.enqueueSampleBuffer(sb)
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

/// Stage 3 Hardcore Touch & Gesture Surface:
/// - Trackpad Tap-and-Hold Drag (double-tap + drag holds Left Mouse cleanly for text/window selection!)
/// - Two-finger scroll with Natural/Traditional toggle + damped momentum inertia
/// - Three-finger swipe gestures (Left/Right -> Alt+Tab, Up -> toggle shortcut keyboard)
/// - Direct touch subtle visual tap ripple + Apple Pencil hover/direct precision/double-tap right-click
final class StreamMTKContainerView: UIView, UIGestureRecognizerDelegate, UIPencilInteractionDelegate {
    let mtkView = MTKView()
    var renderer: MetalVideoRenderer?
    let session: LumaStreamSession
    var controlMode: TouchControlMode = .trackpad
    var viewOnly: Bool = false
    var pointerSensitivity: CGFloat = 1.65
    var naturalScrolling: Bool = true
    var onThreeFingerSwipeUp: (() -> Void)?

    private var activeTouchPrev: CGPoint = .zero
    private var twoFingerPrevY: CGFloat = 0
    private var isDraggingLeft = false
    private var touchStartTime: CFTimeInterval = 0
    private var lastTapEndTime: CFTimeInterval = 0
    private var touchMovedDist: CGFloat = 0

    // Scroll inertia state
    private var scrollVelocityY: CGFloat = 0
    private var inertiaTimer: Timer?

    init(session: LumaStreamSession) {
        self.session = session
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
    }

    private func setupGestures() {
        // Two-finger tap -> Right Click
        let twoTap = UITapGestureRecognizer(target: self, action: #selector(handleTwoFingerTap))
        twoTap.numberOfTouchesRequired = 2
        twoTap.delegate = self
        addGestureRecognizer(twoTap)

        // Two-finger pan -> Mouse Wheel scroll with momentum inertia
        let twoPan = UIPanGestureRecognizer(target: self, action: #selector(handleTwoFingerPan(_:)))
        twoPan.minimumNumberOfTouches = 2
        twoPan.maximumNumberOfTouches = 2
        twoPan.delegate = self
        addGestureRecognizer(twoPan)

        // Three-finger swipe up -> Virtual Keyboard Bar
        let threeUp = UISwipeGestureRecognizer(target: self, action: #selector(handleThreeFingerUp))
        threeUp.numberOfTouchesRequired = 3
        threeUp.direction = .up
        threeUp.delegate = self
        addGestureRecognizer(threeUp)

        // Three-finger swipe left/right -> Alt+Tab window switch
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

        // Pinch -> Zoom office desktop
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(handlePinch(_:)))
        pinch.delegate = self
        addGestureRecognizer(pinch)

        // Hover (Apple Pencil / Magic Keyboard trackpad cursor)
        let hover = UIHoverGestureRecognizer(target: self, action: #selector(handleHover(_:)))
        addGestureRecognizer(hover)
    }

    func gestureRecognizer(_ gestureRecognizer: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        true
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

    @objc private func handleTwoFingerTap() {
        guard !viewOnly else { return }
        StrataHaptics.light()
        session.sendInput([
            .mouseButton(button: 2, down: true),
            .mouseButton(button: 2, down: false)
        ])
    }

    @objc private func handleThreeFingerUp() {
        StrataHaptics.light()
        onThreeFingerSwipeUp?()
    }

    @objc private func handleThreeFingerAltTab() {
        guard !viewOnly else { return }
        StrataHaptics.light()
        session.sendInput([
            .keyEvent(vk: 0, scancode: 0x38, down: true, extended: false),  // Alt down
            .keyEvent(vk: 0, scancode: 0x0F, down: true, extended: false),  // Tab down
            .keyEvent(vk: 0, scancode: 0x0F, down: false, extended: false), // Tab up
            .keyEvent(vk: 0, scancode: 0x38, down: false, extended: false)  // Alt up
        ])
    }

    @objc private func handleTwoFingerPan(_ gr: UIPanGestureRecognizer) {
        guard !viewOnly else { return }
        let loc = gr.location(in: self)
        let sign: CGFloat = naturalScrolling ? 1.0 : -1.0
        switch gr.state {
        case .began:
            inertiaTimer?.invalidate()
            inertiaTimer = nil
            twoFingerPrevY = loc.y
        case .changed:
            let dy = (loc.y - twoFingerPrevY) * sign
            twoFingerPrevY = loc.y
            let wheel = Int16(clamping: Int(dy * 5.8))
            if wheel != 0 {
                session.sendInput([.mouseWheel(dx: 0, dy: wheel)])
            }
        case .ended:
            let velY = gr.velocity(in: self).y * sign
            if abs(velY) > 220 {
                startScrollInertia(initialVelocity: velY)
            }
        default:
            break
        }
    }

    private func startScrollInertia(initialVelocity: CGFloat) {
        inertiaTimer?.invalidate()
        scrollVelocityY = max(-1800, min(1800, initialVelocity))
        inertiaTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] timer in
            guard let self = self else { timer.invalidate(); return }
            let delta = self.scrollVelocityY * (1.0 / 60.0) * 3.5
            let wheel = Int16(clamping: Int(delta))
            if wheel != 0 {
                self.session.sendInput([.mouseWheel(dx: 0, dy: wheel)])
            }
            self.scrollVelocityY *= 0.88
            if abs(self.scrollVelocityY) < 40 {
                timer.invalidate()
                self.inertiaTimer = nil
            }
        }
    }

    @objc private func handlePinch(_ gr: UIPinchGestureRecognizer) {
        guard let r = renderer else { return }
        if gr.state == .changed {
            let next = max(1.0, min(4.0, r.zoomScale * Float(gr.scale)))
            r.zoomScale = next
            if next <= 1.03 {
                r.zoomScale = 1.0
                r.panOffset = .zero
            }
            gr.scale = 1.0
        }
    }

    @objc private func handleHover(_ gr: UIHoverGestureRecognizer) {
        guard controlMode != .gameMouse else { return }
        let pt = gr.location(in: self)
        let norm = normalizedPoint(for: pt)
        session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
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

    private func showTapRipple(at point: CGPoint) {
        let ripple = CAShapeLayer()
        let r: CGFloat = 14
        ripple.path = UIBezierPath(ovalIn: CGRect(x: -r, y: -r, width: r * 2, height: r * 2)).cgPath
        ripple.position = point
        ripple.fillColor = UIColor.systemBlue.withAlphaComponent(0.18).cgColor
        ripple.strokeColor = UIColor.white.withAlphaComponent(0.75).cgColor
        ripple.lineWidth = 1.6
        layer.addSublayer(ripple)

        let scale = CABasicAnimation(keyPath: "transform.scale")
        scale.fromValue = 0.45
        scale.toValue = 1.65
        let fade = CABasicAnimation(keyPath: "opacity")
        fade.fromValue = 0.9
        fade.toValue = 0.0
        let group = CAAnimationGroup()
        group.animations = [scale, fade]
        group.duration = 0.28
        group.timingFunction = CAMediaTimingFunction(name: .easeOut)
        group.isRemovedOnCompletion = false
        group.fillMode = .forwards
        ripple.add(group, forKey: "ripple")

        DispatchQueue.main.asyncAfter(deadline: .now() + 0.30) {
            ripple.removeFromSuperlayer()
        }
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        inertiaTimer?.invalidate()
        inertiaTimer = nil
        guard !viewOnly, touches.count == 1, let t = touches.first, (event?.allTouches?.count ?? 1) == 1 else { return }
        let pt = t.location(in: self)
        let now = CACurrentMediaTime()
        activeTouchPrev = pt
        touchStartTime = now
        touchMovedDist = 0

        // Apple Pencil automatically uses precision direct touch even when finger is in Trackpad mode!
        if controlMode == .directTouch || t.type == .pencil {
            let norm = normalizedPoint(for: pt)
            isDraggingLeft = true
            if t.type != .pencil {
                showTapRipple(at: pt)
            }
            session.sendInput([
                .mouseMoveAbs(xNorm: norm.x, yNorm: norm.y),
                .mouseButton(button: 1, down: true)
            ])
        } else if controlMode == .trackpad && (now - lastTapEndTime) < 0.28 {
            // Stage 3: Trackpad Tap-and-Hold Drag! Second quick touch holds Left Mouse down for effortless dragging.
            isDraggingLeft = true
            StrataHaptics.light()
            session.sendInput([.mouseButton(button: 1, down: true)])
        }
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        guard !viewOnly, touches.count == 1, let t = touches.first, (event?.allTouches?.count ?? 1) == 1 else { return }
        let pt = t.location(in: self)
        let dx = pt.x - activeTouchPrev.x
        let dy = pt.y - activeTouchPrev.y
        activeTouchPrev = pt
        touchMovedDist += hypot(dx, dy)

        if t.type == .pencil {
            let norm = normalizedPoint(for: pt)
            session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
            return
        }

        switch controlMode {
        case .directTouch:
            let norm = normalizedPoint(for: pt)
            session.sendInput([.mouseMoveAbs(xNorm: norm.x, yNorm: norm.y)])
        case .trackpad:
            let ix = Int16(clamping: Int((dx * pointerSensitivity).rounded()))
            let iy = Int16(clamping: Int((dy * pointerSensitivity).rounded()))
            if ix != 0 || iy != 0 {
                session.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
            }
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
        guard !viewOnly else { return }
        if isDraggingLeft {
            isDraggingLeft = false
            session.sendInput([.mouseButton(button: 1, down: false)])
            lastTapEndTime = 0
            return
        }
        let dt = CACurrentMediaTime() - touchStartTime
        if controlMode == .trackpad && dt < 0.24 && touchMovedDist < 10 {
            lastTapEndTime = CACurrentMediaTime()
            session.sendInput([
                .mouseButton(button: 1, down: true),
                .mouseButton(button: 1, down: false)
            ])
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        if isDraggingLeft {
            isDraggingLeft = false
            session.sendInput([.mouseButton(button: 1, down: false)])
        }
    }
}
