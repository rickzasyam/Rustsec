pub mod audio;
pub mod congestion;
pub mod crypto;
pub mod fec;
pub mod packet;
pub mod signaling;

/// Wire protocol version.
pub const PROTOCOL_VERSION: u8 = 1;

/// Magic header prefix (`RS`).
pub const PROTOCOL_MAGIC: [u8; 2] = *b"RS";

/// Safe UDP datagram payload cap (below 1280/1400 MTU to prevent IP fragmentation on 4G/5G WAN).
pub const MAX_UDP_DATAGRAM: usize = 1240;

/// Fixed packet header size in bytes.
pub const PACKET_HEADER_SIZE: usize = 24;

/// AEAD ChaCha20-Poly1305 authentication tag length.
pub const AEAD_TAG_SIZE: usize = 16;

/// Max plaintext payload per packet after header + AEAD tag.
pub const MAX_PACKET_PAYLOAD: usize = MAX_UDP_DATAGRAM - PACKET_HEADER_SIZE - AEAD_TAG_SIZE;

/// Max raw video shard payload inside a video packet (leaving room for VideoShardHeader).
pub const MAX_VIDEO_SHARD_BYTES: usize = MAX_PACKET_PAYLOAD - packet::VIDEO_SHARD_HEADER_SIZE;
