use crate::{now_us_u32, RELAY_HEADER_LEN, RELAY_PREFIX};
use anyhow::{anyhow, Result};
use rustsec_protocol::crypto::{PeerRole, SessionCipher};
use rustsec_protocol::packet::{PacketHeader, PacketType};
use rustsec_protocol::signaling::{CandidateKind, EndpointCandidate};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, info};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PathKind {
    DirectLan,
    DirectP2pV6,
    DirectP2pV4,
    Relayed,
    WssRelay,
}

impl std::fmt::Display for PathKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PathKind::DirectLan => write!(f, "Direct LAN"),
            PathKind::DirectP2pV6 => write!(f, "Direct P2P (IPv6)"),
            PathKind::DirectP2pV4 => write!(f, "Direct P2P (WAN)"),
            PathKind::Relayed => write!(f, "UDP Relay"),
            PathKind::WssRelay => write!(f, "WSS Relay"),
        }
    }
}

pub struct WssRelayLink {
    pub tx: mpsc::Sender<Vec<u8>>,
    pub rx: mpsc::Receiver<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct PunchOutcome {
    pub remote_addr: SocketAddr,
    pub path_kind: PathKind,
    pub rtt_ms: f32,
}

pub fn wrap_relay_envelope(session_id: u32, role: PeerRole, inner: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(RELAY_HEADER_LEN + inner.len());
    out.extend_from_slice(&RELAY_PREFIX);
    out.extend_from_slice(&session_id.to_be_bytes());
    out.push(match role {
        PeerRole::Host => 1,
        PeerRole::Client => 2,
    });
    out.push(0);
    out.extend_from_slice(inner);
    out
}

pub fn unwrap_relay_envelope(datagram: &[u8]) -> Option<(u32, u8, &[u8])> {
    if datagram.len() < RELAY_HEADER_LEN || datagram[0..2] != RELAY_PREFIX {
        return None;
    }
    let session_id = u32::from_be_bytes([datagram[2], datagram[3], datagram[4], datagram[5]]);
    let role_byte = datagram[6];
    Some((session_id, role_byte, &datagram[RELAY_HEADER_LEN..]))
}

fn classify_addr(addr: SocketAddr, candidates: &[EndpointCandidate], relay_addr: Option<SocketAddr>) -> PathKind {
    if relay_addr == Some(addr) {
        return PathKind::Relayed;
    }
    if let Some(c) = candidates.iter().find(|c| c.addr == addr) {
        return match c.kind {
            CandidateKind::LanV4 | CandidateKind::LanV6 => PathKind::DirectLan,
            CandidateKind::WanV6 => PathKind::DirectP2pV6,
            CandidateKind::StunV4 | CandidateKind::PredictedV4 => PathKind::DirectP2pV4,
            CandidateKind::Relay => PathKind::Relayed,
        };
    }
    match addr.ip() {
        std::net::IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() => PathKind::DirectLan,
        std::net::IpAddr::V6(_) => PathKind::DirectP2pV6,
        std::net::IpAddr::V4(_) => PathKind::DirectP2pV4,
    }
}

/// Concurrent Happy-Eyeballs UDP Hole Puncher:
/// 1. Races LAN + IPv6 + STUN IPv4 candidates immediately (0ms head start for direct paths!)
/// 2. Only touches the optional Relay server if direct P2P hasn't succeeded within 1100ms.
/// 3. Authenticates every probe with the E2E ChaCha20-Poly1305 session cipher.
pub async fn establish_p2p_path(
    socket: &UdpSocket,
    session_id: u32,
    shared_secret: &str,
    role: PeerRole,
    remote_candidates: &[EndpointCandidate],
    relay_addr: Option<SocketAddr>,
    total_timeout: Duration,
) -> Result<PunchOutcome> {
    let mut cipher = SessionCipher::from_shared_secret(shared_secret, session_id, role);
    let started = Instant::now();
    let mut seq = 1u64;
    let mut buf = [0u8; 2048];
    let mut relay_activated = false;

    let mut sorted = remote_candidates.to_vec();
    sorted.sort_by(|a, b| b.priority.cmp(&a.priority));

    let mut last_probe_sent = Instant::now() - Duration::from_secs(1);

    while started.elapsed() < total_timeout {
        if last_probe_sent.elapsed() >= Duration::from_millis(80) {
            let now_us = now_us_u32();
            for cand in &sorted {
                if cand.kind == CandidateKind::Relay {
                    continue;
                }
                seq += 1;
                let hdr = PacketHeader::new(PacketType::PunchProbe, 0, session_id, seq, now_us, 0);
                if let Ok(wire) = cipher.seal_packet(hdr, &now_us.to_be_bytes()) {
                    let _ = socket.send_to(&wire, cand.addr).await;
                }
            }

            // Activate relay fallback ONLY after direct paths had 1.1s to punch through NAT
            if let Some(relay) = relay_addr {
                if started.elapsed() >= Duration::from_millis(1100) || sorted.is_empty() {
                    if !relay_activated {
                        debug!("Direct P2P still pending; activating UDP relay fallback {relay}");
                        relay_activated = true;
                    }
                    seq += 1;
                    let hdr = PacketHeader::new(PacketType::PunchProbe, 0, session_id, seq, now_us, 0);
                    if let Ok(wire) = cipher.seal_packet(hdr, &now_us.to_be_bytes()) {
                        let wrapped = wrap_relay_envelope(session_id, role, &wire);
                        let _ = socket.send_to(&wrapped, relay).await;
                    }
                }
            }
            last_probe_sent = Instant::now();
        }

        match timeout(Duration::from_millis(50), socket.recv_from(&mut buf)).await {
            Ok(Ok((n, src))) => {
                let (is_relayed, inner) = if let Some((sid, _r, payload)) = unwrap_relay_envelope(&buf[..n]) {
                    if sid != session_id {
                        continue;
                    }
                    (true, payload)
                } else {
                    (false, &buf[..n])
                };

                let Ok((hdr, payload)) = cipher.open_packet(inner) else {
                    continue;
                };
                if hdr.session_id != session_id {
                    continue;
                }

                match hdr.packet_type {
                    PacketType::PunchProbe => {
                        // CRITICAL for HardSymmetric <-> EasyCone NAT traversal:
                        // Learn the peer's TRUE observed external port `src`, reply with PunchAck,
                        // AND immediately send a reverse PunchProbe to `src` so BOTH peers complete handshake!
                        if !is_relayed && !sorted.iter().any(|c| c.addr == src) {
                            sorted.insert(
                                0,
                                EndpointCandidate {
                                    kind: CandidateKind::StunV4,
                                    addr: src,
                                    priority: 2000,
                                },
                            );
                        }
                        seq += 1;
                        let ack_hdr = PacketHeader::new(
                            PacketType::PunchAck,
                            0,
                            session_id,
                            seq,
                            now_us_u32(),
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(ack_hdr, &payload) {
                            if is_relayed {
                                let wrapped = wrap_relay_envelope(session_id, role, &wire);
                                let _ = socket.send_to(&wrapped, src).await;
                            } else {
                                let _ = socket.send_to(&wire, src).await;
                            }
                        }
                        // Also fire a reverse PunchProbe directly to `src` right now
                        let rev_now = now_us_u32();
                        seq += 1;
                        let rev_hdr = PacketHeader::new(
                            PacketType::PunchProbe,
                            0,
                            session_id,
                            seq,
                            rev_now,
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(rev_hdr, &rev_now.to_be_bytes()) {
                            if is_relayed {
                                let wrapped = wrap_relay_envelope(session_id, role, &wire);
                                let _ = socket.send_to(&wrapped, src).await;
                            } else {
                                let _ = socket.send_to(&wire, src).await;
                            }
                        }
                    }
                    PacketType::PunchAck => {
                        let echoed = if payload.len() >= 4 {
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            hdr.timestamp_us
                        };
                        let rtt_ms = now_us_u32().wrapping_sub(echoed) as f32 / 1000.0;
                        let path_kind = if is_relayed {
                            PathKind::Relayed
                        } else {
                            classify_addr(src, &sorted, relay_addr)
                        };
                        // Send one extra PunchAck back to `src` in case peer hasn't received our ACK yet
                        seq += 1;
                        let ack_hdr = PacketHeader::new(
                            PacketType::PunchAck,
                            0,
                            session_id,
                            seq,
                            now_us_u32(),
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(ack_hdr, &payload) {
                            if is_relayed {
                                let wrapped = wrap_relay_envelope(session_id, role, &wire);
                                let _ = socket.send_to(&wrapped, src).await;
                            } else {
                                let _ = socket.send_to(&wire, src).await;
                            }
                        }
                        info!(
                            "Rustsec P2P handshake succeeded via {} ({}) in {:.2} ms RTT",
                            path_kind, src, rtt_ms
                        );
                        return Ok(PunchOutcome {
                            remote_addr: src,
                            path_kind,
                            rtt_ms,
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    Err(anyhow!(
        "P2P hole-punch timed out after {:?} (checked {} candidates, relay={:?})",
        total_timeout,
        sorted.len(),
        relay_addr
    ))
}

/// Encrypted WebSocket Binary Relay handshake fallback (works through Cloudflare Tunnel & strict corporate firewalls).
/// Every frame remains E2E encrypted with ChaCha20-Poly1305 — the signaling server never sees plaintext.
pub async fn establish_wss_relay_path(
    link: &mut WssRelayLink,
    session_id: u32,
    shared_secret: &str,
    role: PeerRole,
    total_timeout: Duration,
) -> Result<f32> {
    let mut cipher = SessionCipher::from_shared_secret(shared_secret, session_id, role);
    let started = Instant::now();
    let mut seq = 1u64;
    let mut last_probe_sent = Instant::now() - Duration::from_secs(1);

    while started.elapsed() < total_timeout {
        if last_probe_sent.elapsed() >= Duration::from_millis(120) {
            let now_us = now_us_u32();
            seq += 1;
            let hdr = PacketHeader::new(PacketType::PunchProbe, 0, session_id, seq, now_us, 0);
            if let Ok(wire) = cipher.seal_packet(hdr, &now_us.to_be_bytes()) {
                let wrapped = wrap_relay_envelope(session_id, role, &wire);
                if link.tx.send(wrapped).await.is_err() {
                    return Err(anyhow!("WSS relay send channel closed"));
                }
            }
            last_probe_sent = Instant::now();
        }

        match timeout(Duration::from_millis(60), link.rx.recv()).await {
            Ok(Some(raw)) => {
                let Some((sid, _r, inner)) = unwrap_relay_envelope(&raw) else {
                    continue;
                };
                if sid != session_id {
                    continue;
                }
                let Ok((hdr, payload)) = cipher.open_packet(inner) else {
                    continue;
                };
                if hdr.session_id != session_id {
                    continue;
                }
                match hdr.packet_type {
                    PacketType::PunchProbe => {
                        seq += 1;
                        let ack_hdr = PacketHeader::new(
                            PacketType::PunchAck,
                            0,
                            session_id,
                            seq,
                            now_us_u32(),
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(ack_hdr, &payload) {
                            let _ = link.tx.send(wrap_relay_envelope(session_id, role, &wire)).await;
                        }
                        let rev_now = now_us_u32();
                        seq += 1;
                        let rev_hdr = PacketHeader::new(
                            PacketType::PunchProbe,
                            0,
                            session_id,
                            seq,
                            rev_now,
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(rev_hdr, &rev_now.to_be_bytes()) {
                            let _ = link.tx.send(wrap_relay_envelope(session_id, role, &wire)).await;
                        }
                    }
                    PacketType::PunchAck => {
                        let echoed = if payload.len() >= 4 {
                            u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]])
                        } else {
                            hdr.timestamp_us
                        };
                        let rtt_ms = now_us_u32().wrapping_sub(echoed) as f32 / 1000.0;
                        // Send one extra PunchAck so peer also finishes cleanly
                        seq += 1;
                        let ack_hdr = PacketHeader::new(
                            PacketType::PunchAck,
                            0,
                            session_id,
                            seq,
                            now_us_u32(),
                            0,
                        );
                        if let Ok(wire) = cipher.seal_packet(ack_hdr, &payload) {
                            let _ = link.tx.send(wrap_relay_envelope(session_id, role, &wire)).await;
                        }
                        info!("Rustsec WSS Encrypted Relay handshake succeeded in {:.2} ms RTT", rtt_ms);
                        return Ok(rtt_ms);
                    }
                    _ => {}
                }
            }
            Ok(None) => return Err(anyhow!("WSS relay stream closed")),
            Err(_) => {}
        }
    }

    Err(anyhow!("WSS relay handshake timed out after {:?}", total_timeout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn wss_relay_handshake_succeeds_in_memory() {
        let (h_tx, c_rx) = mpsc::channel(32);
        let (c_tx, h_rx) = mpsc::channel(32);
        let mut h_link = WssRelayLink { tx: h_tx, rx: h_rx };
        let mut c_link = WssRelayLink { tx: c_tx, rx: c_rx };

        let h_task = tokio::spawn(async move {
            establish_wss_relay_path(&mut h_link, 777, "secret-key", PeerRole::Host, Duration::from_secs(2)).await
        });
        let c_task = tokio::spawn(async move {
            establish_wss_relay_path(&mut c_link, 777, "secret-key", PeerRole::Client, Duration::from_secs(2)).await
        });

        let (h_res, c_res) = tokio::join!(h_task, c_task);
        assert!(h_res.unwrap().is_ok());
        assert!(c_res.unwrap().is_ok());
    }

    #[tokio::test]
    async fn loopback_direct_p2p_handshake_succeeds() {
        let host_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();

        let host_addr = host_sock.local_addr().unwrap();
        let client_addr = client_sock.local_addr().unwrap();

        let host_cands = vec![EndpointCandidate {
            kind: CandidateKind::LanV4,
            addr: host_addr,
            priority: 1000,
        }];
        let client_cands = vec![EndpointCandidate {
            kind: CandidateKind::LanV4,
            addr: client_addr,
            priority: 1000,
        }];

        let h_task = tokio::spawn(async move {
            establish_p2p_path(
                &host_sock,
                1234,
                "rustsec-test-key",
                PeerRole::Host,
                &client_cands,
                None,
                Duration::from_secs(3),
            )
            .await
        });

        let c_task = tokio::spawn(async move {
            establish_p2p_path(
                &client_sock,
                1234,
                "rustsec-test-key",
                PeerRole::Client,
                &host_cands,
                None,
                Duration::from_secs(3),
            )
            .await
        });

        let (h_res, c_res) = tokio::join!(h_task, c_task);
        let h_out = h_res.unwrap().unwrap();
        let c_out = c_res.unwrap().unwrap();
        assert_eq!(h_out.path_kind, PathKind::DirectLan);
        assert_eq!(c_out.path_kind, PathKind::DirectLan);
        assert!(h_out.rtt_ms < 50.0);
    }
}
