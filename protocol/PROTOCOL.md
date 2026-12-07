# LumaDesk Wire Protocol v1

All multi-byte integers are **little-endian**.

## Authenticated session status

The encrypted `AuthResponse` advertises optional booleans
`session_close_confirmation`, `mic_uplink_status`, and `terminal_status`.
Missing flags preserve the previous behavior.

- With `session_close_confirmation`, encrypted UDP channel `0x1A` carries
  one byte: client request `1`, host confirmation `2`, or host exit with
  audio restore failure `3`. The Windows host matches the authenticated session and
  responds after teardown, including terminal worker completion. A client
  retry uses a fresh envelope sequence. The host can answer retries briefly
  after teardown without touching a replacement session.
- With `mic_uplink_status`, encrypted UDP channel `0x1B` carries a nonzero
  `u32` capture generation followed by the usual audio packet. The host sends
  `MicUplinkStatus` (`0x39`) on the control ARQ stream, with `generation`,
  `state`, and optional `message`. The client ends that generation with
  `MicUplinkStop` (`0x3A`). Late audio and stops from older generations
  do not affect the current capture. Clients without the flag use the
  existing audio channel `0x11` for uplink.
- With `terminal_status`, terminal commands and output remain on the
  terminal ARQ stream. `TerminalStatus` (`0x3B`) arrives on the control
  ARQ stream with `term_id`, `state` (`ready`, `rejected`, `closed`, or
  `busy`), and optional `message`. A client waits for `ready` before
  sending input and ignores late events for a closed terminal.

## Mobile assistance on single UDP v2

An invitation includes the LAN address and port, the host fingerprint (the
first eight bytes of SHA-256 of its Ed25519 public key, in hexadecimal), and a
six-digit PIN. A viewer verifies the signed handshake and matches the
fingerprint before sending the PIN in an encrypted `AuthRequest`. The host
opens a two-minute invitation and creates one pending request. A valid PIN
yields an authenticated `HostNotice` with code `ASSIST_PENDING` and gives the
owner up to 45 seconds to decide. Approval yields `AuthResponse` with a session
ID and no saved-device token. Refusal uses `ERR_ASSIST_DENIED`. An unanswered
request expires with `ERR_ASSIST_TIMEOUT`. The host can retransmit the rejected
result for up to four seconds.

The host uses `HostStateSync.allow_input_control` to grant or revoke input
independently of viewing. The Android owner must explicitly grant operation
after granting viewing. Apple screen sharing always leaves this field false.
The Android host accepts pointer and touch events for the active approved
session. The media flow uses the usual H.264 video shards after
`StartStream`. For mobile sharing, `StreamStarted.first_video_frame_id`
is the inclusive floor of the new format, compared using the same wrapping
frame-ID ordering as the video stream. The sender pauses media and input
until the ordered control acknowledgement, then resumes with a keyframe.
Receivers clear buffered frames from the previous format and reject late
shards below the floor. The field is optional on Windows desktop hosts.
A confirmed viewer-initiated mobile close ends the authorization and media.
The mobile host sends two copies of its close receipt before closing its listener.
When the owner stops sharing, the mobile host invalidates the invitation and
ends both active and verified pending viewing. It sends three copies of byte
`4` on the encrypted `0x1A` channel with one envelope sequence. The viewer
processes the notice once without waiting for ordered control. The host also
sends a legacy `Disconnect` on the control ARQ stream. Byte `4` does not serve
as the receipt for a viewer-initiated close. An idle approved mobile session
expires after eight seconds without authenticated activity. All viewer
annotations stay on the viewer.

## Windows controller relay fallback

Windows and Android controllers can use the Windows host's existing default
MQTT-over-WSS signaling after a successful local pairing. Relay fallback
requires an explicit opt-in, a stored full host key and a nine-digit device
code. The controller first attempts a direct UDP handshake. On transport
failure it verifies a recent, signed host beacon from the device's hidden
topic. It allocates an authenticated TURN relay, binds a channel to the
advertised host relay, and sends its new relay address on the existing
encrypted punch channel. The inner Strata handshake, pairing token, media
and close receipt use the same protocol as the direct path. The controller
uses the advertised TURN transport or tries verified TLS on the same
hostname and port 443 after an unavailable UDP path. TCP and TLS still
request a UDP allocation on the peer side. ChannelData on a stream
uses four-byte alignment and preserves incomplete frames across read
timeouts. An explicit TURN authentication or binding rejection ends the attempt.
The controller
refreshes the allocation and channel and sends Refresh with lifetime zero on
exit. Mobile assistance remains a LAN flow.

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
   Optional `sdr_420_only: true` restricts the session to SDR 4:2:0, including when the host normally prefers HDR or 4:4:4. Hosts that do not implement this field can ignore it. The client must still validate the actual `StreamStarted` format.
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

## V4 Device Group Signaling

Connect to the configured Worker using
`WS /group/<room_id>?device_id=<id>&role=host|client`. The room ID is 32
lowercase hexadecimal digits. Device and session identifiers use 1–128 ASCII
letters, digits, underscores or hyphens. The existing `/<roomKey>` WebSocket
retains its V2 single-device protocol.

GroupHub uses SQLite for opaque device cards and WebSocket tags for live
presence. The first server message is `{"type":"cards","cards":[...]}`.
Each card has `device_id`, `ciphertext`, `updated_at` (Unix milliseconds),
and `online`. The timestamp is assigned by the server. Clients can send
`{"type":"upsert_card","ciphertext":"..."}` or `{"type":"remove_card"}`.
The server identifies the affected card from the socket tag and sends
`card_updated` with the card fields or `card_removed` with `device_id` to
other connections. Presence events carry `device_id` and `online`, changing
on the first connection and last disconnect for that device. Sending the
literal text `ping` returns `pong` through the hibernation auto-responder.

For SDP, ICE candidates and ICE restarts, send
`{"type":"rtc_signal","target_device_id":"...","session_id":"...","ciphertext":"..."}`.
The hub forwards the envelope to active sockets tagged with the target ID,
adds the sender tag as `device_id`, and does not store these messages.
Ciphertexts are limited to 65,536 characters. Clients must independently
validate the authenticated payload and bind it to the expected sender,
recipient and session. GroupHub sees routing identifiers and presence.
Device metadata and signaling content stay encrypted by the endpoints.

### Group payloads and native WebRTC control

The sync code is `STRATA-GRP-` followed by unpadded URL-safe Base64 of a
32-byte random group secret. Room IDs use the first 16 bytes of
HMAC-SHA256 keyed by the secret over `strata-group-room-v1`. The AES-256-GCM
key is SHA256 of `strata-group-aead-v1` concatenated with the secret.
Ciphertexts are unpadded URL-safe Base64 of a 12-byte random nonce followed
by the encrypted UTF-8 JSON and its 16-byte authentication tag. The
additional authenticated data is compact UTF-8 JSON for
`["card-v1", device_id]` or `["signal-v1", sender, recipient, session_id]`.

Signaling payloads use a `type` field. `offer`, `answer` and `restart`
carry `sdp`. `candidate` carries `candidate` and optional `sdp_mid` and
`username_fragment`. `prepare` can request ICE servers from the receiving
host before negotiation. `ice_servers` returns standard
`RTCIceServer` objects. `close` ends a session and `reject` carries a
`message`. Without a Worker URL, MQTT over WSS uses the opaque room prefix
`strata/group/v1/<room_id>`. Cards are retained on `card/<device_id>`.
Live clients republish every 15 seconds and expire presence after 45 seconds.
Directed RTC messages use `rtc/<target_device_id>` without retention.

The independent Windows WebRTC viewer uses the reliable ordered
`strata-control` channel to prove group membership before the host starts
capture or accepts control. The host sends a random 32-byte challenge and
each endpoint proves knowledge of the HMAC-SHA256 key derived with
`strata-group-auth-v1`. The proof message is the challenge followed by
sender ID, recipient ID and the session ID in that order. Prefix each
UTF-8 field with its eight-byte big-endian length. Challenge and proof are
encoded in unpadded URL-safe Base64 when carried in JSON. The endpoints
verify separate proofs with the sender and recipient reversed. The
unordered `strata-input` channel uses zero retransmissions. Key and button
transitions use the reliable channel so losses cannot leave a control held.
