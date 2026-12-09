import SwiftUI
import UIKit

/// Strata v3.0 UU-Aligned Floating Circular Left/Right Mouse Buttons (for `鼠标指针` mode):
/// - Strictly matches user screenshot #3: two sleek translucent Liquid Glass circular buttons on screen.
/// - Independent touch handling allows effortless 2-hand operation: hold Left circle with left thumb
///   while swiping the trackpad canvas with right hand to drag windows or box-select text!
/// - Dragging the subtle center grip repositions the pair anywhere on screen and persists coordinates.
struct FloatingMouseButtonsOverlay: View {
    @ObservedObject var session: LumaStreamSession
    let canvasSize: CGSize
    @Binding var leftDown: Bool

    @AppStorage("strata.floatingMouseBtns.normX") private var savedNormX: Double = 0.16
    @AppStorage("strata.floatingMouseBtns.normY") private var savedNormY: Double = 0.72

    @State private var rightDown = false
    @GestureState private var leftGestureActive = false
    @GestureState private var rightGestureActive = false
    @State private var isMovingGroup = false
    @State private var dragStartCenter: CGPoint = .zero
    @State private var currentCenter: CGPoint = .zero
    @State private var initialized = false

    private let buttonDiameter: CGFloat = 56

    var body: some View {
        ZStack(alignment: .topLeading) {
            Color.clear
                .allowsHitTesting(false)

            VStack(spacing: 12) {
                // Left Mouse Circular Button
                mouseCircleButton(isLeft: true, isPressed: leftDown)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .updating($leftGestureActive) { _, active, _ in active = true }
                            .onChanged { _ in
                                if !leftDown {
                                    leftDown = true
                                    session.sendInput([.mouseButton(button: 1, down: true)])
                                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                }
                            }
                            .onEnded { _ in
                                releaseLeftMouse()
                            }
                    )
                    .onChange(of: leftGestureActive) { active in
                        if !active {
                            releaseLeftMouse()
                        }
                    }

                // Subtle draggable grip pill to reposition the button pair
                Capsule()
                    .fill(Color.white.opacity(isMovingGroup ? 0.85 : 0.34))
                    .frame(width: 28, height: 6)
                    .padding(.vertical, 2)
                    .contentShape(Rectangle().inset(by: -10))
                    .gesture(
                        DragGesture(minimumDistance: 2, coordinateSpace: .named("FloatingBtnsCanvas"))
                            .onChanged { val in
                                if !isMovingGroup {
                                    isMovingGroup = true
                                    dragStartCenter = currentCenter
                                }
                                let next = clampedCenter(
                                    CGPoint(
                                        x: dragStartCenter.x + val.translation.width,
                                        y: dragStartCenter.y + val.translation.height
                                    )
                                )
                                currentCenter = next
                            }
                            .onEnded { _ in
                                isMovingGroup = false
                                if canvasSize.width > 1, canvasSize.height > 1 {
                                    savedNormX = Double(currentCenter.x / canvasSize.width)
                                    savedNormY = Double(currentCenter.y / canvasSize.height)
                                }
                            }
                    )

                // Right Mouse Circular Button
                mouseCircleButton(isLeft: false, isPressed: rightDown)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .updating($rightGestureActive) { _, active, _ in active = true }
                            .onChanged { _ in
                                if !rightDown {
                                    rightDown = true
                                    session.sendInput([.mouseButton(button: 2, down: true)])
                                    UIImpactFeedbackGenerator(style: .light).impactOccurred()
                                }
                            }
                            .onEnded { _ in
                                releaseRightMouse()
                            }
                    )
                    .onChange(of: rightGestureActive) { active in
                        if !active {
                            releaseRightMouse()
                        }
                    }
            }
            .position(x: currentCenter.x, y: currentCenter.y)
        }
        .coordinateSpace(name: "FloatingBtnsCanvas")
        .onAppear {
            syncCenter(for: canvasSize)
        }
        .onChange(of: canvasSize) { nextSize in
            syncCenter(for: nextSize)
        }
        .onDisappear {
            var releases: [InputEvent] = []
            if leftDown {
                leftDown = false
                releases.append(.mouseButton(button: 1, down: false))
            }
            if rightDown {
                rightDown = false
                releases.append(.mouseButton(button: 2, down: false))
            }
            if !releases.isEmpty {
                session.sendReliableReleases(releases)
            }
        }
    }

    private func releaseLeftMouse() {
        if leftDown {
            leftDown = false
            session.sendInput([.mouseButton(button: 1, down: false)])
        }
    }

    private func releaseRightMouse() {
        if rightDown {
            rightDown = false
            session.sendInput([.mouseButton(button: 2, down: false)])
        }
    }

    private func mouseCircleButton(isLeft: Bool, isPressed: Bool) -> some View {
        ZStack {
            Circle()
                .fill(Color.clear)
                .frame(width: buttonDiameter, height: buttonDiameter)
                .strataCircleGlass(
                    tint: isPressed
                        ? Color(red: 0.16, green: 0.49, blue: 1.0).opacity(0.60)
                        : Color.black.opacity(0.24),
                    interactive: true,
                    dark: true,
                    shadowRadius: 12
                )

            // Crisp miniature mouse glyph with Left or Right ear highlighted (matching UU screenshot #3)
            MiniMouseHalfIcon(highlightLeft: isLeft, isPressed: isPressed)
                .frame(width: 22, height: 30)
        }
        .scaleEffect(isPressed ? 0.93 : 1.0)
        .animation(.spring(response: 0.18, dampingFraction: 0.72), value: isPressed)
    }

    private func syncCenter(for size: CGSize) {
        guard size.width > 80, size.height > 80 else { return }
        let raw = CGPoint(x: size.width * CGFloat(savedNormX), y: size.height * CGFloat(savedNormY))
        currentCenter = clampedCenter(raw, in: size)
        initialized = true
    }

    private func clampedCenter(_ pt: CGPoint, in size: CGSize? = nil) -> CGPoint {
        let s = size ?? canvasSize
        let padX: CGFloat = buttonDiameter * 0.5 + 14
        let padY: CGFloat = buttonDiameter + 30
        return CGPoint(
            x: max(padX, min(max(padX, s.width - padX), pt.x)),
            y: max(padY, min(max(padY, s.height - padY), pt.y))
        )
    }
}

private struct MiniMouseHalfIcon: View {
    let highlightLeft: Bool
    let isPressed: Bool

    var body: some View {
        ZStack {
            Capsule()
                .stroke(Color.white.opacity(0.86), lineWidth: 1.6)

            VStack(spacing: 0) {
                HStack(spacing: 1) {
                    StrataCornerRoundedShape(topLeading: 10, bottomLeading: 1, bottomTrailing: 1, topTrailing: 1)
                        .fill(highlightLeft ? (isPressed ? Color.white : Color(red: 0.25, green: 0.60, blue: 1.0)) : Color.white.opacity(0.15))
                    StrataCornerRoundedShape(topLeading: 1, bottomLeading: 1, bottomTrailing: 1, topTrailing: 10)
                        .fill(!highlightLeft ? (isPressed ? Color.white : Color(red: 0.25, green: 0.60, blue: 1.0)) : Color.white.opacity(0.15))
                }
                .frame(height: 13)
                .padding(.horizontal, 2)
                .padding(.top, 2)
                Spacer()
            }
        }
    }
}
