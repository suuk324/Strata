import SwiftUI
import UIKit

/// V5 Single-Layer UIKit 10-Finger Multi-Touch Game Keymap Overlay:
/// - Tracks EVERY active finger independently by `ObjectIdentifier(UITouch)` (true 10-finger simultaneous!).
/// - Passes untouched screen areas through to the underlying `StreamSurfaceView` (`point(inside:with:)`).
/// - Supports all 7 V5 widget types:
///   1. `wasdJoystick` (with outer-ring >88% auto-Shift sprint & floating origin option)
///   2. `lookPad` (transparent 3D camera swipe zone)
///   3. `keyButton` (hold / toggle / turbo Hz)
///   4. `mouseButton` (hold / toggle / turbo Hz)
///   5. `mobaSkillWheel` (directional vector aim + red cancel zone)
///   6. `comboKeys` (multi-scancode chord)
///   7. `macroSequence` (timed multi-step macro)
///   + `mouseWheel` & `crosshair` reticle.
/// - Releases all held keys/buttons cleanly on `touchesCancelled` / view removal so keys NEVER stick!
struct MultiTouchGameOverlayRepresentable: UIViewRepresentable {
    @ObservedObject var store: VirtualProfileStore
    @Binding var editMode: Bool
    @Binding var selectedItemId: UUID?
    var sensitivity: Double
    let isPhoneLandscape: Bool
    let sendInput: ([InputEvent]) -> Void

    func makeUIView(context: Context) -> MultiTouchGameOverlayUIView {
        let view = MultiTouchGameOverlayUIView(sendInput: sendInput)
        view.onItemSelected = { id in
            DispatchQueue.main.async {
                selectedItemId = id
            }
        }
        return view
    }

    func updateUIView(_ uiView: MultiTouchGameOverlayUIView, context: Context) {
        uiView.onItemMoved = { id, x, y in
            store.updateItems(forPhoneLandscape: isPhoneLandscape) { items in
                guard let index = items.firstIndex(where: { $0.id == id }) else { return }
                items[index].x = x
                items[index].y = y
            }
        }
        uiView.onItemDeleteRequested = { id in
            store.updateItems(forPhoneLandscape: isPhoneLandscape) { $0.removeAll { $0.id == id } }
            if selectedItemId == id { selectedItemId = nil }
        }
        uiView.sensitivity = CGFloat(sensitivity)
        uiView.editMode = editMode
        uiView.selectedEditItemId = selectedItemId
        uiView.applyProfile(store.currentProfile, isCompactPhone: isPhoneLandscape)
    }

    static func dismantleUIView(_ uiView: MultiTouchGameOverlayUIView, coordinator: ()) {
        uiView.releaseAllActiveTouches()
    }
}

final class MultiTouchGameOverlayUIView: UIView {
    private let sendInput: ([InputEvent]) -> Void
    var onItemMoved: ((UUID, Double, Double) -> Void)?
    var onItemSelected: ((UUID?) -> Void)?
    var onItemDeleteRequested: ((UUID) -> Void)?

    var selectedEditItemId: UUID? {
        didSet { if selectedEditItemId != oldValue { setNeedsDisplay() } }
    }

    var editMode: Bool = false {
        didSet {
            if editMode != oldValue {
                releaseAllActiveTouches()
                setNeedsDisplay()
            }
        }
    }
    var sensitivity: CGFloat = 1.65

    private var macroTasks: [ObjectIdentifier: [DispatchWorkItem]] = [:]
    private var macroHeldReleases: [ObjectIdentifier: InputEvent] = [:]
    private var items: [VirtualControlItem] = []
    private var overlayOpacity: CGFloat = 0.68

    private struct ActiveTouchState {
        let itemId: UUID
        let kind: VirtualControlKind
        var originPoint: CGPoint
        var currentPoint: CGPoint
        var prevPoint: CGPoint
        var activeW = false
        var activeA = false
        var activeS = false
        var activeD = false
        var activeSprint = false
        var skillCancelled = false
        var turboTimer: DispatchSourceTimer?
        var turboDown = false
    }

    private var activeTouches: [ObjectIdentifier: ActiveTouchState] = [:]
    private var toggledOnItems: Set<UUID> = []
    private var editingItemId: UUID?
    private let haptic = UIImpactFeedbackGenerator(style: .light)

    init(sendInput: @escaping ([InputEvent]) -> Void) {
        self.sendInput = sendInput
        super.init(frame: .zero)
        isOpaque = false
        backgroundColor = .clear
        isMultipleTouchEnabled = true
        contentMode = .redraw
        haptic.prepare()
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        releaseAllActiveTouches()
    }

    func applyProfile(_ profile: VirtualControlProfile, isCompactPhone: Bool) {
        let nextItems = profile.activeItems(isCompactPhone: isCompactPhone)
        let nextOp = CGFloat(profile.opacity)
        if nextItems != items || abs(nextOp - overlayOpacity) > 0.01 {
            if nextItems != items, !editMode {
                releaseAllActiveTouches()
            }
            items = nextItems
            overlayOpacity = nextOp
            setNeedsDisplay()
        }
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        if editMode { return true }
        return hitTestItem(at: point) != nil
    }

    private func frameFor(_ item: VirtualControlItem) -> CGRect {
        let w = CGFloat(item.size)
        let h = CGFloat(item.heightSize ?? item.size)
        let cx = CGFloat(item.x) * bounds.width
        let cy = CGFloat(item.y) * bounds.height
        return CGRect(x: cx - w * 0.5, y: cy - h * 0.5, width: w, height: h)
    }

    private func deleteBadgeCenter(for item: VirtualControlItem) -> CGPoint {
        let r = frameFor(item)
        return CGPoint(x: r.maxX - 4, y: r.minY + 4)
    }

    private func hitTestItem(at pt: CGPoint) -> VirtualControlItem? {
        // Prefer smaller interactive buttons over large transparent look pads
        var padFallback: VirtualControlItem?
        for item in items.reversed() {
            if item.kind == .crosshair && !editMode { continue }
            let rect = frameFor(item)
            if item.kind == .lookPad {
                if rect.contains(pt) {
                    padFallback = item
                }
            } else {
                let hitRect = rect.insetBy(dx: -8, dy: -8)
                if hitRect.contains(pt) {
                    return item
                }
            }
        }
        return padFallback
    }

    // MARK: - 10-Finger Independent Touch Tracking

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let pt = touch.location(in: self)

            if editMode {
                for item in items.reversed() {
                    let badge = deleteBadgeCenter(for: item)
                    if hypot(pt.x - badge.x, pt.y - badge.y) <= 18 {
                        releaseAllActiveTouches()
                        onItemDeleteRequested?(item.id)
                        return
                    }
                }
                if let hit = hitTestItem(at: pt) {
                    editingItemId = hit.id
                    selectedEditItemId = hit.id
                    onItemSelected?(hit.id)
                } else {
                    editingItemId = nil
                    selectedEditItemId = nil
                    onItemSelected?(nil)
                }
                setNeedsDisplay()
                continue
            }

            guard let item = hitTestItem(at: pt) else { continue }
            let tid = ObjectIdentifier(touch)
            let center = CGPoint(x: CGFloat(item.x) * bounds.width, y: CGFloat(item.y) * bounds.height)
            let origin = (item.kind == .wasdJoystick && item.floatingOrigin) ? pt : center

            var st = ActiveTouchState(
                itemId: item.id,
                kind: item.kind,
                originPoint: origin,
                currentPoint: pt,
                prevPoint: pt
            )

            switch item.kind {
            case .wasdJoystick:
                updateJoystickState(&st, item: item, at: pt)
            case .lookPad:
                break
            case .keyButton:
                haptic.impactOccurred()
                handleActionTriggerBegan(item: item, state: &st)
            case .mouseButton:
                haptic.impactOccurred()
                handleActionTriggerBegan(item: item, state: &st)
            case .mobaSkillWheel:
                haptic.impactOccurred()
                // Press skill key down to preview indicator on PC
                sendInput([.keyEvent(vk: 0, scancode: item.scancode, down: true, extended: item.extended)])
            case .comboKeys:
                haptic.impactOccurred()
                let evs = item.comboScancodes.map { InputEvent.keyEvent(vk: 0, scancode: $0, down: true, extended: false) }
                sendInput(evs)
            case .macroSequence:
                haptic.impactOccurred()
                executeMacro(steps: item.macroSteps, for: tid)
            case .mouseWheel:
                haptic.impactOccurred()
                sendInput([.mouseWheel(dx: 0, dy: item.wheelDelta)])
            case .crosshair:
                break
            }

            activeTouches[tid] = st
        }
        setNeedsDisplay()
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent?) {
        for touch in touches {
            let pt = touch.location(in: self)

            if editMode {
                if let eid = editingItemId {
                    let nx = Double(max(0.03, min(0.97, pt.x / max(bounds.width, 1))))
                    let ny = Double(max(0.05, min(0.95, pt.y / max(bounds.height, 1))))
                    if let idx = items.firstIndex(where: { $0.id == eid }) {
                        items[idx].x = nx
                        items[idx].y = ny
                    }
                    onItemMoved?(eid, nx, ny)
                }
                continue
            }

            let tid = ObjectIdentifier(touch)
            guard var st = activeTouches[tid],
                  let item = items.first(where: { $0.id == st.itemId }) else { continue }

            let dx = pt.x - st.prevPoint.x
            let dy = pt.y - st.prevPoint.y
            st.prevPoint = pt
            st.currentPoint = pt

            switch st.kind {
            case .wasdJoystick:
                updateJoystickState(&st, item: item, at: pt)
            case .lookPad:
                let s = sensitivity * 1.4
                let ix = Int16(clamping: Int((dx * s).rounded()))
                let iy = Int16(clamping: Int((dy * s).rounded()))
                if ix != 0 || iy != 0 {
                    sendInput([.mouseMoveRel(dx: ix, dy: iy)])
                }
            case .mobaSkillWheel:
                let vx = pt.x - st.originPoint.x
                let vy = pt.y - st.originPoint.y
                let dist = hypot(vx, vy)
                let cancelDist = CGFloat(item.size) * 1.65
                st.skillCancelled = dist > cancelDist
                if !st.skillCancelled && dist > 8 {
                    // Aim PC cursor around screen center in the skill wheel direction
                    let angle = atan2(vy, vx)
                    let aimRadius: CGFloat = 0.22
                    let nx = max(0.05, min(0.95, 0.5 + cos(angle) * aimRadius))
                    let ny = max(0.05, min(0.95, 0.5 + sin(angle) * aimRadius))
                    sendInput([.mouseMoveAbs(xNorm: UInt16(nx * 65535.0), yNorm: UInt16(ny * 65535.0))])
                }
            default:
                break
            }

            activeTouches[tid] = st
        }
        setNeedsDisplay()
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        if editMode {
            editingItemId = nil
            setNeedsDisplay()
            return
        }
        for touch in touches {
            finishTouch(ObjectIdentifier(touch), cancelled: false)
        }
        setNeedsDisplay()
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        if editMode {
            editingItemId = nil
            setNeedsDisplay()
            return
        }
        for touch in touches {
            finishTouch(ObjectIdentifier(touch), cancelled: true)
        }
        setNeedsDisplay()
    }

    private func finishTouch(_ tid: ObjectIdentifier, cancelled: Bool) {
        guard let st = activeTouches.removeValue(forKey: tid) else { return }
        st.turboTimer?.cancel()
        macroTasks.removeValue(forKey: tid)?.forEach { $0.cancel() }
        if let release = macroHeldReleases.removeValue(forKey: tid) { sendInput([release]) }

        guard let item = items.first(where: { $0.id == st.itemId }) else { return }

        switch st.kind {
        case .wasdJoystick:
            var evs: [InputEvent] = []
            if st.activeW { evs.append(.keyEvent(vk: 0, scancode: 0x11, down: false, extended: false)) }
            if st.activeA { evs.append(.keyEvent(vk: 0, scancode: 0x1E, down: false, extended: false)) }
            if st.activeS { evs.append(.keyEvent(vk: 0, scancode: 0x1F, down: false, extended: false)) }
            if st.activeD { evs.append(.keyEvent(vk: 0, scancode: 0x20, down: false, extended: false)) }
            if st.activeSprint { evs.append(.keyEvent(vk: 0, scancode: 0x2A, down: false, extended: false)) }
            if !evs.isEmpty { sendInput(evs) }

        case .keyButton, .mouseButton:
            if item.triggerMode == .hold {
                emitSingleAction(item: item, down: false)
            } else if item.triggerMode == .turbo && st.turboDown {
                emitSingleAction(item: item, down: false)
            }

        case .mobaSkillWheel:
            if cancelled || st.skillCancelled {
                // Cancel cast cleanly via right-click/Esc + release skill key
                sendInput([
                    .keyEvent(vk: 0, scancode: item.scancode, down: false, extended: item.extended),
                    .mouseButton(button: 2, down: true),
                    .mouseButton(button: 2, down: false)
                ])
            } else {
                // Confirm cast
                sendInput([
                    .mouseButton(button: 1, down: true),
                    .mouseButton(button: 1, down: false),
                    .keyEvent(vk: 0, scancode: item.scancode, down: false, extended: item.extended)
                ])
            }

        case .comboKeys:
            let evs = item.comboScancodes.reversed().map { InputEvent.keyEvent(vk: 0, scancode: $0, down: false, extended: false) }
            sendInput(evs)

        default:
            break
        }
    }

    func releaseAllActiveTouches() {
        let keys = Array(activeTouches.keys)
        for tid in keys {
            finishTouch(tid, cancelled: true)
        }
        for id in toggledOnItems {
            if let item = items.first(where: { $0.id == id }) {
                emitSingleAction(item: item, down: false)
            }
        }
        toggledOnItems.removeAll()
    }

    private func handleActionTriggerBegan(item: VirtualControlItem, state: inout ActiveTouchState) {
        switch item.triggerMode {
        case .hold:
            emitSingleAction(item: item, down: true)
        case .toggle:
            if toggledOnItems.contains(item.id) {
                toggledOnItems.remove(item.id)
                emitSingleAction(item: item, down: false)
            } else {
                toggledOnItems.insert(item.id)
                emitSingleAction(item: item, down: true)
            }
        case .turbo:
            let hz = max(2.0, min(30.0, item.turboHz))
            let halfPeriod = 0.5 / hz
            emitSingleAction(item: item, down: true)
            state.turboDown = true
            let itemCopy = item
            let timer = DispatchSource.makeTimerSource(queue: .main)
            timer.schedule(deadline: .now() + halfPeriod, repeating: halfPeriod)
            var isDown = true
            timer.setEventHandler { [weak self] in
                isDown.toggle()
                self?.emitSingleAction(item: itemCopy, down: isDown)
            }
            timer.resume()
            state.turboTimer = timer
        }
    }

    private func emitSingleAction(item: VirtualControlItem, down: Bool) {
        if item.kind == .mouseButton {
            sendInput([.mouseButton(button: item.mouseButton, down: down)])
        } else {
            sendInput([.keyEvent(vk: 0, scancode: item.scancode, down: down, extended: item.extended)])
        }
    }

    private func updateJoystickState(_ st: inout ActiveTouchState, item: VirtualControlItem, at pt: CGPoint) {
        let maxR = CGFloat(item.size) * 0.42
        let dx = pt.x - st.originPoint.x
        let dy = pt.y - st.originPoint.y
        let nx = dx / max(maxR, 1)
        let ny = dy / max(maxR, 1)
        let mag = hypot(nx, ny)
        let dead: CGFloat = 0.24

        let w = ny < -dead
        let s = ny > dead
        let a = nx < -dead
        let d = nx > dead
        let sprint = item.outerSprintShift && (mag >= 0.88)

        var evs: [InputEvent] = []
        if w != st.activeW { st.activeW = w; evs.append(.keyEvent(vk: 0, scancode: 0x11, down: w, extended: false)) }
        if a != st.activeA { st.activeA = a; evs.append(.keyEvent(vk: 0, scancode: 0x1E, down: a, extended: false)) }
        if s != st.activeS { st.activeS = s; evs.append(.keyEvent(vk: 0, scancode: 0x1F, down: s, extended: false)) }
        if d != st.activeD { st.activeD = d; evs.append(.keyEvent(vk: 0, scancode: 0x20, down: d, extended: false)) }
        if sprint != st.activeSprint {
            st.activeSprint = sprint
            evs.append(.keyEvent(vk: 0, scancode: 0x2A, down: sprint, extended: false))
        }
        if !evs.isEmpty {
            sendInput(evs)
        }
    }

    private func executeMacro(steps: [MacroStep], for touch: ObjectIdentifier) {
        var offsetMs = 0
        let start = DispatchTime.now()
        for step in steps {
            let down: InputEvent = step.mouseButton > 0
                ? .mouseButton(button: step.mouseButton, down: true)
                : .keyEvent(vk: 0, scancode: step.scancode, down: true, extended: step.extended)
            guard let up = down.trackedRelease else { continue }
            let press = DispatchWorkItem { [weak self] in
                self?.macroHeldReleases[touch] = up
                self?.sendInput([down])
            }
            let release = DispatchWorkItem { [weak self] in
                self?.macroHeldReleases.removeValue(forKey: touch)
                self?.sendInput([up])
            }
            macroTasks[touch, default: []].append(contentsOf: [press, release])
            let hold = max(20, step.holdMs)
            DispatchQueue.main.asyncAfter(deadline: start + .milliseconds(offsetMs), execute: press)
            DispatchQueue.main.asyncAfter(deadline: start + .milliseconds(offsetMs + hold), execute: release)
            offsetMs += hold + max(10, step.delayAfterMs)
        }
    }

    // MARK: - Crisp CoreGraphics Vector Rendering

    override func draw(_ rect: CGRect) {
        guard let ctx = UIGraphicsGetCurrentContext() else { return }
        let effectiveAlpha: CGFloat = editMode ? 0.92 : overlayOpacity

        for item in items {
            let r = frameFor(item)
            let activeState = activeTouches.values.first(where: { $0.itemId == item.id })
            let isPressed = (activeState != nil) || toggledOnItems.contains(item.id)

            switch item.kind {
            case .crosshair:
                drawCrosshair(ctx: ctx, center: CGPoint(x: r.midX, y: r.midY), size: r.width)

            case .lookPad:
                if editMode {
                    let path = UIBezierPath(roundedRect: r, cornerRadius: 18)
                    UIColor.systemCyan.withAlphaComponent(0.14).setFill()
                    path.fill()
                    UIColor.systemCyan.withAlphaComponent(0.65).setStroke()
                    path.lineWidth = 1.5
                    let dashes: [CGFloat] = [6, 4]
                    path.setLineDash(dashes, count: 2, phase: 0)
                    path.stroke()
                    drawCenteredLabel(item.label, in: r, fontSize: 12, color: .white.withAlphaComponent(0.85))
                }

            case .wasdJoystick:
                drawJoystick(ctx: ctx, rect: r, item: item, active: activeState, alpha: effectiveAlpha)

            case .mobaSkillWheel:
                drawCircleButton(ctx: ctx, rect: r, label: item.label, pressed: isPressed, accent: UIColor.systemIndigo, alpha: effectiveAlpha)
                if let st = activeState {
                    // Draw live aiming vector & cancel indicator
                    ctx.saveGState()
                    ctx.setStrokeColor((st.skillCancelled ? UIColor.systemRed : UIColor.systemCyan).withAlphaComponent(0.85).cgColor)
                    ctx.setLineWidth(3)
                    ctx.move(to: st.originPoint)
                    ctx.addLine(to: st.currentPoint)
                    ctx.strokePath()
                    if st.skillCancelled {
                        drawCenteredLabel("松手取消施法", in: CGRect(x: r.midX - 54, y: r.minY - 30, width: 108, height: 22), fontSize: 11, color: .systemRed)
                    }
                    ctx.restoreGState()
                }

            default:
                let accent: UIColor = (item.kind == .macroSequence) ? .systemOrange
                    : (item.kind == .comboKeys) ? .systemPurple
                    : UIColor(red: 0.09, green: 0.47, blue: 1.0, alpha: 1.0)
                drawCircleButton(ctx: ctx, rect: r, label: item.label, pressed: isPressed, accent: accent, alpha: effectiveAlpha)
            }

            if editMode {
                if selectedEditItemId == item.id {
                    let selPath = UIBezierPath(roundedRect: r.insetBy(dx: -5, dy: -5), cornerRadius: min(r.width, r.height) * 0.5 + 5)
                    UIColor.systemCyan.withAlphaComponent(0.92).setStroke()
                    selPath.lineWidth = 2.4
                    selPath.stroke()
                }
                let badge = deleteBadgeCenter(for: item)
                let br = CGRect(x: badge.x - 10, y: badge.y - 10, width: 20, height: 20)
                UIColor.systemRed.setFill()
                UIBezierPath(ovalIn: br).fill()
                drawCenteredLabel("×", in: br, fontSize: 14, color: .white)
            }
        }
    }

    private func drawJoystick(ctx: CGContext, rect: CGRect, item: VirtualControlItem, active: ActiveTouchState?, alpha: CGFloat) {
        let baseCenter = active?.originPoint ?? CGPoint(x: rect.midX, y: rect.midY)
        let radius = rect.width * 0.5
        let baseRect = CGRect(x: baseCenter.x - radius, y: baseCenter.y - radius, width: rect.width, height: rect.width)

        ctx.saveGState()
        // Frosted obsidian glass base
        UIColor(red: 0.08, green: 0.10, blue: 0.15, alpha: 0.42 * alpha).setFill()
        let basePath = UIBezierPath(ovalIn: baseRect)
        basePath.fill()

        // Inner frosted specular highlight ring
        let innerRect = baseRect.insetBy(dx: 2.5, dy: 2.5)
        UIColor.white.withAlphaComponent(0.14 * alpha).setStroke()
        let innerPath = UIBezierPath(ovalIn: innerRect)
        innerPath.lineWidth = 1.0
        innerPath.stroke()

        let ringColor: UIColor = (active?.activeSprint == true) ? .systemOrange : .white.withAlphaComponent(0.46 * alpha)
        ringColor.setStroke()
        basePath.lineWidth = (active?.activeSprint == true) ? 2.6 : 1.6
        basePath.stroke()

        let lblColor = UIColor.white.withAlphaComponent(0.58 * alpha)
        drawCenteredLabel("W", in: CGRect(x: baseCenter.x - 12, y: baseRect.minY + 7, width: 24, height: 16), fontSize: 10.5, color: lblColor)
        drawCenteredLabel("S", in: CGRect(x: baseCenter.x - 12, y: baseRect.maxY - 23, width: 24, height: 16), fontSize: 10.5, color: lblColor)
        drawCenteredLabel("A", in: CGRect(x: baseRect.minX + 7, y: baseCenter.y - 8, width: 20, height: 16), fontSize: 10.5, color: lblColor)
        drawCenteredLabel("D", in: CGRect(x: baseRect.maxX - 27, y: baseCenter.y - 8, width: 20, height: 16), fontSize: 10.5, color: lblColor)

        var knobCenter = baseCenter
        if let st = active {
            let maxOffset = radius * 0.62
            let dx = st.currentPoint.x - baseCenter.x
            let dy = st.currentPoint.y - baseCenter.y
            let dist = hypot(dx, dy)
            let scale = dist > maxOffset ? maxOffset / max(dist, 0.001) : 1.0
            knobCenter = CGPoint(x: baseCenter.x + dx * scale, y: baseCenter.y + dy * scale)
        }
        let knobR = radius * 0.34
        let knobRect = CGRect(x: knobCenter.x - knobR, y: knobCenter.y - knobR, width: knobR * 2, height: knobR * 2)
        let knobColor = (active?.activeSprint == true) ? UIColor.systemOrange : UIColor(red: 0.16, green: 0.52, blue: 1.0, alpha: 1.0)
        ctx.setShadow(offset: CGSize(width: 0, height: 2), blur: 10, color: knobColor.withAlphaComponent(0.55).cgColor)
        knobColor.withAlphaComponent(0.78 * alpha).setFill()
        let knobPath = UIBezierPath(ovalIn: knobRect)
        knobPath.fill()
        UIColor.white.withAlphaComponent(0.75 * alpha).setStroke()
        knobPath.lineWidth = 1.6
        knobPath.stroke()
        ctx.restoreGState()
    }

    private func drawCircleButton(ctx: CGContext, rect: CGRect, label: String, pressed: Bool, accent: UIColor, alpha: CGFloat) {
        ctx.saveGState()
        let drawRect = pressed ? rect.insetBy(dx: 2.0, dy: 2.0) : rect
        let path = UIBezierPath(ovalIn: drawRect)

        // Subtle frosted glass shadow + glow on press
        if pressed {
            ctx.setShadow(offset: .zero, blur: 14, color: accent.withAlphaComponent(0.75).cgColor)
            accent.withAlphaComponent(0.78).setFill()
        } else {
            ctx.setShadow(offset: CGSize(width: 0, height: 3), blur: 8, color: UIColor.black.withAlphaComponent(0.32).cgColor)
            UIColor(red: 0.10, green: 0.12, blue: 0.18, alpha: 0.50 * alpha).setFill()
        }
        path.fill()

        // Top inner specular glass rim
        let innerPath = UIBezierPath(ovalIn: drawRect.insetBy(dx: 1.8, dy: 1.8))
        UIColor.white.withAlphaComponent(pressed ? 0.45 : 0.18 * alpha).setStroke()
        innerPath.lineWidth = 1.0
        innerPath.stroke()

        // Outer glass edge stroke
        (pressed ? UIColor.white : UIColor.white.withAlphaComponent(0.54 * alpha)).setStroke()
        path.lineWidth = pressed ? 2.2 : 1.4
        path.stroke()
        ctx.restoreGState()

        let fontSize = max(10, min(15, drawRect.width * 0.23))
        drawCenteredLabel(label, in: drawRect.insetBy(dx: 4, dy: 4), fontSize: fontSize, color: .white.withAlphaComponent(pressed ? 1.0 : max(0.88, alpha)))
    }

    private func drawCrosshair(ctx: CGContext, center: CGPoint, size: CGFloat) {
        let half = size * 0.5
        let gap: CGFloat = 4
        ctx.saveGState()
        ctx.setStrokeColor(UIColor.systemGreen.withAlphaComponent(0.9).cgColor)
        ctx.setLineWidth(1.8)
        ctx.move(to: CGPoint(x: center.x - half, y: center.y))
        ctx.addLine(to: CGPoint(x: center.x - gap, y: center.y))
        ctx.move(to: CGPoint(x: center.x + gap, y: center.y))
        ctx.addLine(to: CGPoint(x: center.x + half, y: center.y))
        ctx.move(to: CGPoint(x: center.x, y: center.y - half))
        ctx.addLine(to: CGPoint(x: center.x, y: center.y - gap))
        ctx.move(to: CGPoint(x: center.x, y: center.y + gap))
        ctx.addLine(to: CGPoint(x: center.x, y: center.y + half))
        ctx.strokePath()
        ctx.restoreGState()
    }

    private func drawCenteredLabel(_ text: String, in rect: CGRect, fontSize: CGFloat, color: UIColor) {
        let style = NSMutableParagraphStyle()
        style.alignment = .center
        let attrs: [NSAttributedString.Key: Any] = [
            .font: UIFont.systemFont(ofSize: fontSize, weight: .bold),
            .foregroundColor: color,
            .paragraphStyle: style
        ]
        let ns = text as NSString
        let textSz = ns.size(withAttributes: attrs)
        let drawRect = CGRect(
            x: rect.minX,
            y: rect.midY - textSz.height * 0.5,
            width: rect.width,
            height: textSz.height
        )
        ns.draw(in: drawRect, withAttributes: attrs)
    }
}
