import GameController
import SwiftUI
import UIKit

enum ActiveKeyboardMode: Equatable {
    case hidden
    case nativeIme
    case pcFull
}

/// SwiftUI wrapper around an invisible `ZeroLatencyImeTextView` that pulls up the real iOS
/// system keyboard (Chinese Pinyin / Wubi / Handwriting / Voice / English / Emoji) and streams
/// committed text, Backspace, Enter, and modifier+key combos straight to Windows with 0ms relay!
struct NativeKeyboardBridgeView: UIViewRepresentable {
    @Binding var mode: ActiveKeyboardMode
    let sendInput: ([InputEvent]) -> Void
    let onSendClipboard: () -> Void
    let onSendCtrlAltDel: () -> Void
    let onKeyboardHeightChanged: (CGFloat) -> Void

    func makeUIView(context: Context) -> ZeroLatencyImeHostView {
        ZeroLatencyImeHostView()
    }

    func updateUIView(_ uiView: ZeroLatencyImeHostView, context: Context) {
        uiView.sendInput = sendInput
        uiView.onSendClipboard = onSendClipboard
        uiView.onSendCtrlAltDel = onSendCtrlAltDel
        uiView.onSwitchToPcKeyboard = {
            mode = .pcFull
        }
        uiView.onDismissKeyboard = {
            if mode == .nativeIme {
                mode = .hidden
            }
        }
        uiView.onKeyboardHeightChanged = onKeyboardHeightChanged
        uiView.setNativeKeyboardActive(mode == .nativeIme)
    }
}

final class ZeroLatencyImeHostView: UIView, UITextViewDelegate {
    var sendInput: (([InputEvent]) -> Void)?
    var onSendClipboard: (() -> Void)?
    var onSendCtrlAltDel: (() -> Void)?
    var onSwitchToPcKeyboard: (() -> Void)?
    var onDismissKeyboard: (() -> Void)?
    var onKeyboardHeightChanged: ((CGFloat) -> Void)?

    private let textView = ZeroLatencyImeTextView()
    private var stickyCtrl = false
    private var stickyAlt = false
    private var stickyShift = false
    private var stickyWin = false
    private var stickyButtons: [String: UIButton] = [:]
    private var isFlushing = false
    private var flushScheduled = false
    private var wantsNativeKeyboard = false
    private var focusRevision = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        isUserInteractionEnabled = false

        textView.frame = CGRect(x: 0, y: 0, width: 1, height: 1)
        textView.alpha = 0.01
        textView.autocorrectionType = .default
        textView.autocapitalizationType = .none
        textView.spellCheckingType = .no
        textView.smartQuotesType = .no
        textView.smartDashesType = .no
        textView.smartInsertDeleteType = .no
        textView.keyboardAppearance = .dark
        textView.returnKeyType = .default
        textView.delegate = self
        textView.onPhysicalKey = { [weak self] scancode, extended in
            self?.sendHardwareKey(scancode: scancode, extended: extended)
            self?.releaseStickyAfterComboIfNeeded()
        }
        textView.onUnmarkedBackspace = { [weak self] in
            guard let self = self, self.wantsNativeKeyboard else { return }
            self.sendHardwareKey(scancode: 0x0E, extended: false)
        }
        textView.inputAccessoryView = buildAccessoryToolbar()
        addSubview(textView)

        let nc = NotificationCenter.default
        nc.addObserver(self, selector: #selector(handleKeyboardFrameChange(_:)), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        nc.addObserver(self, selector: #selector(handleKeyboardHide(_:)), name: UIResponder.keyboardWillHideNotification, object: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit {
        NotificationCenter.default.removeObserver(self)
        releaseAllStickyModifiers()
    }

    func setNativeKeyboardActive(_ active: Bool) {
        if wantsNativeKeyboard != active {
            wantsNativeKeyboard = active
            focusRevision += 1
        }
        let revision = focusRevision
        if active {
            if !textView.isFirstResponder {
                DispatchQueue.main.async { [weak self] in
                    guard let self = self, self.focusRevision == revision,
                          !self.textView.isFirstResponder else { return }
                    self.textView.becomeFirstResponder()
                }
            }
        } else {
            if textView.isFirstResponder {
                releaseAllStickyModifiers()
                DispatchQueue.main.async { [weak self] in
                    guard let self = self, self.focusRevision == revision else { return }
                    self.textView.resignFirstResponder()
                    self.textView.text = ""
                }
            }
        }
    }

    // MARK: - Keyboard Height Notification (Viewport Avoidance)

    @objc private func handleKeyboardFrameChange(_ note: Notification) {
        guard let info = note.userInfo,
              let endFrame = info[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect else { return }
        guard let window else { return }
        let keyboard = window.convert(endFrame, from: window.screen.coordinateSpace)
        let overlap = window.bounds.intersection(keyboard)
        let visibleH = !overlap.isNull && overlap.height > 1
            && keyboard.maxY >= window.bounds.maxY - 2
            && keyboard.width >= window.bounds.width * 0.72 ? overlap.height : 0
        let revision = focusRevision
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.focusRevision == revision, self.wantsNativeKeyboard else { return }
            self.onKeyboardHeightChanged?(visibleH)
        }
    }

    @objc private func handleKeyboardHide(_ note: Notification) {
        releaseAllStickyModifiers()
        let revision = focusRevision
        DispatchQueue.main.async { [weak self] in
            guard let self = self, self.focusRevision == revision else { return }
            self.onKeyboardHeightChanged?(0)
        }
    }

    // MARK: - UITextViewDelegate (Zero-Delay Commit + Chinese Pinyin Safe)

    func textViewDidChange(_ textView: UITextView) {
        guard wantsNativeKeyboard, !isFlushing, !flushScheduled,
              textView.markedTextRange == nil else { return }
        flushScheduled = true
        let revision = focusRevision
        DispatchQueue.main.async { [weak self, weak textView] in
            guard let self else { return }
            self.flushScheduled = false
            guard let textView, self.wantsNativeKeyboard, self.focusRevision == revision,
                  textView.markedTextRange == nil, let committed = textView.text, !committed.isEmpty else { return }
            self.isFlushing = true
            textView.text = ""
            self.isFlushing = false
            self.dispatchCommittedText(committed)
        }
    }

    private func dispatchCommittedText(_ text: String) {
        if text == "\n" {
            sendHardwareKey(scancode: 0x1C, extended: false)
            releaseStickyAfterComboIfNeeded()
            return
        }
        if text == "\t" {
            sendHardwareKey(scancode: 0x0F, extended: false)
            releaseStickyAfterComboIfNeeded()
            return
        }

        // If Ctrl / Alt / Win sticky modifier is armed and user tapped a single ASCII key (e.g. Ctrl + C),
        // convert to real hardware scancode so Windows shortcuts work natively from the iOS keyboard!
        if (stickyCtrl || stickyAlt || stickyWin || stickyShift), text.count == 1,
           let ascii = text.lowercased().first,
           let sc = Self.asciiScancodeMap[ascii] {
            sendHardwareKey(scancode: sc, extended: false)
            releaseStickyAfterComboIfNeeded()
            return
        }

        releaseAllStickyModifiers()
        let parts = text.replacingOccurrences(of: "\r\n", with: "\n").components(separatedBy: "\n")
        for (index, part) in parts.enumerated() {
            if index > 0 { sendHardwareKey(scancode: 0x1C, extended: false) }
            for chunk in inputTextChunks(part) {
                sendInput?([.unicodeText(text: chunk)])
            }
        }
        releaseStickyAfterComboIfNeeded()
    }

    private func sendHardwareKey(scancode: UInt16, extended: Bool) {
        sendInput?([
            .keyEvent(vk: 0, scancode: scancode, down: true, extended: extended),
            .keyEvent(vk: 0, scancode: scancode, down: false, extended: extended)
        ])
    }

    private func sendCombo(_ keys: [(UInt16, Bool)]) {
        StrataHaptics.light()
        var evs = takeStickyReleases()
        for k in keys { evs.append(.keyEvent(vk: 0, scancode: k.0, down: true, extended: k.1)) }
        for k in keys.reversed() { evs.append(.keyEvent(vk: 0, scancode: k.0, down: false, extended: k.1)) }
        sendInput?(evs)
    }

    private func toggleSticky(_ name: String, scancode: UInt16, extended: Bool) {
        StrataHaptics.selection()
        let next: Bool
        switch name {
        case "Ctrl": stickyCtrl.toggle(); next = stickyCtrl
        case "Alt": stickyAlt.toggle(); next = stickyAlt
        case "Shift": stickyShift.toggle(); next = stickyShift
        case "Win": stickyWin.toggle(); next = stickyWin
        default: return
        }
        sendInput?([.keyEvent(vk: 0, scancode: scancode, down: next, extended: extended)])
        refreshStickyButtonVisuals()
    }

    private func releaseStickyAfterComboIfNeeded() {
        guard stickyCtrl || stickyAlt || stickyShift || stickyWin else { return }
        releaseAllStickyModifiers()
    }

    private func releaseAllStickyModifiers() {
        let releases = takeStickyReleases()
        if !releases.isEmpty { sendInput?(releases) }
    }

    private func takeStickyReleases() -> [InputEvent] {
        var evs: [InputEvent] = []
        if stickyCtrl { stickyCtrl = false; evs.append(.keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)) }
        if stickyAlt { stickyAlt = false; evs.append(.keyEvent(vk: 0, scancode: 0x38, down: false, extended: false)) }
        if stickyShift { stickyShift = false; evs.append(.keyEvent(vk: 0, scancode: 0x2A, down: false, extended: false)) }
        if stickyWin { stickyWin = false; evs.append(.keyEvent(vk: 0, scancode: 0x5B, down: false, extended: true)) }
        refreshStickyButtonVisuals()
        return evs
    }

    private func refreshStickyButtonVisuals() {
        let states: [String: Bool] = [
            "Ctrl": stickyCtrl,
            "Alt": stickyAlt,
            "Shift": stickyShift,
            "Win": stickyWin
        ]
        for (k, btn) in stickyButtons {
            let active = states[k] ?? false
            btn.backgroundColor = active
                ? UIColor(red: 0.16, green: 0.50, blue: 1.0, alpha: 0.95)
                : UIColor.white.withAlphaComponent(0.14)
        }
    }

    // MARK: - 42pt Frosted Native Accessory Bar Glued to Top of iOS Keyboard

    private func buildAccessoryToolbar() -> UIView {
        let bar = UIInputView(frame: CGRect(x: 0, y: 0, width: UIScreen.main.bounds.width, height: 48), inputViewStyle: .keyboard)
        bar.allowsSelfSizing = true

        let blur = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterialDark))
        blur.translatesAutoresizingMaskIntoConstraints = false
        bar.addSubview(blur)
        NSLayoutConstraint.activate([
            blur.leadingAnchor.constraint(equalTo: bar.leadingAnchor),
            blur.trailingAnchor.constraint(equalTo: bar.trailingAnchor),
            blur.topAnchor.constraint(equalTo: bar.topAnchor),
            blur.bottomAnchor.constraint(equalTo: bar.bottomAnchor),
            bar.heightAnchor.constraint(equalToConstant: 48)
        ])

        let outer = UIStackView()
        outer.axis = .horizontal
        outer.spacing = 6
        outer.alignment = .center
        outer.translatesAutoresizingMaskIntoConstraints = false
        blur.contentView.addSubview(outer)
        NSLayoutConstraint.activate([
            outer.leadingAnchor.constraint(equalTo: blur.contentView.safeAreaLayoutGuide.leadingAnchor, constant: 6),
            outer.trailingAnchor.constraint(equalTo: blur.contentView.safeAreaLayoutGuide.trailingAnchor, constant: -6),
            outer.topAnchor.constraint(equalTo: blur.contentView.topAnchor, constant: 4),
            outer.bottomAnchor.constraint(equalTo: blur.contentView.bottomAnchor, constant: -4)
        ])

        // Pinned Left: Switch to PC Full Keyboard
        let pcBtn = makeKeyButton(title: "PC全键盘", bg: UIColor(red: 0.16, green: 0.50, blue: 1.0, alpha: 0.42)) { [weak self] in
            StrataHaptics.light()
            self?.suppressHideUntil = CACurrentMediaTime() + 0.65
            self?.releaseAllStickyModifiers()
            self?.textView.resignFirstResponder()
            self?.onSwitchToPcKeyboard?()
        }
        outer.addArrangedSubview(pcBtn)

        // Scrollable Middle: Esc / Tab / Modifiers / Arrows / Combos
        let scroll = UIScrollView()
        scroll.showsHorizontalScrollIndicator = false
        scroll.translatesAutoresizingMaskIntoConstraints = false
        let stack = UIStackView()
        stack.axis = .horizontal
        stack.spacing = 5
        stack.alignment = .center
        stack.translatesAutoresizingMaskIntoConstraints = false
        scroll.addSubview(stack)
        NSLayoutConstraint.activate([
            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor),
            stack.topAnchor.constraint(equalTo: scroll.contentLayoutGuide.topAnchor),
            stack.bottomAnchor.constraint(equalTo: scroll.contentLayoutGuide.bottomAnchor),
            stack.heightAnchor.constraint(equalTo: scroll.frameLayoutGuide.heightAnchor)
        ])
        outer.addArrangedSubview(scroll)

        stack.addArrangedSubview(makeKeyButton(title: "Esc") { [weak self] in
            StrataHaptics.light()
            self?.sendHardwareKey(scancode: 0x01, extended: false)
            self?.releaseStickyAfterComboIfNeeded()
        })
        stack.addArrangedSubview(makeKeyButton(title: "Tab") { [weak self] in
            StrataHaptics.light()
            self?.sendHardwareKey(scancode: 0x0F, extended: false)
            self?.releaseStickyAfterComboIfNeeded()
        })

        for mod in [("Ctrl", UInt16(0x1D), false), ("Alt", UInt16(0x38), false), ("Shift", UInt16(0x2A), false), ("Win", UInt16(0x5B), true)] {
            let b = makeKeyButton(title: mod.0) { [weak self] in
                self?.toggleSticky(mod.0, scancode: mod.1, extended: mod.2)
            }
            stickyButtons[mod.0] = b
            stack.addArrangedSubview(b)
        }

        for arrow in [("←", UInt16(0x4B)), ("↑", UInt16(0x48)), ("↓", UInt16(0x50)), ("→", UInt16(0x4D))] {
            stack.addArrangedSubview(makeKeyButton(title: arrow.0) { [weak self] in
                StrataHaptics.light()
                self?.sendHardwareKey(scancode: arrow.1, extended: true)
                self?.releaseStickyAfterComboIfNeeded()
            })
        }

        stack.addArrangedSubview(makeKeyButton(title: "Del") { [weak self] in
            StrataHaptics.light()
            self?.sendHardwareKey(scancode: 0x53, extended: true)
            self?.releaseStickyAfterComboIfNeeded()
        })
        stack.addArrangedSubview(makeKeyButton(title: "复制") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x2E, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "粘贴") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x2F, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "撤销") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x2C, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "全选") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x1E, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "保存") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x1F, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "Alt+Tab") { [weak self] in
            self?.sendCombo([(0x38, false), (0x0F, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "桌面") { [weak self] in
            self?.sendCombo([(0x5B, true), (0x20, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "任务管理器") { [weak self] in
            self?.sendCombo([(0x1D, false), (0x2A, false), (0x01, false)])
        })
        stack.addArrangedSubview(makeKeyButton(title: "剪贴板") { [weak self] in
            StrataHaptics.light()
            self?.onSendClipboard?()
        })
        stack.addArrangedSubview(makeKeyButton(title: "CAD", bg: UIColor.systemRed.withAlphaComponent(0.38)) { [weak self] in
            StrataHaptics.medium()
            self?.onSendCtrlAltDel?()
        })

        // Pinned Right: Hide Keyboard
        let hideBtn = makeKeyButton(title: "收起", bg: UIColor.white.withAlphaComponent(0.18)) { [weak self] in
            StrataHaptics.light()
            self?.suppressHideUntil = 0
            self?.releaseAllStickyModifiers()
            self?.textView.resignFirstResponder()
            self?.onDismissKeyboard?()
        }
        outer.addArrangedSubview(hideBtn)

        return bar
    }

    private func makeKeyButton(title: String, bg: UIColor = UIColor.white.withAlphaComponent(0.14), action: @escaping () -> Void) -> UIButton {
        let btn = ClosureKeyButton(type: .system)
        btn.setTitle(title, for: .normal)
        btn.setTitleColor(.white, for: .normal)
        btn.titleLabel?.font = .systemFont(ofSize: 12, weight: .semibold)
        btn.backgroundColor = bg
        btn.layer.cornerRadius = 7
        btn.contentEdgeInsets = UIEdgeInsets(top: 6, left: 10, bottom: 6, right: 10)
        btn.onTap = action
        btn.setContentHuggingPriority(.required, for: .horizontal)
        btn.setContentCompressionResistancePriority(.required, for: .horizontal)
        return btn
    }

    private static let asciiScancodeMap: [Character: UInt16] = [
        "1": 0x02, "2": 0x03, "3": 0x04, "4": 0x05, "5": 0x06,
        "6": 0x07, "7": 0x08, "8": 0x09, "9": 0x0A, "0": 0x0B,
        "-": 0x0C, "=": 0x0D,
        "q": 0x10, "w": 0x11, "e": 0x12, "r": 0x13, "t": 0x14,
        "y": 0x15, "u": 0x16, "i": 0x17, "o": 0x18, "p": 0x19,
        "[": 0x1A, "]": 0x1B,
        "a": 0x1E, "s": 0x1F, "d": 0x20, "f": 0x21, "g": 0x22,
        "h": 0x23, "j": 0x24, "k": 0x25, "l": 0x26, ";": 0x27, "'": 0x28, "`": 0x29,
        "\\": 0x2B,
        "z": 0x2C, "x": 0x2D, "c": 0x2E, "v": 0x2F, "b": 0x30,
        "n": 0x31, "m": 0x32, ",": 0x33, ".": 0x34, "/": 0x35,
        " ": 0x39
    ]
}

private final class ZeroLatencyImeTextView: UITextView {
    var onUnmarkedBackspace: (() -> Void)?
    var onPhysicalKey: ((UInt16, Bool) -> Void)?

    override func pressesBegan(_ presses: Set<UIPress>, with event: UIPressesEvent?) {
        guard markedTextRange == nil else {
            super.pressesBegan(presses, with: event)
            return
        }
        var unhandled = presses
        for press in presses {
            guard let key = press.key else { continue }
            let usage = key.keyCode.rawValue
            // Leave printable keys and editing shortcuts to UIKit and the active IME.
            guard usage == 0x29 || (0x3A...0x45).contains(usage) || (0x49...0x52).contains(usage),
                  let code = GCKeyCode(rawValue: Int(usage)),
                  let mapping = HardwareInputManager.hidToWindowsScancode(code) else { continue }
            onPhysicalKey?(mapping.scancode, mapping.extended)
            unhandled.remove(press)
        }
        if !unhandled.isEmpty { super.pressesBegan(unhandled, with: event) }
    }

    override func deleteBackward() {
        if markedTextRange != nil || !(text ?? "").isEmpty {
            super.deleteBackward()
        } else {
            onUnmarkedBackspace?()
        }
    }
}

private final class ClosureKeyButton: UIButton {
    var onTap: (() -> Void)?

    override init(frame: CGRect) {
        super.init(frame: frame)
        addTarget(self, action: #selector(handleTap), for: .touchUpInside)
    }

    required init?(coder: NSCoder) { fatalError() }

    @objc private func handleTap() {
        onTap?()
    }
}
