import XCTest
@testable import LumaDeskProtocol

final class StartupRelayFallbackTests: XCTestCase {
    func testOneRelayRetryAfterAnAuthorizedDirectStartupStall() {
        var fallback = StartupRelayFallback()
        XCTAssertFalse(fallback.takeRetry(stalledOnAuthorizedDirect: false, canReadHostBeacon: true))
        XCTAssertTrue(fallback.takeRetry(stalledOnAuthorizedDirect: true, canReadHostBeacon: true))
        XCTAssertFalse(fallback.takeRetry(stalledOnAuthorizedDirect: true, canReadHostBeacon: true))
    }

    func testMissingHostDiscoveryDoesNotSpendTheRelayRetry() {
        var fallback = StartupRelayFallback()
        XCTAssertFalse(fallback.takeRetry(stalledOnAuthorizedDirect: true, canReadHostBeacon: false))
        XCTAssertTrue(fallback.takeRetry(stalledOnAuthorizedDirect: true, canReadHostBeacon: true))
    }
}
