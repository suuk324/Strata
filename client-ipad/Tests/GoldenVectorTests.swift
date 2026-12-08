import Foundation
import XCTest
@testable import LumaDeskProtocol

private struct GoldenVectors: Decodable {
    let adpcmEncodedHex: String
    let adpcmDecodedSamples: [Int16]
    let maxVideoShardPayload: Int
    let videoShardEncodedHex: String
    let cursorPosEncodedHex: String
    let nackBitmapEncodedHex: String
    let inputBatchEncodedHex: String

    enum CodingKeys: String, CodingKey {
        case adpcmEncodedHex = "adpcm_encoded_hex"
        case adpcmDecodedSamples = "adpcm_decoded_samples"
        case maxVideoShardPayload = "max_video_shard_payload"
        case videoShardEncodedHex = "video_shard_encoded_hex"
        case cursorPosEncodedHex = "cursor_pos_encoded_hex"
        case nackBitmapEncodedHex = "nack_bitmap_encoded_hex"
        case inputBatchEncodedHex = "input_batch_encoded_hex"
    }
}

final class GoldenVectorTests: XCTestCase {
    private func loadVectors() throws -> GoldenVectors {
        let thisFile = URL(fileURLWithPath: #filePath)
        let repoRoot = thisFile
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // client-ipad
            .deletingLastPathComponent() // repo root
        let path = repoRoot.appendingPathComponent("protocol/golden_vectors.json")
        let data = try Data(contentsOf: path)
        return try JSONDecoder().decode(GoldenVectors.self, from: data)
    }

    func testHostStateSyncUsesStableWireKeys() throws {
        let original = HostStateSync(
            privacyMode: "black", hostMuteEnabled: false, audioEnabled: true,
            allowInputControl: false, micPassthrough: true, virtualMicReady: true, virtualMicName: "VB-Cable"
        )
        let encoded = try encodeControlPayload(.hostStateSync, body: original)
        XCTAssertEqual(encoded.first, 0x38)
        let payload = Data(encoded.dropFirst())
        let keys = try XCTUnwrap(JSONSerialization.jsonObject(with: payload) as? [String: Any])
        XCTAssertEqual(keys["privacy_mode"] as? String, "black")
        XCTAssertEqual(keys["allow_input_control"] as? Bool, false)
        XCTAssertEqual(keys["virtual_mic_name"] as? String, "VB-Cable")
        XCTAssertEqual(try JSONDecoder().decode(HostStateSync.self, from: payload), original)
    }

    func testUnicodeInputNeverSplitsChineseEmojiOrCombiningScalars() {
        let prefix = String(repeating: "a", count: 510)
        for suffix in ["叠境", "🙂", "👩‍💻", "e\u{301}"] {
            let input = prefix + suffix + String(repeating: "叠🙂", count: 130)
            let chunks = inputTextChunks(input)
            XCTAssertTrue(chunks.count > 1)
            XCTAssertEqual(Array(chunks.joined().utf8), Array(input.utf8))
            for chunk in chunks {
                XCTAssertLessThanOrEqual(chunk.utf8.count, 512)
                let encoded = encodeInputBatch([.unicodeText(text: chunk)])
                XCTAssertEqual(Int(encoded.readUInt16LE(at: 2)), chunk.utf8.count)
                XCTAssertEqual(String(data: Data(encoded.dropFirst(4)), encoding: .utf8), chunk)
            }
            let truncated = encodeInputBatch([.unicodeText(text: input)])
            XCTAssertEqual(String(data: Data(truncated.dropFirst(4)), encoding: .utf8), chunks.first)
        }
    }

    func testCrossPlatformProtocolGoldenVectorsBitExact() throws {
        let v = try loadVectors()
        XCTAssertEqual(LumaConstants.maxVideoShardPayload, v.maxVideoShardPayload)

        // 1. IMA-ADPCM stereo decode bit-exact match with Rust
        let adpcmBytes = try XCTUnwrap(Data(hexString: v.adpcmEncodedHex))
        XCTAssertEqual(ImaAdpcmDecoder.decodeStereoPacket(adpcmBytes), v.adpcmDecodedSamples)

        // 2. VideoShard, CursorPos, NackBitmap, InputBatch wire formats
        let shard = VideoShard(
            frameId: 42,
            timestampUs: 1_700_000_000_000,
            codec: .hevc,
            frameFlags: VideoFlags.keyframe | VideoFlags.fullRange,
            dataShards: 4,
            parityShards: 2,
            shardIndex: 1,
            frameByteLen: 4000,
            data: Data([0xAA, 0xBB, 0xCC, 0xDD])
        )
        XCTAssertEqual(shard.encode().hexString, v.videoShardEncodedHex)

        let cursor = CursorPosPacket(cursorSeq: 100, shapeId: 0xAABBCCDD, xNorm: 32768, yNorm: 16384)
        XCTAssertEqual(cursor.encode().hexString, v.cursorPosEncodedHex)

        let nack = NackBitmapPacket(frameId: 42, baseShard: 0, missingMask: 0x15)
        XCTAssertEqual(nack.encode().hexString, v.nackBitmapEncodedHex)

        let batch: [InputEvent] = [
            .mouseMoveAbs(xNorm: 1000, yNorm: 2000),
            .mouseMoveRel(dx: -12, dy: 34),
            .mouseButton(button: 2, down: true),
            .mouseWheel(dx: 0, dy: 120),
            .keyEvent(vk: 0, scancode: 0x1E, down: true, extended: false),
            .unicodeText(text: "流光"),
            .lockStateSync(capsLock: true, numLock: false)
        ]
        XCTAssertEqual(encodeInputBatch(batch).hexString, v.inputBatchEncodedHex)
    }
}
