import SwiftUI
import UIKit

/// Strata v3.0 UU-Aligned Translucent Liquid Glass Silhouette Virtual Mouse (for `屏幕触控` mode):
/// - Attached crisp white cursor arrow (with dark outline) directly atop an `84×116pt` oval mouse body.
/// - Dragging the palm/body glides the entire mouse smoothly and aligns the arrow tip 1:1 with Windows coordinates.
/// - Upper left curved half = Left click (supports press-and-drag directly on the mouse body for 1-hand drag-select!).
/// - Upper right curved half = Right click; center capsule = smooth sub-pixel scroll wheel.
/// - Auto-dims to 38% after 2.5s idle so it never obstructs desktop content.
struct VirtualMouseWidget: View {
    @ObservedObject var session: LumaStreamSession
    let surfaceBridge: StreamSurfaceBridge
    let canvasSize: CGSize
    let onDragLockChanged: (Bool) -> Void

    @State private var mouseCenter: CGPoint = .zero
    @State private var didInitialize = false
    @State private var dragStartCenter: CGPoint = .zero
    @State private var isDraggingBody = false
    @State private var leftPressed = false
    @State private var rightPressed = false
    @State private var dragLocked = false
    @State private var wheelDragging = false
    @State private var lastWheelY: CGFloat = 0
    @State private var wheelAccum = SubpixelScrollAccumulator()

    @State private var dimmed = false
    @State private var dimWorkItem: DispatchWorkItem?

    private let bodyW: CGFloat = 84
    private let bodyH: CGFloat = 116
    private let arrowHeadH: CGFloat = 22

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear
                .allowsHitTesting(false)

            VStack(spacing: -2) {
                // Attached top white pointer arrow (exact hotspot = top-left tip of arrow!)
                PointerArrowSilhouette()
                    .frame(width: 18, height: arrowHeadH)
                    .shadow(color: .black.opacity(0.65), radius: 3, x: 0, y: 1.5)
                    .allowsHitTesting(false)

                // Liquid Glass Oval Mouse Body
                ZStack {
                    // Main ergonomic mouse shell
                    Capsule()
                        .fill(Color.clear)
                        .frame(width: bodyW, height: bodyH)
                        .strataCapsuleGlass(
                            tint: (leftPressed || dragLocked)
                                ? Color(red: 0.14, green: 0.45, blue: 1.0).opacity(0.24)
                                : Color.black.opacity(0.18),
                            interactive: true,
                            dark: true,
                            shadowRadius: 16
                        )

                    VStack(spacing: 0) {
                        // Top curved Left / Right button halves
                        HStack(spacing: 1) {
                            // Left Mouse Button (tap = click; drag while holding = 1-hand drag selection!)
                            ZStack {
                                StrataCornerRoundedShape(
                                    topLeading: 42,
                                    bottomLeading: 4,
                                    bottomTrailing: 4,
                                    topTrailing: 4
                                )
                                .fill(
                                    (leftPressed || dragLocked)
                                        ? Color(red: 0.15, green: 0.48, blue: 1.0).opacity(0.68)
                                        : Color.white.opacity(0.08)
                                )
                                Text("L")
                                    .font(.system(size: 11, weight: .bold, design: .rounded))
                                    .foregroundStyle(.white.opacity(0.88))
                            }
                            .frame(width: (bodyW - 1) / 2, height: 48)
                            .contentShape(Rectangle())
                            .gesture(
                                DragGesture(minimumDistance: 0, coordinateSpace: .named("VirtualMouseCanvas"))
                                    .onChanged { val in
                                        wakeWidget()
                                        if !leftPressed {
                                            leftPressed = true
                                            dragStartCenter = mouseCenter
                                            sendTipMove(for: mouseCenter)
                                            session.sendInput([.mouseButton(button: 1, down: true)])
                                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                        }
                                        // Allow smooth 1-hand drag-select while holding Left button!
                                        if hypot(val.translation.width, val.translation.height) > 5 {
                                            let next = clampedCenter(
                                                CGPoint(
                                                    x: dragStartCenter.x + val.translation.width,
                                                    y: dragStartCenter.y + val.translation.height
                                                )
                                            )
                                            mouseCenter = next
                                            sendTipMove(for: next)
                                        }
                                    }
                                    .onEnded { _ in
                                        if leftPressed && !dragLocked {
                                            leftPressed = false
                                            session.sendInput([.mouseButton(button: 1, down: false)])
                                        }
                                        scheduleAutoDim()
                                    }
                            )

                            // Right Mouse Button
                            ZStack {
                                StrataCornerRoundedShape(
                                    topLeading: 4,
                                    bottomLeading: 4,
                                    bottomTrailing: 4,
                                    topTrailing: 42
                                )
                                .fill(
                                    rightPressed
                                        ? Color(red: 0.15, green: 0.48, blue: 1.0).opacity(0.68)
                                        : Color.white.opacity(0.08)
                                )
                                Text("R")
                                    .font(.system(size: 11, weight: .bold, design: .rounded))
                                    .foregroundStyle(.white.opacity(0.88))
                            }
                            .frame(width: (bodyW - 1) / 2, height: 48)
                            .contentShape(Rectangle())
                            .gesture(
                                DragGesture(minimumDistance: 0)
                                    .onChanged { _ in
                                        wakeWidget()
                                        if !rightPressed {
                                            rightPressed = true
                                            sendTipMove(for: mouseCenter)
                                            session.sendInput([.mouseButton(button: 2, down: true)])
                                            UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                        }
                                    }
                                    .onEnded { _ in
                                        if rightPressed {
                                            rightPressed = false
                                            session.sendInput([.mouseButton(button: 2, down: false)])
                                        }
                                        scheduleAutoDim()
                                    }
                            )
                        }

                        // Subtle horizontal hairline separating buttons from palm grip
                        Rectangle()
                            .fill(Color.white.opacity(0.18))
                            .frame(width: bodyW - 14, height: 0.8)

                        // Lower Palm Area: drag body to steer pointer tip directly; double-tap toggles Drag Lock
                        VStack(spacing: 4) {
                            Image(systemName: dragLocked ? "lock.fill" : "hand.draw")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(dragLocked ? Color(red: 0.35, green: 0.72, blue: 1.0) : .white.opacity(0.62))
                            Text(dragLocked ? "拖拽锁定" : "拖动移动")
                                .font(.system(size: 9, weight: .medium))
                                .foregroundStyle(.white.opacity(0.55))
                        }
                        .frame(width: bodyW, height: bodyH - 49)
                        .contentShape(Rectangle())
                        .onTapGesture(count: 2) {
                            toggleDragLock()
                        }
                        .gesture(
                            DragGesture(minimumDistance: 1, coordinateSpace: .named("VirtualMouseCanvas"))
                                .onChanged { val in
                                    wakeWidget()
                                    if !isDraggingBody {
                                        isDraggingBody = true
                                        dragStartCenter = mouseCenter
                                    }
                                    let next = clampedCenter(
                                        CGPoint(
                                            x: dragStartCenter.x + val.translation.width,
                                            y: dragStartCenter.y + val.translation.height
                                        )
                                    )
                                    mouseCenter = next
                                    sendTipMove(for: next)
                                }
                                .onEnded { _ in
                                    isDraggingBody = false
                                    scheduleAutoDim()
                                }
                        )
                    }
                    .frame(width: bodyW, height: bodyH)
                    .clipShape(Capsule())

                    // Center tactile scroll wheel pill (overlaps L/R seam)
                    Capsule()
                        .fill(wheelDragging ? Color(red: 0.22, green: 0.56, blue: 1.0) : Color.white.opacity(0.85))
                        .frame(width: 12, height: 28)
                        .shadow(color: .black.opacity(0.45), radius: 3, x: 0, y: 1)
                        .offset(y: -30)
                        .gesture(
                            DragGesture(minimumDistance: 1)
                                .onChanged { val in
                                    wakeWidget()
                                    if !wheelDragging {
                                        wheelDragging = true
                                        lastWheelY = val.location.y
                                        wheelAccum.reset()
                                    }
                                    let dy = val.location.y - lastWheelY
                                    lastWheelY = val.location.y
                                    let (_, wy) = wheelAccum.step(dx: 0, dy: dy, naturalScrolling: false, gain: 4.5)
                                    if wy != 0 {
                                        sendTipMove(for: mouseCenter)
                                        session.sendInput([.mouseWheel(dx: 0, dy: wy)])
                                    }
                                }
                                .onEnded { _ in
                                    wheelDragging = false
                                    wheelAccum.reset()
                                    scheduleAutoDim()
                                }
                        )
                }
            }
            .opacity(dimmed ? 0.38 : 1.0)
            .animation(.easeOut(duration: 0.22), value: dimmed)
            .position(x: mouseCenter.x, y: mouseCenter.y)
        }
        .coordinateSpace(name: "VirtualMouseCanvas")
        .onAppear {
            if !didInitialize && canvasSize.width > 100 && canvasSize.height > 100 {
                didInitialize = true
                mouseCenter = CGPoint(x: canvasSize.width * 0.42, y: canvasSize.height * 0.56)
                sendTipMove(for: mouseCenter)
                scheduleAutoDim()
            }
        }
        .onChange(of: canvasSize) { newSize in
            guard newSize.width > 100, newSize.height > 100 else { return }
            if !didInitialize {
                didInitialize = true
                mouseCenter = CGPoint(x: newSize.width * 0.42, y: newSize.height * 0.56)
            } else {
                mouseCenter = clampedCenter(mouseCenter)
            }
        }
        .onDisappear {
            dimWorkItem?.cancel()
            releaseHeldButtons()
        }
    }

    /// The exact screen point of the attached pointer arrow tip above the mouse body.
    private func arrowTipPoint(for center: CGPoint) -> CGPoint {
        let totalH = arrowHeadH + bodyH - 2
        return CGPoint(x: center.x - 4, y: center.y - totalH * 0.5 + 2)
    }

    private func sendTipMove(for center: CGPoint) {
        let tip = arrowTipPoint(for: center)
        if let (xNorm, yNorm) = surfaceBridge.mapContainerPointToDesktop(tip) {
            session.sendInput([.mouseMoveAbs(xNorm: xNorm, yNorm: yNorm)])
        }
    }

    private func clampedCenter(_ raw: CGPoint) -> CGPoint {
        let minX: CGFloat = bodyW * 0.5 + 8
        let maxX: CGFloat = max(minX, canvasSize.width - bodyW * 0.5 - 8)
        let minY: CGFloat = (bodyH + arrowHeadH) * 0.5 + 6
        let maxY: CGFloat = max(minY, canvasSize.height - bodyH * 0.5 - 8)
        return CGPoint(
            x: max(minX, min(maxX, raw.x)),
            y: max(minY, min(maxY, raw.y))
        )
    }

    private func toggleDragLock() {
        wakeWidget()
        dragLocked.toggle()
        onDragLockChanged(dragLocked)
        UIImpactFeedbackGenerator(style: .medium).impactOccurred()
        if dragLocked {
            sendTipMove(for: mouseCenter)
            session.sendInput([.mouseButton(button: 1, down: true)])
        } else {
            leftPressed = false
            session.sendInput([.mouseButton(button: 1, down: false)])
        }
        scheduleAutoDim()
    }

    private func releaseHeldButtons() {
        var releases: [InputEvent] = []
        if leftPressed || dragLocked {
            leftPressed = false
            dragLocked = false
            onDragLockChanged(false)
            releases.append(.mouseButton(button: 1, down: false))
        }
        if rightPressed {
            rightPressed = false
            releases.append(.mouseButton(button: 2, down: false))
        }
        if !releases.isEmpty {
            session.sendReliableReleases(releases)
        }
    }

    private func wakeWidget() {
        dimWorkItem?.cancel()
        if dimmed { dimmed = false }
    }

    private func scheduleAutoDim() {
        dimWorkItem?.cancel()
        guard !dragLocked && !leftPressed && !rightPressed else { return }
        let work = DispatchWorkItem { dimmed = true }
        dimWorkItem = work
        DispatchQueue.main.asyncAfter(deadline: .now() + 2.5, execute: work)
    }
}

/// Crisp white Windows-style cursor silhouette with dark stroke for visibility on both light & dark desktops.
private struct PointerArrowSilhouette: View {
    var body: some View {
        ZStack {
            PointerArrowShape()
                .fill(Color.white)
            PointerArrowShape()
                .stroke(Color.black.opacity(0.82), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
        }
    }
}

private struct PointerArrowShape: Shape {
    func path(in rect: CGRect) -> Path {
        var p = Path()
        p.move(to: CGPoint(x: rect.minX + 2, y: rect.minY + 1))
        p.addLine(to: CGPoint(x: rect.minX + 2, y: rect.maxY - 2))
        p.addLine(to: CGPoint(x: rect.minX + rect.width * 0.44, y: rect.maxY - 6.5))
        p.addLine(to: CGPoint(x: rect.maxX - 1.5, y: rect.maxY - 7.5))
        p.closeSubpath()
        return p
    }
}
