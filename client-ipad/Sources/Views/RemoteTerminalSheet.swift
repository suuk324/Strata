import SwiftUI

/// Lightweight Remote Windows PowerShell Terminal over Single-UDP ARQ Stream 2 (V5 M6).
/// Works even on ultra-weak 2G/high-latency networks without needing video bandwidth!
struct RemoteTerminalSheet: View {
    @ObservedObject var session: LumaStreamSession
    @Environment(\.dismiss) private var dismiss

    @State private var commandText = ""
    @State private var termId = UInt32.random(in: 1...UInt32.max)

    var body: some View {
        NavigationStack {
            GeometryReader { geometry in
                terminalContent(size: geometry.size)
            }
        }
    }

    private func terminalContent(size: CGSize) -> some View {
        let columns = UInt16(max(20, min(240, Int((size.width - 24) / 7.3))))
        let rows = UInt16(max(8, min(120, Int((size.height - 108) / 15))))
        return VStack(spacing: 0) {
            HStack {
                Text(session.terminalNotice ?? session.terminalStatus.message)
                    .font(.caption)
                    .accessibilityAddTraits(.updatesFrequently)
                Spacer()
                if !session.terminalStatus.acceptsOutput && session.state == .streaming {
                    Button("重试") {
                        termId = UInt32.random(in: 1...UInt32.max)
                        session.openRemoteTerminal(termId: termId, cols: columns, rows: rows)
                    }
                    .font(.caption.weight(.semibold))
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 8)
            ScrollViewReader { proxy in
                ScrollView {
                    Text(session.terminalOutput)
                        .font(.system(size: 12, design: .monospaced))
                        .foregroundStyle(Color(red: 0.85, green: 0.95, blue: 0.88))
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(12)
                        .id("term-bottom")
                }
                .background(Color(red: 0.06, green: 0.07, blue: 0.09))
                .onChange(of: session.terminalOutput) { _ in
                    withAnimation { proxy.scrollTo("term-bottom", anchor: .bottom) }
                }
            }

            // Quick command chips
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    Button("Ctrl+C") {
                        session.sendTerminalInput(termId: termId, text: "\u{03}")
                    }
                    .font(.system(size: 11.5, weight: .bold, design: .monospaced))
                    .padding(.horizontal, 11)
                    .frame(minHeight: 34)
                    .background(LumaTheme.dangerRed.opacity(0.35), in: Capsule())
                    .foregroundStyle(.white)

                    quickCmd("ipconfig")
                    quickCmd("nvidia-smi")
                    quickCmd("dir")
                    quickCmd("tasklist | findstr lumadesk")
                    quickCmd("whoami")
                }
                .padding(.horizontal, 12)
                .padding(.vertical, 6)
            }
            .background(Color(red: 0.10, green: 0.11, blue: 0.14))
            .disabled(!session.terminalStatus.acceptsInput)

            HStack(spacing: 8) {
                TextField("输入 PowerShell 命令...", text: $commandText)
                    .textFieldStyle(.roundedBorder)
                    .font(.system(size: 13, design: .monospaced))
                    .autocorrectionDisabled()
                    .textInputAutocapitalization(.never)
                    .submitLabel(.send)
                    .onSubmit { sendCommand() }

                Button("执行") { sendCommand() }
                    .buttonStyle(.borderedProminent)
                    .tint(LumaTheme.brandBlue)
            }
            .padding(10)
            .background(Color(red: 0.12, green: 0.13, blue: 0.17))
            .disabled(!session.terminalStatus.acceptsInput)
        }
        .navigationTitle("远程命令行")
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .cancellationAction) {
                Button("关闭") {
                    dismiss()
                }
            }
            ToolbarItem(placement: .primaryAction) {
                Button("清屏") { session.terminalOutput = "" }
            }
        }
        .onAppear {
            if session.state == .streaming {
                session.openRemoteTerminal(termId: termId, cols: columns, rows: rows)
            }
        }
        .onChange(of: session.state) { state in
            if state == .streaming {
                termId = UInt32.random(in: 1...UInt32.max)
                session.openRemoteTerminal(termId: termId, cols: columns, rows: rows)
            }
        }
        .onChange(of: size) { _ in
            session.resizeRemoteTerminal(termId: termId, cols: columns, rows: rows)
        }
        .onDisappear {
            session.closeRemoteTerminal(termId: termId)
        }
    }

    private func quickCmd(_ cmd: String) -> some View {
        Button(cmd) {
            session.sendTerminalInput(termId: termId, text: cmd + "\r\n")
        }
        .font(.system(size: 11.5, weight: .semibold, design: .monospaced))
        .padding(.horizontal, 11)
        .frame(minHeight: 34)
        .background(Color.white.opacity(0.12), in: Capsule())
        .foregroundStyle(.white)
    }

    private func sendCommand() {
        guard session.terminalStatus.acceptsInput, !commandText.isEmpty else { return }
        session.sendTerminalInput(termId: termId, text: commandText + "\r\n")
        commandText = ""
    }
}
