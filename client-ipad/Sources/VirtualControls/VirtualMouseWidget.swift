import SwiftUI

/// UU-Aligned Ergonomic Frosted Virtual Mouse:
/// - Top handle bar moves the widget position (persisted only on drag end, zero frame-drop I/O)
/// - Wide Left / Right click buttons + smooth notch-calibrated Scroll Wheel strip
/// - Bottom Palm Trackpad moves the Windows cursor directly (one-handed aim + click + drag!)
struct VirtualMouseWidget: View {
    @Binding var dragLocked: Bool
    @Binding var position: CGPoint
    let bounds: CGSize
    let safeInsets: EdgeInsets
    var pointerSensitivity: Double = 1.65
    var naturalScrolling: Bool = true
    let onMouseEvent: ([InputEvent]) -> Void
    var onPositionCommit: ((CGPoint) -> Void)? = nil
    let onClose: () -> Void

    @State private var leftPressed = false
    @State private var leftDownSent = false
    @State private var rightPressed = false
    @State private var wheelAccum: CGFloat = 0
    @State private var moveOrigin: CGPoint?
    @State private var palmPrevPt: CGPoint?
    @State private var palmMovedDist: CGFloat = 0
    @State private var palmRemX: CGFloat = 0
    @State private var palmRemY: CGFloat = 0

    @GestureState private var leftGestureActive = false
    @GestureState private var rightGestureActive = false
    @GestureState private var wheelGestureActive = false
    @GestureState private var moveGestureActive = false
    @GestureState private var palmGestureActive = false

    private let widgetW: CGFloat = 164
    private let widgetH: CGFloat = 204

    var body: some View {
        let clamped = clamp(position)
        VStack(spacing: 6) {
            // 1. Top Move Handle + Close Button
            HStack(spacing: 6) {
                HStack(spacing: 4) {
                    Image(systemName: "line.3.horizontal")
                        .font(.system(size: 10, weight: .bold))
                    Text("拖此移动")
                        .font(.system(size: 9.5, weight: .semibold))
                }
                .foregroundStyle(.white.opacity(0.68))
                Spacer()
                Button {
                    StrataHaptics.light()
                    onClose()
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 10, weight: .bold))
                        .foregroundStyle(.white.opacity(0.8))
                        .frame(width: 22, height: 22)
                        .background(Color.white.opacity(0.14), in: Circle())
                }
            }
            .padding(.horizontal, 10)
            .padding(.top, 7)
            .contentShape(Rectangle())
            .gesture(
                DragGesture(coordinateSpace: .global)
                    .updating($moveGestureActive) { _, active, _ in active = true }
                    .onChanged { value in
                        let origin = moveOrigin ?? clamped
                        moveOrigin = origin
                        position = clamp(CGPoint(
                            x: origin.x + value.translation.width,
                            y: origin.y + value.translation.height
                        ))
                    }
                    .onEnded { _ in
                        moveOrigin = nil
                        onPositionCommit?(position)
                    }
            )
            .onChange(of: moveGestureActive) { active in
                if !active && moveOrigin != nil {
                    moveOrigin = nil
                    onPositionCommit?(position)
                }
            }

            // 2. Wide Left & Right Click Buttons
            HStack(spacing: 6) {
                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(leftPressed || dragLocked ? LumaTheme.brandBlue : Color.white.opacity(0.15))
                    .overlay(
                        Text(dragLocked ? "左键(锁)" : "左键")
                            .font(.system(size: 12, weight: .bold))
                            .foregroundStyle(.white)
                    )
                    .frame(height: 44)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .updating($leftGestureActive) { _, active, _ in active = true }
                            .onChanged { _ in
                                if !leftPressed {
                                    leftPressed = true
                                    StrataHaptics.light()
                                    if dragLocked {
                                        dragLocked = false
                                        onMouseEvent([.mouseButton(button: 1, down: false)])
                                    } else {
                                        leftDownSent = true
                                        onMouseEvent([.mouseButton(button: 1, down: true)])
                                    }
                                }
                            }
                            .onEnded { _ in releaseLeft() }
                    )
                    .onChange(of: leftGestureActive) { if !$0 { releaseLeft() } }

                RoundedRectangle(cornerRadius: 12, style: .continuous)
                    .fill(rightPressed ? LumaTheme.brandCyan.opacity(0.8) : Color.white.opacity(0.15))
                    .overlay(
                        Text("右键")
                            .font(.system(size: 12, weight: .bold))
                            .foregroundStyle(.white)
                    )
                    .frame(height: 44)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 0)
                            .updating($rightGestureActive) { _, active, _ in active = true }
                            .onChanged { _ in
                                if !rightPressed {
                                    rightPressed = true
                                    StrataHaptics.light()
                                    onMouseEvent([.mouseButton(button: 2, down: true)])
                                }
                            }
                            .onEnded { _ in releaseRight() }
                    )
                    .onChange(of: rightGestureActive) { if !$0 { releaseRight() } }
            }
            .padding(.horizontal, 8)

            // 3. Dedicated Smooth Scroll Wheel + Middle Click + Drag Lock Row
            HStack(spacing: 5) {
                RoundedRectangle(cornerRadius: 10, style: .continuous)
                    .fill(wheelGestureActive ? LumaTheme.brandCyan.opacity(0.28) : Color.white.opacity(0.11))
                    .overlay(
                        HStack(spacing: 4) {
                            Image(systemName: "arrow.up.and.down")
                                .font(.system(size: 10, weight: .bold))
                                .foregroundStyle(LumaTheme.brandCyan)
                            Text("滚轮")
                                .font(.system(size: 10.5, weight: .semibold))
                                .foregroundStyle(.white)
                        }
                    )
                    .frame(height: 34)
                    .contentShape(Rectangle())
                    .gesture(
                        DragGesture(minimumDistance: 2)
                            .updating($wheelGestureActive) { _, active, _ in active = true }
                            .onChanged { val in
                                let dy = val.translation.height - wheelAccum
                                let stepPx: CGFloat = 14
                                if abs(dy) >= stepPx {
                                    let notches = Int((dy / stepPx).rounded(.towardZero))
                                    if notches != 0 {
                                        let dir = naturalScrolling ? 1 : -1
                                        let delta = Int16(clamping: notches * dir * 120)
                                        onMouseEvent([.mouseWheel(dx: 0, dy: delta)])
                                        wheelAccum += CGFloat(notches) * stepPx
                                    }
                                }
                            }
                            .onEnded { _ in wheelAccum = 0 }
                    )
                    .onChange(of: wheelGestureActive) { if !$0 { wheelAccum = 0 } }

                Button {
                    StrataHaptics.light()
                    onMouseEvent([
                        .mouseButton(button: 3, down: true),
                        .mouseButton(button: 3, down: false)
                    ])
                } label: {
                    Text("中键")
                        .font(.system(size: 10.5, weight: .semibold))
                        .frame(width: 36, height: 34)
                        .background(Color.white.opacity(0.11), in: RoundedRectangle(cornerRadius: 10))
                }
                .buttonStyle(.plain)

                Button {
                    StrataHaptics.selection()
                    dragLocked.toggle()
                    onMouseEvent([.mouseButton(button: 1, down: dragLocked)])
                } label: {
                    Image(systemName: dragLocked ? "lock.fill" : "lock.open")
                        .font(.system(size: 11, weight: .bold))
                        .frame(width: 36, height: 34)
                        .background(
                            dragLocked ? LumaTheme.brandBlue : Color.white.opacity(0.11),
                            in: RoundedRectangle(cornerRadius: 10)
                        )
                }
                .buttonStyle(.plain)
            }
            .foregroundStyle(.white)
            .padding(.horizontal, 8)

            // 4. Built-in Palm Trackpad: Drag directly moves Windows cursor, Tap clicks Left!
            RoundedRectangle(cornerRadius: 13, style: .continuous)
                .fill(palmGestureActive ? Color.white.opacity(0.16) : Color.white.opacity(0.08))
                .overlay(
                    VStack(spacing: 2) {
                        Image(systemName: "hand.draw")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(.white.opacity(0.55))
                        Text("在此滑动移光标 · 轻点左键")
                            .font(.system(size: 9.5, weight: .medium))
                            .foregroundStyle(.white.opacity(0.55))
                    }
                )
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(.horizontal, 8)
                .padding(.bottom, 8)
                .contentShape(Rectangle())
                .gesture(
                    DragGesture(minimumDistance: 0)
                        .updating($palmGestureActive) { _, active, _ in active = true }
                        .onChanged { val in
                            let cur = val.location
                            if let prev = palmPrevPt {
                                let dx = cur.x - prev.x
                                let dy = cur.y - prev.y
                                palmMovedDist += hypot(dx, dy)
                                let scale = CGFloat(pointerSensitivity) * 1.15
                                let fx = dx * scale + palmRemX
                                let fy = dy * scale + palmRemY
                                let ix = Int16(clamping: Int(fx.rounded(.towardZero)))
                                let iy = Int16(clamping: Int(fy.rounded(.towardZero)))
                                palmRemX = fx - CGFloat(ix)
                                palmRemY = fy - CGFloat(iy)
                                if ix != 0 || iy != 0 {
                                    onMouseEvent([.mouseMoveRel(dx: ix, dy: iy)])
                                }
                            }
                            palmPrevPt = cur
                        }
                        .onEnded { _ in
                            if palmMovedDist < 6 {
                                StrataHaptics.light()
                                onMouseEvent([
                                    .mouseButton(button: 1, down: true),
                                    .mouseButton(button: 1, down: false)
                                ])
                            }
                            palmPrevPt = nil
                            palmMovedDist = 0
                            palmRemX = 0
                            palmRemY = 0
                        }
                )
                .onChange(of: palmGestureActive) { active in
                    if !active {
                        palmPrevPt = nil
                        palmMovedDist = 0
                        palmRemX = 0
                        palmRemY = 0
                    }
                }
        }
        .frame(width: widgetW, height: widgetH)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 22, style: .continuous))
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 22, style: .continuous)
                .stroke(Color.white.opacity(0.22), lineWidth: 1)
        )
        .shadow(color: .black.opacity(0.45), radius: 16, y: 6)
        .position(clamped)
        .onDisappear {
            releaseLeft()
            releaseRight()
            if dragLocked {
                dragLocked = false
                onMouseEvent([.mouseButton(button: 1, down: false)])
            }
        }
    }

    private func releaseLeft() {
        leftPressed = false
        guard leftDownSent else { return }
        leftDownSent = false
        if !dragLocked { onMouseEvent([.mouseButton(button: 1, down: false)]) }
    }

    private func releaseRight() {
        guard rightPressed else { return }
        rightPressed = false
        onMouseEvent([.mouseButton(button: 2, down: false)])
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
