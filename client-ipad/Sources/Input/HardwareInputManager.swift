import CoreHaptics
import CoreMotion
import Foundation
import GameController
import QuartzCore
import UIKit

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
    private weak var activeController: GCController?
    private var hapticEngines: [GCHapticsLocality: CHHapticEngine] = [:]
    private var hapticPlayers: [GCHapticsLocality: CHHapticPatternPlayer] = [:]
    private let motionManager = CMMotionManager()
    private struct WindowsKey {
        let scancode: UInt16
        let extended: Bool
        var vk: UInt16 = 0

        func event(down: Bool) -> InputEvent {
            .keyEvent(vk: vk, scancode: scancode, down: down, extended: extended)
        }
    }

    private var heldKeys: [GCKeyCode: WindowsKey] = [:]
    private var physicalModifiers = Set<GCKeyCode>()
    private var deferredGuiKeys = Set<GCKeyCode>()
    private var suppressedModifiers = Set<GCKeyCode>()
    private var lockKeysDown = Set<GCKeyCode>()
    private var capsLock = false
    private var numLock = true
    private var heldMouseButtons = Set<UInt8>()
    private var running = false
    private var lastComboTriggered = false
    private var chordDownSince: [UInt16: TimeInterval] = [:]
    private var forwardedChordButtons: UInt16 = 0

    var cmdMapsToWin: Bool = true
    var fnMapsToEsc: Bool = true
    var naturalScrolling = true
    var pointerSensitivity: Double = 1.65
    private var mouseRemainder = SIMD2<Double>.zero
    private var wheelRemainder = SIMD2<Double>.zero
    private var lastNeutralSent = false

    private static func accumulateMouseDelta(_ x: Double, _ y: Double, remainder: inout SIMD2<Double>) -> (Int16, Int16) {
        remainder += SIMD2(x, y)
        let dx = Int16(clamping: Int(remainder.x))
        let dy = Int16(clamping: Int(remainder.y))
        remainder -= SIMD2(Double(dx), Double(dy))
        return (dx, dy)
    }

    private static func gamepadStick(_ stick: GCControllerDirectionPad) -> (Int16, Int16) {
        let x = stick.xAxis.value
        let y = stick.yAxis.value
        let magnitude = hypotf(x, y)
        let deadZone: Float = 0.14
        guard magnitude > deadZone else { return (0, 0) }
        let scale = (min(1, magnitude) - deadZone) / ((1 - deadZone) * magnitude)
        return (Int16(clamping: Int(x * scale * 32767)), Int16(clamping: Int(y * scale * 32767)))
    }
    var capturesGamepad = true {
        didSet {
            guard oldValue && !capturesGamepad else { return }
            chordDownSince.removeAll()
            forwardedChordButtons = 0
            if activeController != nil { sendNeutralGamepad() }
        }
    }
    var capturesKeyboard = true {
        didSet { if !capturesKeyboard { releaseKeyboard() } }
    }
    var capturesMouse = false {
        didSet {
            if oldValue && !capturesMouse { releaseMouse() }
        }
    }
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

    deinit { stop() }

    func start() {
        guard !running else { return }
        running = true
        let nc = NotificationCenter.default
        observers.append(nc.addObserver(forName: .GCKeyboardDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.attachKeyboard()
        })
        observers.append(nc.addObserver(forName: .GCMouseDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.attachMice()
        })
        observers.append(nc.addObserver(forName: .GCKeyboardDidDisconnect, object: nil, queue: .main) { [weak self] _ in
            self?.releaseKeyboard()
        })
        observers.append(nc.addObserver(forName: .GCMouseDidDisconnect, object: nil, queue: .main) { [weak self] _ in
            self?.releaseMouse()
        })
        observers.append(nc.addObserver(forName: .GCControllerDidConnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshGamepad()
        })
        observers.append(nc.addObserver(forName: .GCControllerDidDisconnect, object: nil, queue: .main) { [weak self] _ in
            self?.refreshGamepad()
        })

        attachKeyboard()
        attachMice()
        refreshGamepad()
        if gyroAimEnabled { startGyroIfAvailable() }
    }

    func stop() {
        guard running else { return }
        running = false
        stopGyro()
        releaseKeyboard()
        releaseMouse()
        observers.forEach { NotificationCenter.default.removeObserver($0) }
        observers.removeAll()
        gamepadTimer?.invalidate()
        gamepadTimer = nil
        if activeController != nil { sendNeutralGamepad() }
        activeController = nil
        lastComboTriggered = false
        stopRumble()
        GCKeyboard.coalesced?.keyboardInput?.keyChangedHandler = nil
        for m in GCMouse.mice() {
            m.mouseInput?.mouseMovedHandler = nil
            m.mouseInput?.leftButton.pressedChangedHandler = nil
            m.mouseInput?.rightButton?.pressedChangedHandler = nil
            m.mouseInput?.middleButton?.pressedChangedHandler = nil
            m.mouseInput?.auxiliaryButtons?.forEach { $0.pressedChangedHandler = nil }
            m.mouseInput?.scroll.valueChangedHandler = nil
        }
    }

    private func refreshGamepad() {
        let next = GCController.controllers().first { $0.extendedGamepad != nil }
        if activeController !== next {
            if activeController != nil || gamepadTimer != nil { sendNeutralGamepad() }
            stopRumble()
            lastComboTriggered = false
            chordDownSince.removeAll()
            forwardedChordButtons = 0
            activeController = next
        }
        if next == nil {
            gamepadTimer?.invalidate()
            gamepadTimer = nil
        } else {
            startGamepadPolling()
        }
    }

    private func sendNeutralGamepad() {
        lastNeutralSent = false
        sendInput([.gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0)])
    }

    private func currentInterfaceOrientation() -> UIInterfaceOrientation {
        for scene in UIApplication.shared.connectedScenes {
            if let ws = scene as? UIWindowScene, ws.activationState == .foregroundActive {
                return ws.interfaceOrientation
            }
        }
        return .landscapeRight
    }

    private func startGyroIfAvailable() {
        guard running, motionManager.isDeviceMotionAvailable, !motionManager.isDeviceMotionActive else { return }
        motionManager.deviceMotionUpdateInterval = 1.0 / 90.0
        motionManager.startDeviceMotionUpdates(to: .main) { [weak self] motion, _ in
            guard let self = self, self.gyroAimEnabled, let m = motion else { return }
            let rate = m.rotationRate
            let gain = 14.0 * self.gyroSensitivity
            // Project device angular velocity cleanly into current UI orientation screen axes
            let rawDx: Double
            let rawDy: Double
            switch self.currentInterfaceOrientation() {
            case .landscapeRight:
                rawDx = (-rate.x - rate.z * 0.35) * gain
                rawDy = rate.y * gain
            case .landscapeLeft:
                rawDx = (rate.x - rate.z * 0.35) * gain
                rawDy = -rate.y * gain
            case .portraitUpsideDown:
                rawDx = (rate.y - rate.z * 0.35) * gain
                rawDy = rate.x * gain
            default:
                rawDx = (-rate.y - rate.z * 0.35) * gain
                rawDy = -rate.x * gain
            }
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

    /// Uses individual actuators when the connected controller exposes both handles.
    func playRumble(leftMotor: UInt8, rightMotor: UInt8) {
        guard running, let haptics = activeController?.haptics, !haptics.supportedLocalities.isEmpty else { return }
        if haptics.supportedLocalities.contains(.leftHandle) && haptics.supportedLocalities.contains(.rightHandle) {
            playMotor(leftMotor, locality: .leftHandle, haptics: haptics)
            playMotor(rightMotor, locality: .rightHandle, haptics: haptics)
        } else {
            playMotor(max(leftMotor, rightMotor), locality: .default, haptics: haptics)
        }
    }

    private func playMotor(_ value: UInt8, locality: GCHapticsLocality, haptics: GCDeviceHaptics) {
        if let previous = hapticPlayers.removeValue(forKey: locality) {
            try? previous.stop(atTime: CHHapticTimeImmediate)
        }
        guard value > 0, let engine = hapticEngines[locality] ?? haptics.createEngine(withLocality: locality) else { return }
        let event = CHHapticEvent(
            eventType: .hapticContinuous,
            parameters: [
                CHHapticEventParameter(parameterID: .hapticIntensity, value: Float(value) / 255.0)
            ],
            relativeTime: 0,
            duration: 0.16
        )
        do {
            try engine.start()
            hapticEngines[locality] = engine
            let pattern = try CHHapticPattern(events: [event], parameters: [])
            let player = try engine.makePlayer(with: pattern)
            try player.start(atTime: CHHapticTimeImmediate)
            hapticPlayers[locality] = player
        } catch {
            hapticEngines.removeValue(forKey: locality)
        }
    }

    private func stopRumble() {
        for player in hapticPlayers.values { try? player.stop(atTime: CHHapticTimeImmediate) }
        hapticPlayers.removeAll()
        for engine in hapticEngines.values { engine.stop() }
        hapticEngines.removeAll()
    }

    private func releaseKeyboard() {
        let events = heldKeys.values.map { $0.event(down: false) }
        heldKeys.removeAll()
        physicalModifiers.removeAll()
        deferredGuiKeys.removeAll()
        suppressedModifiers.removeAll()
        lockKeysDown.removeAll()
        if !events.isEmpty { sendInput(events) }
    }

    private func releaseMouse() {
        let events = heldMouseButtons.map { InputEvent.mouseButton(button: $0, down: false) }
        heldMouseButtons.removeAll()
        if !events.isEmpty { sendInput(events) }
    }

    private func mouseButton(_ button: UInt8, pressed: Bool) {
        guard running, capturesMouse else { return }
        if pressed {
            heldMouseButtons.insert(button)
        } else {
            heldMouseButtons.remove(button)
        }
        sendInput([.mouseButton(button: button, down: pressed)])
    }

    private func attachKeyboard() {
        guard let kb = GCKeyboard.coalesced?.keyboardInput else { return }
        kb.keyChangedHandler = { [weak self] _, _, code, pressed in
            DispatchQueue.main.async { self?.handleKeyboard(code, pressed: pressed) }
        }
    }

    private func handleKeyboard(_ code: GCKeyCode, pressed: Bool) {
        guard running, capturesKeyboard else { return }
        let gui = code == .leftGUI || code == .rightGUI
        let control = code == .leftControl || code == .rightControl
        if !pressed {
            physicalModifiers.remove(code)
            suppressedModifiers.remove(code)
            lockKeysDown.remove(code)
            if let held = heldKeys.removeValue(forKey: code) {
                sendInput([held.event(down: false)])
            } else if deferredGuiKeys.remove(code) != nil, let key = windowsKey(code) {
                sendInput([key.event(down: true), key.event(down: false)])
            }
            return
        }

        if gui || control { physicalModifiers.insert(code) }
        if suppressedModifiers.contains(code) { return }
        let cmdDown = physicalModifiers.contains(.leftGUI) || physicalModifiers.contains(.rightGUI)
        let ctrlDown = physicalModifiers.contains(.leftControl) || physicalModifiers.contains(.rightControl)
        if fnMapsToEsc && ((cmdDown && code == .period) || (ctrlDown && code == .openBracket)) {
            let modifiers: [GCKeyCode] = [.leftGUI, .rightGUI, .leftControl, .rightControl]
            var batch: [InputEvent] = []
            for modifier in modifiers where physicalModifiers.contains(modifier) {
                deferredGuiKeys.remove(modifier)
                suppressedModifiers.insert(modifier)
                if let key = heldKeys.removeValue(forKey: modifier) { batch.append(key.event(down: false)) }
            }
            let escape = WindowsKey(scancode: 0x01, extended: false)
            batch.append(escape.event(down: true))
            batch.append(escape.event(down: false))
            suppressedModifiers.insert(code)
            sendInput(batch)
            return
        }
        if gui && fnMapsToEsc && cmdMapsToWin && heldKeys[code] == nil {
            // An isolated Win down/up opens Start. Wait for the second key before emitting Win.
            deferredGuiKeys.insert(code)
            return
        }
        if code == .capsLock || code.rawValue == 0x53 {
            guard lockKeysDown.insert(code).inserted else { return }
            if code == .capsLock { capsLock.toggle() } else { numLock.toggle() }
            sendInput([.lockStateSync(capsLock: capsLock, numLock: numLock)])
            return
        }
        guard let key = heldKeys[code] ?? windowsKey(code) else { return }
        var batch: [InputEvent] = []
        for modifier in deferredGuiKeys.sorted(by: { $0.rawValue < $1.rawValue }) {
            if let mapped = windowsKey(modifier) {
                heldKeys[modifier] = mapped
                batch.append(mapped.event(down: true))
            }
        }
        deferredGuiKeys.removeAll()
        heldKeys[code] = key
        batch.append(key.event(down: true))
        sendInput(batch)
    }

    private func windowsKey(_ code: GCKeyCode) -> WindowsKey? {
        if fnMapsToEsc && code.rawValue == 0x29D { return WindowsKey(scancode: 0x01, extended: false) }
        if !cmdMapsToWin && (code == .leftGUI || code == .rightGUI) {
            return WindowsKey(scancode: 0x1D, extended: code == .rightGUI)
        }
        switch code.rawValue {
        case 0x48: return WindowsKey(scancode: 0, extended: false, vk: 0x13) // Pause
        case 0x67: return WindowsKey(scancode: 0, extended: false, vk: 0x92) // Keypad =
        case 0x85: return WindowsKey(scancode: 0, extended: false, vk: 0x6C) // Keypad comma
        default: break
        }
        guard let (scan, extended) = Self.hidToWindowsScancode(code) else { return nil }
        return WindowsKey(scancode: scan, extended: extended)
    }

    private func attachMice() {
        for mouse in GCMouse.mice() {
            guard let mi = mouse.mouseInput else { continue }
            mi.mouseMovedHandler = { [weak self] _, dx, dy in
                guard let self = self, self.running, self.capturesMouse else { return }
                let (ix, iy) = Self.accumulateMouseDelta(
                    Double(dx) * self.pointerSensitivity, -Double(dy) * self.pointerSensitivity,
                    remainder: &self.mouseRemainder
                )
                if ix != 0 || iy != 0 {
                    self.sendInput([.mouseMoveRel(dx: ix, dy: iy)])
                }
            }
            mi.leftButton.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.mouseButton(1, pressed: pressed)
            }
            mi.rightButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.mouseButton(2, pressed: pressed)
            }
            mi.middleButton?.pressedChangedHandler = { [weak self] _, _, pressed in
                self?.mouseButton(3, pressed: pressed)
            }
            for (index, button) in (mi.auxiliaryButtons ?? []).prefix(2).enumerated() {
                button.pressedChangedHandler = { [weak self] _, _, pressed in
                    self?.mouseButton(UInt8(index + 4), pressed: pressed)
                }
            }
            mi.scroll.valueChangedHandler = { [weak self] _, xVal, yVal in
                guard let self = self, self.running, self.capturesMouse else { return }
                let gain: Float = self.naturalScrolling ? 40 : -40
                let (dx, dy) = Self.accumulateMouseDelta(
                    Double(xVal * gain), Double(yVal * gain), remainder: &self.wheelRemainder
                )
                if dx != 0 || dy != 0 {
                    self.sendInput([.mouseWheel(dx: dx, dy: dy)])
                }
            }
        }
    }

    private func startGamepadPolling() {
        guard gamepadTimer == nil else { return }
        gamepadTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 60.0, repeats: true) { [weak self] _ in
            guard let self = self, let gp = self.activeController?.extendedGamepad else { return }
            var buttons: UInt16 = 0
            if gp.dpad.up.isPressed { buttons |= 0x0001 }
            if gp.dpad.down.isPressed { buttons |= 0x0002 }
            if gp.dpad.left.isPressed { buttons |= 0x0004 }
            if gp.dpad.right.isPressed { buttons |= 0x0008 }
            if gp.buttonOptions?.isPressed == true { buttons |= 0x0020 }
            if gp.leftThumbstickButton?.isPressed == true { buttons |= 0x0040 }
            if gp.rightThumbstickButton?.isPressed == true { buttons |= 0x0080 }
            if gp.buttonHome?.isPressed == true { buttons |= 0x0400 }

            let chord: [(UInt16, Bool)] = [(0x0100, gp.leftShoulder.isPressed),
                                         (0x0200, gp.rightShoulder.isPressed),
                                         (0x0010, gp.buttonMenu.isPressed)]
            if chord.allSatisfy({ $0.1 }) && !self.lastComboTriggered {
                self.lastComboTriggered = true
                self.chordDownSince.removeAll()
                self.forwardedChordButtons = 0
                if self.capturesGamepad { self.sendNeutralGamepad() }
                self.onToggleControlCenter?()
            }
            if self.lastComboTriggered {
                if !chord.contains(where: { $0.1 }) { self.lastComboTriggered = false }
                return
            }
            guard self.capturesGamepad else { return }
            let now = CACurrentMediaTime()
            for (mask, pressed) in chord {
                if pressed {
                    let downSince = self.chordDownSince[mask] ?? now
                    self.chordDownSince[mask] = downSince
                    if now - downSince >= 0.09 {
                        buttons |= mask
                        self.forwardedChordButtons |= mask
                    }
                } else if self.chordDownSince.removeValue(forKey: mask) != nil {
                    if (self.forwardedChordButtons & mask) == 0 { buttons |= mask }
                    self.forwardedChordButtons &= ~mask
                }
            }
            if gp.buttonA.isPressed { buttons |= 0x1000 }
            if gp.buttonB.isPressed { buttons |= 0x2000 }
            if gp.buttonX.isPressed { buttons |= 0x4000 }
            if gp.buttonY.isPressed { buttons |= 0x8000 }

            let lt = UInt8(clamping: Int(gp.leftTrigger.value * 255))
            let rt = UInt8(clamping: Int(gp.rightTrigger.value * 255))
            let (lx, ly) = Self.gamepadStick(gp.leftThumbstick)
            let (rx, ry) = Self.gamepadStick(gp.rightThumbstick)
            let neutral = buttons == 0 && lt == 0 && rt == 0 && lx == 0 && ly == 0 && rx == 0 && ry == 0
            guard !neutral || !self.lastNeutralSent else { return }
            self.lastNeutralSent = neutral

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
        default:
            // USB keyboard usage page entries unavailable as names in some SDKs.
            switch code.rawValue {
            case 0x46: return (0x37, true)  // Print Screen
            case 0x47: return (0x46, false) // Scroll Lock
            case 0x53: return (0x45, false) // Num Lock
            case 0x54: return (0x35, true)  // Keypad /
            case 0x55: return (0x37, false) // Keypad *
            case 0x56: return (0x4A, false) // Keypad -
            case 0x57: return (0x4E, false) // Keypad +
            case 0x58: return (0x1C, true)  // Keypad Enter
            case 0x59: return (0x4F, false)
            case 0x5A: return (0x50, false)
            case 0x5B: return (0x51, false)
            case 0x5C: return (0x4B, false)
            case 0x5D: return (0x4C, false)
            case 0x5E: return (0x4D, false)
            case 0x5F: return (0x47, false)
            case 0x60: return (0x48, false)
            case 0x61: return (0x49, false)
            case 0x62: return (0x52, false)
            case 0x63: return (0x53, false)
            case 0x65, 0x76: return (0x5D, true) // Application / Menu
            default: return nil
            }
        }
    }
}
