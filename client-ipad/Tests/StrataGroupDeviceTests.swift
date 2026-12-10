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

    func testDecodesV5MergedDeviceTelemetryAndDiagReport() throws {
        let devJson = Data("""
        [{"device_id":"win1","device_code":"987654321","host_name":"Studio","os":"Windows",
          "gpu_name":"RTX 4060","resolution":"2560x1440","online":true,"mac_addr":"AA:BB:CC:DD:EE:FF",
          "identity_pub_b64":null,"updated_at":9,"allow_direct":true,"lan_reachable":true,
          "usb_reachable":false,"wol_capable":true,"source":"both","lan_ips":["192.168.1.10"],
          "media_port":47990}]
        """.utf8)
        let devs = try JSONDecoder().decode([StrataGroupDevice].self, from: devJson)
        XCTAssertEqual(devs.first?.source, "both")
        XCTAssertEqual(devs.first?.isWolCapable, true)
        XCTAssertEqual(devs.first?.isLanReachable, true)

        let telemJson = Data("""
        {"route":"5G 对撞直连","route_kind":"5g_punch","route_raw":"srflx","rtt_ms":21.5,
         "jitter_ms":2.3,"fps":119.4,"bitrate_kbps":24500.0,"loss_pct":0.1,
         "fec_recovered":3,"nack_retransmits":1,"rfi_sent":0,"codec":"hevc_10bit_hdr",
         "resolution":"2560x1440","upgrading":false}
        """.utf8)
        let telem = try JSONDecoder().decode(StrataV5TelemetrySnapshot.self, from: telemJson)
        XCTAssertEqual(telem.routeKind, "5g_punch")
        XCTAssertEqual(telem.fecRecovered, 3)

        let diagJson = Data("""
        {"summary_zh":"检测为对称型 NAT（Symmetric）","nat_mapping":"symmetric","port_stride":4,
         "ipv6_ready":true,"usb_detected":false,"lan_ipv4":["192.168.1.2"],"ipv6_globals":["2408::1"],
         "clat_detected":true,"proxy_detected":false,"udp_rcvbuf_bytes":4194304,"udp_sndbuf_bytes":2097152,
         "stun":[{"server":"stun.miwifi.com:3478","ok":true,"mapped":"1.2.3.4:5000","rtt_ms":22.0}],
         "recommendations_zh":["建议开启 IPv6"]}
        """.utf8)
        let diag = try JSONDecoder().decode(StrataV5DiagReport.self, from: diagJson)
        XCTAssertEqual(diag.natMapping, "symmetric")
        XCTAssertEqual(diag.clatDetected, true)
    }

    func testExtractsGroupPayloadAcrossAllSupportedQrAndPasteFormats() {
        let token = String(repeating: "AbCdEf0123_-", count: 3) + "AbCdEf0" // 43 chars Base64URL
        XCTAssertEqual(token.count, 43)
        let code = "STRATA-GRP-\(token)"

        // 1. Pure text preserving mixed case
        let plain = StrataGroupQrParser.extractGroupPayload("  \(code)\n")
        XCTAssertEqual(plain?.code, code)
        XCTAssertNil(plain?.worker)

        // 2. Recovery JSON sanitizing legacy fake worker domain
        let recoveryFake = """
        {"code":"\(code)","worker":"https://signal.strata-remote.workers.dev"}
        """
        let rFake = StrataGroupQrParser.extractGroupPayload(recoveryFake)
        XCTAssertEqual(rFake?.code, code)
        XCTAssertEqual(rFake?.worker, "")

        // 3. Recovery JSON with custom worker
        let recoveryCustom = """
        {"code":"\(code)","worker":"https://my-signal.workers.dev"}
        """
        let rCustom = StrataGroupQrParser.extractGroupPayload(recoveryCustom)
        XCTAssertEqual(rCustom?.code, code)
        XCTAssertEqual(rCustom?.worker, "https://my-signal.workers.dev")

        // 4. PairingQrPayload JSON with group_code / group_worker
        let pairingJson = """
        {"v":1,"host_id":"h1","device_code":"123456789","name":"PC","ips":["192.168.1.2"],
         "port":47990,"pin":"123456","group_code":"\(code)","group_worker":"https://signal.strata.example"}
        """
        let rPairing = StrataGroupQrParser.extractGroupPayload(pairingJson)
        XCTAssertEqual(rPairing?.code, code)
        XCTAssertEqual(rPairing?.worker, "")

        // 5. strata://join URI
        let uri = "strata://join?code=\(code)&worker=https%3A%2F%2Fcustom-hub.workers.dev"
        let rUri = StrataGroupQrParser.extractGroupPayload(uri)
        XCTAssertEqual(rUri?.code, code)
        XCTAssertEqual(rUri?.worker, "https://custom-hub.workers.dev")

        // 6. Invalid inputs rejected
        XCTAssertNil(StrataGroupQrParser.extractGroupPayload("not-a-valid-code"))
        XCTAssertNil(StrataGroupQrParser.extractGroupPayload("STRATA-GRP-tooshort"))
    }

    func testAssistOnlyQrIsolationAndControllerOnlyDeviceBoundary() throws {
        // One-time PairingQrPayload with assist_only must NOT be accepted by Group Space scanner
        let tempAssistJson = """
        {"v":1,"host_id":"host-1","device_code":"987654321","name":"WinPC","ips":["192.168.1.50"],
         "port":55000,"pin":"654321","assist_only":true,"group_code":null}
        """
        XCTAssertNil(StrataGroupQrParser.extractGroupPayload(tempAssistJson))

        let decodedTemp = try JSONDecoder().decode(PairingQrPayload.self, from: Data(tempAssistJson.utf8))
        XCTAssertTrue(decodedTemp.isTemporaryAssistOnly)
        XCTAssertEqual(decodedTemp.deviceCode, "987654321")
        XCTAssertEqual(decodedTemp.pin, "654321")

        // Controller-only mobile peer (allow_direct = false) stays honest
        let phoneJson = Data("""
        [{"device_id":"ios-1","device_code":"111222333","host_name":"iPhone","os":"iOS",
          "gpu_name":"","resolution":"","online":true,"mac_addr":null,"identity_pub_b64":null,
          "updated_at":1,"allow_direct":false,"lan_reachable":false,"usb_reachable":false,"wol_capable":false}]
        """.utf8)
        let phones = try JSONDecoder().decode([StrataGroupDevice].self, from: phoneJson)
        XCTAssertEqual(phones.first?.allowDirect, false)
        XCTAssertEqual(phones.first?.isWolCapable, false)
    }

    func testSanitizeWorkerUrlNormalizesSchemesPathsAndLegacyHosts() {
        XCTAssertEqual(StrataGroupQrParser.sanitizeWorkerUrl(nil), "")
        XCTAssertEqual(StrataGroupQrParser.sanitizeWorkerUrl("   \n "), "")
        XCTAssertEqual(StrataGroupQrParser.sanitizeWorkerUrl("signal.example.com/v1/"), "https://signal.example.com")
        XCTAssertEqual(
            StrataGroupQrParser.sanitizeWorkerUrl("https://signal.example.com:8443/path?a=1#frag"),
            "https://signal.example.com:8443"
        )
        XCTAssertEqual(StrataGroupQrParser.sanitizeWorkerUrl("http://192.168.1.10:8787/test/"), "http://192.168.1.10:8787")
        XCTAssertEqual(StrataGroupQrParser.sanitizeWorkerUrl("signal.strata-remote.workers.dev/abc"), "")
    }
}
