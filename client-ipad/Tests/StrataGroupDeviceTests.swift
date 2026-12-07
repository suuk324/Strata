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

        let cached = try JSONEncoder().encode(devices)
        let restored = try JSONDecoder().decode([StrataGroupDevice].self, from: cached)
        XCTAssertEqual(restored, devices)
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

    func testPairingQrPayloadDecodesWithAndWithoutGroupCredentials() throws {
        let withGroup = Data("""
        {"v":1,"host_id":"h1","device_code":"123456789","name":"MyPC",
         "ips":["192.168.1.2"],"port":47990,"pin":"654321",
         "group_code":"STRATA-GRP-TEST","group_worker":"https://w.example.dev"}
        """.utf8)
        let decoded = try JSONDecoder().decode(PairingQrPayload.self, from: withGroup)
        XCTAssertEqual(decoded.hostId, "h1")
        XCTAssertEqual(decoded.groupCode, "STRATA-GRP-TEST")
        XCTAssertEqual(decoded.groupWorker, "https://w.example.dev")

        let legacy = Data("""
        {"v":1,"host_id":"h1","name":"LegacyPC","ips":["10.0.0.2"],"port":47990,"pin":"111111"}
        """.utf8)
        let legacyDecoded = try JSONDecoder().decode(PairingQrPayload.self, from: legacy)
        XCTAssertNil(legacyDecoded.groupCode)
        XCTAssertNil(legacyDecoded.groupWorker)
    }

    func testGroupImageClipboardAssemblerReassemblesOutOfOrderChunks() throws {
        var assembler = GroupImageClipboardAssembler()
        let full = Data(repeating: 0xAB, count: GroupImageClipboardAssembler.chunkSize + 256)
        let part0 = full.prefix(GroupImageClipboardAssembler.chunkSize).base64EncodedString()
        let part1 = full.dropFirst(GroupImageClipboardAssembler.chunkSize).base64EncodedString()

        XCTAssertNil(assembler.push(id: "img1", index: 1, total: 2, dataB64: part1))
        let assembled = assembler.push(id: "img1", index: 0, total: 2, dataB64: part0)
        XCTAssertEqual(assembled, full)
        XCTAssertNil(assembler.push(id: "img2", index: 2, total: 2, dataB64: part0))
    }
}
