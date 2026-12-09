import SwiftUI

private struct PCKeySpec: Identifiable {
    let id: String
    let label: String
    let scancode: UInt16
    let extended: Bool
    let weight: CGFloat
    let repeatable: Bool
    let showPopup: Bool

    init(
        _ label: String,
        sc: UInt16,
        ext: Bool = false,
        weight: CGFloat = 1.0,
        repeatOnHold: Bool = false,
        showPopup: Bool = true,
        id: String? = nil
    ) {
        self.id = id ?? "\(label)_\(sc)_\(ext)"
        self.label = label
        self.scancode = sc
        self.extended = ext
        self.weight = weight
        self.repeatable = repeatOnHold
        self.showPopup = showPopup
    }
}

private enum PCKeyboardTab: String, CaseIterable, Identifiable {
    case standard = "65% 全键盘"
    case fnSymbols = "F1-F12 / 功能"
    case combos = "常用组合"
    var id: String { rawValue }
}

/// Mode B · UU Remote 4.0 Parity Multi-Touch Frosted PC 65% Keyboard:
/// - Full-width ergonomic 5-row staggered 65% layout with crisp non-fading labels
/// - Keycap press popups, 15Hz hold auto-repeat on Backspace/Space/Arrows/Del
/// - Auto-releases sticky modifiers after triggering a regular key combo
struct KeyboardShortcutBarView: View {
    let sendInput: ([InputEvent]) -> Void
    let onSendClipboard: () -> Void
    var onSendCtrlAltDel: (() -> Void)? = nil
    let onSwitchToNativeIme: () -> Void
    let onDismiss: () -> Void
    @Binding var opacity: Double

    @State private var activeTab: PCKeyboardTab = .standard
    @State private var stickyCtrl = false
    @State private var stickyAlt = false
    @State private var stickyShift = false
    @State private var stickyWin = false
    @State private var showOpacitySlider = false

    private let row1: [PCKeySpec] = [
        PCKeySpec("Esc", sc: 0x01, weight: 1.15, showPopup: false),
        PCKeySpec("1", sc: 0x02), PCKeySpec("2", sc: 0x03), PCKeySpec("3", sc: 0x04),
        PCKeySpec("4", sc: 0x05), PCKeySpec("5", sc: 0x06), PCKeySpec("6", sc: 0x07),
        PCKeySpec("7", sc: 0x08), PCKeySpec("8", sc: 0x09), PCKeySpec("9", sc: 0x0A),
        PCKeySpec("0", sc: 0x0B), PCKeySpec("-", sc: 0x0C), PCKeySpec("=", sc: 0x0D),
        PCKeySpec("⌫", sc: 0x0E, weight: 1.55, repeatOnHold: true, showPopup: false)
    ]

    private let row2: [PCKeySpec] = [
        PCKeySpec("Tab", sc: 0x0F, weight: 1.35, showPopup: false),
        PCKeySpec("Q", sc: 0x10), PCKeySpec("W", sc: 0x11), PCKeySpec("E", sc: 0x12),
        PCKeySpec("R", sc: 0x13), PCKeySpec("T", sc: 0x14), PCKeySpec("Y", sc: 0x15),
        PCKeySpec("U", sc: 0x16), PCKeySpec("I", sc: 0x17), PCKeySpec("O", sc: 0x18),
        PCKeySpec("P", sc: 0x19), PCKeySpec("[", sc: 0x1A), PCKeySpec("]", sc: 0x1B),
        PCKeySpec("\\", sc: 0x2B, weight: 1.15)
    ]

    private let row3: [PCKeySpec] = [
        PCKeySpec("Caps", sc: 0x3A, weight: 1.45, showPopup: false),
        PCKeySpec("A", sc: 0x1E), PCKeySpec("S", sc: 0x1F), PCKeySpec("D", sc: 0x20),
        PCKeySpec("F", sc: 0x21), PCKeySpec("G", sc: 0x22), PCKeySpec("H", sc: 0x23),
        PCKeySpec("J", sc: 0x24), PCKeySpec("K", sc: 0x25), PCKeySpec("L", sc: 0x26),
        PCKeySpec(";", sc: 0x27), PCKeySpec("'", sc: 0x28),
        PCKeySpec("Enter ↵", sc: 0x1C, weight: 1.9, showPopup: false)
    ]

    private let row4: [PCKeySpec] = [
        PCKeySpec("Z", sc: 0x2C), PCKeySpec("X", sc: 0x2D), PCKeySpec("C", sc: 0x2E),
        PCKeySpec("V", sc: 0x2F), PCKeySpec("B", sc: 0x30), PCKeySpec("N", sc: 0x31),
        PCKeySpec("M", sc: 0x32), PCKeySpec(",", sc: 0x33), PCKeySpec(".", sc: 0x34),
        PCKeySpec("/", sc: 0x35),
        PCKeySpec("↑", sc: 0x48, ext: true, repeatOnHold: true, showPopup: false),
        PCKeySpec("Del", sc: 0x53, ext: true, weight: 1.15, repeatOnHold: true, showPopup: false)
    ]

    private let fnRow1: [PCKeySpec] = [
        PCKeySpec("F1", sc: 0x3B), PCKeySpec("F2", sc: 0x3C), PCKeySpec("F3", sc: 0x3D),
        PCKeySpec("F4", sc: 0x3E), PCKeySpec("F5", sc: 0x3F), PCKeySpec("F6", sc: 0x40),
        PCKeySpec("F7", sc: 0x41), PCKeySpec("F8", sc: 0x42), PCKeySpec("F9", sc: 0x43),
        PCKeySpec("F10", sc: 0x44), PCKeySpec("F11", sc: 0x57), PCKeySpec("F12", sc: 0x58)
    ]

    private let symRow1: [PCKeySpec] = [
        PCKeySpec("` ~", sc: 0x29), PCKeySpec("- _", sc: 0x0C), PCKeySpec("= +", sc: 0x0D),
        PCKeySpec("[ {", sc: 0x1A), PCKeySpec("] }", sc: 0x1B), PCKeySpec("\\ |", sc: 0x2B),
        PCKeySpec("; :", sc: 0x27), PCKeySpec("' \"", sc: 0x28), PCKeySpec("/ ?", sc: 0x35)
    ]

    private let navRow: [PCKeySpec] = [
        PCKeySpec("Ins", sc: 0x52, ext: true, showPopup: false),
        PCKeySpec("Home", sc: 0x47, ext: true, showPopup: false),
        PCKeySpec("PgUp", sc: 0x49, ext: true, showPopup: false),
        PCKeySpec("Del", sc: 0x53, ext: true, repeatOnHold: true, showPopup: false),
        PCKeySpec("End", sc: 0x4F, ext: true, showPopup: false),
        PCKeySpec("PgDn", sc: 0x51, ext: true, showPopup: false),
        PCKeySpec("PrtSc", sc: 0x37, ext: true, showPopup: false),
        PCKeySpec("Pause", sc: 0, showPopup: false)
    ]

    var body: some View {
        VStack(spacing: 6) {
            // Top Utility Bar (horizontally adaptive so iPhone 390pt portrait never clips)
            HStack(spacing: 6) {
                Button {
                    StrataHaptics.light()
                    releaseAllStickyModifiers()
                    onSwitchToNativeIme()
                } label: {
                    HStack(spacing: 4) {
                        Image(systemName: "character.textbox")
                        Text("系统输入法")
                    }
                    .font(.system(size: 11.5, weight: .bold))
                    .lineLimit(1)
                    .fixedSize(horizontal: true, vertical: false)
                    .padding(.horizontal, 10)
                    .frame(height: 32)
                    .background(LumaTheme.brandBlue, in: Capsule())
                    .foregroundStyle(.white)
                }

                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 4) {
                        ForEach(PCKeyboardTab.allCases) { tab in
                            Button(tab.rawValue) {
                                StrataHaptics.selection()
                                activeTab = tab
                            }
                            .font(.system(size: 11, weight: .semibold))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                            .padding(.horizontal, 9)
                            .frame(height: 30)
                            .background(activeTab == tab ? Color.white.opacity(0.26) : Color.white.opacity(0.08), in: Capsule())
                            .foregroundStyle(.white)
                        }
                    }
                }
                .frame(maxWidth: .infinity)

                Button {
                    StrataHaptics.light()
                    withAnimation(.easeInOut(duration: 0.18)) {
                        showOpacitySlider.toggle()
                    }
                } label: {
                    Image(systemName: "circle.lefthalf.filled")
                        .font(.system(size: 14, weight: .semibold))
                        .frame(width: 32, height: 32)
                        .background(showOpacitySlider ? LumaTheme.brandBlue.opacity(0.6) : Color.white.opacity(0.14), in: Circle())
                        .foregroundStyle(.white)
                }

                Button {
                    StrataHaptics.light()
                    releaseAllStickyModifiers()
                    onDismiss()
                } label: {
                    Image(systemName: "keyboard.chevron.compact.down")
                        .font(.system(size: 14, weight: .bold))
                        .frame(width: 32, height: 32)
                        .background(Color.white.opacity(0.16), in: Circle())
                        .foregroundStyle(.white)
                }
            }

            if showOpacitySlider {
                HStack(spacing: 10) {
                    Text("背景透明度")
                        .font(.caption2)
                        .foregroundStyle(.white.opacity(0.85))
                    Slider(value: $opacity, in: 0.35...0.95, step: 0.05)
                        .tint(LumaTheme.brandCyan)
                    Text("\(Int(opacity * 100))%")
                        .font(.caption2.monospacedDigit())
                        .foregroundStyle(LumaTheme.brandCyan)
                        .frame(width: 34)
                }
                .padding(.horizontal, 4)
            }

            switch activeTab {
            case .standard:
                standardLayout
            case .fnSymbols:
                fnAndSymbolsLayout
            case .combos:
                combosLayout
            }
        }
        .padding(.horizontal, 8)
        .padding(.vertical, 8)
        // Opacity only dims the translucent backdrop, keeping keycap labels crisp white!
        .background(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .fill(Color(red: 0.08, green: 0.10, blue: 0.15).opacity(opacity))
                .background(.ultraThinMaterial.opacity(opacity), in: RoundedRectangle(cornerRadius: 16, style: .continuous))
        )
        .environment(\.colorScheme, .dark)
        .overlay(
            RoundedRectangle(cornerRadius: 16, style: .continuous)
                .stroke(Color.white.opacity(0.18), lineWidth: 1)
        )
        .padding(.horizontal, 4)
        .onDisappear {
            releaseAllStickyModifiers()
        }
    }

    private var standardLayout: some View {
        VStack(spacing: 5) {
            proportionalKeyRow(row1, height: 38)
            proportionalKeyRow(row2, height: 38)
            proportionalKeyRow(row3, height: 38)
            HStack(spacing: 4) {
                stickyModifierKey("Shift", scancode: 0x2A, extended: false, active: $stickyShift)
                    .frame(width: 56, height: 38)
                proportionalKeyRow(row4, height: 38)
            }
            HStack(spacing: 4) {
                stickyModifierKey("Ctrl", scancode: 0x1D, extended: false, active: $stickyCtrl)
                    .frame(width: 48, height: 40)
                stickyModifierKey("Win", scancode: 0x5B, extended: true, active: $stickyWin)
                    .frame(width: 44, height: 40)
                stickyModifierKey("Alt", scancode: 0x38, extended: false, active: $stickyAlt)
                    .frame(width: 44, height: 40)

                HoldRepeatKeyCap(spec: PCKeySpec("Space", sc: 0x39, repeatOnHold: true, showPopup: false), height: 40) { down, isRepeat in
                    handleRegularKeyEdge(scancode: 0x39, extended: false, down: down, isAutoRepeat: isRepeat)
                }
                .frame(maxWidth: .infinity)

                HoldRepeatKeyCap(spec: PCKeySpec("←", sc: 0x4B, ext: true, repeatOnHold: true, showPopup: false), height: 40) { down, isRepeat in
                    handleRegularKeyEdge(scancode: 0x4B, extended: true, down: down, isAutoRepeat: isRepeat)
                }
                .frame(width: 38)

                HoldRepeatKeyCap(spec: PCKeySpec("↓", sc: 0x50, ext: true, repeatOnHold: true, showPopup: false), height: 40) { down, isRepeat in
                    handleRegularKeyEdge(scancode: 0x50, extended: true, down: down, isAutoRepeat: isRepeat)
                }
                .frame(width: 38)

                HoldRepeatKeyCap(spec: PCKeySpec("→", sc: 0x4D, ext: true, repeatOnHold: true, showPopup: false), height: 40) { down, isRepeat in
                    handleRegularKeyEdge(scancode: 0x4D, extended: true, down: down, isAutoRepeat: isRepeat)
                }
                .frame(width: 38)
            }
        }
    }

    private var fnAndSymbolsLayout: some View {
        VStack(spacing: 6) {
            proportionalKeyRow(fnRow1, height: 40)
            proportionalKeyRow(symRow1, height: 40)
            proportionalKeyRow(navRow, height: 40)
        }
    }

    private var combosLayout: some View {
        let cols = [GridItem(.adaptive(minimum: 88), spacing: 6)]
        return LazyVGrid(columns: cols, spacing: 6) {
            comboTile("复制 Ctrl+C", keys: [(0x1D, false), (0x2E, false)])
            comboTile("粘贴 Ctrl+V", keys: [(0x1D, false), (0x2F, false)])
            comboTile("剪切 Ctrl+X", keys: [(0x1D, false), (0x2D, false)])
            comboTile("撤销 Ctrl+Z", keys: [(0x1D, false), (0x2C, false)])
            comboTile("全选 Ctrl+A", keys: [(0x1D, false), (0x1E, false)])
            comboTile("保存 Ctrl+S", keys: [(0x1D, false), (0x1F, false)])
            comboTile("切窗 Alt+Tab", keys: [(0x38, false), (0x0F, false)])
            comboTile("关窗 Alt+F4", keys: [(0x38, false), (0x3E, false)])
            comboTile("桌面 Win+D", keys: [(0x5B, true), (0x20, false)])
            comboTile("任务管理器", keys: [(0x1D, false), (0x2A, false), (0x01, false)])
            comboTile("系统截图", keys: [(0x5B, true), (0x2A, false), (0x1F, false)])

            Button {
                StrataHaptics.light()
                onSendClipboard()
            } label: {
                Text("同步剪贴板")
                    .font(.system(size: 11.5, weight: .semibold))
                    .frame(maxWidth: .infinity)
                    .frame(height: 40)
                    .background(LumaTheme.brandBlue.opacity(0.55), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                    .foregroundStyle(.white)
            }

            if let cad = onSendCtrlAltDel {
                Button {
                    StrataHaptics.medium()
                    cad()
                } label: {
                    Text("Ctrl+Alt+Del")
                        .font(.system(size: 11.5, weight: .bold))
                        .frame(maxWidth: .infinity)
                        .frame(height: 40)
                        .background(LumaTheme.dangerRed.opacity(0.55), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .foregroundStyle(.white)
                }
            }
        }
        .padding(.vertical, 2)
    }

    private func proportionalKeyRow(_ keys: [PCKeySpec], height: CGFloat) -> some View {
        GeometryReader { geo in
            let spacing: CGFloat = 3.5
            let totalWeight = keys.reduce(CGFloat(0)) { $0 + $1.weight }
            let usableW = max(1, geo.size.width - spacing * CGFloat(max(keys.count - 1, 0)))
            HStack(spacing: spacing) {
                ForEach(keys) { spec in
                    HoldRepeatKeyCap(spec: spec, height: height) { down, isRepeat in
                        handleRegularKeyEdge(vk: spec.label == "Pause" ? 0x13 : 0, scancode: spec.scancode, extended: spec.extended, down: down, isAutoRepeat: isRepeat)
                    }
                    .frame(width: usableW * (spec.weight / max(totalWeight, 0.01)))
                }
            }
        }
        .frame(height: height)
    }

    private func handleRegularKeyEdge(vk: UInt16 = 0, scancode: UInt16, extended: Bool, down: Bool, isAutoRepeat: Bool) {
        sendInput([.keyEvent(vk: vk, scancode: scancode, down: down, extended: extended)])
        // Preserve sticky modifiers (e.g. Shift+Arrow / Ctrl+Backspace) throughout hold-repeat until finger lifts!
        if !down && !isAutoRepeat {
            releaseAllStickyModifiers()
        }
    }

    private func stickyModifierKey(_ title: String, scancode: UInt16, extended: Bool, active: Binding<Bool>) -> some View {
        Button {
            StrataHaptics.selection()
            active.wrappedValue.toggle()
            sendInput([.keyEvent(vk: 0, scancode: scancode, down: active.wrappedValue, extended: extended)])
        } label: {
            Text(title)
                .font(.system(size: 11.5, weight: .bold))
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .background(
                    active.wrappedValue ? LumaTheme.brandBlue : Color.white.opacity(0.20),
                    in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                )
                .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
    }

    private func comboTile(_ title: String, keys: [(UInt16, Bool)]) -> some View {
        Button {
            StrataHaptics.light()
            var evs = takeStickyReleases()
            for k in keys { evs.append(.keyEvent(vk: 0, scancode: k.0, down: true, extended: k.1)) }
            for k in keys.reversed() { evs.append(.keyEvent(vk: 0, scancode: k.0, down: false, extended: k.1)) }
            sendInput(evs)
        } label: {
            Text(title)
                .font(.system(size: 11.5, weight: .semibold))
                .lineLimit(1)
                .minimumScaleFactor(0.85)
                .frame(maxWidth: .infinity)
                .frame(height: 40)
                .background(Color.white.opacity(0.18), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
                .foregroundStyle(.white)
        }
        .buttonStyle(.plain)
    }

    private func releaseAllStickyModifiers() {
        let releases = takeStickyReleases()
        if !releases.isEmpty { sendInput(releases) }
    }

    private func takeStickyReleases() -> [InputEvent] {
        var evs: [InputEvent] = []
        if stickyCtrl { stickyCtrl = false; evs.append(.keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)) }
        if stickyAlt { stickyAlt = false; evs.append(.keyEvent(vk: 0, scancode: 0x38, down: false, extended: false)) }
        if stickyShift { stickyShift = false; evs.append(.keyEvent(vk: 0, scancode: 0x2A, down: false, extended: false)) }
        if stickyWin { stickyWin = false; evs.append(.keyEvent(vk: 0, scancode: 0x5B, down: false, extended: true)) }
        return evs
    }
}

/// Tactile press-down / release PC keycap with keycap popup preview and optional 15Hz auto-repeat.
private struct HoldRepeatKeyCap: View {
    let spec: PCKeySpec
    let height: CGFloat
    let onKeyEdge: (Bool, Bool) -> Void
    @GestureState private var isGestureActive = false

    @State private var isPressed = false
    @State private var repeatTimer: Timer?
    @State private var delayWork: DispatchWorkItem?

    var body: some View {
        ZStack {
            Text(spec.label)
                .font(.system(size: spec.label.count > 2 ? 10.5 : 13.5, weight: .semibold, design: .rounded))
                .lineLimit(1)
                .minimumScaleFactor(0.75)
                .frame(maxWidth: .infinity)
                .frame(height: height)
                .background(
                    isPressed ? LumaTheme.brandBlue : Color.white.opacity(0.18),
                    in: RoundedRectangle(cornerRadius: 7, style: .continuous)
                )
                .overlay(
                    RoundedRectangle(cornerRadius: 7, style: .continuous)
                        .stroke(Color.white.opacity(isPressed ? 0.55 : 0.14), lineWidth: 0.9)
                )
                .foregroundStyle(.white)
                .scaleEffect(isPressed ? 0.96 : 1.0)
        }
        .overlay(alignment: .top) {
            if isPressed && spec.showPopup {
                Text(spec.label)
                    .font(.system(size: 18, weight: .bold, design: .rounded))
                    .foregroundStyle(.white)
                    .frame(width: 40, height: 42)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                    .shadow(color: .black.opacity(0.35), radius: 6, y: 2)
                    .offset(y: -46)
                    .allowsHitTesting(false)
            }
        }
        .zIndex(isPressed ? 10 : 0)
        .gesture(
            DragGesture(minimumDistance: 0)
                .updating($isGestureActive) { _, active, _ in active = true }
                .onChanged { _ in
                    guard !isPressed else { return }
                    isPressed = true
                    StrataHaptics.light()
                    onKeyEdge(true, false)
                    if spec.repeatable {
                        let work = DispatchWorkItem {
                            repeatTimer?.invalidate()
                            repeatTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 15.0, repeats: true) { _ in
                                onKeyEdge(true, true)
                            }
                        }
                        delayWork = work
                        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35, execute: work)
                    }
                }
                .onEnded { _ in finishPress() }
        )
        .onChange(of: isGestureActive) { if !$0 { finishPress() } }
        .onDisappear { finishPress() }
    }

    private func finishPress() {
        stopRepeat()
        if isPressed {
            isPressed = false
            onKeyEdge(false, false)
        }
    }

    private func stopRepeat() {
        delayWork?.cancel()
        delayWork = nil
        repeatTimer?.invalidate()
        repeatTimer = nil
    }
}
