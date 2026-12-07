import XCTest
@testable import LumaDeskProtocol

final class RemoteTerminalStatusTests: XCTestCase {
    func testReceiptAndOutputHaveDifferentRoles() {
        var terminal = RemoteTerminalProgress(id: 3, supportsStatus: true, startedAt: 0)
        XCTAssertNil(terminal.receivedOutput())
        XCTAssertFalse(terminal.status.acceptsInput)
        XCTAssertNil(terminal.apply(TerminalStatusMsg(termId: 2, state: .ready, message: nil)))
        XCTAssertEqual(terminal.apply(TerminalStatusMsg(termId: 3, state: .ready, message: nil)), .ready)
        XCTAssertTrue(terminal.status.acceptsInput)
        XCTAssertNil(terminal.expire(at: 6))
    }

    func testRevokeAndTimeoutIgnoreLateReadyReceipts() {
        var revoked = RemoteTerminalProgress(id: 3, supportsStatus: true, startedAt: 0)
        let ready = TerminalStatusMsg(termId: 3, state: .ready, message: nil)
        XCTAssertEqual(revoked.apply(TerminalStatusMsg(termId: 3, state: .closed, message: "revoked")), .closed("revoked"))
        XCTAssertNil(revoked.apply(ready))
        XCTAssertFalse(revoked.status.acceptsOutput)

        var timedOut = RemoteTerminalProgress(id: 3, supportsStatus: true, startedAt: 0)
        XCTAssertNil(timedOut.expire(at: 4.9))
        XCTAssertNotNil(timedOut.expire(at: 5))
        XCTAssertNil(timedOut.apply(ready))
    }

    func testRefusalAndLegacyOutput() {
        var terminal = RemoteTerminalProgress(id: 3, supportsStatus: true, startedAt: 0)
        let rejected = TerminalStatusMsg(termId: 3, state: .rejected, message: "disabled")
        XCTAssertEqual(terminal.apply(rejected), .unavailable("disabled"))
        XCTAssertFalse(terminal.status.acceptsInput)
        var legacy = RemoteTerminalProgress(id: 3, supportsStatus: false, startedAt: 0)
        XCTAssertEqual(legacy.receivedOutput(), .ready)

        var expiredLegacy = RemoteTerminalProgress(id: 4, supportsStatus: false, startedAt: 0)
        XCTAssertNotNil(expiredLegacy.expire(at: 5))
        XCTAssertNil(expiredLegacy.receivedOutput())
    }
}
