import SwiftUI

struct VirtualGamepadOverlayView: View {
    @ObservedObject var store: VirtualProfileStore
    @Binding var editMode: Bool
    let sendInput: ([InputEvent]) -> Void

    @State private var showAddKeySheet = false

    private let quickKeyLibrary: [(String, UInt16, Bool)] = [
        ("W", 0x11, false), ("A", 0x1E, false), ("S", 0x1F, false), ("D", 0x20, false),
        ("Q", 0x10, false), ("E", 0x12, false), ("R", 0x13, false), ("F", 0x21, false),
        ("G", 0x22, false), ("C", 0x2E, false), ("V", 0x2F, false), ("Z", 0x2C, false),
        ("X", 0x2D, false), ("1", 0x02, false), ("2", 0x03, false), ("3", 0x04, false),
        ("4", 0x05, false), ("Space", 0x39, false), ("Shift", 0x2A, false), ("Ctrl", 0x1D, false),
        ("Alt", 0x38, false), ("Tab", 0x0F, false), ("Esc", 0x01, false), ("Enter", 0x1C, false)
    ]

    var body: some View {
        GeometryReader { geo in
            ZStack {
                ForEach($store.profiles[min(store.selectedIndex, store.profiles.count - 1)].items) { $item in
                    Group {
                        if item.kind == .wasdJoystick {
                            VirtualWasdStick(
                                size: item.size,
                                opacity: store.currentProfile.opacity,
                                editMode: editMode,
                                sendInput: sendInput
                            )
                        } else {
                            VirtualActionButton(
                                item: item,
                                opacity: store.currentProfile.opacity,
                                editMode: editMode,
                                sendInput: sendInput
                            )
                        }
                    }
                    .overlay(alignment: .topTrailing) {
                        if editMode {
                            Button {
                                removeItem(id: item.id)
                            } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(.red, .white)
                                    .font(.system(size: 18))
                            }
                            .offset(x: 6, y: -6)
                        }
                    }
                    .position(
                        x: item.x * geo.size.width,
                        y: item.y * geo.size.height
                    )
                    .gesture(
                        editMode ? DragGesture()
                            .onChanged { val in
                                item.x = max(0.03, min(0.97, val.location.x / max(geo.size.width, 1)))
                                item.y = max(0.05, min(0.95, val.location.y / max(geo.size.height, 1)))
                            }
                            .onEnded { _ in store.save() }
                        : nil
                    )
                }

                if editMode {
                    VStack {
                        HStack(spacing: 12) {
                            Text("键位编辑模式 · 拖动调整位置")
                                .font(.subheadline.bold())
                                .foregroundStyle(.white)
                            Button("添加按键") { showAddKeySheet = true }
                                .buttonStyle(.borderedProminent)
                                .tint(.cyan)
                            Button("完成保存") {
                                store.save()
                                editMode = false
                            }
                            .buttonStyle(.borderedProminent)
                            .tint(.green)
                        }
                        .padding(.horizontal, 18)
                        .padding(.vertical, 10)
                        .background(.ultraThinMaterial, in: Capsule())
                        .padding(.top, 16)
                        Spacer()
                    }
                }
            }
        }
        .sheet(isPresented: $showAddKeySheet) {
            NavigationStack {
                ScrollView {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: 74))], spacing: 12) {
                        Button("WASD 摇杆") {
                            var p = store.currentProfile
                            p.items.append(.joystick(x: 0.2, y: 0.65))
                            store.currentProfile = p
                            showAddKeySheet = false
                        }
                        .buttonStyle(.borderedProminent)

                        Button("鼠标左键") {
                            var p = store.currentProfile
                            p.items.append(.mouse("左键", button: 1, x: 0.5, y: 0.5))
                            store.currentProfile = p
                            showAddKeySheet = false
                        }
                        .buttonStyle(.bordered)

                        Button("鼠标右键") {
                            var p = store.currentProfile
                            p.items.append(.mouse("右键", button: 2, x: 0.55, y: 0.5))
                            store.currentProfile = p
                            showAddKeySheet = false
                        }
                        .buttonStyle(.bordered)

                        ForEach(quickKeyLibrary, id: \.0) { entry in
                            Button(entry.0) {
                                var p = store.currentProfile
                                p.items.append(.key(entry.0, scancode: entry.1, extended: entry.2, x: 0.5, y: 0.5))
                                store.currentProfile = p
                                showAddKeySheet = false
                            }
                            .buttonStyle(.bordered)
                        }
                    }
                    .padding()
                }
                .navigationTitle("添加虚拟按键")
                .toolbar {
                    ToolbarItem(placement: .cancellationAction) {
                        Button("关闭") { showAddKeySheet = false }
                    }
                }
            }
            .presentationDetents([.medium])
        }
    }

    private func removeItem(id: UUID) {
        var p = store.currentProfile
        p.items.removeAll { $0.id == id }
        store.currentProfile = p
    }
}

private struct VirtualActionButton: View {
    let item: VirtualControlItem
    let opacity: Double
    let editMode: Bool
    let sendInput: ([InputEvent]) -> Void

    @State private var isPressed = false

    var body: some View {
        ZStack {
            Circle()
                .fill(isPressed ? Color.cyan.opacity(0.65) : Color.black.opacity(0.45))
                .overlay(
                    Circle().stroke(isPressed ? Color.cyan : Color.white.opacity(0.55), lineWidth: 1.8)
                )
            Text(item.label)
                .font(.system(size: max(11, item.size * 0.25), weight: .bold))
                .foregroundStyle(.white)
                .lineLimit(1)
                .minimumScaleFactor(0.6)
                .padding(4)
        }
        .frame(width: item.size, height: item.size)
        .opacity(editMode ? 0.92 : opacity)
        .simultaneousGesture(
            editMode ? nil : DragGesture(minimumDistance: 0)
                .onChanged { _ in
                    if !isPressed {
                        isPressed = true
                        trigger(down: true)
                    }
                }
                .onEnded { _ in
                    if isPressed {
                        isPressed = false
                        trigger(down: false)
                    }
                }
        )
    }

    private func trigger(down: Bool) {
        switch item.kind {
        case .keyButton:
            sendInput([.keyEvent(vk: 0, scancode: item.scancode, down: down, extended: item.extended)])
        case .mouseButton:
            sendInput([.mouseButton(button: item.mouseButton, down: down)])
        case .wasdJoystick:
            break
        }
    }
}

private struct VirtualWasdStick: View {
    let size: Double
    let opacity: Double
    let editMode: Bool
    let sendInput: ([InputEvent]) -> Void

    @State private var knobOffset: CGSize = .zero
    @State private var activeW = false
    @State private var activeA = false
    @State private var activeS = false
    @State private var activeD = false

    var body: some View {
        let radius = size * 0.5
        ZStack {
            Circle()
                .fill(Color.black.opacity(0.32))
                .overlay(Circle().stroke(Color.white.opacity(0.42), lineWidth: 2))
            VStack {
                Text("W").font(.caption2.bold()).foregroundStyle(.white.opacity(0.6))
                Spacer()
                Text("S").font(.caption2.bold()).foregroundStyle(.white.opacity(0.6))
            }.padding(8)
            HStack {
                Text("A").font(.caption2.bold()).foregroundStyle(.white.opacity(0.6))
                Spacer()
                Text("D").font(.caption2.bold()).foregroundStyle(.white.opacity(0.6))
            }.padding(8)

            Circle()
                .fill(Color.cyan.opacity(0.65))
                .frame(width: size * 0.36, height: size * 0.36)
                .offset(knobOffset)
        }
        .frame(width: size, height: size)
        .opacity(editMode ? 0.9 : opacity)
        .simultaneousGesture(
            editMode ? nil : DragGesture(minimumDistance: 0)
                .onChanged { val in
                    let dx = val.location.x - radius
                    let dy = val.location.y - radius
                    let maxR = radius * 0.65
                    let dist = hypot(dx, dy)
                    let clampedScale = dist > maxR ? maxR / max(dist, 0.001) : 1.0
                    knobOffset = CGSize(width: dx * clampedScale, height: dy * clampedScale)
                    updateWasd(dx: dx / maxR, dy: dy / maxR)
                }
                .onEnded { _ in
                    knobOffset = .zero
                    updateWasd(dx: 0, dy: 0)
                }
        )
    }

    private func updateWasd(dx: Double, dy: Double) {
        let dead = 0.25
        let w = dy < -dead
        let s = dy > dead
        let a = dx < -dead
        let d = dx > dead

        var events: [InputEvent] = []
        if w != activeW { activeW = w; events.append(.keyEvent(vk: 0, scancode: 0x11, down: w, extended: false)) }
        if a != activeA { activeA = a; events.append(.keyEvent(vk: 0, scancode: 0x1E, down: a, extended: false)) }
        if s != activeS { activeS = s; events.append(.keyEvent(vk: 0, scancode: 0x1F, down: s, extended: false)) }
        if d != activeD { activeD = d; events.append(.keyEvent(vk: 0, scancode: 0x20, down: d, extended: false)) }
        if !events.isEmpty {
            sendInput(events)
        }
    }
}
