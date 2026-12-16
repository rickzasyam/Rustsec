use crate::transport::{ReceivedEvent, RustsecTransport};
use anyhow::Result;
use std::net::SocketAddr;
use tokio::net::UdpSocket;

/// Optional Zero-VPN UDP Bridge:
/// Tunnels a local UDP service (e.g., Sunshine/Apollo RTP/ENet stream ports) directly
/// across Rustsec's encrypted Direct P2P UDP socket without installing Tailscale/VPN!
pub async fn run_udp_bridge(
    mut transport: RustsecTransport,
    local_listen: SocketAddr,
    local_target: SocketAddr,
) -> Result<()> {
    let local_sock = UdpSocket::bind(local_listen).await?;
    let mut local_buf = [0u8; 2048];
    let mut last_local_peer: Option<SocketAddr> = None;

    loop {
        tokio::select! {
            Ok((n, src)) = local_sock.recv_from(&mut local_buf) => {
                last_local_peer = Some(src);
                transport.send_bridge_payload(&local_buf[..n]).await?;
            }
            Ok(Some(ev)) = transport.recv_event() => {
                if let ReceivedEvent::BridgePayload(bytes) = ev {
                    let dest = last_local_peer.unwrap_or(local_target);
                    let _ = local_sock.send_to(&bytes, dest).await;
                }
            }
        }
    }
}
