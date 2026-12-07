import Foundation
import XCTest
@testable import LumaDeskProtocol

final class SessionCloseTests: XCTestCase {
    func testCloseWireMessagesRequireOneKnownByte() {
        XCTAssertEqual(SessionCloseMessage(payload: Data([1])), .request)
        XCTAssertEqual(SessionCloseMessage(payload: Data([2])), .confirmed)
        XCTAssertNil(SessionCloseMessage(payload: Data([2, 0])))
        XCTAssertEqual(SessionCloseMessage(payload: Data([3])), .audioRestoreFailed)
        XCTAssertEqual(SessionCloseMessage(payload: Data([4])), .sharingStopped)
        XCTAssertNil(SessionCloseMessage(payload: Data([5])))
        XCTAssertEqual(UdpChannel.sessionClose.rawValue, 0x1A)
    }

    func testCloseRetriesBeforeBoundedTimeout() {
        var attempt = SessionCloseAttempt(supportsConfirmation: true, startedAt: 10)
        XCTAssertEqual(attempt.poll(now: 10), .sendRequest)
        XCTAssertEqual(attempt.poll(now: 10.10), .wait)
        XCTAssertEqual(attempt.poll(now: 10.16), .sendRequest)
        XCTAssertEqual(attempt.poll(now: 12), .timedOut)
    }

    func testCloseReceiptsHonorTheDeadlineEvenBeforeTheTimerRuns() {
        let attempt = SessionCloseAttempt(supportsConfirmation: true, startedAt: 10)
        XCTAssertEqual(attempt.receiptOutcome(Data([2]), receivedAt: 11.79), .confirmed)
        XCTAssertEqual(attempt.receiptOutcome(Data([3]), receivedAt: 11.79), .audioRestoreFailed)
        XCTAssertEqual(attempt.receiptOutcome(Data([2]), receivedAt: 11.8), .unconfirmed)
        XCTAssertNil(attempt.receiptOutcome(Data([1]), receivedAt: 11))
        XCTAssertNil(attempt.receiptOutcome(Data([4]), receivedAt: 11))
        XCTAssertNil(attempt.receiptOutcome(Data([4]), receivedAt: 12))
        XCTAssertNil(attempt.receiptOutcome(Data([2, 0]), receivedAt: 11))
    }

    func testLegacyAuthorizationUsesBoundedControlFlush() throws {
        let data = Data(#"{"ok":true,"session_id":42,"displays":[]}"#.utf8)
        let auth = try JSONDecoder().decode(AuthResponse.self, from: data)
        var attempt = SessionCloseAttempt(supportsConfirmation: auth.sessionCloseConfirmation == true, startedAt: 10)
        XCTAssertEqual(attempt.poll(now: 10), .flushLegacyControl)
        XCTAssertEqual(attempt.poll(now: 10.4), .flushLegacyControl)
        XCTAssertEqual(attempt.poll(now: 10.5), .timedOut)
        XCTAssertNil(attempt.receiptOutcome(Data([2]), receivedAt: 10.1))
    }
}
