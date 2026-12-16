use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket as StdUdpSocket};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::time::timeout;

pub const LAN_DISCOVERY_PORT: u16 = 47950;
const DISCOVERY_MAGIC: &str = "RUSTSEC_LAN_V1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LanBeacon {
    pub magic: String,
    pub peer_id: String,
    pub display_name: String,
    pub stream_port: u16,
    pub gpu_name: String,
    pub supports_hevc_10bit: bool,
    pub supports_chroma_444: bool,
}

#[derive(Debug, Clone)]
pub struct DiscoveredLanHost {
    pub beacon: LanBeacon,
    pub lan_addr: SocketAddr,
    pub discovered_at: Instant,
}

/// Detects the machine's active LAN IPv4 address using OS routing table lookup (no packet actually sent).
pub fn detect_local_lan_ipv4() -> Option<IpAddr> {
    let sock = StdUdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    let addr = sock.local_addr().ok()?;
    if !addr.ip().is_loopback() && !addr.ip().is_unspecified() {
        Some(addr.ip())
    } else {
        None
    }
}

/// Broadcasts this Host's availability on LAN so phones (Xiaomi 11T) and laptops find it with <1ms latency.
pub async fn run_lan_advertiser(beacon: LanBeacon) -> Result<()> {
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.set_broadcast(true)?;
    let broadcast_target = SocketAddr::new(IpAddr::V4(Ipv4Addr::BROADCAST), LAN_DISCOVERY_PORT);

    let payload = serde_json::to_vec(&beacon)?;
    loop {
        let _ = socket.send_to(&payload, broadcast_target).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }
}

/// Listens on the LAN discovery port for Rustsec hosts broadcasting on the same Wi-Fi/Ethernet.
pub async fn discover_lan_hosts(scan_duration: Duration) -> Result<Vec<DiscoveredLanHost>> {
    use socket2::{Domain, Protocol, Socket, Type};

    let sock = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    let bind_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), LAN_DISCOVERY_PORT);
    sock.bind(&bind_addr.into())?;

    let std_sock: StdUdpSocket = sock.into();
    let udp = UdpSocket::from_std(std_sock)?;

    let mut found: HashMap<String, DiscoveredLanHost> = HashMap::new();
    let mut buf = [0u8; 2048];
    let deadline = Instant::now() + scan_duration;

    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match timeout(rem, udp.recv_from(&mut buf)).await {
            Ok(Ok((n, src))) => {
                if let Ok(beacon) = serde_json::from_slice::<LanBeacon>(&buf[..n]) {
                    if beacon.magic == DISCOVERY_MAGIC {
                        let stream_addr = SocketAddr::new(src.ip(), beacon.stream_port);
                        found.insert(
                            beacon.peer_id.clone(),
                            DiscoveredLanHost {
                                beacon,
                                lan_addr: stream_addr,
                                discovered_at: Instant::now(),
                            },
                        );
                    }
                }
            }
            _ => break,
        }
    }

    Ok(found.into_values().collect())
}

impl LanBeacon {
    pub fn new(
        peer_id: String,
        display_name: String,
        stream_port: u16,
        gpu_name: String,
        supports_hevc_10bit: bool,
        supports_chroma_444: bool,
    ) -> Self {
        Self {
            magic: DISCOVERY_MAGIC.to_string(),
            peer_id,
            display_name,
            stream_port,
            gpu_name,
            supports_hevc_10bit,
            supports_chroma_444,
        }
    }
}
