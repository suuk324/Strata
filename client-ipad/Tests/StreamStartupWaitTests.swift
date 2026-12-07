import XCTest
@testable import LumaDeskProtocol

final class StreamStartupWaitTests: XCTestCase {
    func testAuthorizationResponseCanEndWaitingForOwner() {
        XCTAssertTrue(StreamStartupWait.authorization.acceptsAuthorizationResponse)
        XCTAssertTrue(StreamStartupWait.assistOwner.acceptsAuthorizationResponse)
        XCTAssertFalse(StreamStartupWait.streamReply.acceptsAuthorizationResponse)
        XCTAssertFalse(StreamStartupWait.firstFrame.acceptsAuthorizationResponse)
    }
}
