import CoreHaptics
import CoreMotion
import Foundation
import GameController

/// Captures physical Magic Keyboard / Bluetooth Keyboard, Bluetooth Mouse (FPS relative delta!),
/// CoreMotion Gyro Aiming, and Xbox/PlayStation/MFi Gamepads natively via Apple's frameworks.
/// Stage 3 upgrades:
/// - `L1 + R1 + Menu` gamepad combo hotkey toggles Control Center without touching screen
/// - Native `CoreMotion` Gyro Aiming mapped smoothly to relative mouse deltas
/// - `Cmd + .` or `Ctrl + [` universal `Esc` shortcut fallback for Magic Keyboard users
/// - Dual-motor gamepad haptic rumble receiver (`playRumble(left:right:)`)
final class HardwareInputManager {
    private let sendInput: ([InputEvent]) -> Void
    private var observers: [NSObjectProtocol] = []
    private var gamepadTimer: Timer?
    private var hapticEngine: CHHapticEngine?
    private let motionManager = CMMotionManager()
    private var heldCmd = false
    private var heldCtrl = false
    private var lastComboTriggered = false

    var cmdMapsToWin: Bool = true
    var fnMapsToEsc: Bool = true
    var gyroAimEnabled: Bool = false {
        didSet {
            if gyroAimEnabled { startGyroIfAvailable() } else { stopGyro() }
        }
    }
    var gyroSensitivity: Double = 1.0
    var onToggleControlCenter: (() -> Void)?

    init(sendInput: @escaping ([InputEvent]) -> Void) {
        self.sendInput = sendInput
    }

    func start() {
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCKeyboardDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.attachKeyboard()
        })
        observers.append(nc.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.attachMice()
        })
        observers.append(nc.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.startGamepadPolling()
        })

        attachKeyboard()
        attachMice()
        if !GCController.controllers().isEmpty {
            startGamepadPolling()
        }
    }

    func stop() {
        stopGyro()
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        gamepadTimer?.invalidate()
        gamepadTimer = nil
        hapticEngine?.stop()
        hapticEngine = nil
        GCKeyboard.coalesced?.keyboardInput?.keyChangedHandler = nil
        for m in GCMouse.mice() {
            m.mouseInput?.mouseMovedHandler = nil
            m.mouseInput?.leftButton.pressedChangedHandler = nil
            m.mouseInput?.rightButton?.pressedChangedHandler = nil
            m.mouseInput?.middleButton?.pressedChangedHandler = nil
            m.mouseInput?.scroll.valueChangedHandler = nil
        }
    }

    private func startGyroIfAvailable() {
        guard motionManager.isDeviceMotionAvailable, !motionManager.isDeviceMotionActive else { return }
        motionManager.deviceMotionUpdateInterval = 1.0 / 90.0
        motionManager.startDeviceMotionUpdates(to: .main) { [weak self] motion, _ in
            guard let self = self, self.gyroAimEnabled, let m = motion else { return }
            let rate = m.rotationRate
            // Deadzone suppresses micro-hand tremor while preserving crisp sniper/aim tracking
            let gain = 14.0 * self.gyroSensitivity
            let rawDx = -rate.z * gain
            let rawDy = -rate.x * gain
            let dx = abs(rawDx) > 0.35 ? Int16(clamping: Int(rawDx.rounded())) : 0
            let dy = abs(rawDy) > 0.35 ? Int16(clamping: Int(rawDy.rounded())) : 0
            if dx != 0 || dy != 0 {
                self.sendInput([.mouseMoveRel(dx: dx, dy: dy)])
            }
        }
    }

    private func stopGyro() {
        if motionManager.isDeviceMotionActive {
            motionManager.stopDeviceMotionUpdates()
        }
    }

    /// Plays dual-motor Xbox/PS controller rumble on connected iOS/iPadOS controller (or device Taptic fallback).
    func playRumble(leftMotor: UInt8, rightMotor: UInt8) {
        let intensity = max(Float(leftMotor), Float(rightMotor)) / 255.0
        guard intensity > 0.02 else { return }
        guard let controller = GCController.controllers().first,
              let haptics = controller.haptics else { return }
        if hapticEngine == nil {
            hapticEngine = haptics.createEngine(withLocality: .default)
            try? hapticEngine?.start()
        }
        guard let engine = hapticEngine else { return }
        let sharpness = Float(rightMotor) / 255.0
        let event = CHHapticEvent(
            eventType: .hapticContinuous,
            parameters: [
                CHHapticEventParameter(parameterID: .hapticIntensity, value: intensity),
                CHHapticEventParameter(parameterID: .hapticSharpness, value: max(0.1, sharpness))
            ],
            relativeTime: 0,
            duration: 0.12
        )
        if let pattern = try? CHHapticPattern(events: [event], parameters: []),
           let player = try? engine.makePlayer(with: pattern) {
            try? player.start(atTime: CHHapticTimeImmediate)
        }
    }

    private func attachKeyboard() {
        guard let kb = GCKeyboard.coalesced?.keyboardInput else { return }
        kb.keyChangedHandler = { [weak self] _, _, keyCode, pressed in
            guard let self = self else { return }

            if keyCode == .leftGUI || keyCode == .rightGUI { self.heldCmd = pressed }
            if keyCode == .leftControl || keyCode == .rightControl { self.heldCtrl = pressed }

            // Universal Magic Keyboard Esc fallback: Cmd+. or Ctrl+[ -> Esc (works without iPadOS Modifier Keys!)
            if self.fnMapsToEsc && ((self.heldCmd && keyCode == .period) || (self.heldCtrl && keyCode == .openBracket)) {
                self.sendInput([.keyEvent(vk: 0, scancode: 0x01, down: pressed, extended: false)])
                return
            }

            if !self.cmdMapsToWin && (keyCode == .leftGUI || keyCode == .rightGUI) {
                self.sendInput([
                    .keyEvent(vk: 0, scancode: 0x1D, down: pressed, extended: keyCode == .rightGUI)
                ])
                return
            }

            // Magic Keyboard Globe/Fn key (HID usage 0x29D)
            if self.fnMapsToEsc && keyCode.rawValue == 0x29D {
                self.sendInput([.keyEvent(vk: 0, scancode: 0x01, down: pressed, extended: false)])
                return
            }

            guard let mapped = Self.hidToWindowsScancode(keyCode) else { return }
            self.sendInput([
                .keyEvent(vk: 0, scancode: mapped.scancode, down: pressed, extended: mapped.extended)
            ])
        }
    }

    private func attachMice() {
        for mouse in GCMouse.mice() {
            guard let mi = mouse.mouseInput else { continue }
            mi.mouseMovedHandler = { [weak self] _, dx, dy in
                let ix = Int16(clamping: Int(dx.rounded()))
                let iy = Int16(clamping: Int((-dy).rounded()))
                if ix != 0 || iy != 0 {
                    self?.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
                }
            }
            mi.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.sendInput([.mouseButton(button: 1, down: pressed)])
            }
            mi.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.sendInput([.mouseButton(button: 2, down: pressed)])
            }
            mi.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.sendInput([.mouseButton(button: 3, down: pressed)])
            }
            mi.scroll.valueChangedHandler = { [weak self] _, xVal, yVal in
                let dx = Int16(clamping: Int(xVal * 40))
                let dy = Int16(clamping: Int(yVal * 40))
                if dx != 0 || dy != 0 {
                    self?.sendInput([.mouseWheel(dx: dx, dy: dy)])
                }
            }
        }
    }

    private func startGamepadPolling() {
        guard gamepadTimer == nil else { return }
        gamepadTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in
            guard let self = self, let gp = GCController.controllers().first?.extendedGamepad else { return }
            var buttons: UInt16 = 0
            if gp.dpad.up.isPressed { buttons |= 0x0001 }
            if gp.dpad.down.isPressed { buttons |= 0x0002 }
            if gp.dpad.left.isPressed { buttons |= 0x0004 }
            if gp.dpad.right.isPressed { buttons |= 0x0008 }
            if gp.buttonMenu.isPressed { buttons |= 0x0010 }
            if gp.buttonOptions?.isPressed == true { buttons |= 0x0020 }
            if gp.leftThumbstickButton?.isPressed == true { buttons |= 0x0040 }
            if gp.rightThumbstickButton?.isPressed == true { buttons |= 0x0080 }
            if gp.leftShoulder.isPressed { buttons |= 0x0100 }
            if gp.rightShoulder.isPressed { buttons |= 0x0200 }

            // Couch-gaming hotkey: L1 + R1 + Menu toggles Control Center without touching iPad screen!
            let comboDown = gp.leftShoulder.isPressed && gp.rightShoulder.isPressed && gp.buttonMenu.isPressed
            if comboDown && !self.lastComboTriggered {
                self.lastComboTriggered = true
                DispatchQueue.main.async { self.onToggleControlCenter?() }
            } else if !comboDown {
                self.lastComboTriggered = false
            }
            if gp.buttonA.isPressed { buttons |= 0x1000 }
            if gp.buttonB.isPressed { buttons |= 0x2000 }
            if gp.buttonX.isPressed { buttons |= 0x4000 }
            if gp.buttonY.isPressed { buttons |= 0x8000 }

            let lt = UInt8(clamping: Int(gp.leftTrigger.value * 255))
            let rt = UInt8(clamping: Int(gp.rightTrigger.value * 255))
            let lx = Int16(clamping: Int(gp.leftThumbstick.xAxis.value * 32767))
            let ly = Int16(clamping: Int(gp.leftThumbstick.yAxis.value * 32767))
            let rx = Int16(clamping: Int(gp.rightThumbstick.xAxis.value * 32767))
            let ry = Int16(clamping: Int(gp.rightThumbstick.yAxis.value * 32767))

            self.sendInput([.gamepadState(buttons: buttons, lt: lt, rt: rt, lx: lx, ly: ly, rx: rx, ry: ry)])
        }
    }

    /// Maps USB HID GCKeyCode -> Windows PS/2 Set 1 Scancode
    static func hidToWindowsScancode(_ code: GCKeyCode) -> (scancode: UInt16, extended: Bool)? {
        switch code {
        case .keyA: return (0x1E, false)
        case .keyB: return (0x30, false)
        case .keyC: return (0x2E, false)
        case .keyD: return (0x20, false)
        case .keyE: return (0x12, false)
        case .keyF: return (0x21, false)
        case .keyG: return (0x22, false)
        case .keyH: return (0x23, false)
        case .keyI: return (0x17, false)
        case .keyJ: return (0x24, false)
        case .keyK: return (0x25, false)
        case .keyL: return (0x26, false)
        case .keyM: return (0x32, false)
        case .keyN: return (0x31, false)
        case .keyO: return (0x18, false)
        case .keyP: return (0x19, false)
        case .keyQ: return (0x10, false)
        case .keyR: return (0x13, false)
        case .keyS: return (0x1F, false)
        case .keyT: return (0x14, false)
        case .keyU: return (0x16, false)
        case .keyV: return (0x2F, false)
        case .keyW: return (0x11, false)
        case .keyX: return (0x2D, false)
        case .keyY: return (0x15, false)
        case .keyZ: return (0x2C, false)
        case .one: return (0x02, false)
        case .two: return (0x03, false)
        case .three: return (0x04, false)
        case .four: return (0x05, false)
        case .five: return (0x06, false)
        case .six: return (0x07, false)
        case .seven: return (0x08, false)
        case .eight: return (0x09, false)
        case .nine: return (0x0A, false)
        case .zero: return (0x0B, false)
        case .returnOrEnter: return (0x1C, false)
        case .escape: return (0x01, false)
        case .deleteOrBackspace: return (0x0E, false)
        case .tab: return (0x0F, false)
        case .spacebar: return (0x39, false)
        case .hyphen: return (0x0C, false)
        case .equalSign: return (0x0D, false)
        case .openBracket: return (0x1A, false)
        case .closeBracket: return (0x1B, false)
        case .backslash: return (0x2B, false)
        case .semicolon: return (0x27, false)
        case .quote: return (0x28, false)
        case .graveAccentAndTilde: return (0x29, false)
        case .comma: return (0x33, false)
        case .period: return (0x34, false)
        case .slash: return (0x35, false)
        case .capsLock: return (0x3A, false)
        case .F1: return (0x3B, false)
        case .F2: return (0x3C, false)
        case .F3: return (0x3D, false)
        case .F4: return (0x3E, false)
        case .F5: return (0x3F, false)
        case .F6: return (0x40, false)
        case .F7: return (0x41, false)
        case .F8: return (0x42, false)
        case .F9: return (0x43, false)
        case .F10: return (0x44, false)
        case .F11: return (0x57, false)
        case .F12: return (0x58, false)
        case .insert: return (0x52, true)
        case .home: return (0x47, true)
        case .pageUp: return (0x49, true)
        case .deleteForward: return (0x53, true)
        case .end: return (0x4F, true)
        case .pageDown: return (0x51, true)
        case .rightArrow: return (0x4D, true)
        case .leftArrow: return (0x4B, true)
        case .downArrow: return (0x50, true)
        case .upArrow: return (0x48, true)
        case .leftControl: return (0x1D, false)
        case .leftShift: return (0x2A, false)
        case .leftAlt: return (0x38, false)
        case .leftGUI: return (0x5B, true)
        case .rightControl: return (0x1D, true)
        case .rightShift: return (0x36, false)
        case .rightAlt: return (0x38, true)
        case .rightGUI: return (0x5C, true)
        default: return nil
        }
    }
}
