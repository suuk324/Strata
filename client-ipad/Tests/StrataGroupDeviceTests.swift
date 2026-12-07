import Foundation
import XCTest
@testable import LumaDeskProtocol

final class StrataGroupDeviceTests: XCTestCase {
    func testDecodesPresenceAndOptionalIdentity() throws {
        let data = Data("""
        [{"device_id":"host","device_code":"A1B2","host_name":"Desktop","os":"Windows",
          "gpu_name":"GPU","resolution":"1920x1080","online":true,"mac_addr":null,
          "identity_pub_b64":null,"updated_at":1234,"allow_direct":true}]
        """.utf8)
        let devices = try JSONDecoder().decode([StrataGroupDevice].self, from: data)
        XCTAssertEqual(devices.first?.id, "host")
        XCTAssertEqual(devices.first?.updatedAt, 1234)
        XCTAssertEqual(devices.first?.online, true)
        XCTAssertNil(devices.first?.identityPublicKey)
    }

    func testPencilEncodingUsesHostFieldNames() throws {
        let event = InputEvent.penContact(phase: 1, xNorm: 20, yNorm: 30,
                                          pressure: 500, tiltX: -10, tiltY: 5, buttons: 1)
        let payload = try XCTUnwrap(event.strataJSON["PenContact"] as? [String: Any])
        XCTAssertEqual(payload["x_norm"] as? UInt16, 20)
        XCTAssertEqual(payload["tilt_x"] as? Int8, -10)
        XCTAssertTrue(JSONSerialization.isValidJSONObject([event.strataJSON]))
    }
    func testRouteSnapshotPreservesCandidateTypesAndMissingRTT() throws {
        let relay = Data(#"{"local":"host","remote":"relay","rtt_ms":12.25}"#.utf8)
        let selected = try JSONDecoder().decode(StrataRouteSnapshot.self, from: relay)
        XCTAssertEqual(selected.label, "TURN 中继")
        XCTAssertEqual(selected.rttMs, 12.25)

        let lan = Data(#"{"local":"host","remote":"host","rtt_ms":null}"#.utf8)
        let direct = try JSONDecoder().decode(StrataRouteSnapshot.self, from: lan)
        XCTAssertEqual(direct.label, "P2P 局域网")
        XCTAssertNil(direct.rttMs)
    }
}
