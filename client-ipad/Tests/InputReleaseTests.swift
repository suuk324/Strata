import XCTest
@testable import LumaDeskProtocol

final class InputReleaseTests: XCTestCase {
    func testWhileViewingOnlyReleaseEventsCanPass() {
        let mouseUp = InputEvent.mouseButton(button: 1, down: false)
        let keyUp = InputEvent.keyEvent(vk: 0, scancode: 0x1D, down: false, extended: false)
        let neutralPad = InputEvent.gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0)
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
            .gamepadState(buttons: 1, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 1, rt: 0, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 1, lx: 0, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 1, ly: 0, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: -1, rx: 0, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 1, ry: 0),
            .gamepadState(buttons: 0, lt: 0, rt: 0, lx: 0, ly: 0, rx: 0, ry: -1),
            neutralPad,
        ]
        XCTAssertEqual(events.filter(\.isRelease), [mouseUp, keyUp, neutralPad])
    }
}
