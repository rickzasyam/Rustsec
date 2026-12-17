use anyhow::Result;
use clap::Parser;
use futures_util::{SinkExt, StreamExt};
use rustsec_net::punch::unwrap_relay_envelope;
use rustsec_protocol::signaling::{ClientToSignal, HostRecord, SignalToClient};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, RwLock};
use tokio_tungstenite::{accept_async, tungstenite::Message};
use tracing::{info, warn};

#[derive(Parser, Debug)]
#[command(name = "rustsec-signaling", about = "Lightweight Rustsec P2P Signaling & Emergency UDP Relay Server")]
struct Args {
    /// WebSocket signaling bind address
    #[arg(long, default_value = "0.0.0.0:8443")]
    ws_bind: SocketAddr,

    /// Optional emergency UDP relay bind address (zero bandwidth used when Direct P2P succeeds)
    #[arg(long, default_value = "0.0.0.0:8444")]
    relay_bind: SocketAddr,

    /// Public IP:Port advertised to clients for UDP relay fallback (e.g., your Jakarta VPS IP:8444)
    #[arg(long)]
    public_relay_addr: Option<SocketAddr>,

    /// Optional server-wide access token (empty = allow any account isolated by each user's BLAKE3 secret)
    #[arg(long, default_value = "")]
    token: String,
}

struct ConnectedPeer {
    account_token: String,
    tx: mpsc::UnboundedSender<SignalToClient>,
}

#[derive(Default)]
struct ServerState {
    peers: HashMap<String, ConnectedPeer>,
    hosts: HashMap<String, HostRecord>,
    /// Zero-knowledge WSS binary relay pairs: session_id -> (host_tx, client_tx)
    ws_relay: HashMap<u32, (Option<mpsc::Sender<Vec<u8>>>, Option<mpsc::Sender<Vec<u8>>>)>,
    next_session_id: u32,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "rustsec_signaling=info".into()),
        )
        .init();

    let args = Args::parse();
    let state = Arc::new(RwLock::new(ServerState {
        next_session_id: 100,
        ..Default::default()
    }));

    // Spawn lightweight zero-knowledge UDP relay (forwards E2E encrypted packets ONLY if P2P fails)
    let relay_bind = args.relay_bind;
    tokio::spawn(async move {
        if let Err(e) = run_udp_relay(relay_bind).await {
            warn!("UDP relay stopped: {e}");
        }
    });

    let listener = TcpListener::bind(args.ws_bind).await?;
    let advertised_relay = args.public_relay_addr;
    info!(
        "Rustsec Signaling listening on ws://{} (UDP relay={}, advertised_relay={:?})",
        args.ws_bind, args.relay_bind, advertised_relay
    );

    while let Ok((stream, addr)) = listener.accept().await {
        let state = Arc::clone(&state);
        let required_token = args.token.clone();
        tokio::spawn(async move {
            if let Err(e) = handle_ws_client(stream, addr, state, required_token, advertised_relay).await {
                warn!("Client {addr} disconnected: {e}");
            }
        });
    }

    Ok(())
}

async fn handle_ws_client(
    stream: TcpStream,
    addr: SocketAddr,
    state: Arc<RwLock<ServerState>>,
    required_token: String,
    relay_addr: Option<SocketAddr>,
) -> Result<()> {
    let _ = stream.set_nodelay(true);
    let ws = accept_async(stream).await?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<SignalToClient>();
    let (bin_tx, mut bin_rx) = mpsc::channel::<Vec<u8>>(1024);

    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                maybe_msg = rx.recv() => {
                    let Some(msg) = maybe_msg else { break; };
                    if let Ok(json) = serde_json::to_string(&msg) {
                        if ws_tx.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                }
                maybe_bin = bin_rx.recv() => {
                    let Some(bin) = maybe_bin else { break; };
                    if ws_tx.send(Message::Binary(bin.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut authed_peer_id: Option<String> = None;
    let mut authed_name = String::new();
    let mut authed_token = String::new();
    let mut joined_relay_sessions: Vec<(u32, u8)> = Vec::new();

    while let Some(frame) = ws_rx.next().await {
        let msg = frame?;
        match msg {
            Message::Binary(bytes) => {
                // Zero-knowledge E2E encrypted WSS Binary Relay fallback!
                // Server ONLY inspects the 8-byte RL session header and forwards opaque AEAD ciphertext.
                if let Some((session_id, role_byte, _inner)) = unwrap_relay_envelope(&bytes) {
                    let peer_tx_opt = {
                        let mut guard = state.write().await;
                        let entry = guard.ws_relay.entry(session_id).or_insert((None, None));
                        let already_joined = joined_relay_sessions.contains(&(session_id, role_byte));
                        if !already_joined {
                            joined_relay_sessions.push((session_id, role_byte));
                            if role_byte == 1 {
                                entry.0 = Some(bin_tx.clone());
                            } else {
                                entry.1 = Some(bin_tx.clone());
                            }
                            if entry.0.is_some() && entry.1.is_some() {
                                info!("WSS Encrypted Relay BRIDGED session #{session_id} (Host <-> Client)");
                            }
                        }
                        if role_byte == 1 {
                            entry.1.clone()
                        } else {
                            entry.0.clone()
                        }
                    };
                    if let Some(dest) = peer_tx_opt {
                        // NEVER drop HEVC shards over WSS Relay while peer is alive — propagate clean backpressure!
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(5),
                            dest.send(bytes.to_vec()),
                        )
                        .await;
                    }
                }
                continue;
            }
            Message::Text(text) => {
                let Ok(req) = serde_json::from_str::<ClientToSignal>(&text) else {
                    let _ = tx.send(SignalToClient::Error {
                        message: "invalid JSON message".into(),
                    });
                    continue;
                };

                match req {
                    ClientToSignal::Authenticate {
                        account_token,
                        peer_id,
                        display_name,
                        is_host: _,
                    } => {
                        if !required_token.is_empty() && account_token != required_token {
                            let _ = tx.send(SignalToClient::Error {
                                message: "invalid account token".into(),
                            });
                            break;
                        }
                        info!("Authenticated peer '{display_name}' ({peer_id}) from {addr}");
                        authed_peer_id = Some(peer_id.clone());
                        authed_name = display_name.clone();
                        authed_token = account_token.clone();

                        let mut guard = state.write().await;
                        guard.peers.insert(
                            peer_id.clone(),
                            ConnectedPeer {
                                account_token,
                                tx: tx.clone(),
                            },
                        );
                        let _ = tx.send(SignalToClient::Authenticated {
                            peer_id,
                            relay_addr,
                        });
                    }
                    ClientToSignal::PublishHost { mut record } => {
                        if let Some(pid) = &authed_peer_id {
                            record.peer_id = pid.clone();
                            record.online = true;
                            let mut guard = state.write().await;
                            guard.hosts.insert(pid.clone(), record);
                        }
                    }
                    ClientToSignal::ListHosts => {
                        let guard = state.read().await;
                        let hosts: Vec<HostRecord> = guard
                            .hosts
                            .values()
                            .filter(|h| {
                                guard
                                    .peers
                                    .get(&h.peer_id)
                                    .map(|p| p.account_token == authed_token)
                                    .unwrap_or(false)
                            })
                            .cloned()
                            .collect();
                        let _ = tx.send(SignalToClient::HostList { hosts });
                    }
                    ClientToSignal::RequestSession {
                        target_host_id,
                        client_nat,
                        client_candidates,
                    } => {
                        let Some(client_id) = authed_peer_id.clone() else {
                            continue;
                        };
                        let mut guard = state.write().await;
                        guard.next_session_id = guard.next_session_id.wrapping_add(1).max(100);
                        let session_id = guard.next_session_id;

                        if let Some(host_peer) = guard.peers.get(&target_host_id) {
                            let _ = host_peer.tx.send(SignalToClient::IncomingSession {
                                session_id,
                                client_peer_id: client_id,
                                client_name: authed_name.clone(),
                                client_nat,
                                client_candidates,
                            });
                        } else {
                            let _ = tx.send(SignalToClient::Error {
                                message: format!("host '{target_host_id}' is offline"),
                            });
                        }
                    }
                    ClientToSignal::AcceptSession {
                        session_id,
                        target_client_id,
                        host_nat,
                        host_candidates,
                    } => {
                        let Some(host_id) = authed_peer_id.clone() else {
                            continue;
                        };
                        let guard = state.read().await;
                        if let Some(client_peer) = guard.peers.get(&target_client_id) {
                            let _ = client_peer.tx.send(SignalToClient::SessionReady {
                                session_id,
                                host_peer_id: host_id,
                                host_nat,
                                host_candidates,
                                relay_addr,
                            });
                        }
                    }
                    ClientToSignal::RequestRelay { session_id, .. } => {
                        if let Some(r) = relay_addr {
                            let _ = tx.send(SignalToClient::RelayAllocated {
                                session_id,
                                relay_addr: r,
                            });
                        }
                    }
                    ClientToSignal::Heartbeat => {
                        let _ = tx.send(SignalToClient::Pong);
                    }
                }
            }
            _ => continue,
        }
    }

    {
        let mut guard = state.write().await;
        if let Some(pid) = authed_peer_id {
            guard.peers.remove(&pid);
            guard.hosts.remove(&pid);
        }
        for (sid, role_byte) in joined_relay_sessions {
            if let Some(entry) = guard.ws_relay.get_mut(&sid) {
                if role_byte == 1 {
                    entry.0 = None;
                } else {
                    entry.1 = None;
                }
                if entry.0.is_none() && entry.1.is_none() {
                    guard.ws_relay.remove(&sid);
                }
            }
        }
    }
    writer.abort();
    Ok(())
}

/// Stateless-crypto UDP packet forwarder for sessions blocked by Symmetric NAT / corporate firewalls.
/// Maps `(session_id) -> (host_addr, client_addr)` based on the 8-byte `RL` header.
async fn run_udp_relay(bind_addr: SocketAddr) -> Result<()> {
    let sock = UdpSocket::bind(bind_addr).await?;
    let mut sessions: HashMap<u32, (Option<SocketAddr>, Option<SocketAddr>)> = HashMap::new();
    let mut buf = [0u8; 4096];

    loop {
        let (n, src) = sock.recv_from(&mut buf).await?;
        let Some((session_id, role_byte, _inner)) = unwrap_relay_envelope(&buf[..n]) else {
            continue;
        };

        let entry = sessions.entry(session_id).or_insert((None, None));
        let dest = if role_byte == 1 {
            entry.0 = Some(src);
            entry.1
        } else {
            entry.1 = Some(src);
            entry.0
        };

        if let Some(peer_addr) = dest {
            let _ = sock.send_to(&buf[..n], peer_addr).await;
        }
    }
}
