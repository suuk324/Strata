# LumaDesk Wire Protocol v1

All multi-byte integers are **little-endian**.

## Current single-UDP file and gamepad channels

The v2.7 file flow runs after pairing on single-UDP `ReliableControl` (`0x01`), logical ARQ stream `1`. Each assembled message has a one-byte type followed by UTF-8 JSON.

| Type | Message | Fields |
| --- | --- | --- |
| `0x20` | FileListReq | `path` (empty for drive list) |
| `0x21` | FileListResp | `path`, `entries`, `error` |
| `0x22` | FileDownloadReq | `transfer_id`, `remote_path`, `offset` |
| `0x23` | FileUploadInit | `transfer_id`, `file_name`, optional `target_dir`, `total_size`, `offset` |
| `0x24` | FileChunk | `transfer_id`, `offset`, `data_b64` |
| `0x25` | FileComplete | `transfer_id`, `total_size`, `sha256_hex`, `ok`, `error` |

- Offsets are zero-based byte counts. Chunks are contiguous and contain at most 64 KiB of decoded data. Success includes the exact total size and the SHA-256 digest of the whole file, including any prefix skipped by a resumed download.
- The client can send `FileComplete` with `ok: false` and a matching transfer ID to cancel an active upload or download. A resumed download uses a new ID and the bytes already saved as the offset. Upload pause preserves the in-session receiver and resumes from the current position. The app cleans up staged content on normal disconnect.
- Gamepad vibration travels on encrypted UDP channel `0x19` with two bytes in order, `left_motor` and `right_motor`. Zero turns off that motor.

## Ports & Discovery
- **Control Channel**: TCP port `47989` (default, configurable)
- **Media & Input Channel**: UDP port `47990` (default, configurable)
- **LAN Discovery**:
  - UDP broadcast / multicast responder on port `47988` (magic `LMDS` + JSON host info)
  - Bonjour / mDNS service `_lumadesk._tcp`

## 1. Control Channel Framing (TCP)
Before key exchange (plaintext handshake):
`[length: u32][msg_type: u8][json_payload: UTF-8]`

After key exchange (encrypted frames):
`[length: u32][nonce_seq: u64][ciphertext_and_tag: bytes]`
- Cipher: **AES-256-GCM**
- Nonce (12 bytes): `[direction: u8 (0x01=C->S, 0x02=S->C)][channel: u8 (0x01=Control)][0x00, 0x00][nonce_seq: u64 LE]`
- Plaintext inside ciphertext: `[msg_type: u8][json_payload: UTF-8]`

### Handshake & Pairing Flow
1. `ClientHello` (`0x01`): `{ protocol_version: 1, client_id, client_name, ephemeral_pubkey_b64 }`
2. `ServerHello` (`0x02`): `{ protocol_version: 1, host_id, host_name, ephemeral_pubkey_b64, salt_b64, pairing_required: bool, capabilities }`
3. Both derive 32-byte `session_key` using `HKDF-SHA256(ikm = X25519(priv, peer_pub), salt = salt, info = "lumadesk-v1-session")`.
4. Encrypted `AuthRequest` (`0x03`): `{ pin?: string, auth_token?: string, udp_port?: u16 }`
5. Encrypted `AuthResponse` (`0x04`): `{ ok: bool, auth_token?: string, session_id: u32, udp_port: u16, displays: [...], error?: string }`
6. Encrypted `StartStream` (`0x05`): `{ display_index: u32, codec: "h264"|"hevc", width: u32, height: u32, fps: u32, bitrate_kbps: u32, audio_codec: "pcm"|"adpcm"|"none" }`
7. Encrypted `StreamStarted` (`0x06`): `{ width, height, fps, codec, audio_codec, sample_rate, channels }`
8. Encrypted `UpdateStreamConfig` (`0x07`): dynamic bitrate / fps / display change
9. Encrypted `RequestKeyframe` (`0x08`): PLI keyframe request
10. Encrypted `ClipboardSync` (`0x09`): `{ text: string }`
11. Encrypted `StatsReport` (`0x0A`): `{ rtt_ms, loss_pct, decode_ms, render_fps }`
12. Encrypted `Ping` (`0x0B`) / `Pong` (`0x0C`): `{ client_ts_us, server_ts_us }`
13. Encrypted `LockScreen` (`0x0D`) / `Disconnect` (`0x0E`)
14. Encrypted `ReliableInput` (`0x0F`): reliable keyboard/shortcut fallback

## 2. Media & Input Channel Framing (UDP)
Every UDP datagram:
```
[magic: 2B = 0x4C, 0x44 ("LD")]
[session_id: u32]
[channel: u8]          // 0x10=Video, 0x11=Audio, 0x12=Input, 0x13=UdpPing, 0x14=UdpPong, 0x15=KeyframeReq
[flags: u8]            // bit0=encrypted(1)
[seq: u64]             // monotonic per-direction packet sequence (used in AES-GCM nonce)
[ciphertext + 16B GCM tag]
```
- Nonce (12 bytes): `[direction: u8 (0x01=C->S, 0x02=S->C)][channel: u8][0x00, 0x00][seq: u64 LE]`
- AAD (Associated Authenticated Data): the 16-byte plaintext UDP header (`magic..seq`).

### Video Shard Payload (channel `0x10`, inside ciphertext)
```
[frame_id: u32]
[timestamp_us: u64]
[codec: u8]            // 1=H.264 Annex-B, 2=HEVC Annex-B
[frame_flags: u8]      // bit0=keyframe(IDR), bit1=parity_shard
[data_shards: u16]     // K (number of data shards)
[parity_shards: u16]   // M (number of RS parity shards)
[shard_index: u16]     // 0..K-1 data, K..K+M-1 parity
[frame_byte_len: u32]  // original unpadded frame length
[shard_data: bytes]    // equal-length shard bytes (max ~1180 bytes)
```

### Audio Packet Payload (channel `0x11`, inside ciphertext)
```
[frame_id: u32]
[timestamp_us: u64]
[codec: u8]            // 1=PCM_S16LE, 2=IMA_ADPCM
[channels: u8]         // 2
[sample_rate: u32]     // 48000
[sample_count: u16]    // samples per channel (e.g. 480 for 10ms)
[audio_data: bytes]
```

### Input Event Payload (channel `0x12`, inside ciphertext)
```
[event_count: u8]
repeated event_count times:
  [event_type: u8]
  - 1 = MouseMoveAbs  { x_norm: u16 (0..65535), y_norm: u16 (0..65535) }
  - 2 = MouseMoveRel  { dx: i16, dy: i16 }
  - 3 = MouseButton   { button: u8 (1=L,2=R,3=M,4=X1,5=X2), down: u8 }
  - 4 = MouseWheel    { dx: i16, dy: i16 }
  - 5 = KeyEvent      { hid_or_vk: u16, scancode: u16, down: u8, flags: u8 (bit0=extended) }
  - 6 = GamepadState  { buttons: u16, lt: u8, rt: u8, lx: i16, ly: i16, rx: i16, ry: i16 }
```
