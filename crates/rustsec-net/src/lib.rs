pub mod bridge;
pub mod lan;
pub mod punch;
pub mod signaling_client;
pub mod stun;
pub mod transport;

/// 8-byte relay envelope prefix used ONLY when falling back to UDP relay:
/// [b'R', b'L', session_id_be(4), role_byte(1), reserved(1)]
pub const RELAY_PREFIX: [u8; 2] = *b"RL";
pub const RELAY_HEADER_LEN: usize = 8;

/// Returns a monotonic microsecond timestamp truncated to u32 for compact packet headers.
pub fn now_us_u32() -> u32 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    (start.elapsed().as_micros() & 0xFFFF_FFFF) as u32
}
