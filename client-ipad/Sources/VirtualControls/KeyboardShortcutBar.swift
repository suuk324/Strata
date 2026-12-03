import SwiftUI
import UIKit

/// UU-style floating PC shortcut key bar + iPad soft keyboard text bridge.
struct KeyboardShortcutBarView: View {
    let sendInput: ([InputEvent]) -> Void
    let onSendClipboard: () -> Void
    @Binding var isVisible: Bool

    @State private var stickyCtrl = false
    @State private var stickyAlt = false
    @State private var stickyShift = false
    @State private var stickyWin = false
    @State private var textBuffer = ""
    @FocusState private var textFocused: Bool

    var body: some View {
        VStack(spacing: 8) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 7) {
                    keyChip("Esc", sc: 0x01)
                    keyChip("Tab", sc: 0x0F)
                    toggleMod("Ctrl", active: $stickyCtrl, sc: 0x1D, ext: false)
                    toggleMod("Alt", active: $stickyAlt, sc: 0x38, ext: false)
                    toggleMod("Shift", active: $stickyShift, sc: 0x2A, ext: false)
                    toggleMod("Win", active: $stickyWin, sc: 0x5B, ext: true)

                    Divider().frame(height: 22).background(.white.opacity(0.2))

                    comboChip("复制", modSc: 0x1D, keySc: 0x2E)
                    comboChip("粘贴", modSc: 0x1D, keySc: 0x2F)
                    comboChip("切窗", modSc: 0x38, keySc: 0x0F)
                    comboChip("桌面", modSc: 0x5B, modExt: true, keySc: 0x20)
                    keyChip("Del", sc: 0x53, ext: true)
                    keyChip("Enter", sc: 0x1C)
                    keyChip("←", sc: 0x4B, ext: true)
                    keyChip("↑", sc: 0x48, ext: true)
                    keyChip("↓", sc: 0x50, ext: true)
                    keyChip("→", sc: 0x4D, ext: true)
                    keyChip("F5", sc: 0x3F)
                    keyChip("F11", sc: 0x57)

                    Button {
                        onSendClipboard()
                    } label: {
                        Label("发剪贴板", systemImage: "doc.on.clipboard")
                            .font(.caption.bold())
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(Color.blue.opacity(0.35), in: RoundedRectangle(cornerRadius: 8))
                            .foregroundStyle(.white)
                    }

                    Button {
                        releaseAllSticky()
                        textFocused = false
                        isVisible = false
                    } label: {
                        Image(systemName: "keyboard.chevron.compact.down")
                            .padding(.horizontal, 10)
                            .padding(.vertical, 7)
                            .background(Color.white.opacity(0.15), in: RoundedRectangle(cornerRadius: 8))
                            .foregroundStyle(.white)
                    }
                }
                .padding(.horizontal, 12)
            }

            HStack(spacing: 8) {
                TextField("在此打字（回车发送到电脑，支持中文粘贴）", text: $textBuffer)
                    .textFieldStyle(.roundedBorder)
                    .focused($textFocused)
                    .onSubmit {
                        sendTypedText(textBuffer)
                        textBuffer = ""
                    }
                Button("发送文字") {
                    sendTypedText(textBuffer)
                    textBuffer = ""
                }
                .buttonStyle(.borderedProminent)
                .tint(.cyan)
            }
            .padding(.horizontal, 12)
        }
        .padding(.vertical, 10)
        .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 16))
        .padding(.horizontal, 12)
        .onAppear { textFocused = true }
        .onDisappear { releaseAllSticky() }
    }

    private func keyChip(_ title: String, sc: UInt16, ext: Bool = false) -> some View {
        Button(title) {
            sendInput([
                .keyEvent(vk: 0, scancode: sc, down: true, extended: ext),
                .keyEvent(vk: 0, scancode: sc, down: false, extended: ext)
            ])
        }
        .font(.caption.bold())
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 8))
        .foregroundStyle(.white)
    }

    private func toggleMod(_ title: String, active: Binding<Bool>, sc: UInt16, ext: Bool) -> some View {
        Button(title) {
            active.wrappedValue.toggle()
            sendInput([.keyEvent(vk: 0, scancode: sc, down: active.wrappedValue, extended: ext)])
        }
        .font(.caption.bold())
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(active.wrappedValue ? Color.cyan : Color.white.opacity(0.14), in: RoundedRectangle(cornerRadius: 8))
        .foregroundStyle(active.wrappedValue ? .black : .white)
    }

    private func comboChip(_ title: String, modSc: UInt16, modExt: Bool = false, keySc: UInt16) -> some View {
        Button(title) {
            sendInput([
                .keyEvent(vk: 0, scancode: modSc, down: true, extended: modExt),
                .keyEvent(vk: 0, scancode: keySc, down: true, extended: false),
                .keyEvent(vk: 0, scancode: keySc, down: false, extended: false),
                .keyEvent(vk: 0, scancode: modSc, down: false, extended: modExt)
            ])
        }
        .font(.caption.bold())
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .background(Color.indigo.opacity(0.45), in: RoundedRectangle(cornerRadius: 8))
        .foregroundStyle(.white)
    }

    private func sendTypedText(_ text: String) {
        guard !text.isEmpty else { return }
        // Reliable cross-language (including Chinese!) input via clipboard sync + Ctrl+V
        UIPasteboard.general.string = text
        onSendClipboard()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.08) {
            sendInput([
                .keyEvent(vk: 0, scancode: 0x1D, down: true, extended: false),
                .keyEvent(vk: 0, scancode: 0x2F, down: true, extended: false),
                .keyEvent(vk: 0, scancode: 0x2F, down: false, extended: false),
                .keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)
            ])
        }
    }

    private func releaseAllSticky() {
        var evs: [InputEvent] = []
        if stickyCtrl { stickyCtrl = false; evs.append(.keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)) }
        if stickyAlt { stickyAlt = false; evs.append(.keyEvent(vk: 0, scancode: 0x38, down: false, extended: false)) }
        if stickyShift { stickyShift = false; evs.append(.keyEvent(vk: 0, scancode: 0x2A, down: false, extended: false)) }
        if stickyWin { stickyWin = false; evs.append(.keyEvent(vk: 0, scancode: 0x5B, down: false, extended: true)) }
        if !evs.isEmpty { sendInput(evs) }
    }
}
