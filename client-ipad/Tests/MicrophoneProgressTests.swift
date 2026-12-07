import XCTest
@testable import LumaDeskProtocol

final class MicrophoneProgressTests: XCTestCase {
    func testCaptureAndHostConfirmationAreSeparate() {
        var progress = MicrophoneProgress(generation: 8, supportsReceipt: true, now: 0)
        let current = MicUplinkStatus(generation: 8, state: .receiving, message: nil)
        XCTAssertNil(progress.receiver(current, at: 0.2))
        XCTAssertEqual(progress.sample(at: 1), .waitingForHost)
        XCTAssertNil(progress.receiver(MicUplinkStatus(generation: 7, state: .receiving, message: nil), at: 2))
        XCTAssertEqual(progress.receiver(current, at: 2), .receiving)
        XCTAssertNil(progress.failure(at: 3))
        XCTAssertNotNil(progress.failure(at: 4))
    }

    func testTimeoutDistinguishesNoSamplesFromNoHostReceipt() {
        var progress = MicrophoneProgress(generation: 1, supportsReceipt: true, now: 0)
        let noSample = progress.failure(at: 3)
        XCTAssertNotNil(noSample)
        XCTAssertEqual(progress.sample(at: 1), .waitingForHost)
        XCTAssertNil(progress.sample(at: 4))
        XCTAssertNotNil(progress.failure(at: 5))
        XCTAssertNotEqual(progress.failure(at: 5), noSample)
    }

    func testPauseAndFailureAndLegacyFallback() {
        var progress = MicrophoneProgress(generation: 3, supportsReceipt: true, now: 0)
        _ = progress.sample(at: 1)
        let paused = MicUplinkStatus(generation: 3, state: .paused, message: nil)
        XCTAssertEqual(progress.receiver(paused, at: 2), .waitingForHost)
        let failed = MicUplinkStatus(generation: 3, state: .unavailable, message: "renderer stopped")
        XCTAssertEqual(progress.receiver(failed, at: 3), .failed("renderer stopped"))
        var legacy = MicrophoneProgress(generation: 1, supportsReceipt: false, now: 0)
        XCTAssertEqual(legacy.sample(at: 1), .sendingToLegacyHost)
        XCTAssertFalse(MicrophoneStatus.failed("denied").isRequested)
    }
}
