use anyhow::{anyhow, Result};
use rustsec_capture::codec::{decode_rgba_lz4, encode_rgba_lz4, frame_fingerprint};
use rustsec_capture::input::WindowsInputInjector;
use rustsec_capture::nvenc::{probe_gpu_and_nvenc, GpuHardwareReport};
use rustsec_capture::profile::StreamProfile;
use rustsec_net::lan::{detect_local_lan_ipv4, run_lan_advertiser, LanBeacon};
use rustsec_net::now_us_u32;
use rustsec_net::punch::{establish_p2p_path, PathKind};
use rustsec_net::signaling_client::SignalingClient;
use rustsec_net::stun::{build_candidates, probe_nat};
use rustsec_net::transport::{ReceivedEvent, RustsecTransport};
use rustsec_protocol::crypto::PeerRole;
use rustsec_protocol::packet::{
    AckFeedback, InputKeyEvent, InputMouseEvent, StreamMode, VideoCodec,
};
use rustsec_protocol::signaling::{
    CandidateKind, ClientToSignal, EndpointCandidate, HostRecord, NatType, SignalToClient,
};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tracing::info;

#[derive(Debug, Clone)]
pub struct DecodedRemoteFrame {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
    pub frame_id: u32,
}

#[derive(Debug, Clone)]
pub struct LiveHudStats {
    pub connected: bool,
    pub path_label: String,
    pub remote_addr: String,
    pub rtt_ms: f32,
    pub capture_or_decode_ms: f32,
    pub bitrate_kbps: u32,
    pub loss_percent: f32,
    pub fec_percent: f32,
    pub fps: f32,
    pub fec_recoveries: u64,
}

impl Default for LiveHudStats {
    fn default() -> Self {
        Self {
            connected: false,
            path_label: "Disconnected".into(),
            remote_addr: "-".into(),
            rtt_ms: 0.0,
            capture_or_decode_ms: 0.0,
            bitrate_kbps: 0,
            loss_percent: 0.0,
            fec_percent: 0.0,
            fps: 0.0,
            fec_recoveries: 0,
        }
    }
}

pub struct SharedStreamState {
    pub latest_frame: Option<DecodedRemoteFrame>,
    pub hud: LiveHudStats,
    pub status_log: Vec<String>,
    pub host_running: bool,
    pub client_running: bool,
    pub nat_type: NatType,
    pub public_addr: Option<SocketAddr>,
    pub lan_ip: Option<String>,
    pub gpu: Option<GpuHardwareReport>,
}

impl Default for SharedStreamState {
    fn default() -> Self {
        Self {
            latest_frame: None,
            hud: LiveHudStats::default(),
            status_log: vec!["Rustsec engine initialized.".into()],
            host_running: false,
            client_running: false,
            nat_type: NatType::Unknown,
            public_addr: None,
            lan_ip: detect_local_lan_ipv4().map(|ip| ip.to_string()),
            gpu: probe_gpu_and_nvenc().ok(),
        }
    }
}

impl SharedStreamState {
    pub fn log(&mut self, msg: impl Into<String>) {
        let s = msg.into();
        self.status_log.push(s);
        if self.status_log.len() > 80 {
            self.status_log.remove(0);
        }
    }
}

#[derive(Debug, Clone)]
pub enum OutgoingInput {
    Mouse(InputMouseEvent),
    #[allow(dead_code)]
    Key(InputKeyEvent),
    Disconnect,
}

/// Runs a Host session bound to `port`, advertising on LAN (<1ms) and optionally registering on Signaling Server.
pub async fn run_host_service(
    display_name: String,
    port: u16,
    shared_secret: String,
    mode: StreamMode,
    signaling_url: Option<String>,
    shared: Arc<Mutex<SharedStreamState>>,
    mut stop_rx: mpsc::Receiver<()>,
) -> Result<()> {
    let gpu = probe_gpu_and_nvenc()?;
    let sock = Arc::new(UdpSocket::bind(format!("0.0.0.0:{port}")).await?);
    let actual_port = sock.local_addr()?.port();
    let lan_ip = detect_local_lan_ipv4();
    let stun = probe_nat(&sock).await;
    let my_candidates = build_candidates(lan_ip, actual_port, &stun);
    let peer_id = format!("host-{}", actual_port);

    {
        let mut st = shared.lock().unwrap();
        st.host_running = true;
        st.nat_type = stun.nat_type;
        st.public_addr = stun.primary_public;
        st.lan_ip = lan_ip.map(|i| i.to_string());
        st.log(format!(
            "Host ACTIVE on UDP :{actual_port} | LAN={:?} | STUN={:?} ({:?})",
            lan_ip, stun.primary_public, stun.nat_type
        ));
    }

    // 1. Spawn LAN Advertiser (<1ms discovery on home Wi-Fi for Xiaomi 11T & Laptop)
    let beacon = LanBeacon::new(
        peer_id.clone(),
        display_name.clone(),
        actual_port,
        gpu.adapter_name.clone(),
        gpu.supports_hevc_10bit,
        gpu.supports_hevc_444,
    );
    let lan_task = tokio::spawn(async move {
        let _ = run_lan_advertiser(beacon).await;
    });

    // 2. Optional Signaling Server Registration for Zero-VPN WAN access
    let mut sig_task = None;
    if let Some(url) = signaling_url.filter(|u| !u.trim().is_empty()) {
        let shared_sig = Arc::clone(&shared);
        let secret_sig = shared_secret.clone();
        let name_sig = display_name.clone();
        let pid_sig = peer_id.clone();
        let caps = gpu.to_host_capabilities(1920, 1080, 120);
        let cands = my_candidates.clone();
        let nat = stun.nat_type;
        sig_task = Some(tokio::spawn(async move {
            match SignalingClient::connect(&url).await {
                Ok(mut client) => {
                    let _ = client
                        .send(&ClientToSignal::Authenticate {
                            account_token: secret_sig,
                            peer_id: pid_sig.clone(),
                            display_name: name_sig.clone(),
                            is_host: true,
                        })
                        .await;
                    let _ = client
                        .send(&ClientToSignal::PublishHost {
                            record: HostRecord {
                                peer_id: pid_sig,
                                display_name: name_sig,
                                os: "Windows".into(),
                                online: true,
                                nat_type: nat,
                                capabilities: caps,
                                candidates: cands.clone(),
                            },
                        })
                        .await;
                    shared_sig
                        .lock()
                        .unwrap()
                        .log(format!("Registered with WAN Signaling Server: {url}"));

                    while let Ok(msg) = client.recv().await {
                        if let SignalToClient::IncomingSession {
                            session_id,
                            client_peer_id,
                            client_name,
                            ..
                        } = msg
                        {
                            shared_sig.lock().unwrap().log(format!(
                                "Incoming WAN session #{session_id} from '{client_name}' ({client_peer_id})"
                            ));
                            let _ = client
                                .send(&ClientToSignal::AcceptSession {
                                    session_id,
                                    target_client_id: client_peer_id,
                                    host_nat: nat,
                                    host_candidates: cands.clone(),
                                })
                                .await;
                        }
                    }
                }
                Err(e) => {
                    shared_sig
                        .lock()
                        .unwrap()
                        .log(format!("Signaling offline ({e}); LAN mode still active."));
                }
            }
        }));
    }

    // 3. Wait for direct LAN or P2P handshake packet on our UDP socket
    let mut probe_buf = [0u8; 2048];
    let mut temp_cipher =
        rustsec_protocol::crypto::SessionCipher::from_shared_secret(&shared_secret, 1, PeerRole::Host);

    let mut active_client: Option<(SocketAddr, PathKind)> = None;
    while active_client.is_none() {
        tokio::select! {
            _ = stop_rx.recv() => {
                lan_task.abort();
                if let Some(t) = sig_task { t.abort(); }
                shared.lock().unwrap().host_running = false;
                return Ok(());
            }
            Ok((n, src)) = sock.recv_from(&mut probe_buf) => {
                if let Ok((hdr, payload)) = temp_cipher.open_packet(&probe_buf[..n]) {
                    if hdr.packet_type == rustsec_protocol::packet::PacketType::PunchProbe {
                        let ack_hdr = rustsec_protocol::packet::PacketHeader::new(
                            rustsec_protocol::packet::PacketType::PunchAck,
                            0,
                            hdr.session_id,
                            hdr.seq + 1,
                            now_us_u32(),
                            0,
                        );
                        if let Ok(wire) = temp_cipher.seal_packet(ack_hdr, &payload) {
                            let _ = sock.send_to(&wire, src).await;
                        }
                        let path = match src.ip() {
                            std::net::IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() => PathKind::DirectLan,
                            std::net::IpAddr::V6(_) => PathKind::DirectP2pV6,
                            _ => PathKind::DirectP2pV4,
                        };
                        active_client = Some((src, path));
                    }
                }
            }
        }
    }

    let (client_addr, path_kind) = active_client.unwrap();
    {
        let mut st = shared.lock().unwrap();
        st.log(format!("Client connected via {path_kind} ({client_addr})! Starting live DXGI stream..."));
        st.hud.connected = true;
        st.hud.path_label = path_kind.to_string();
        st.hud.remote_addr = client_addr.to_string();
    }

    let mut transport = RustsecTransport::new(
        Arc::clone(&sock),
        client_addr,
        path_kind,
        1,
        &shared_secret,
        PeerRole::Host,
        mode,
    );

    let profile = StreamProfile::for_mode(mode);
    let mut injector = WindowsInputInjector::new();

    #[cfg(windows)]
    let mut capturer = rustsec_capture::dxgi::DxgiCapturer::new(0).ok();

    let mut frame_id = 0u32;
    let mut last_hash = [0u8; 32];
    let frame_period = Duration::from_millis((1000 / profile.target_fps.min(60)).max(16) as u64);
    let mut ticker = tokio::time::interval(frame_period);
    let mut fps_counter = 0u32;
    let mut fps_window = Instant::now();

    loop {
        tokio::select! {
            _ = stop_rx.recv() => {
                break;
            }
            _ = ticker.tick() => {
                #[cfg(windows)]
                if let Some(cap) = capturer.as_mut() {
                    let downscale = profile.preview_downscale.max(3);
                    if let Ok(Some(frame)) = cap.capture_rgba(8, downscale) {
                        let fp = frame_fingerprint(&frame.rgba);
                        // In Work444 mode skip static frames to save WAN bandwidth!
                        if mode == StreamMode::Work444 && fp == last_hash && frame_id > 0 {
                            continue;
                        }
                        last_hash = fp;

                        let compressed = encode_rgba_lz4(&frame.rgba);
                        // Keep within single FEC block budget (~200 KB)
                        if compressed.len() < 195_000 {
                            frame_id = frame_id.wrapping_add(1);
                            let _ = transport.send_video_frame(
                                frame_id,
                                VideoCodec::RawBgraScaledLz4,
                                frame.width as u16,
                                frame.height as u16,
                                true,
                                &compressed,
                            ).await;
                            fps_counter += 1;

                            if fps_window.elapsed() >= Duration::from_millis(500) {
                                let fps = fps_counter as f32 / fps_window.elapsed().as_secs_f32();
                                fps_counter = 0;
                                fps_window = Instant::now();
                                let tel = transport.telemetry();
                                let mut st = shared.lock().unwrap();
                                st.hud.fps = fps;
                                st.hud.rtt_ms = tel.congestion.rtt_ms;
                                st.hud.bitrate_kbps = tel.congestion.target_bitrate_kbps;
                                st.hud.loss_percent = tel.congestion.loss_percent;
                                st.hud.fec_percent = tel.congestion.fec_ratio * 100.0;
                                st.hud.capture_or_decode_ms = frame.capture_us as f32 / 1000.0;
                            }
                        }
                    }
                }
            }
            Ok(Some(ev)) = transport.recv_event() => {
                match ev {
                    ReceivedEvent::InputMouse(m) => injector.inject_mouse(&m),
                    ReceivedEvent::InputKey(k) => injector.inject_key(&k),
                    ReceivedEvent::InputGamepad(g) => injector.inject_gamepad(&g),
                    ReceivedEvent::AckFeedback(_) | ReceivedEvent::KeepAlive => {}
                    _ => {}
                }
            }
        }
    }

    lan_task.abort();
    if let Some(t) = sig_task {
        t.abort();
    }
    let mut st = shared.lock().unwrap();
    st.host_running = false;
    st.hud.connected = false;
    st.log("Host stopped.");
    Ok(())
}

/// Connects Client directly to a Host address (LAN or WAN P2P candidate) with zero VPN.
pub async fn run_client_session(
    target_addr: SocketAddr,
    shared_secret: String,
    mode: StreamMode,
    shared: Arc<Mutex<SharedStreamState>>,
    mut input_rx: mpsc::Receiver<OutgoingInput>,
) -> Result<()> {
    let sock = Arc::new(UdpSocket::bind("0.0.0.0:0").await?);
    {
        let mut st = shared.lock().unwrap();
        st.client_running = true;
        st.log(format!("Punching encrypted UDP link to {target_addr}..."));
    }

    let cands = vec![EndpointCandidate {
        kind: match target_addr.ip() {
            std::net::IpAddr::V4(v4) if v4.is_private() || v4.is_loopback() => CandidateKind::LanV4,
            std::net::IpAddr::V6(_) => CandidateKind::WanV6,
            _ => CandidateKind::StunV4,
        },
        addr: target_addr,
        priority: 1000,
    }];

    let outcome = establish_p2p_path(
        &sock,
        1,
        &shared_secret,
        PeerRole::Client,
        &cands,
        None,
        Duration::from_secs(5),
    )
    .await?;

    {
        let mut st = shared.lock().unwrap();
        st.hud.connected = true;
        st.hud.path_label = outcome.path_kind.to_string();
        st.hud.remote_addr = outcome.remote_addr.to_string();
        st.hud.rtt_ms = outcome.rtt_ms;
        st.log(format!(
            "Connected via {} ({}) — initial RTT {:.2} ms",
            outcome.path_kind, outcome.remote_addr, outcome.rtt_ms
        ));
    }

    let mut transport = RustsecTransport::new(
        sock,
        outcome.remote_addr,
        outcome.path_kind,
        1,
        &shared_secret,
        PeerRole::Client,
        mode,
    );

    let mut ack_interval = tokio::time::interval(Duration::from_millis(120));
    let mut last_sender_ts = 0u32;
    let mut last_decode_us = 0u32;
    let mut frames_in_window = 0u32;
    let mut fps_window = Instant::now();
    let mut current_fps = 0.0f32;

    loop {
        tokio::select! {
            Some(inp) = input_rx.recv() => {
                match inp {
                    OutgoingInput::Mouse(m) => { let _ = transport.send_input_mouse(&m).await; }
                    OutgoingInput::Key(k) => { let _ = transport.send_input_key(&k).await; }
                    OutgoingInput::Disconnect => break,
                }
            }
            _ = ack_interval.tick() => {
                let ack = AckFeedback {
                    highest_seq: 0,
                    echoed_send_ts_us: last_sender_ts,
                    receiver_ts_us: now_us_u32(),
                    loss_permille: transport.estimated_loss_permille(),
                    jitter_us: 0,
                    decode_us: last_decode_us,
                    recv_fps_x10: (current_fps * 10.0) as u16,
                };
                let _ = transport.send_ack_feedback(&ack).await;
            }
            Ok(Some(ev)) = transport.recv_event() => {
                if let ReceivedEvent::VideoFrame { frame, sender_ts_us, .. } = ev {
                    last_sender_ts = sender_ts_us;
                    let dec_start = Instant::now();
                    if let Ok(rgba) = decode_rgba_lz4(&frame.data) {
                        last_decode_us = dec_start.elapsed().as_micros() as u32;
                        frames_in_window += 1;
                        if fps_window.elapsed() >= Duration::from_millis(500) {
                            current_fps = frames_in_window as f32 / fps_window.elapsed().as_secs_f32();
                            frames_in_window = 0;
                            fps_window = Instant::now();
                        }
                        let tel = transport.telemetry();
                        let mut st = shared.lock().unwrap();
                        st.latest_frame = Some(DecodedRemoteFrame {
                            width: frame.width as usize,
                            height: frame.height as usize,
                            rgba,
                            frame_id: frame.frame_id,
                        });
                        st.hud.fps = current_fps;
                        st.hud.capture_or_decode_ms = last_decode_us as f32 / 1000.0;
                        st.hud.loss_percent = transport.estimated_loss_permille() as f32 / 10.0;
                        st.hud.fec_recoveries = tel.fec_recoveries;
                    }
                }
            }
        }
    }

    let mut st = shared.lock().unwrap();
    st.client_running = false;
    st.hud.connected = false;
    st.log("Disconnected from host.");
    Ok(())
}

pub async fn run_headless_host(
    name: String,
    port: u16,
    secret: String,
    signaling: Option<String>,
) -> Result<()> {
    let shared = Arc::new(Mutex::new(SharedStreamState::default()));
    let (_tx, rx) = mpsc::channel(1);
    info!("Starting headless Rustsec Host '{name}' on UDP :{port}...");
    run_host_service(name, port, secret, StreamMode::GameLan, signaling, shared, rx).await
}

pub async fn run_headless_client_test(addr: String, secret: String) -> Result<()> {
    let target: SocketAddr = addr
        .parse()
        .map_err(|e| anyhow!("invalid host address '{addr}': {e}"))?;
    let shared = Arc::new(Mutex::new(SharedStreamState::default()));
    let (_tx, rx) = mpsc::channel(8);
    info!("Connecting Rustsec Client to {target}...");
    run_client_session(target, secret, StreamMode::GameLan, shared, rx).await
}
