import Foundation
import XCTest
@testable import LumaDeskProtocol

final class AssistFormatTests: XCTestCase {
    func testExistingWindowsStreamStartedWithoutFormatBoundary() throws {
        let response = try decode(#"{"width":1920,"height":1080,"fps":60,"codec":"h264","audio_codec":"none","sample_rate":0,"channels":0}"#)
        XCTAssertNil(response.firstVideoFrameId)
        XCTAssertEqual(response.width, 1920)
    }

    func testMobileFormatBoundaryPreservesWrappingFrameIDs() throws {
        let response = try decode(#"{"width":1280,"height":720,"fps":30,"codec":"h264","audio_codec":"none","sample_rate":0,"channels":0,"first_video_frame_id":0}"#)
        XCTAssertEqual(response.firstVideoFrameId, 0)
        XCTAssertEqual(response.height, 720)
    }

    private func decode(_ json: String) throws -> StreamStartedResponse {
        try JSONDecoder().decode(StreamStartedResponse.self, from: Data(json.utf8))
    }
}
