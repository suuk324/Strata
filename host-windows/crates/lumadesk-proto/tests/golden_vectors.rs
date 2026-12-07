//! Deterministic Cross-Platform Protocol Golden Test Vectors (Rust ↔ Swift).
//! Generates `protocol/golden_vectors.json` if missing and asserts bit-exact output on every run.

use std::path::PathBuf;

use lumadesk_proto::arq::{ArqPacket, ARQ_FLAG_MSG_END, ARQ_FLAG_MSG_START, STREAM_CONTROL};
use lumadesk_proto::audio_codec::{decode_stereo_packet, encode_stereo_packet};
use lumadesk_proto::crypto::{
    verify_handshake_signature, EphemeralKeyPair, HostIdentity, ReplayWindow, SessionCipher,
    DIRECTION_S2C,
};
use lumadesk_proto::fec::{decode_missing_data, encode_parity};
use lumadesk_proto::media::{
    decode_input_batch, encode_input_batch, open_udp_packet, seal_udp_packet, CursorPosPacket,
    InputEvent, NackBitmapPacket, UdpChannel, VideoCodecId, VideoShard, VIDEO_FLAG_FULL_RANGE,
    VIDEO_FLAG_KEYFRAME,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct GoldenVectors {
    version: u32,
    x25519_client_priv_hex: String,
    x25519_client_pub_hex: String,
    x25519_server_priv_hex: String,
    x25519_server_pub_hex: String,
    hkdf_salt_hex: String,
    derived_session_key_hex: String,

    ed25519_seed_hex: String,
    ed25519_pub_hex: String,
    ed25519_handshake_sig_hex: String,

    udp_session_id: u32,
    udp_seq: u64,
    udp_plaintext_hex: String,
    udp_sealed_datagram_hex: String,

    fec_k: usize,
    fec_m: usize,
    fec_data_shards_hex: Vec<String>,
    fec_parity_shards_hex: Vec<String>,

    adpcm_pcm_samples: Vec<i16>,
    adpcm_encoded_hex: String,
    adpcm_decoded_samples: Vec<i16>,

    arq_encoded_hex: String,
    max_video_shard_payload: usize,
    video_shard_encoded_hex: String,
    cursor_pos_encoded_hex: String,
    nack_bitmap_encoded_hex: String,
    input_batch_encoded_hex: String,
}

fn build_deterministic_vectors() -> GoldenVectors {
    let client_priv = [0x11u8; 32];
    let server_priv = [0x22u8; 32];
    let salt = [0x33u8; 16];
    let client_kp = EphemeralKeyPair::from_secret_bytes(client_priv);
    let server_kp = EphemeralKeyPair::from_secret_bytes(server_priv);
    let session_key = client_kp.derive_session_key(&server_kp.public, &salt).unwrap();
    assert_eq!(
        session_key,
        server_kp.derive_session_key(&client_kp.public, &salt).unwrap()
    );

    let ed_seed = [0x44u8; 32];
    let host_id = HostIdentity::from_seed(ed_seed);
    let sig = host_id.sign_handshake(&client_kp.public, &server_kp.public, &salt);
    verify_handshake_signature(&host_id.public_bytes(), &client_kp.public, &server_kp.public, &salt, &sig).unwrap();

    let cipher = SessionCipher::new(&session_key);
    let udp_pt = b"LumaDesk-V5-Golden-UDP-Payload".to_vec();
    let udp_sealed = seal_udp_packet(&cipher, DIRECTION_S2C, 0x12345678, UdpChannel::Video, 987654321, &udp_pt).unwrap();
    let (_, opened) = open_udp_packet(&cipher, DIRECTION_S2C, &udp_sealed).unwrap();
    assert_eq!(opened, udp_pt);

    let k = 4usize;
    let m = 2usize;
    let data_shards: Vec<Vec<u8>> = (0..k)
        .map(|i| (0..16).map(|j| ((i * 31 + j * 7 + 5) & 0xFF) as u8).collect())
        .collect();
    let refs: Vec<&[u8]> = data_shards.iter().map(|v| v.as_slice()).collect();
    let parity_shards = encode_parity(&refs, m).unwrap();

    // Verify recovery of 2 lost data shards
    let mut rec: Vec<Option<Vec<u8>>> = data_shards.iter().cloned().map(Some).collect();
    rec.extend(parity_shards.iter().cloned().map(Some));
    rec[0] = None;
    rec[2] = None;
    decode_missing_data(&mut rec, k, m).unwrap();
    for d in 0..k {
        assert_eq!(rec[d].as_ref().unwrap(), &data_shards[d]);
    }

    let pcm: Vec<i16> = vec![0, 0, 1200, -1200, 4800, -4200, 12000, -9000, 3200, -1500, -6000, 7500];
    let adpcm_enc = encode_stereo_packet(&pcm);
    let adpcm_dec = decode_stereo_packet(&adpcm_enc);

    let arq = ArqPacket {
        stream_id: STREAM_CONTROL,
        arq_flags: ARQ_FLAG_MSG_START | ARQ_FLAG_MSG_END,
        msg_seq: 7,
        ack_seq: 5,
        ack_sack_mask: 0x0005,
        payload: b"hello-arq".to_vec(),
    };
    let arq_hex = hex::encode(arq.encode());

    let shard = VideoShard {
        frame_id: 42,
        timestamp_us: 1_700_000_000_000,
        codec: VideoCodecId::Hevc,
        frame_flags: VIDEO_FLAG_KEYFRAME | VIDEO_FLAG_FULL_RANGE,
        data_shards: 4,
        parity_shards: 2,
        shard_index: 1,
        frame_byte_len: 4000,
        data: vec![0xAA, 0xBB, 0xCC, 0xDD],
    };
    let shard_hex = hex::encode(shard.encode());

    let cursor_hex = hex::encode(
        CursorPosPacket {
            cursor_seq: 100,
            shape_id: 0xAABBCCDD,
            x_norm: 32768,
            y_norm: 16384,
        }
        .encode(),
    );

    let nack_hex = hex::encode(
        NackBitmapPacket {
            frame_id: 42,
            base_shard: 0,
            missing_mask: 0x0000_0000_0000_0015,
        }
        .encode(),
    );

    let input_events = vec![
        InputEvent::MouseMoveAbs { x_norm: 1000, y_norm: 2000 },
        InputEvent::MouseMoveRel { dx: -12, dy: 34 },
        InputEvent::MouseButton { button: 2, down: true },
        InputEvent::MouseWheel { dx: 0, dy: 120 },
        InputEvent::KeyEvent { vk: 0, scancode: 0x1E, down: true, extended: false },
        InputEvent::UnicodeText { text: "流光".to_string() },
        InputEvent::LockStateSync { caps_lock: true, num_lock: false },
    ];
    let input_raw = encode_input_batch(&input_events);
    assert_eq!(decode_input_batch(&input_raw).unwrap(), input_events);

    GoldenVectors {
        version: 2,
        x25519_client_priv_hex: hex::encode(client_priv),
        x25519_client_pub_hex: hex::encode(client_kp.public),
        x25519_server_priv_hex: hex::encode(server_priv),
        x25519_server_pub_hex: hex::encode(server_kp.public),
        hkdf_salt_hex: hex::encode(salt),
        derived_session_key_hex: hex::encode(session_key),
        ed25519_seed_hex: hex::encode(ed_seed),
        ed25519_pub_hex: hex::encode(host_id.public_bytes()),
        ed25519_handshake_sig_hex: hex::encode(sig),
        udp_session_id: 0x12345678,
        udp_seq: 987654321,
        udp_plaintext_hex: hex::encode(udp_pt),
        udp_sealed_datagram_hex: hex::encode(udp_sealed),
        fec_k: k,
        fec_m: m,
        fec_data_shards_hex: data_shards.into_iter().map(hex::encode).collect(),
        fec_parity_shards_hex: parity_shards.into_iter().map(hex::encode).collect(),
        adpcm_pcm_samples: pcm,
        adpcm_encoded_hex: hex::encode(adpcm_enc),
        adpcm_decoded_samples: adpcm_dec,
        arq_encoded_hex: arq_hex,
        max_video_shard_payload: lumadesk_proto::MAX_VIDEO_SHARD_PAYLOAD,
        video_shard_encoded_hex: shard_hex,
        cursor_pos_encoded_hex: cursor_hex,
        nack_bitmap_encoded_hex: nack_hex,
        input_batch_encoded_hex: hex::encode(input_raw),
    }
}

#[test]
fn verify_and_sync_golden_vectors() {
    let generated = build_deterministic_vectors();
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..");
    let golden_path = repo_root.join("protocol").join("golden_vectors.json");

    if !golden_path.exists() {
        let json = serde_json::to_string_pretty(&generated).unwrap();
        std::fs::write(&golden_path, json).unwrap();
    } else {
        let existing_str = std::fs::read_to_string(&golden_path).unwrap();
        let existing: GoldenVectors = serde_json::from_str(&existing_str).unwrap();
        assert_eq!(existing, generated, "Protocol golden vectors drifted!");
    }

    // Also test RFC 6479 ReplayWindow determinism
    let mut rw = ReplayWindow::new();
    for s in [1u64, 2, 5, 3, 4, 260] {
        assert!(rw.check_and_accept(s));
    }
    assert!(!rw.check_and_accept(4)); // older than 260 - 255 = 5
    assert!(rw.check_and_accept(6));
    assert!(!rw.check_and_accept(6));
}
