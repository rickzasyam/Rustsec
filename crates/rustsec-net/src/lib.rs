pub mod bridge;
pub mod lan;
pub mod punch;
pub mod signaling_client;
pub mod stun;
pub mod transport;

use anyhow::Result;
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{SocketAddr, UdpSocket as StdUdpSocket};
use tokio::net::UdpSocket;

/// 8-byte relay envelope prefix used ONLY when falling back to UDP relay:
/// [b'R', b'L', session_id_be(4), role_byte(1), reserved(1)]
pub const RELAY_PREFIX: [u8; 2] = *b"RL";
pub const RELAY_HEADER_LEN: usize = 8;

/// Binds a UDP socket tuned for low-latency high-bitrate video streaming with large 4 MB
/// kernel send/receive buffers (prevents Wi-Fi / Android kernel burst drops on HEVC keyframes!).
pub fn bind_streaming_udp(bind_addr: &str) -> Result<UdpSocket> {
    let addr: SocketAddr = bind_addr.parse()?;
    let domain = if addr.is_ipv6() {
        Domain::IPV6
    } else {
        Domain::IPV4
    };
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    let _ = sock.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sock.set_send_buffer_size(4 * 1024 * 1024);
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    let std_sock: StdUdpSocket = sock.into();
    Ok(UdpSocket::from_std(std_sock)?)
}

/// Upgrades an already-bound UDP socket (e.g., winning Birthday-Paradox P2P socket)
/// to 4 MB kernel send/receive buffers for zero-drop high-bitrate video streaming.
pub fn tune_udp_buffers(sock: &UdpSocket) {
    let sref = socket2::SockRef::from(sock);
    let _ = sref.set_recv_buffer_size(4 * 1024 * 1024);
    let _ = sref.set_send_buffer_size(4 * 1024 * 1024);
}

/// Returns a monotonic microsecond timestamp truncated to u32 for compact packet headers.
pub fn now_us_u32() -> u32 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    let start = START.get_or_init(Instant::now);
    (start.elapsed().as_micros() & 0xFFFF_FFFF) as u32
}
