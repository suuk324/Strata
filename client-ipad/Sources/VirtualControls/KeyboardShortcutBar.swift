import SwiftUI

/// Full PC Virtual Keyboard & Shortcut Deck (V5 M3):
/// - Direct Chinese / Emoji / English text bar injecting via Windows `KEYEVENTF_UNICODE`
///   (zero clipboard pollution!).
/// - Sticky modifiers (`Ctrl`, `Alt`, `Shift`, `Win`) + full F1–F12 / Arrows / Esc / Tab / Del / CAD.
/// - Toggleable compact PC QWERTY layout for one-hand / iPad touch typing without iOS keyboard pop-up.
struct KeyboardShortcutBarView: View {
    let sendInput: ([InputEvent]) -> Void
    let onSendClipboard: () -> Void
    var onSendCtrlAltDel: (() -> Void)? = nil
    @Binding var isVisible: Bool

    @State private var stickyCtrl = false
    @State private var stickyAlt = false
    @State private var stickyShift = false
    @State private var stickyWin = false
    @State private var directText = ""
    @State private var showFullQwerty = false

    private let row1: [(String, UInt16)] = [
        ("1", 0x02), ("2", 0x03), ("3", 0x04), ("4", 0x05), ("5", 0x06),
        ("6", 0x07), ("7", 0x08), ("8", 0x09), ("9", 0x0A), ("0", 0x0B), ("⌫", 0x0E)
    ]
    private let row2: [(String, UInt16)] = [
        ("Q", 0x10), ("W", 0x11), ("E", 0x12), ("R", 0x13), ("T", 0x14),
        ("Y", 0x15), ("U", 0x16), ("I", 0x17), ("O", 0x18), ("P", 0x19)
    ]
    private let row3: [(String, UInt16)] = [
        ("A", 0x1E), ("S", 0x1F), ("D", 0x20), ("F", 0x21), ("G", 0x22),
        ("H", 0x23), ("J", 0x24), ("K", 0x25), ("L", 0x26), ("↵", 0x1C)
    ]
    private let row4: [(String, UInt16)] = [
        ("Z", 0x2C), ("X", 0x2D), ("C", 0x2E), ("V", 0x2F), ("B", 0x30),
        ("N", 0x31), ("M", 0x32), (",", 0x33), (".", 0x34), ("/", 0x35)
    ]

    var body: some View {
        VStack(spacing: 7) {
            // Direct Unicode Input Strip (uses KEYEVENTF_UNICODE -> never touches PC clipboard!)
            HStack(spacing: 8) {
                TextField("直接输入中/英文发送到电脑（不覆盖剪贴板）...", text: $directText)
                    .textFieldStyle(.roundedBorder)
                    .font(.caption)
                    .submitLabel(.send)
                    .onSubmit { flushDirectText() }

                Button("发送") { flushDirectText() }
                    .font(.caption.bold())
                    .padding(.horizontal, 12)
                    .padding(.vertical, 6)
                    .background(LumaTheme.brandBlue, in: RoundedRectangle(cornerRadius: 8))
                    .foregroundStyle(.white)

                Button {
                    showFullQwerty.toggle()
                } label: {
                    Image(systemName: showFullQwerty ? "keyboard.chevron.compact.down" : "keyboard")
                        .font(.system(size: 13, weight: .semibold))
                        .padding(7)
                        .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 8))
                        .foregroundStyle(.white)
                }

                Button {
                    isVisible = false
                } label: {
                    Image(systemName: "xmark")
                        .font(.system(size: 12, weight: .bold))
                        .padding(7)
                        .background(Color.white.opacity(0.14), in: Circle())
                        .foregroundStyle(.white)
                }
            }

            // Function / Modifier Bar
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    keyTapBtn("Esc", scancode: 0x01)
                    keyTapBtn("Tab", scancode: 0x0F)
                    stickyModBtn("Ctrl", scancode: 0x1D, extended: false, active: $stickyCtrl)
                    stickyModBtn("Alt", scancode: 0x38, extended: false, active: $stickyAlt)
                    stickyModBtn("Shift", scancode: 0x2A, extended: false, active: $stickyShift)
                    stickyModBtn("Win", scancode: 0x5B, extended: true, active: $stickyWin)

                    Divider().frame(height: 18).overlay(Color.white.opacity(0.2))

                    comboBtn("Alt+Tab", keys: [(0x38, false), (0x0F, false)])
                    comboBtn("Win+D", keys: [(0x5B, true), (0x20, false)])
                    comboBtn("Ctrl+C", keys: [(0x1D, false), (0x2E, false)])
                    comboBtn("Ctrl+V", keys: [(0x1D, false), (0x2F, false)])
                    comboBtn("Ctrl+Z", keys: [(0x1D, false), (0x2C, false)])
                    comboBtn("任务管理器", keys: [(0x1D, false), (0x2A, false), (0x01, false)])

                    if let cad = onSendCtrlAltDel {
                        Button("Ctrl+Alt+Del") { cad() }
                            .font(.caption2.bold())
                            .padding(.horizontal, 9)
                            .padding(.vertical, 6)
                            .background(LumaTheme.dangerRed.opacity(0.35), in: RoundedRectangle(cornerRadius: 7))
                            .foregroundStyle(.white)
                    }

                    Button("同步剪贴板") { onSendClipboard() }
                        .font(.caption2.bold())
                        .padding(.horizontal, 9)
                        .padding(.vertical, 6)
                        .background(LumaTheme.brandBlue.opacity(0.35), in: RoundedRectangle(cornerRadius: 7))
                        .foregroundStyle(.white)

                    Divider().frame(height: 18).overlay(Color.white.opacity(0.2))

                    keyTapBtn("←", scancode: 0x4B, extended: true)
                    keyTapBtn("↑", scancode: 0x48, extended: true)
                    keyTapBtn("↓", scancode: 0x50, extended: true)
                    keyTapBtn("→", scancode: 0x4D, extended: true)
                    keyTapBtn("Del", scancode: 0x53, extended: true)
                    ForEach(1...12, id: \.self) { fn in
                        let sc: UInt16 = fn <= 10 ? UInt16(0x3A + fn) : (fn == 11 ? 0x57 : 0x58)
                        keyTapBtn("F\(fn)", scancode: sc)
                    }
                }
            }

            if showFullQwerty {
                VStack(spacing: 5) {
                    qwertyRow(row1)
                    qwertyRow(row2)
                    qwertyRow(row3)
                    qwertyRow(row4)
                    HStack(spacing: 6) {
                        keyTapBtn("Space", scancode: 0x39)
                            .frame(maxWidth: .infinity)
                    }
                }
                .padding(.top, 2)
            }
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .stroke(Color.white.opacity(0.14), lineWidth: 1)
        )
        .padding(.horizontal, 10)
    }

    private func qwertyRow(_ keys: [(String, UInt16)]) -> some View {
        HStack(spacing: 4) {
            ForEach(keys, id: \.0) { item in
                Button(item.0) {
                    tapScancode(item.1, extended: false)
                }
                .font(.system(size: 12, weight: .semibold, design: .monospaced))
                .frame(maxWidth: .infinity)
                .padding(.vertical, 7)
                .background(Color.white.opacity(0.13), in: RoundedRectangle(cornerRadius: 6))
                .foregroundStyle(.white)
            }
        }
    }

    private func flushDirectText() {
        guard !directText.isEmpty else { return }
        sendInput([.unicodeText(text: directText)])
        directText = ""
    }

    private func tapScancode(_ sc: UInt16, extended: Bool) {
        sendInput([
            .keyEvent(vk: 0, scancode: sc, down: true, extended: extended),
            .keyEvent(vk: 0, scancode: sc, down: false, extended: extended)
        ])
    }

    private func keyTapBtn(_ title: String, scancode: UInt16, extended: Bool = false) -> some View {
        Button(title) { tapScancode(scancode, extended: extended) }
            .font(.caption2.bold())
            .padding(.horizontal, 9)
            .padding(.vertical, 6)
            .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 7))
            .foregroundStyle(.white)
    }

    private func stickyModBtn(_ title: String, scancode: UInt16, extended: Bool, active: Binding<Bool>) -> some View {
        Button(title) {
            active.wrappedValue.toggle()
            sendInput([.keyEvent(vk: 0, scancode: scancode, down: active.wrappedValue, extended: extended)])
        }
        .font(.caption2.bold())
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(active.wrappedValue ? LumaTheme.brandBlue : Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 7))
        .foregroundStyle(.white)
    }

    private func comboBtn(_ title: String, keys: [(UInt16, Bool)]) -> some View {
        Button(title) {
            var evs: [InputEvent] = []
            for k in keys { evs.append(.keyEvent(vk: 0, scancode: k.0, down: true, extended: k.1)) }
            for k in keys.reversed() { evs.append(.keyEvent(vk: 0, scancode: k.0, down: false, extended: k.1)) }
            sendInput(evs)
        }
        .font(.caption2.bold())
        .padding(.horizontal, 9)
        .padding(.vertical, 6)
        .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 7))
        .foregroundStyle(.white)
    }
}
