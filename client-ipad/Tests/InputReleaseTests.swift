import XCTest
@testable import LumaDeskProtocol

final class InputReleaseTests: XCTestCase {
    func testWhileViewingOnlyReleaseEventsCanPass() {
        let mouseUp = InputEvent.mouseButton(button: 1, down: false)
        let keyUp = InputEvent.keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)
        let neutralPad = InputEvent.gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0)
        let touchUp = InputEvent.touchContact(id: 1, phase: 2, xNorm: 1000, yNorm: 2000)
        let touchCancel = InputEvent.touchContact(id: 2, phase: 3, xNorm: 3000, yNorm: 4000)
        let penUp = InputEvent.penContact(phase: 2, xNorm: 1000, yNorm: 2000, pressure: 0, tiltX: 0, tiltY: 0, buttons: 0)
        let penCancel = InputEvent.penContact(phase: 3, xNorm: 1000, yNorm: 2000, pressure: 0, tiltX: 0, tiltY: 0, buttons: 0)
        let events: [InputEvent] = [
            .mouseButton(button: 1, down: true),
            mouseUp,
            .keyEvent(vk: 0, scancode: 0x1D, down: true, extended: false),
            .mouseMoveAbs(xNorm: 1, yNorm: 2),
            .mouseMoveRel(dx: 3, dy: 4),
            .mouseWheel(dx: 0, dy: 1),
            keyUp,
            .unicodeText(text: "测试"),
            .lockStateSync(capsLock: true, numLock: false),
            .touchContact(id: 1, phase: 0, xNorm: 1000, yNorm: 2000),
            .touchContact(id: 1, phase: 1, xNorm: 1200, yNorm: 2200),
            touchUp,
            touchCancel,
            .penContact(phase: 0, xNorm: 500, yNorm: 500, pressure: 512, tiltX: 10, tiltY: -5, buttons: 0),
            .penContact(phase: 1, xNorm: 600, yNorm: 600, pressure: 768, tiltX: 12, tiltY: -6, buttons: 1),
            .penContact(phase: 4, xNorm: 700, yNorm: 700, pressure: 0, tiltX: 0, tiltY: 0, buttons: 0),
            penUp,
            penCancel,
            .gamepadState(buttons: 1, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 1, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 1, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 1, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: -1, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 1, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: -1),
            neutralPad,
        ]
        XCTAssertEqual(events.filter(\.isRelease), [mouseUp, keyUp, touchUp, touchCancel, penUp, penCancel, neutralPad])
    }
}
