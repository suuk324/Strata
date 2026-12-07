import CryptoKit
import Foundation
import XCTest
@testable import LumaDeskProtocol

private struct GoldenVectors: Decodable {
    let version: UInt32
    let x25519ClientPrivHex: String
    let x25519ClientPubHex: String
    let x25519ServerPrivHex: String
    let x25519ServerPubHex: String
    let hkdfSaltHex: String
    let derivedSessionKeyHex: String
    let ed25519SeedHex: String
    let ed25519PubHex: String
    let ed25519HandshakeSigHex: String
    let udpSessionId: UInt32
    let udpSeq: UInt64
    let udpPlaintextHex: String
    let udpSealedDatagramHex: String
    let fecK: Int
    let fecM: Int
    let fecDataShardsHex: [String]
    let fecParityShardsHex: [String]
    let adpcmPcmSamples: [Int16]
    let adpcmEncodedHex: String
    let adpcmDecodedSamples: [Int16]
    let arqEncodedHex: String
    let maxVideoShardPayload: Int
    let videoShardEncodedHex: String
    let cursorPosEncodedHex: String
    let nackBitmapEncodedHex: String
    let inputBatchEncodedHex: String

    enum CodingKeys: String, CodingKey {
        case version
        case x25519ClientPrivHex = "x25519_client_priv_hex"
        case x25519ClientPubHex = "x25519_client_pub_hex"
        case x25519ServerPrivHex = "x25519_server_priv_hex"
        case x25519ServerPubHex = "x25519_server_pub_hex"
        case hkdfSaltHex = "hkdf_salt_hex"
        case derivedSessionKeyHex = "derived_session_key_hex"
        case ed25519SeedHex = "ed25519_seed_hex"
        case ed25519PubHex = "ed25519_pub_hex"
        case ed25519HandshakeSigHex = "ed25519_handshake_sig_hex"
        case udpSessionId = "udp_session_id"
        case udpSeq = "udp_seq"
        case udpPlaintextHex = "udp_plaintext_hex"
        case udpSealedDatagramHex = "udp_sealed_datagram_hex"
        case fecK = "fec_k"
        case fecM = "fec_m"
        case fecDataShardsHex = "fec_data_shards_hex"
        case fecParityShardsHex = "fec_parity_shards_hex"
        case adpcmPcmSamples = "adpcm_pcm_samples"
        case adpcmEncodedHex = "adpcm_encoded_hex"
        case adpcmDecodedSamples = "adpcm_decoded_samples"
        case arqEncodedHex = "arq_encoded_hex"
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

        // 1. X25519 + HKDF-SHA256 session key bit-exact match with Rust
        let clientPriv = try XCTUnwrap(Data(hexString: v.x25519ClientPrivHex))
        let serverPub = try XCTUnwrap(Data(hexString: v.x25519ServerPubHex))
        let salt = try XCTUnwrap(Data(hexString: v.hkdfSaltHex))
        let kp = try LumaKeyExchange(rawPrivateBytes: clientPriv)
        XCTAssertEqual(kp.publicKeyData.hexString, v.x25519ClientPubHex)

        let derivedKey = try kp.deriveSessionKey(peerPublicKeyData: serverPub, saltData: salt)
        let derivedHex = derivedKey.withUnsafeBytes { Data($0).hexString }
        XCTAssertEqual(derivedHex, v.derivedSessionKeyHex)

        // 2. Ed25519 handshake signature verification
        let edPub = try XCTUnwrap(Data(hexString: v.ed25519PubHex))
        let edSig = try XCTUnwrap(Data(hexString: v.ed25519HandshakeSigHex))
        XCTAssertTrue(HostIdentityVerifier.verifyHandshakeSignature(
            hostIdentityPub: edPub,
            clientEph: kp.publicKeyData,
            serverEph: serverPub,
            salt: salt,
            signature: edSig
        ))

        // 3. AES-256-GCM UDP envelope decrypt bit-exact match with Rust
        let cipher = SessionCipher(key: derivedKey)
        let sealedUdp = try XCTUnwrap(Data(hexString: v.udpSealedDatagramHex))
        let (hdr, pt) = try cipher.openUdpPacket(sealedUdp)
        XCTAssertEqual(hdr.sessionId, v.udpSessionId)
        XCTAssertEqual(hdr.seq, v.udpSeq)
        XCTAssertEqual(hdr.channel, .video)
        XCTAssertEqual(pt.hexString, v.udpPlaintextHex)

        // 4. GF(256) Cauchy Reed-Solomon FEC recovery from Rust parity shards
        var shards: [[UInt8]?] = []
        for h in v.fecDataShardsHex {
            shards.append([UInt8](try XCTUnwrap(Data(hexString: h))))
        }
        for h in v.fecParityShardsHex {
            shards.append([UInt8](try XCTUnwrap(Data(hexString: h))))
        }
        let orig0 = shards[0]
        let orig2 = shards[2]
        shards[0] = nil
        shards[2] = nil
        XCTAssertTrue(ReedSolomonFEC.decodeMissingData(shards: &shards, k: v.fecK, m: v.fecM))
        XCTAssertEqual(shards[0], orig0)
        XCTAssertEqual(shards[2], orig2)

        // 5. IMA-ADPCM stereo decode bit-exact match with Rust
        let adpcmBytes = try XCTUnwrap(Data(hexString: v.adpcmEncodedHex))
        XCTAssertEqual(ImaAdpcmDecoder.decodeStereoPacket(adpcmBytes), v.adpcmDecodedSamples)

        // 6. ARQ packet wire format
        let arq = ArqPacket(
            streamId: ArqStreamId.control,
            arqFlags: ArqFlags.msgStart | ArqFlags.msgEnd,
            msgSeq: 7,
            ackSeq: 5,
            ackSackMask: 0x0005,
            payload: Data("hello-arq".utf8)
        )
        XCTAssertEqual(arq.encode().hexString, v.arqEncodedHex)
        XCTAssertEqual(ArqPacket.decode(arq.encode()), arq)

        // 7. VideoShard, CursorPos, NackBitmap, InputBatch wire formats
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

        // 8. RFC 6479 256-bit ReplayWindow determinism
        var rw = ReplayWindow()
        for s: UInt64 in [1, 2, 5, 3, 4, 260] {
            XCTAssertTrue(rw.checkAndAccept(s))
        }
        XCTAssertFalse(rw.checkAndAccept(4))
        XCTAssertTrue(rw.checkAndAccept(6))
        XCTAssertFalse(rw.checkAndAccept(6))
    }
}
