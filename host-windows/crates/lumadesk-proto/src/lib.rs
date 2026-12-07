pub mod arq;
pub mod assist;
pub mod audio_codec;
pub mod client;
pub mod control;
pub mod crypto;
pub mod fec;
pub mod media;
pub mod ratelimit;
pub mod signaling;
pub mod stun;
pub mod turn;

/// V5 Single-UDP Multiplexed Wire Protocol version
pub const PROTOCOL_VERSION: u32 = 2;
pub const MIN_SUPPORTED_VERSION: u32 = 2;

/// Single UDP port carrying STUN, hole-punching, handshake, ARQ control/file/terminal, and media
pub const DEFAULT_MEDIA_PORT: u16 = 47990;
/// Legacy discovery fallback UDP port (Bonjour `_lumadesk._udp` is primary)
pub const DEFAULT_DISCOVERY_PORT: u16 = 47988;

/// Strict IPv6/5G zero-fragmentation MTU ceiling (IPv6 min MTU 1280 - 40 IPv6 - 8 UDP - 32 margin)
pub const MAX_UDP_DATAGRAM: usize = 1200;
/// 1100 media bytes + 56 protocol bytes + 36 IPv4-peer TURN bytes + 48 IPv6/UDP bytes = 1240 bytes.
pub const MAX_VIDEO_SHARD_PAYLOAD: usize = 1100;
/// 1200 - 16 (UDP header) - 16 (AES-GCM tag) - 12 (ARQ inner header) = 1156 -> safe 1120 bytes
pub const MAX_ARQ_CHUNK_PAYLOAD: usize = 1120;

pub const UDP_MAGIC: [u8; 2] = [0x4C, 0x44]; // "LD"
pub const DISCOVERY_MAGIC: [u8; 4] = *b"LMDS";
