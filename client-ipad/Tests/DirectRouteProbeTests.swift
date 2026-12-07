import Foundation
import XCTest
@testable import LumaDeskProtocol

final class DirectRouteProbeTests: XCTestCase {
    func testRelayHandshakeWaitsUnlessSymmetricNatHasNoPublicIPv6() {
        XCTAssertEqual(RelayRacePolicy.delay(clientSymmetric: false, hasPublicIPv6: false), 2)
        XCTAssertEqual(RelayRacePolicy.delay(clientSymmetric: false, hasPublicIPv6: true), 2)
        XCTAssertEqual(RelayRacePolicy.delay(clientSymmetric: true, hasPublicIPv6: true), 2)
        XCTAssertEqual(RelayRacePolicy.delay(clientSymmetric: true, hasPublicIPv6: false), 0)
    }

    func testProbeAndCommitUseDistinctPhasesAndRoundTripTheToken() {
        let token: UInt64 = 0x0807_0605_0403_0201
        let probe = DirectRouteProbe(phase: .probe, token: token)
        let commit = DirectRouteProbe(phase: .commit, token: token)
        XCTAssertEqual(probe.payload, Data([0x4c, 0x44, 0x55, 0x50, 0, 1, 2, 3, 4, 5, 6, 7, 8]))
        XCTAssertEqual(commit.payload[4], 1)
        XCTAssertEqual(DirectRouteProbe(payload: probe.payload), probe)
        XCTAssertEqual(DirectRouteProbe(payload: commit.payload), commit)
        XCTAssertNil(DirectRouteProbe(payload: Data(commit.payload.dropLast())))
        var invalid = commit.payload
        invalid[4] = 2
        XCTAssertNil(DirectRouteProbe(payload: invalid))
    }
}


final class MqttFramingTests: XCTestCase {
    func testConnackAndSubackCanShareOneWebSocketMessage() {
        var buffer = Data([0x20, 2, 0, 0, 0x90, 3, 0, 1, 0])
        XCTAssertEqual(MqttFraming.takePacket(from: &buffer), Data([0x20, 2, 0, 0]))
        XCTAssertEqual(MqttFraming.takePacket(from: &buffer), Data([0x90, 3, 0, 1, 0]))
        XCTAssertTrue(buffer.isEmpty)
    }

    func testMultiByteLengthCanSpanWebSocketMessages() {
        var buffer = Data([0x30, 0x80])
        XCTAssertNil(MqttFraming.takePacket(from: &buffer))
        buffer.append(1)
        XCTAssertNil(MqttFraming.takePacket(from: &buffer))
        buffer.append(Data(repeating: 0x12, count: 128))
        XCTAssertEqual(MqttFraming.takePacket(from: &buffer)?.count, 131)
        XCTAssertTrue(buffer.isEmpty)
    }
}
