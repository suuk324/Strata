import SwiftUI

/// UU Remote 4.0 Parity Draggable Frosted Virtual Mouse Silhouette Widget:
/// - Curved top Left/Right click halves + vertical Scroll Wheel track + Drag-Lock button
/// - Clamped safely within Safe Area margins and freely draggable to any corner
struct VirtualMouseWidget: View {
    @Binding var dragLocked: Bool
    @Binding var position: CGPoint
    let bounds: CGSize
    let safeInsets: EdgeInsets
    let onMouseEvent: ([InputEvent]) -> Void
    let onClose: () -> Void

    @State private var leftPressed = false
    @State private var rightPressed = false
    @State private var wheelAccum: CGFloat = 0

    private let widgetW: CGFloat = 148
    private let widgetH: CGFloat = 152

    var body: some View {
        let clamped = clamp(position)
        VStack(spacing: 6) {
            // Drag handle bar
            HStack(spacing: 6) {
                Capsule()
                    .fill(Color.white.opacity(0.38))
                    .frame(width: 28, height: 4)
                Spacer()
                Button {
                    StrataHaptics.light()
                    if dragLocked {
                        dragLocked = false
                        onMouseEvent([.mouseButton(button: 1, down: false)])
                    }
                    onClose()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white.opacity(0.75))
                        .frame(width: 22, height: 22)
                        .background(Color.white.opacity(0.12), in: Circle())
                }
            }
            .padding(.horizontal, 8)
            .padding(.top, 6)
            .contentShape(Rectangle())
            .gesture(
                DragGesture()
                    .onChanged { val in
                        position = clamp(val.location)
                    }
            )

            // Upper Curved Mouse Buttons (Left / Wheel / Right)
            HStack(spacing: 5) {
                // Left Button
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(leftPressed ? LumaTheme.brandBlue : Color.white.opacity(0.14))
                    .overlay(
                        VStack(spacing: 2) {
                            Text("左键")
                                .font(.system(size: 11.5, weight: .bold))
                            Text("点击")
                                .font(.system(size: 9))
                                .foregroundStyle(.white.opacity(0.62))
                        }
                        .foregroundStyle(.white)
                    )
                    .frame(height: 54)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { _ in
                                if !leftPressed {
                                    leftPressed = true
                                    StrataHaptics.light()
                                    if dragLocked {
                                        dragLocked = false
                                        onMouseEvent([.mouseButton(button: 1, down: false)])
                                    } else {
                                        onMouseEvent([.mouseButton(button: 1, down: true)])
                                    }
                                }
                            }
                            .onEnded { _ in
                                if leftPressed {
                                    leftPressed = false
                                    if !dragLocked {
                                        onMouseEvent([.mouseButton(button: 1, down: false)])
                                    }
                                }
                            }
                    )

                // Center Scroll Wheel Track
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(Color.white.opacity(0.10))
                    .overlay(
                        VStack(spacing: 3) {
                            Image(systemName: "chevron.up").font(.system(size: 8.5, weight: .bold))
                            Image(systemName: "computermouse").font(.system(size: 11))
                            Image(systemName: "chevron.down").font(.system(size: 8.5, weight: .bold))
                        }
                        .foregroundStyle(LumaTheme.brandCyan)
                    )
                    .frame(width: 30, height: 54)
                    .gesture(
                        DragGesture(minimumDistance: 2)
                            .onChanged { val in
                                let dy = val.translation.height - wheelAccum
                                if abs(dy) >= 8 {
                                    let steps = Int16((-dy * 15).clamped(to: -240...240))
                                    onMouseEvent([.mouseWheel(dx: 0, dy: steps)])
                                    wheelAccum = val.translation.height
                                }
                            }
                            .onEnded { _ in
                                wheelAccum = 0
                            }
                    )

                // Right Button
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(rightPressed ? LumaTheme.brandCyan.opacity(0.75) : Color.white.opacity(0.14))
                    .overlay(
                        VStack(spacing: 2) {
                            Text("右键")
                                .font(.system(size: 11.5, weight: .bold))
                            Text("菜单")
                                .font(.system(size: 9))
                                .foregroundStyle(.white.opacity(0.62))
                        }
                        .foregroundStyle(.white)
                    )
                    .frame(height: 54)
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .onChanged { _ in
                                if !rightPressed {
                                    rightPressed = true
                                    StrataHaptics.light()
                                    onMouseEvent([.mouseButton(button: 2, down: true)])
                                }
                            }
                            .onEnded { _ in
                                if rightPressed {
                                    rightPressed = false
                                    onMouseEvent([.mouseButton(button: 2, down: false)])
                                }
                            }
                    )
            }
            .padding(.horizontal, 8)

            // Bottom Drag Lock Bar (>=44pt hit area)
            Button {
                StrataHaptics.selection()
                dragLocked.toggle()
                onMouseEvent([.mouseButton(button: 1, down: dragLocked)])
            } label: {
                HStack(spacing: 5) {
                    Image(systemName: dragLocked ? "lock.fill" : "hand.tap.fill")
                        .font(.system(size: 11))
                    Text(dragLocked ? "拖动已锁定" : "长按/拖动锁定")
                        .font(.system(size: 11, weight: .semibold))
                }
                .frame(maxWidth: .infinity)
                .frame(height: 36)
                .background(
                    dragLocked ? LumaTheme.brandBlue : Color.white.opacity(0.12),
                    in: RoundedRectangle(cornerRadius: 10, style: .continuous)
                )
                .foregroundStyle(.white)
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 8)
            .padding(.bottom, 8)
        }
        .frame(width: widgetW, height: widgetH)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 20, style: .continuous)
                .stroke(Color.white.opacity(0.20), lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.42), radius: 16, y: 6)
        .position(clamped)
    }

    private func clamp(_ pt: CGPoint) -> CGPoint {
        let minX = max(widgetW * 0.5 + 8, safeInsets.leading + widgetW * 0.5 + 8)
        let maxX = max(minX, bounds.width - max(widgetW * 0.5 + 8, safeInsets.trailing + widgetW * 0.5 + 8))
        let minY = max(widgetH * 0.5 + 12, safeInsets.top + widgetH * 0.5 + 12)
        let maxY = max(minY, bounds.height - max(widgetH * 0.5 + 12, safeInsets.bottom + widgetH * 0.5 + 12))
        return CGPoint(
            x: min(max(pt.x, minX), maxX),
            y: min(max(pt.y, minY), maxY)
        )
    }
}

private extension Comparable {
    func clamped(to range: ClosedRange<Self>) -> Self {
        min(max(self, range.lowerBound), range.upperBound)
    }
}
