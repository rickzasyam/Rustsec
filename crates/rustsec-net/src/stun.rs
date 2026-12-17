use anyhow::{anyhow, Result};
use rand::RngCore;
use rustsec_protocol::signaling::{CandidateKind, EndpointCandidate, NatType};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use tokio::net::{lookup_host, UdpSocket};
use tokio::time::timeout;

const STUN_BINDING_REQUEST: u16 = 0x0001;
const STUN_BINDING_RESPONSE: u16 = 0x0101;
const STUN_MAGIC_COOKIE: u32 = 0x2112_A442;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;

pub const DEFAULT_STUN_SERVERS: &[&str] = &[
    "stun.l.google.com:19302",
    "stun.cloudflare.com:3478",
    "stun1.l.google.com:19302",
];

#[derive(Debug, Clone)]
pub struct StunProbeResult {
    pub public_addrs: Vec<SocketAddr>,
    pub nat_type: NatType,
    pub primary_public: Option<SocketAddr>,
    pub rtt_ms: Option<f32>,
}

fn build_binding_request(tx_id: &[u8; 12]) -> [u8; 20] {
    let mut pkt = [0u8; 20];
    pkt[0..2].copy_from_slice(&STUN_BINDING_REQUEST.to_be_bytes());
    pkt[2..4].copy_from_slice(&0u16.to_be_bytes());
    pkt[4..8].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
    pkt[8..20].copy_from_slice(tx_id);
    pkt
}

pub fn parse_stun_response(buf: &[u8], expected_tx_id: &[u8; 12]) -> Option<SocketAddr> {
    if buf.len() < 20 {
        return None;
    }
    let msg_type = u16::from_be_bytes([buf[0], buf[1]]);
    if msg_type != STUN_BINDING_RESPONSE {
        return None;
    }
    let msg_len = u16::from_be_bytes([buf[2], buf[3]]) as usize;
    let cookie = u32::from_be_bytes([buf[4], buf[5], buf[6], buf[7]]);
    if cookie != STUN_MAGIC_COOKIE || &buf[8..20] != expected_tx_id {
        return None;
    }

    let end = (20 + msg_len).min(buf.len());
    let mut offset = 20usize;
    let mut fallback_mapped: Option<SocketAddr> = None;

    while offset + 4 <= end {
        let attr_type = u16::from_be_bytes([buf[offset], buf[offset + 1]]);
        let attr_len = u16::from_be_bytes([buf[offset + 2], buf[offset + 3]]) as usize;
        offset += 4;
        if offset + attr_len > end {
            break;
        }
        let val = &buf[offset..offset + attr_len];

        if attr_type == ATTR_XOR_MAPPED_ADDRESS && attr_len >= 8 {
            let family = val[1];
            let xport = u16::from_be_bytes([val[2], val[3]]) ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
            if family == 0x01 && attr_len >= 8 {
                let raw_ip = u32::from_be_bytes([val[4], val[5], val[6], val[7]]) ^ STUN_MAGIC_COOKIE;
                return Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(raw_ip)), xport));
            } else if family == 0x02 && attr_len >= 20 {
                let mut mask = [0u8; 16];
                mask[0..4].copy_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
                mask[4..16].copy_from_slice(expected_tx_id);
                let mut ip_bytes = [0u8; 16];
                for i in 0..16 {
                    ip_bytes[i] = val[4 + i] ^ mask[i];
                }
                return Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip_bytes)), xport));
            }
        } else if attr_type == ATTR_MAPPED_ADDRESS && attr_len >= 8 {
            let family = val[1];
            let port = u16::from_be_bytes([val[2], val[3]]);
            if family == 0x01 {
                let ip = Ipv4Addr::new(val[4], val[5], val[6], val[7]);
                fallback_mapped = Some(SocketAddr::new(IpAddr::V4(ip), port));
            }
        }

        // STUN attributes are padded to 4-byte boundaries
        let padded = (attr_len + 3) & !3;
        offset += padded;
    }

    fallback_mapped
}

/// Queries a single STUN server using the exact local UDP socket we will hole-punch on.
pub async fn stun_query(socket: &UdpSocket, server: &str, timeout_ms: u64) -> Result<(SocketAddr, f32)> {
    let target = lookup_host(server)
        .await?
        .find(|addr| addr.is_ipv4())
        .ok_or_else(|| anyhow!("no IPv4 address resolved for STUN server {server}"))?;

    let mut tx_id = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut tx_id);
    let req = build_binding_request(&tx_id);

    let start = std::time::Instant::now();
    socket.send_to(&req, target).await?;

    let mut buf = [0u8; 512];
    let deadline = Duration::from_millis(timeout_ms);
    let res = timeout(deadline, async {
        loop {
            let (n, _from) = socket.recv_from(&mut buf).await?;
            if let Some(mapped) = parse_stun_response(&buf[..n], &tx_id) {
                return Ok::<SocketAddr, anyhow::Error>(mapped);
            }
        }
    })
    .await??;

    Ok((res, start.elapsed().as_secs_f32() * 1000.0))
}

/// Probes 2 independent STUN servers on the same UDP socket to discover public IP:Port
/// AND classify whether your ISP/Router uses Easy Cone NAT (direct P2P!) or Hard Symmetric NAT.
pub async fn probe_nat(socket: &UdpSocket) -> StunProbeResult {
    let mut public_addrs = Vec::new();
    let mut rtts = Vec::new();

    for server in DEFAULT_STUN_SERVERS {
        if let Ok((mapped, rtt_ms)) = stun_query(socket, server, 1500).await {
            public_addrs.push(mapped);
            rtts.push(rtt_ms);
            if public_addrs.len() >= 2 {
                break;
            }
        }
    }

    let primary_public = public_addrs.first().copied();
    let local_port = socket.local_addr().map(|a| a.port()).unwrap_or(0);

    let nat_type = match public_addrs.as_slice() {
        [] => NatType::Unknown,
        [a] => {
            if a.port() == local_port {
                NatType::EasyCone
            } else {
                NatType::EasyCone
            }
        }
        [a, b, ..] => {
            if a == b {
                // Identical external IP:Port across 2 independent STUN servers -> Cone NAT!
                if let Ok(local) = socket.local_addr() {
                    if local.ip() == a.ip() && local.port() == a.port() {
                        NatType::OpenInternet
                    } else {
                        NatType::EasyCone
                    }
                } else {
                    NatType::EasyCone
                }
            } else if a.ip() == b.ip() && a.port() != b.port() {
                // External port changed per destination -> Symmetric NAT (common on 4G/5G or strict corporate firewall)
                NatType::HardSymmetric
            } else {
                NatType::HardSymmetric
            }
        }
    };

    let rtt_ms = if rtts.is_empty() {
        None
    } else {
        Some(rtts.iter().sum::<f32>() / rtts.len() as f32)
    };

    StunProbeResult {
        public_addrs,
        nat_type,
        primary_public,
        rtt_ms,
    }
}

/// Builds prioritized endpoint candidates (LAN + STUN + optional port-prediction for Symmetric NAT).
pub fn build_candidates(
    lan_ip: Option<IpAddr>,
    local_port: u16,
    stun: &StunProbeResult,
) -> Vec<EndpointCandidate> {
    let mut out = Vec::new();

    if let Some(ip) = lan_ip {
        out.push(EndpointCandidate {
            kind: if ip.is_ipv4() {
                CandidateKind::LanV4
            } else {
                CandidateKind::LanV6
            },
            addr: SocketAddr::new(ip, local_port),
            priority: 1000,
        });
    }

    if let Some(pub_addr) = stun.primary_public {
        out.push(EndpointCandidate {
            kind: if pub_addr.is_ipv6() {
                CandidateKind::WanV6
            } else {
                CandidateKind::StunV4
            },
            addr: pub_addr,
            priority: if pub_addr.is_ipv6() { 900 } else { 700 },
        });

        // For Symmetric NATs (office MikroTik / 4G), predict surrounding sequential ports (+1..+48, -1..-4)
        // Office MikroTik routers typically allocate sequentially at +2..+10 ports/sec!
        if stun.nat_type == NatType::HardSymmetric && stun.public_addrs.len() >= 2 {
            let p0 = stun.public_addrs[0].port() as i32;
            let p1 = stun.public_addrs[1].port() as i32;
            let raw_stride = p1 - p0;
            let stride = if raw_stride.abs() <= 16 && raw_stride != 0 {
                raw_stride
            } else {
                1
            };
            let mut steps: Vec<i32> = (1..=48).collect();
            steps.extend([-1, -2, -3, -4]);
            for step in steps {
                let pred = p1 + stride * step;
                if (1024..=65535).contains(&pred) {
                    out.push(EndpointCandidate {
                        kind: CandidateKind::PredictedV4,
                        addr: SocketAddr::new(pub_addr.ip(), pred as u16),
                        priority: 500,
                    });
                }
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_xor_mapped_ipv4() {
        let tx_id = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
        let mut resp = Vec::new();
        resp.extend_from_slice(&STUN_BINDING_RESPONSE.to_be_bytes());
        resp.extend_from_slice(&12u16.to_be_bytes());
        resp.extend_from_slice(&STUN_MAGIC_COOKIE.to_be_bytes());
        resp.extend_from_slice(&tx_id);

        // XOR-MAPPED-ADDRESS for 203.0.113.42:51820
        let port: u16 = 51820;
        let xport = port ^ ((STUN_MAGIC_COOKIE >> 16) as u16);
        let ip = u32::from(Ipv4Addr::new(203, 0, 113, 42));
        let xip = ip ^ STUN_MAGIC_COOKIE;

        resp.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
        resp.extend_from_slice(&8u16.to_be_bytes());
        resp.push(0);
        resp.push(0x01); // IPv4
        resp.extend_from_slice(&xport.to_be_bytes());
        resp.extend_from_slice(&xip.to_be_bytes());

        let parsed = parse_stun_response(&resp, &tx_id).unwrap();
        assert_eq!(
            parsed,
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)), 51820)
        );
    }
}
