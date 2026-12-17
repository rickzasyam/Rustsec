use anyhow::{anyhow, Result};
use rustsec_capture::codec::decode_rgba_lz4;
use rustsec_capture::input::WindowsInputInjector;
use rustsec_capture::nvenc::{probe_gpu_and_nvenc, GpuHardwareReport};
use rustsec_capture::profile::StreamProfile;
use rustsec_net::lan::{detect_local_lan_ipv4, run_lan_advertiser, LanBeacon};
use rustsec_net::now_us_u32;
use rustsec_net::punch::{
    establish_p2p_birthday_client, establish_p2p_path, establish_p2p_path_for_nat,
    establish_wss_relay_path, PathKind, WssRelayLink,
};
use rustsec_net::signaling_client::SignalingClient;
use rustsec_net::stun::{build_candidates, probe_nat};
use rustsec_net::transport::{ReceivedEvent, RustsecTransport};
use rustsec_protocol::audio::{decode_stereo_adpcm, encode_stereo_adpcm, is_silent_pcm};
use rustsec_protocol::crypto::PeerRole;
use rustsec_protocol::packet::{
    AckFeedback, InputKeyEvent, InputMouseEvent, StreamMode, VideoCodec,
};
use rustsec_protocol::signaling::{
    CandidateKind, ClientToSignal, EndpointCandidate, HostRecord, NatType, SignalToClient,
};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tracing::info;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum CodecPreference {
    /// Automatically chooses H.264 Hardware DXVA on Intel/AMD laptops & HEVC on NVIDIA RTX/GTX GPUs.
    Auto,
    /// Forces H.264 (guaranteed 1-2ms hardware QuickSync DXVA on all Intel laptops!).
    H264,
    /// Forces HEVC (higher compression efficiency on NVIDIA NVDEC / Xiaomi 11T).
    Hevc,
}

impl Default for CodecPreference {
    fn default() -> Self {
        Self::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ResolutionPreset {
    /// Parsec default: switches Host Windows display to match Client's exact native resolution & restores on disconnect!
    UseClient,
    /// Keeps Host PC's native display resolution untouched (e.g. 2560x1440).
    KeepHost,
    /// Explicit resolution preset `(width, height)` (e.g. 1920x1080, 2400x1080 20:9, 1600x900, 1280x720).
    Fixed(u16, u16),
}

impl Default for ResolutionPreset {
    fn default() -> Self {
        Self::UseClient
    }
}

impl ResolutionPreset {
    pub fn resolve_dims(self) -> (u16, u16) {
        match self {
            Self::UseClient => {
                let (w, h) = rustsec_capture::display::primary_screen_resolution();
                (w.clamp(640, 3840) as u16, h.clamp(480, 2160) as u16)
            }
            Self::KeepHost => (0, 0),
            Self::Fixed(w, h) => (w, h),
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::UseClient => {
                let (w, h) = rustsec_capture::display::primary_screen_resolution();
                format!("Use Client Resolution ({w}x{h})")
            }
            Self::KeepHost => "Keep Host Resolution".into(),
            Self::Fixed(w, h) => format!("{w}x{h}"),
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct ClientVideoPrefs {
    pub codec_pref: CodecPreference,
    pub max_bitrate_kbps: u32,
    pub res_preset: ResolutionPreset,
    pub lock_bitrate: bool,
    pub constant_fps: bool,
}

impl Default for ClientVideoPrefs {
    fn default() -> Self {
        Self {
            codec_pref: CodecPreference::Auto,
            max_bitrate_kbps: 10_000,
            res_preset: ResolutionPreset::UseClient,
            lock_bitrate: false,
            constant_fps: false,
        }
    }
}

fn parse_json_u32_field(json: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

fn parse_json_bool_field(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{key}\":");
    let start = json.find(&needle)? + needle.len();
    let rest = json[start..].trim_start();
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

struct ClipboardImageReassembler {
    transfer_id: u32,
    total_chunks: usize,
    chunks: Vec<Option<Vec<u8>>>,
    received: usize,
    started_at: Instant,
}

impl ClipboardImageReassembler {
    fn new() -> Self {
        Self {
            transfer_id: 0,
            total_chunks: 0,
            chunks: Vec::new(),
            received: 0,
            started_at: Instant::now(),
        }
    }

    fn push_chunk(&mut self, body: &[u8]) -> Option<Vec<u8>> {
        if body.len() < 8 {
            return None;
        }
        let tid = u32::from_be_bytes([body[0], body[1], body[2], body[3]]);
        let idx = u16::from_be_bytes([body[4], body[5]]) as usize;
        let total = u16::from_be_bytes([body[6], body[7]]) as usize;
        if total == 0 || total > 4096 || idx >= total {
            return None;
        }
        if tid != self.transfer_id
            || total != self.total_chunks
            || self.started_at.elapsed() > Duration::from_secs(12)
        {
            self.transfer_id = tid;
            self.total_chunks = total;
            self.chunks = vec![None; total];
            self.received = 0;
            self.started_at = Instant::now();
        }
        if self.chunks[idx].is_none() {
            self.chunks[idx] = Some(body[8..].to_vec());
            self.received += 1;
        }
        if self.received == self.total_chunks {
            let total_len: usize = self
                .chunks
                .iter()
                .map(|c| c.as_ref().map(|v| v.len()).unwrap_or(0))
                .sum();
            let mut compressed = Vec::with_capacity(total_len);
            for c in self.chunks.drain(..) {
                if let Some(part) = c {
                    compressed.extend_from_slice(&part);
                }
            }
            self.total_chunks = 0;
            self.received = 0;
            if let Ok(dib) = lz4_flex::decompress_size_prepended(&compressed) {
                if dib.len() >= 40 && dib.len() <= 24_000_000 {
                    return Some(dib);
                }
            }
        }
        None
    }
}

fn hash_clipboard_content(content: &rustsec_capture::clipboard::ClipboardContent) -> [u8; 32] {
    match content {
        rustsec_capture::clipboard::ClipboardContent::Text(s) => {
            let mut h = blake3::Hasher::new();
            h.update(b"T:");
            h.update(s.as_bytes());
            *h.finalize().as_bytes()
        }
        rustsec_capture::clipboard::ClipboardContent::ImageDib(b) => {
            let mut h = blake3::Hasher::new();
            h.update(b"I:");
            h.update(b);
            *h.finalize().as_bytes()
        }
    }
}

fn hash_clipboard_text(s: &str) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"T:");
    h.update(s.as_bytes());
    *h.finalize().as_bytes()
}

fn hash_clipboard_dib(b: &[u8]) -> [u8; 32] {
    let mut h = blake3::Hasher::new();
    h.update(b"I:");
    h.update(b);
    *h.finalize().as_bytes()
}

async fn send_clipboard_content(
    transport: &mut RustsecTransport,
    content: &rustsec_capture::clipboard::ClipboardContent,
    transfer_counter: &mut u32,
) -> Result<()> {
    match content {
        rustsec_capture::clipboard::ClipboardContent::Text(txt) => {
            let limit = if transport.is_wss_relay() {
                48_000
            } else {
                1_150
            };
            let mut end = txt.len().min(limit);
            while end > 0 && !txt.is_char_boundary(end) {
                end -= 1;
            }
            if end == 0 {
                return Ok(());
            }
            let mut pkt = Vec::with_capacity(1 + end);
            pkt.push(3u8);
            pkt.extend_from_slice(&txt.as_bytes()[..end]);
            transport.send_bridge_payload(&pkt).await?;
        }
        rustsec_capture::clipboard::ClipboardContent::ImageDib(dib) => {
            let compressed = lz4_flex::compress_prepend_size(dib);
            if compressed.is_empty() || compressed.len() > 4_000_000 {
                return Ok(());
            }
            let chunk_size = if transport.is_wss_relay() {
                44_000
            } else {
                1_100
            };
            let total_chunks = compressed.len().div_ceil(chunk_size);
            if total_chunks == 0 || total_chunks > 4096 {
                return Ok(());
            }
            *transfer_counter = transfer_counter.wrapping_add(1).max(1);
            let tid = *transfer_counter;
            let is_udp = !transport.is_wss_relay();
            for (idx, chunk) in compressed.chunks(chunk_size).enumerate() {
                let mut pkt = Vec::with_capacity(9 + chunk.len());
                pkt.push(6u8);
                pkt.extend_from_slice(&tid.to_be_bytes());
                pkt.extend_from_slice(&(idx as u16).to_be_bytes());
                pkt.extend_from_slice(&(total_chunks as u16).to_be_bytes());
                pkt.extend_from_slice(chunk);
                transport.send_bridge_payload(&pkt).await?;
                if is_udp && (idx + 1) % 8 == 0 {
                    tokio::time::sleep(Duration::from_micros(120)).await;
                }
            }
        }
    }
    Ok(())
}

fn resolve_codec_request(pref: CodecPreference, gpu: Option<&GpuHardwareReport>) -> &'static str {
    match pref {
        CodecPreference::H264 => "h264",
        CodecPreference::Hevc => "hevc",
        CodecPreference::Auto => {
            let is_nvidia = gpu
                .map(|g| {
                    let n = g.adapter_name.to_lowercase();
                    n.contains("nvidia") || n.contains("rtx") || n.contains("gtx")
                })
                .unwrap_or(false);
            if is_nvidia {
                "hevc"
            } else {
                // Intel UHD / Iris / AMD iGPU laptops: H.264 is 100% built-in hardware DXVA (~1-2ms, never CPU fallback!)
                "h264"
            }
        }
    }
}

fn append_live_perf_log(line: &str) {
    use std::io::Write;
    let Ok(base) = std::env::var("APPDATA").or_else(|_| std::env::var("HOME")) else {
        return;
    };
    let dir = std::path::PathBuf::from(base).join("Rustsec");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("perf-live.log");
    // Rotate cleanly if log exceeds 256 KB
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > 256 * 1024 {
            let _ = std::fs::write(&path, "");
        }
    }
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "[{ts}] {line}");
    }
}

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
    pub codec_label: String,
    pub resolution_label: String,
    pub audio_active: bool,
    pub remote_addr: String,
    pub rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub queuing_delay_ms: f32,
    pub capture_or_decode_ms: f32,
    pub max_decode_ms: f32,
    pub bitrate_kbps: u32,
    pub avg_frame_kb: f32,
    pub loss_percent: f32,
    pub fec_percent: f32,
    pub fps: f32,
    pub rx_fps: f32,
    pub frames_ok: u64,
    pub frames_dropped: u64,
    pub dec_queue_drops: u64,
    pub fec_recoveries: u64,
}

impl Default for LiveHudStats {
    fn default() -> Self {
        Self {
            connected: false,
            path_label: "Disconnected".into(),
            codec_label: "-".into(),
            resolution_label: "-".into(),
            audio_active: false,
            remote_addr: "-".into(),
            rtt_ms: 0.0,
            min_rtt_ms: 0.0,
            queuing_delay_ms: 0.0,
            capture_or_decode_ms: 0.0,
            max_decode_ms: 0.0,
            bitrate_kbps: 0,
            avg_frame_kb: 0.0,
            loss_percent: 0.0,
            fec_percent: 0.0,
            fps: 0.0,
            rx_fps: 0.0,
            frames_ok: 0,
            frames_dropped: 0,
            dec_queue_drops: 0,
            fec_recoveries: 0,
        }
    }
}

pub struct SharedStreamState {
    pub latest_frame: Option<DecodedRemoteFrame>,
    pub spare_rgba_buf: Option<Vec<u8>>,
    pub hud: LiveHudStats,
    pub status_log: Vec<String>,
    pub host_running: bool,
    pub client_running: bool,
    pub reconnecting: bool,
    pub reconnect_status: String,
    pub nat_type: NatType,
    pub public_addr: Option<SocketAddr>,
    pub lan_ip: Option<String>,
    pub gpu: Option<GpuHardwareReport>,
}

impl Default for SharedStreamState {
    fn default() -> Self {
        Self {
            latest_frame: None,
            spare_rgba_buf: None,
            hud: LiveHudStats::default(),
            status_log: vec![
                "Rustsec ready (Zero-Copy NVENC + DXVA GPU Decode + WASAPI 10ms Audio + ViGEmBus)."
                    .into(),
            ],
            host_running: false,
            client_running: false,
            reconnecting: false,
            reconnect_status: String::new(),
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

    /// Generates a structured, copy-pasteable Performance & Network Diagnostic Report
    /// for pinpoint debugging of lag, visual noise, decoder GPU/CPU mode, and NAT traversal.
    pub fn build_perf_report(&self, app_version: &str, mode: StreamMode) -> String {
        let gpu_info = self
            .gpu
            .as_ref()
            .map(|g| {
                format!(
                    "{} ({} MiB VRAM, NVENC v{}.{}, HEVC10={}, HEVC444={})",
                    g.adapter_name,
                    g.dedicated_vram_mb,
                    g.nvenc_api_major,
                    g.nvenc_api_minor,
                    g.supports_hevc_10bit,
                    g.supports_hevc_444
                )
            })
            .unwrap_or_else(|| "Unknown GPU".into());
        let h = &self.hud;
        let role = if self.host_running && self.client_running {
            "Host + Client"
        } else if self.host_running {
            "Host"
        } else if self.client_running {
            "Client"
        } else {
            "Idle"
        };

        let mut out = String::new();
        out.push_str(&format!("=== RUSTSEC PERF REPORT (v{app_version}) ===\n"));
        out.push_str(&format!("Role / Profile  : {role} | {mode:?}\n"));
        out.push_str(&format!("GPU Adapter     : {gpu_info}\n"));
        out.push_str(&format!(
            "Network / NAT   : LAN={} | Public={:?} | NAT={:?}\n",
            self.lan_ip.as_deref().unwrap_or("-"),
            self.public_addr,
            self.nat_type
        ));
        out.push_str(&format!(
            "Active Link     : connected={} | path={} | remote={}\n",
            h.connected, h.path_label, h.remote_addr
        ));
        out.push_str(&format!(
            "Video Pipeline  : codec={} | res={} | bitrate={} kbps | avg_frame={:.1} KB\n",
            h.codec_label, h.resolution_label, h.bitrate_kbps, h.avg_frame_kb
        ));
        out.push_str(&format!(
            "Frame Timing    : dec/enc={:.2} ms (max {:.2} ms) | rx_fps={:.1} | out_fps={:.1}\n",
            h.capture_or_decode_ms, h.max_decode_ms, h.rx_fps, h.fps
        ));
        out.push_str(&format!(
            "Network Health  : rtt={:.1} ms (min {:.1} ms, queue {:.1} ms) | loss={:.2}% | fec={:.0}%\n",
            h.rtt_ms, h.min_rtt_ms, h.queuing_delay_ms, h.loss_percent, h.fec_percent
        ));
        out.push_str(&format!(
            "Packet Counters : frames_ok={} | net_dropped={} | dec_queue_drops={} | fec_recov={} | audio={}\n",
            h.frames_ok, h.frames_dropped, h.dec_queue_drops, h.fec_recoveries, h.audio_active
        ));
        out.push_str("--- Recent Events ---\n");
        let start = self.status_log.len().saturating_sub(25);
        for line in &self.status_log[start..] {
            out.push_str(line);
            out.push('\n');
        }
        out
    }
}

#[derive(Debug, Clone)]
pub enum OutgoingInput {
    Mouse(InputMouseEvent),
    Key(InputKeyEvent),
    SetAudioEnabled(bool),
    SetClipboardSync(bool),
    FlushClipboardNow,
    SetMaxBitrateKbps(u32),
    SetResolution(ResolutionPreset),
    SetLockBitrate(bool),
    SetConstantFps(bool),
    SetCodec(CodecPreference),
    SwitchMonitor,
    Disconnect,
}

struct EncodedVideoPacket {
    frame_id: u32,
    codec: VideoCodec,
    width: u16,
    height: u16,
    is_keyframe: bool,
    encode_us: u32,
    bitrate_kbps: u32,
    data: Vec<u8>,
}

struct IncomingEncodedFrame {
    frame_id: u32,
    codec: VideoCodec,
    width: u16,
    height: u16,
    data: Vec<u8>,
}

/// Queries the Signaling Server for online remote WAN PCs registered under `account_token`.
pub async fn fetch_wan_hosts(signaling_url: &str, account_token: &str) -> Result<Vec<HostRecord>> {
    let mut client = SignalingClient::connect(signaling_url).await?;
    let peer_id = format!("browser-{}", rand::random::<u32>());
    client
        .send(&ClientToSignal::Authenticate {
            account_token: account_token.to_string(),
            peer_id,
            display_name: "Rustsec-Client".into(),
            is_host: false,
        })
        .await?;
    let _ = client.recv().await?;
    client.send(&ClientToSignal::ListHosts).await?;
    match client.recv().await? {
        SignalToClient::HostList { hosts } => Ok(hosts),
        SignalToClient::Error { message } => Err(anyhow!("signaling error: {message}")),
        other => Err(anyhow!("unexpected signaling reply: {other:?}")),
    }
}

/// Generates a stable, per-machine peer ID based on the OS computer hostname + UDP port.
/// Prevents collisions when two PCs share the same display name under one account.
pub fn machine_peer_id(port: u16) -> String {
    let raw = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "rustsec-pc".into());
    let slug: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = slug.trim_matches('-');
    let id_part = if trimmed.is_empty() { "pc" } else { trimmed };
    format!("host-{id_part}-{port}")
}

/// Runs a Host session bound to `port`, advertising on LAN (<1ms) and optionally registering on Signaling Server.
/// Spawns dedicated OS threads for:
/// 1) Zero-Copy D3D11 DXGI + GPU BGRA->NV12 + Hardware NVENC MFT
/// 2) 10ms WASAPI Loopback System Audio + Stereo 48kHz IMA-ADPCM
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
    let sock = {
        let mut last_err = None;
        let mut bound = None;
        for attempt in 0..8 {
            match rustsec_net::bind_streaming_udp(&format!("0.0.0.0:{port}")) {
                Ok(s) => {
                    bound = Some(Arc::new(s));
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if attempt < 7 {
                        tokio::time::sleep(Duration::from_millis(120)).await;
                    }
                }
            }
        }
        bound.ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("failed to bind UDP :{port}")))?
    };
    let actual_port = sock.local_addr()?.port();
    let lan_ip = detect_local_lan_ipv4();
    let stun = probe_nat(&sock).await;
    let my_candidates = build_candidates(lan_ip, actual_port, &stun);
    let peer_id = machine_peer_id(actual_port);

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

    // Incoming WAN signaling trigger channel -> initiates Birthday-Paradox / concurrent UDP hole-punching!
    let (wan_punch_tx, mut wan_punch_rx) =
        mpsc::channel::<(u32, Vec<EndpointCandidate>, NatType, Option<SocketAddr>)>(4);

    let active_sig_url = signaling_url.filter(|u| !u.trim().is_empty());
    let mut sig_task = None;
    if let Some(url) = active_sig_url.clone() {
        let shared_sig = Arc::clone(&shared);
        let secret_sig = shared_secret.clone();
        let name_sig = display_name.clone();
        let pid_sig = peer_id.clone();
        let caps = gpu.to_host_capabilities(1920, 1080, 120);
        let cands = my_candidates.clone();
        let nat = stun.nat_type;
        sig_task = Some(tokio::spawn(async move {
            let mut logged_offline = false;
            loop {
                match SignalingClient::connect(&url).await {
                    Ok(mut client) => {
                        logged_offline = false;
                        let _ = client
                            .send(&ClientToSignal::Authenticate {
                                account_token: secret_sig.clone(),
                                peer_id: pid_sig.clone(),
                                display_name: name_sig.clone(),
                                is_host: true,
                            })
                            .await;
                        let mut relay_addr = None;
                        if let Ok(SignalToClient::Authenticated {
                            relay_addr: r, ..
                        }) = client.recv().await
                        {
                            relay_addr = r;
                        }
                        let _ = client
                            .send(&ClientToSignal::PublishHost {
                                record: HostRecord {
                                    peer_id: pid_sig.clone(),
                                    display_name: name_sig.clone(),
                                    os: "Windows".into(),
                                    online: true,
                                    nat_type: nat,
                                    capabilities: caps.clone(),
                                    candidates: cands.clone(),
                                },
                            })
                            .await;
                        shared_sig
                            .lock()
                            .unwrap()
                            .log(format!("Registered with WAN Signaling Server: {url}"));

                        let mut hb = tokio::time::interval(Duration::from_secs(25));
                        loop {
                            tokio::select! {
                                _ = hb.tick() => {
                                    if client.send(&ClientToSignal::Heartbeat).await.is_err() {
                                        shared_sig.lock().unwrap().log("Signaling heartbeat lost — reconnecting in 5s...");
                                        break;
                                    }
                                }
                                res = client.recv() => {
                                    let Ok(msg) = res else {
                                        shared_sig.lock().unwrap().log("Signaling websocket closed — reconnecting in 5s...");
                                        break;
                                    };
                                    if let SignalToClient::IncomingSession {
                                        session_id,
                                        client_peer_id,
                                        client_name,
                                        client_nat,
                                        client_candidates,
                                        ..
                                    } = msg
                                    {
                                        shared_sig.lock().unwrap().log(format!(
                                            "Incoming WAN session #{session_id} from '{client_name}' ({client_peer_id}, {client_nat:?}) — starting Direct UDP hole-punch..."
                                        ));
                                        let _ = client
                                            .send(&ClientToSignal::AcceptSession {
                                                session_id,
                                                target_client_id: client_peer_id,
                                                host_nat: nat,
                                                host_candidates: cands.clone(),
                                            })
                                            .await;
                                        let _ = wan_punch_tx.try_send((
                                            session_id,
                                            client_candidates,
                                            client_nat,
                                            relay_addr,
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    Err(e) => {
                        if !logged_offline {
                            shared_sig.lock().unwrap().log(format!(
                                "Signaling offline ({e}); LAN mode still active — retrying every 5s..."
                            ));
                            logged_offline = true;
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }));
    }

    enum ActiveHostLink {
        Udp {
            addr: SocketAddr,
            path: PathKind,
            sid: u32,
        },
        Wss {
            link: WssRelayLink,
            sid: u32,
            rtt_ms: f32,
        },
    }

    // Persistent Host Accept Loop: seamlessly handles repeated connects, Wi-Fi roaming & instant preemption!
    // Keeps HostDisplayManager alive across Wi-Fi preemption so monitor never blinks on roaming, and restores on disconnect/Drop!
    let host_display_mgr = Arc::new(Mutex::new(
        rustsec_capture::display::HostDisplayManager::new(),
    ));
    let mut pending_next_session: Option<(u32, Vec<EndpointCandidate>, NatType, Option<SocketAddr>)> =
        None;
    'host_outer: loop {
        let mut probe_buf = [0u8; 2048];
        let mut active_client: Option<ActiveHostLink> = None;
        let mut nat_keepalive = tokio::time::interval(Duration::from_secs(25));
        nat_keepalive.tick().await; // consume immediate first tick

        while active_client.is_none() {
            let incoming_wan = if let Some(preempted) = pending_next_session.take() {
                Some(preempted)
            } else {
                tokio::select! {
                    _ = stop_rx.recv() => {
                        break 'host_outer;
                    }
                    _ = nat_keepalive.tick() => {
                        // Keep home router's EasyCone NAT pinhole for this UDP socket warm 24/7!
                        let _ = rustsec_net::stun::stun_query(&sock, "stun.l.google.com:19302", 800).await;
                        None
                    }
                    Some(req) = wan_punch_rx.recv() => {
                        Some(req)
                    }
                    Ok((n, src)) = sock.recv_from(&mut probe_buf) => {
                        // Use fresh cipher per handshake check so reconnecting clients with fresh seq are always accepted!
                        if let Ok(raw_hdr) = rustsec_protocol::packet::PacketHeader::decode(&probe_buf[..n]) {
                            let temp_cipher = rustsec_protocol::crypto::SessionCipher::from_shared_secret(
                                &shared_secret,
                                raw_hdr.session_id,
                                PeerRole::Host,
                            );
                            if let Ok((hdr, payload)) = temp_cipher.open_packet_stateless(&probe_buf[..n]) {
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
                                    active_client = Some(ActiveHostLink::Udp {
                                        addr: src,
                                        path,
                                        sid: hdr.session_id,
                                    });
                                }
                            }
                        }
                        None
                    }
                }
            };

            if let Some((sid, remote_cands, client_nat, relay)) = incoming_wan {
                match establish_p2p_path_for_nat(
                    &sock,
                    sid,
                    &shared_secret,
                    PeerRole::Host,
                    &remote_cands,
                    client_nat,
                    relay,
                    Duration::from_millis(2800),
                )
                .await
                {
                    Ok(outcome) => {
                        active_client = Some(ActiveHostLink::Udp {
                            addr: outcome.remote_addr,
                            path: outcome.path_kind,
                            sid,
                        });
                    }
                    Err(e) => {
                        if relay.is_none() {
                            if let Some(sig_url) = active_sig_url.as_deref() {
                                shared.lock().unwrap().log(format!(
                                    "Session #{sid}: Direct UDP blocked ({e}) — switching to Encrypted WSS Relay..."
                                ));
                                match SignalingClient::connect(sig_url).await {
                                    Ok(mut rsig) => {
                                        let _ = rsig
                                            .send(&ClientToSignal::Authenticate {
                                                account_token: shared_secret.clone(),
                                                peer_id: format!("relay-h-{sid}"),
                                                display_name: display_name.clone(),
                                                is_host: false,
                                            })
                                            .await;
                                        let _ = rsig.recv().await;
                                        let (wtx, wrx) = rsig.into_binary_relay_channels();
                                        let mut link = WssRelayLink { tx: wtx, rx: wrx };
                                        match establish_wss_relay_path(
                                            &mut link,
                                            sid,
                                            &shared_secret,
                                            PeerRole::Host,
                                            Duration::from_secs(6),
                                        )
                                        .await
                                        {
                                            Ok(rtt_ms) => {
                                                active_client = Some(ActiveHostLink::Wss {
                                                    link,
                                                    sid,
                                                    rtt_ms,
                                                });
                                            }
                                            Err(e2) => {
                                                shared.lock().unwrap().log(format!(
                                                    "Session #{sid}: WSS Relay fallback failed ({e2})"
                                                ));
                                            }
                                        }
                                    }
                                    Err(e2) => {
                                        shared.lock().unwrap().log(format!(
                                            "Session #{sid}: WSS Relay connect failed ({e2})"
                                        ));
                                    }
                                }
                            }
                        } else {
                            shared
                                .lock()
                                .unwrap()
                                .log(format!("Session #{sid}: WAN P2P failed ({e})"));
                        }
                    }
                }
            }
        }

        let (mut transport, path_kind, remote_label) = match active_client.unwrap() {
            ActiveHostLink::Udp { addr, path, sid } => (
                RustsecTransport::new(
                    Arc::clone(&sock),
                    addr,
                    path,
                    sid,
                    &shared_secret,
                    PeerRole::Host,
                    mode,
                ),
                path,
                addr.to_string(),
            ),
            ActiveHostLink::Wss { link, sid, rtt_ms } => (
                RustsecTransport::new_wss_relay(link, sid, &shared_secret, PeerRole::Host, mode),
                PathKind::WssRelay,
                format!("WSS Relay #{sid} ({rtt_ms:.1} ms)"),
            ),
        };

        let profile = StreamProfile::for_mode(mode);
        let mut injector = WindowsInputInjector::new();
        // Never hide Host's global Windows system cursor (breaks Chrome Remote Desktop & local PC use!)
        let mut last_rumble = (0u8, 0u8);

        {
            let mut st = shared.lock().unwrap();
            st.log(format!(
                "Client connected via {path_kind} ({remote_label}) | {}",
                injector.virtual_gamepad.status_message
            ));
            st.hud.connected = true;
            st.hud.path_label = path_kind.to_string();
            st.hud.remote_addr = remote_label;
        }

        let stop_flag = Arc::new(AtomicBool::new(false));
        let force_keyframe_flag = Arc::new(AtomicBool::new(true));
        let target_bitrate_atomic = Arc::new(AtomicU32::new(transport.target_bitrate_kbps()));
        // Pre-encode backpressure from WSS Relay channel (prevents multi-second TCP queue buildup!)
        let transport_congested = Arc::new(AtomicBool::new(false));
        // Live codec negotiation from client: 0 = default, 1 = H.264, 2 = HEVC
        let requested_codec = Arc::new(AtomicU8::new(0));
        // Parsec native resolution switch request: u32::MAX = no pending change, 0 = Keep Host Native, (w<<16)|h = WxH!
        let requested_res_packed = Arc::new(AtomicU32::new(u32::MAX));
        // Legacy fallback max_h for Android clients that don't send res_w/res_h yet
        let requested_max_height = Arc::new(AtomicU32::new(if path_kind == PathKind::WssRelay {
            1080
        } else {
            0
        }));
        let is_wss_relay = path_kind == PathKind::WssRelay;
        let base_fps = if is_wss_relay {
            profile.target_fps.clamp(30, 60)
        } else {
            profile.target_fps.clamp(30, 120)
        };
        let target_fps_atomic = Arc::new(AtomicU32::new(base_fps));
        // Parsec-style Ctrl+Shift+D multi-monitor switcher
        let switch_monitor_flag = Arc::new(AtomicBool::new(false));
        let (frame_tx, mut frame_rx) = mpsc::channel::<EncodedVideoPacket>(2);
        let (audio_tx, mut audio_rx) = mpsc::channel::<Vec<u8>>(32);

        // 1. Dedicated OS thread for Zero-Copy D3D11 Capture + Native Display Switch + GPU NV12 + Hardware NVENC MFT
        let vid_thread = {
            let stop_t = Arc::clone(&stop_flag);
            let kf_t = Arc::clone(&force_keyframe_flag);
            let br_t = Arc::clone(&target_bitrate_atomic);
            let fps_t = Arc::clone(&target_fps_atomic);
            let congested_t = Arc::clone(&transport_congested);
            let req_codec_t = Arc::clone(&requested_codec);
            let req_res_t = Arc::clone(&requested_res_packed);
            let req_max_h_t = Arc::clone(&requested_max_height);
            let display_mgr_t = Arc::clone(&host_display_mgr);
            let switch_mon_t = Arc::clone(&switch_monitor_flag);
            let shared_t = Arc::clone(&shared);
            let target_fps = base_fps;

            std::thread::Builder::new()
                .name("rustsec-nvenc-host".into())
                .spawn(move || {
                    #[cfg(windows)]
                    {
                        let Ok(mut cap) = rustsec_capture::dxgi::DxgiCapturer::new(0) else {
                            shared_t.lock().unwrap().log("DXGI capture init failed.");
                            return;
                        };
                        let calc_out_size =
                            |w: u32, h: u32, scale_dims: (u32, u32), max_h: u32| -> (u32, u32) {
                                if scale_dims.0 >= 320 && scale_dims.1 >= 240 {
                                    ((scale_dims.0 & !1).max(2), (scale_dims.1 & !1).max(2))
                                } else if max_h > 0 && h > max_h {
                                    let scaled_w = ((w as u64 * max_h as u64) / h.max(1) as u64) as u32;
                                    ((scaled_w & !1).max(2), (max_h & !1).max(2))
                                } else {
                                    (w, h)
                                }
                            };
                        let mut active_scale_dims: (u32, u32) = (0, 0);
                        let mut active_max_h = req_max_h_t.load(Ordering::Relaxed);
                        let (out_w, out_h) =
                            calc_out_size(cap.width, cap.height, active_scale_dims, active_max_h);
                        let Ok(mut conv) = rustsec_capture::gpu_convert::GpuBgraToNv12::new(
                            cap.device(),
                            cap.context(),
                            cap.width,
                            cap.height,
                            out_w,
                            out_h,
                        ) else {
                            shared_t.lock().unwrap().log("GPU BGRA->NV12 init failed.");
                            return;
                        };
                        let init_kbps = br_t.load(Ordering::Relaxed);
                        let Ok(mut enc) = rustsec_capture::hw_encoder::HwVideoEncoder::new(
                            cap.device(),
                            conv.out_width,
                            conv.out_height,
                            target_fps,
                            init_kbps,
                            true,
                        ) else {
                            shared_t
                                .lock()
                                .unwrap()
                                .log("Hardware NVENC MFT init failed.");
                            return;
                        };
                        enc.force_keyframe();
                        {
                            let mut st = shared_t.lock().unwrap();
                            st.log(format!(
                                "Zero-Copy GPU Pipeline ACTIVE: {} ({:?}, {}x{} @ {}fps)",
                                enc.encoder_name, enc.codec, conv.out_width, conv.out_height, target_fps
                            ));
                            st.hud.codec_label = format!("{} ({:?})", enc.encoder_name, enc.codec);
                        }

                        let mut frame_id = 0u32;
                        // Tail-frame flusher: after any real pixel change (e.g. clicking Minimize),
                        // emit 5 tiny repeat frames (~80ms) to flush NVENC MFT + MediaTek MediaCodec's
                        // internal 1-2 frame pipeline immediately so clicks NEVER stall for seconds!
                        let mut flush_tail_frames = 3u8;

                        let mut active_prefer_hevc = true;
                        let mut monitor_idx = 0u32;

                        while !stop_t.load(Ordering::Relaxed) {
                            // Parsec Ctrl+Shift+D: live cycle through connected Host monitors!
                            if switch_mon_t.swap(false, Ordering::Relaxed) {
                                let next_idx = monitor_idx + 1;
                                let picked = rustsec_capture::dxgi::DxgiCapturer::new(next_idx)
                                    .map(|c| (next_idx, c))
                                    .or_else(|_| {
                                        rustsec_capture::dxgi::DxgiCapturer::new(0).map(|c| (0, c))
                                    });
                                if let Ok((new_idx, new_cap)) = picked {
                                    monitor_idx = new_idx;
                                    cap = new_cap;
                                    let (nw, nh) = calc_out_size(
                                        cap.width,
                                        cap.height,
                                        active_scale_dims,
                                        active_max_h,
                                    );
                                    if let Ok(new_conv) =
                                        rustsec_capture::gpu_convert::GpuBgraToNv12::new(
                                            cap.device(),
                                            cap.context(),
                                            cap.width,
                                            cap.height,
                                            nw,
                                            nh,
                                        )
                                    {
                                        conv = new_conv;
                                        if let Ok(new_enc) =
                                            rustsec_capture::hw_encoder::HwVideoEncoder::new(
                                                cap.device(),
                                                conv.out_width,
                                                conv.out_height,
                                                target_fps,
                                                br_t.load(Ordering::Relaxed),
                                                active_prefer_hevc,
                                            )
                                        {
                                            enc = new_enc;
                                            enc.force_keyframe();
                                            flush_tail_frames = 4;
                                            shared_t.lock().unwrap().log(format!(
                                                "Switched capture display to Monitor #{} ({}x{})",
                                                monitor_idx + 1,
                                                cap.width,
                                                cap.height
                                            ));
                                        }
                                    }
                                }
                            }

                            // Parsec-style Native Host Display Resolution Switch (ChangeDisplaySettingsExW)
                            // Switches Windows monitor 1:1 to Client's resolution (zero downscale blur!) & restores on disconnect!
                            let mut force_recreate_pipeline = false;
                            let res_req = req_res_t.swap(u32::MAX, Ordering::Relaxed);
                            if res_req != u32::MAX {
                                let rw = (res_req >> 16) & 0xFFFF;
                                let rh = res_req & 0xFFFF;
                                let (mode_changed, matched_native) =
                                    display_mgr_t.lock().unwrap().apply_resolution(rw, rh);
                                if mode_changed {
                                    // Let Windows DWM settle mode switch before re-acquiring DXGI Desktop Duplication
                                    std::thread::sleep(Duration::from_millis(160));
                                    if let Ok(new_cap) =
                                        rustsec_capture::dxgi::DxgiCapturer::new(monitor_idx)
                                            .or_else(|_| rustsec_capture::dxgi::DxgiCapturer::new(0))
                                    {
                                        cap = new_cap;
                                    }
                                }
                                if matched_native {
                                    active_scale_dims = (0, 0);
                                    active_max_h = 0;
                                    shared_t.lock().unwrap().log(format!(
                                        "Host display switched natively to {}x{} (1:1 pixel-perfect!)",
                                        cap.width, cap.height
                                    ));
                                } else {
                                    // Exotic aspect ratio (e.g. 2400x1080 20:9 Xiaomi 11T on 16:9 monitor) -> GPU VRAM scale
                                    active_scale_dims = (rw, rh);
                                    active_max_h = 0;
                                    shared_t.lock().unwrap().log(format!(
                                        "Resolution {rw}x{rh} not native on monitor — applying crisp GPU VRAM scaling"
                                    ));
                                }
                                force_recreate_pipeline = true;
                            }

                            // Live codec or resolution switch when Client changes Video Settings
                            let req_c = req_codec_t.swap(0, Ordering::Relaxed);
                            let want_hevc_next = match req_c {
                                1 => false,
                                2 => true,
                                _ => active_prefer_hevc,
                            };
                            let desired_max_h = if active_scale_dims != (0, 0) {
                                0
                            } else {
                                req_max_h_t.load(Ordering::Relaxed)
                            };
                            let (desired_w, desired_h) = calc_out_size(
                                cap.width,
                                cap.height,
                                active_scale_dims,
                                desired_max_h,
                            );
                            let need_res_change = force_recreate_pipeline
                                || desired_w != conv.out_width
                                || desired_h != conv.out_height;
                            if want_hevc_next != active_prefer_hevc || need_res_change {
                                active_max_h = desired_max_h;
                                let conv_ok = if need_res_change {
                                    match rustsec_capture::gpu_convert::GpuBgraToNv12::new(
                                        cap.device(),
                                        cap.context(),
                                        cap.width,
                                        cap.height,
                                        desired_w,
                                        desired_h,
                                    ) {
                                        Ok(new_conv) => {
                                            conv = new_conv;
                                            true
                                        }
                                        Err(_) => false,
                                    }
                                } else {
                                    true
                                };
                                if conv_ok {
                                    if let Ok(new_enc) =
                                        rustsec_capture::hw_encoder::HwVideoEncoder::new(
                                            cap.device(),
                                            conv.out_width,
                                            conv.out_height,
                                            target_fps,
                                            br_t.load(Ordering::Relaxed),
                                            want_hevc_next,
                                        )
                                    {
                                        active_prefer_hevc = want_hevc_next;
                                        enc = new_enc;
                                        enc.force_keyframe();
                                        flush_tail_frames = 5;
                                        let mut st = shared_t.lock().unwrap();
                                        st.log(format!(
                                            "Live encoder active: {} ({:?} {}x{})",
                                            enc.encoder_name, enc.codec, conv.out_width, conv.out_height
                                        ));
                                        st.hud.codec_label =
                                            format!("{} ({:?})", enc.encoder_name, enc.codec);
                                    }
                                }
                            }

                            // CRITICAL: Pre-encode backpressure! Never encode a frame if the send queue OR WSS relay
                            // buffer is busy — dropping an already-encoded P-frame breaks DPB and freezes/corrupts video!
                            if frame_tx.capacity() == 0 || congested_t.load(Ordering::Relaxed) {
                                std::thread::sleep(Duration::from_millis(2));
                                continue;
                            }

                            let tick_start = Instant::now();
                            enc.set_bitrate_kbps(br_t.load(Ordering::Relaxed));

                            let need_kf = kf_t.swap(false, Ordering::Relaxed);
                            if need_kf {
                                flush_tail_frames = flush_tail_frames.max(4);
                            }
                            // Event-driven DXGI capture: AcquireNextFrame(16) wakes in ~0.05ms the exact instant
                            // a keystroke or UI update renders on desktop (zero blind sleep latency while typing!).
                            let tex_opt = match cap.capture_gpu_texture(16) {
                                Ok(Some((tex, _))) => {
                                    flush_tail_frames = 3;
                                    Some(tex)
                                }
                                Ok(None) if need_kf || frame_id < 6 || flush_tail_frames > 0 => {
                                    flush_tail_frames = flush_tail_frames.saturating_sub(1);
                                    cap.last_gpu_texture()
                                        .or_else(|| cap.create_test_bgra_texture().ok())
                                }
                                Ok(None) => None,
                                Err(_) => {
                                    // Auto-recover from DXGI_ERROR_ACCESS_LOST (UAC / Admin window / fullscreen game switch)
                                    std::thread::sleep(Duration::from_millis(40));
                                    if let Ok(new_cap) = rustsec_capture::dxgi::DxgiCapturer::new(monitor_idx)
                                        .or_else(|_| rustsec_capture::dxgi::DxgiCapturer::new(0))
                                    {
                                        cap = new_cap;
                                        let (nw, nh) = calc_out_size(
                                            cap.width,
                                            cap.height,
                                            active_scale_dims,
                                            active_max_h,
                                        );
                                        if let Ok(new_conv) =
                                            rustsec_capture::gpu_convert::GpuBgraToNv12::new(
                                                cap.device(),
                                                cap.context(),
                                                cap.width,
                                                cap.height,
                                                nw,
                                                nh,
                                            )
                                        {
                                            conv = new_conv;
                                            if let Ok(new_enc) =
                                                rustsec_capture::hw_encoder::HwVideoEncoder::new(
                                                    cap.device(),
                                                    conv.out_width,
                                                    conv.out_height,
                                                    target_fps,
                                                    br_t.load(Ordering::Relaxed),
                                                    active_prefer_hevc,
                                                )
                                            {
                                                enc = new_enc;
                                                enc.force_keyframe();
                                            }
                                        }
                                    }
                                    None
                                }
                            };

                            if let Some(bgra_tex) = tex_opt {
                                if let Ok(nv12_tex) = conv.convert(&bgra_tex) {
                                    frame_id = frame_id.wrapping_add(1);
                                    // Infinite GOP on reliable WSS Relay; long 10s GOP on UDP (loss triggers instant IDR!).
                                    if need_kf
                                        || frame_id <= 2
                                        || (!is_wss_relay && frame_id % 600 == 0)
                                    {
                                        enc.force_keyframe();
                                    }
                                    if let Ok(Some(bs)) =
                                        enc.encode_nv12_texture(&nv12_tex, frame_id as u64)
                                    {
                                        if bs.data.len() < 4_000_000 {
                                            let pkt = EncodedVideoPacket {
                                                frame_id,
                                                codec: bs.codec,
                                                width: enc.width as u16,
                                                height: enc.height as u16,
                                                is_keyframe: bs.is_keyframe || need_kf || frame_id <= 2,
                                                encode_us: bs.encode_us,
                                                bitrate_kbps: enc.current_bitrate_kbps,
                                                data: bs.data,
                                            };
                                            if frame_tx.try_send(pkt).is_err() {
                                                // Defense-in-depth: force clean IDR recovery if channel ever races full
                                                enc.force_keyframe();
                                            }
                                        }
                                    }
                                }
                            }

                            let cur_target_fps = fps_t.load(Ordering::Relaxed).clamp(24, 120);
                            let dyn_period = Duration::from_micros(1_000_000 / cur_target_fps as u64);
                            let elapsed = tick_start.elapsed();
                            if elapsed < dyn_period {
                                std::thread::sleep(dyn_period - elapsed);
                            }
                        }
                    }
                })?
        };

        // 2. Dedicated OS thread for 10ms WASAPI Loopback Audio Capture (48 kHz Stereo IMA-ADPCM)
        let aud_thread = {
            let stop_a = Arc::clone(&stop_flag);
            let shared_a = Arc::clone(&shared);
            std::thread::Builder::new()
                .name("rustsec-wasapi-cap".into())
                .spawn(move || {
                    #[cfg(windows)]
                    match rustsec_capture::audio_wasapi::WasapiLoopbackCapturer::new() {
                        Ok(mut cap) => {
                            {
                                let mut st = shared_a.lock().unwrap();
                                st.hud.audio_active = true;
                                st.log("WASAPI 48kHz Stereo 10ms Loopback Audio ACTIVE.");
                            }
                            let mut silent_streak = 0u32;
                            while !stop_a.load(Ordering::Relaxed) {
                                for pcm in cap.poll_10ms_frames() {
                                    if is_silent_pcm(&pcm) {
                                        silent_streak = silent_streak.saturating_add(1);
                                    } else {
                                        silent_streak = 0;
                                    }
                                    // Keep streaming 250ms of trailing silence so music pauses never chop/click!
                                    if silent_streak <= 25 {
                                        let enc = encode_stereo_adpcm(&pcm);
                                        let _ = audio_tx.try_send(enc);
                                    }
                                }
                                std::thread::sleep(Duration::from_millis(2));
                            }
                        }
                        Err(e) => {
                            shared_a
                                .lock()
                                .unwrap()
                                .log(format!("WASAPI audio loopback unavailable: {e}"));
                        }
                    }
                })?
        };

        let mut rumble_ticker = tokio::time::interval(Duration::from_millis(25));
        let mut clip_ticker = tokio::time::interval(Duration::from_millis(250));
        let mut last_host_clip_seq = rustsec_capture::clipboard::clipboard_sequence_number();
        let mut last_host_clip_hash = [0u8; 32];
        let mut host_clip_tid = 0u32;
        let mut host_img_reassembler = ClipboardImageReassembler::new();
        let mut watchdog = tokio::time::interval(Duration::from_secs(1));
        let mut last_client_seen = Instant::now();
        let mut last_host_tx = Instant::now();
        let mut constant_fps_mode = false;
        let mut fps_counter = 0u32;
        let mut fps_window = Instant::now();
        let mut stop_host_requested = false;

        loop {
            tokio::select! {
                biased;
                _ = stop_rx.recv() => {
                    stop_host_requested = true;
                    break;
                }
                // Parsec Seamless Roaming: if client switched Wi-Fi 1 -> Wi-Fi 2 and immediately
                // sends a fresh session request, preempt the dead link instantly (0s stall!).
                Some(next_req) = wan_punch_rx.recv() => {
                    shared.lock().unwrap().log(format!(
                        "Incoming reconnect session #{} — preempting previous link immediately!",
                        next_req.0
                    ));
                    pending_next_session = Some(next_req);
                    break;
                }
                res = transport.recv_event() => {
                    match res {
                        Ok(Some(ev)) => {
                            last_client_seen = Instant::now();
                            match ev {
                                ReceivedEvent::InputMouse(m) => injector.inject_mouse(&m),
                                ReceivedEvent::InputKey(k) => injector.inject_key(&k),
                                ReceivedEvent::InputGamepad(g) => injector.inject_gamepad(&g),
                                ReceivedEvent::AckFeedback(ack) => {
                                    target_bitrate_atomic.store(transport.target_bitrate_kbps(), Ordering::Relaxed);
                                    target_fps_atomic.store(
                                        transport.recommended_fps(base_fps, constant_fps_mode),
                                        Ordering::Relaxed,
                                    );
                                    // Request IDR only on actual packet loss or before client receives its first frame
                                    // (when desktop is idle & static, AccumulatedFrames==0 intentionally sends 0 fps!)
                                    if ack.recv_fps_x10 == 0 || ack.loss_permille > 30 {
                                        force_keyframe_flag.store(true, Ordering::Relaxed);
                                    }
                                }
                                ReceivedEvent::BridgePayload(payload) => {
                                    if let Some((&tag, body)) = payload.split_first() {
                                        match tag {
                                            1 => {
                                                if let Ok(text) = std::str::from_utf8(body) {
                                                    // Client Hello / Codec + Bitrate + Native Resolution + Quality-First Preference
                                                    if text.contains("\"codec\":\"h264\"") {
                                                        requested_codec.store(1, Ordering::Relaxed);
                                                    } else if text.contains("\"codec\":\"hevc\"") {
                                                        requested_codec.store(2, Ordering::Relaxed);
                                                    }
                                                    if let Some(max_kbps) = parse_json_u32_field(text, "max_kbps") {
                                                        transport.set_max_bitrate_kbps(max_kbps);
                                                    }
                                                    if let Some(locked) = parse_json_bool_field(text, "lock_br") {
                                                        transport.set_lock_bitrate(locked);
                                                    }
                                                    if let Some(cfps) = parse_json_bool_field(text, "const_fps") {
                                                        constant_fps_mode = cfps;
                                                        target_fps_atomic.store(
                                                            transport.recommended_fps(base_fps, constant_fps_mode),
                                                            Ordering::Relaxed,
                                                        );
                                                    }
                                                    target_bitrate_atomic.store(
                                                        transport.target_bitrate_kbps(),
                                                        Ordering::Relaxed,
                                                    );
                                                    if let (Some(rw), Some(rh)) = (
                                                        parse_json_u32_field(text, "res_w"),
                                                        parse_json_u32_field(text, "res_h"),
                                                    ) {
                                                        requested_max_height.store(0, Ordering::Relaxed);
                                                        requested_res_packed.store(
                                                            ((rw & 0xFFFF) << 16) | (rh & 0xFFFF),
                                                            Ordering::Relaxed,
                                                        );
                                                    } else if let Some(max_h) = parse_json_u32_field(text, "max_h") {
                                                        requested_max_height.store(max_h, Ordering::Relaxed);
                                                    }
                                                    shared.lock().unwrap().log(format!("Client hello: {text}"));
                                                    append_live_perf_log(&format!("HELLO {text}"));
                                                }
                                            }
                                            2 => {
                                                if let Ok(text) = std::str::from_utf8(body) {
                                                    // Automatic live Client Perf Telemetry -> combined Host+Client perf-live.log!
                                                    let host_snap = {
                                                        let st = shared.lock().unwrap();
                                                        let h = &st.hud;
                                                        format!(
                                                            "PATH={} | HOST: {} {} {:.1}fps enc={:.2}ms br={}kbps avg={:.1}KB rtt={:.1}ms(q={:.1}ms)",
                                                            h.path_label,
                                                            h.codec_label,
                                                            h.resolution_label,
                                                            h.fps,
                                                            h.capture_or_decode_ms,
                                                            h.bitrate_kbps,
                                                            h.avg_frame_kb,
                                                            h.rtt_ms,
                                                            h.queuing_delay_ms
                                                        )
                                                    };
                                                    append_live_perf_log(&format!("{host_snap} | CLIENT: {text}"));
                                                }
                                            }
                                            3 => {
                                                // Parsec Bi-Directional Clipboard Text Sync: Client -> Host
                                                if let Ok(text) = std::str::from_utf8(body) {
                                                    let h = hash_clipboard_text(text);
                                                    if h != last_host_clip_hash {
                                                        last_host_clip_hash = h;
                                                        if rustsec_capture::clipboard::set_clipboard_text(text) {
                                                            last_host_clip_seq =
                                                                rustsec_capture::clipboard::clipboard_sequence_number();
                                                        }
                                                    }
                                                }
                                            }
                                            4 => {
                                                // Parsec Ctrl+Shift+D: Switch Host Monitor
                                                switch_monitor_flag.store(true, Ordering::Relaxed);
                                            }
                                            5 => {
                                                // Live Max Bitrate update from Client overlay/settings!
                                                if body.len() >= 4 {
                                                    let kbps = u32::from_be_bytes([
                                                        body[0], body[1], body[2], body[3],
                                                    ]);
                                                    transport.set_max_bitrate_kbps(kbps);
                                                    let eff = transport.target_bitrate_kbps();
                                                    target_bitrate_atomic.store(eff, Ordering::Relaxed);
                                                    shared.lock().unwrap().log(format!(
                                                        "Live Max Bitrate set to {:.1} Mbps (target {} kbps)",
                                                        kbps as f32 / 1000.0,
                                                        eff
                                                    ));
                                                }
                                            }
                                            6 => {
                                                // Bi-Directional Clipboard Image Sync (CF_DIB + LZ4): Client -> Host
                                                if let Some(dib) = host_img_reassembler.push_chunk(body) {
                                                    let h = hash_clipboard_dib(&dib);
                                                    if h != last_host_clip_hash {
                                                        last_host_clip_hash = h;
                                                        if rustsec_capture::clipboard::set_clipboard_dib(&dib) {
                                                            last_host_clip_seq =
                                                                rustsec_capture::clipboard::clipboard_sequence_number();
                                                            shared.lock().unwrap().log(format!(
                                                                "Synced clipboard image ({} KB) from Client",
                                                                dib.len() / 1024
                                                            ));
                                                        }
                                                    }
                                                }
                                            }
                                            7 => {
                                                // Live Parsec Video Settings Control!
                                                if let Some((&sub, rest)) = body.split_first() {
                                                    match sub {
                                                        1 if rest.len() >= 4 => {
                                                            let rw = u16::from_be_bytes([rest[0], rest[1]]) as u32;
                                                            let rh = u16::from_be_bytes([rest[2], rest[3]]) as u32;
                                                            requested_max_height.store(0, Ordering::Relaxed);
                                                            requested_res_packed.store((rw << 16) | rh, Ordering::Relaxed);
                                                        }
                                                        2 if !rest.is_empty() => {
                                                            let locked = rest[0] != 0;
                                                            transport.set_lock_bitrate(locked);
                                                            target_bitrate_atomic.store(
                                                                transport.target_bitrate_kbps(),
                                                                Ordering::Relaxed,
                                                            );
                                                            shared.lock().unwrap().log(format!(
                                                                "Lock Bitrate (Anti-Burem): {}",
                                                                if locked { "ON" } else { "OFF" }
                                                            ));
                                                        }
                                                        3 if !rest.is_empty() => {
                                                            constant_fps_mode = rest[0] != 0;
                                                            target_fps_atomic.store(
                                                                transport.recommended_fps(base_fps, constant_fps_mode),
                                                                Ordering::Relaxed,
                                                            );
                                                            shared.lock().unwrap().log(format!(
                                                                "Constant FPS mode: {}",
                                                                if constant_fps_mode { "ON" } else { "OFF (Quality-First)" }
                                                            ));
                                                        }
                                                        4 if !rest.is_empty() => {
                                                            requested_codec.store(rest[0], Ordering::Relaxed);
                                                        }
                                                        _ => {}
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                                ReceivedEvent::Disconnect => {
                                    shared.lock().unwrap().log("Client disconnected cleanly — ready for next connection.");
                                    break;
                                }
                                ReceivedEvent::KeepAlive => {}
                                _ => {}
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            shared.lock().unwrap().log(format!("Transport closed ({e}) — ready for next connection."));
                            break;
                        }
                    }
                }
                Some(audio_pkt) = audio_rx.recv() => {
                    let _ = transport.send_audio_packet(&audio_pkt).await;
                }
                _ = clip_ticker.tick() => {
                    let seq = rustsec_capture::clipboard::clipboard_sequence_number();
                    if seq != last_host_clip_seq {
                        last_host_clip_seq = seq;
                        if let Some(content) =
                            rustsec_capture::clipboard::get_clipboard_content(48_000, 20_000_000)
                        {
                            let h = hash_clipboard_content(&content);
                            if h != last_host_clip_hash {
                                last_host_clip_hash = h;
                                let _ = send_clipboard_content(
                                    &mut transport,
                                    &content,
                                    &mut host_clip_tid,
                                )
                                .await;
                            }
                        }
                    }
                }
                _ = rumble_ticker.tick() => {
                    transport_congested.store(transport.is_send_congested(), Ordering::Relaxed);
                    let cur_rumble = injector.current_rumble();
                    if cur_rumble != last_rumble {
                        last_rumble = cur_rumble;
                        let _ = transport.send_gamepad_rumble(cur_rumble.0, cur_rumble.1).await;
                    }
                }
                _ = watchdog.tick() => {
                    if last_client_seen.elapsed() > Duration::from_secs(4) {
                        shared.lock().unwrap().log("Client timed out (4s idle) — ready for next connection.");
                        break;
                    }
                    // Send lightweight KeepAlive on static screens so Client's roaming watchdog stays green!
                    if last_host_tx.elapsed() >= Duration::from_millis(1200) {
                        let _ = transport.send_keepalive().await;
                        last_host_tx = Instant::now();
                    }
                }
                Some(pkt) = frame_rx.recv() => {
                    let _ = transport.send_video_frame(
                        pkt.frame_id,
                        pkt.codec,
                        pkt.width,
                        pkt.height,
                        pkt.is_keyframe,
                        &pkt.data,
                    ).await;
                    last_host_tx = Instant::now();
                    transport_congested.store(transport.is_send_congested(), Ordering::Relaxed);
                    fps_counter += 1;

                    if fps_window.elapsed() >= Duration::from_millis(500) {
                        let fps = fps_counter as f32 / fps_window.elapsed().as_secs_f32();
                        fps_counter = 0;
                        fps_window = Instant::now();
                        let tel = transport.telemetry();
                        target_bitrate_atomic.store(transport.target_bitrate_kbps(), Ordering::Relaxed);
                        let mut st = shared.lock().unwrap();
                        st.hud.fps = fps;
                        st.hud.rtt_ms = tel.congestion.rtt_ms;
                        st.hud.min_rtt_ms = tel.congestion.min_rtt_ms;
                        st.hud.queuing_delay_ms = tel.congestion.queuing_delay_ms;
                        st.hud.bitrate_kbps = pkt.bitrate_kbps;
                        st.hud.resolution_label = format!("{}x{}", pkt.width, pkt.height);
                        st.hud.avg_frame_kb = pkt.data.len() as f32 / 1024.0;
                        st.hud.loss_percent = tel.congestion.loss_percent;
                        st.hud.fec_percent = tel.congestion.fec_ratio * 100.0;
                        st.hud.capture_or_decode_ms = pkt.encode_us as f32 / 1000.0;
                        st.hud.frames_ok = tel.frames_ok;
                        st.hud.frames_dropped = tel.frames_dropped;
                    }
                }
            }
        }

        stop_flag.store(true, Ordering::Relaxed);
        let _ = vid_thread.join();
        let _ = aud_thread.join();
        // Restore Host PC's native Windows resolution (e.g. 2560x1440) when client truly disconnects!
        // Skip restoring during instant Wi-Fi roam preemption so the monitor doesn't blink unnecessarily.
        if pending_next_session.is_none() || stop_host_requested {
            if host_display_mgr.lock().unwrap().restore() {
                shared
                    .lock()
                    .unwrap()
                    .log("Restored Host PC's native display resolution.");
            }
        }
        {
            let mut st = shared.lock().unwrap();
            st.hud.connected = false;
            st.hud.audio_active = false;
            st.hud.fps = 0.0;
        }
        if stop_host_requested {
            break 'host_outer;
        }
    }
    let _ = host_display_mgr.lock().unwrap().restore();

    lan_task.abort();
    if let Some(t) = sig_task {
        t.abort();
    }
    let mut st = shared.lock().unwrap();
    st.host_running = false;
    st.hud.connected = false;
    st.hud.audio_active = false;
    st.log("Host stopped.");
    Ok(())
}

enum ClientLoopExit {
    UserDisconnected,
    LinkLost(String),
}

struct ClientRuntimeSettings {
    audio_enabled: bool,
    clipboard_sync_enabled: bool,
    video: ClientVideoPrefs,
}

async fn wait_reconnect_backoff(
    delay: Duration,
    input_rx: &mut mpsc::Receiver<OutgoingInput>,
    cfg: &mut ClientRuntimeSettings,
) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    loop {
        let now = tokio::time::Instant::now();
        if now >= deadline {
            return true;
        }
        match tokio::time::timeout(deadline - now, input_rx.recv()).await {
            Ok(Some(OutgoingInput::Disconnect)) | Ok(None) => return false,
            Ok(Some(OutgoingInput::SetAudioEnabled(en))) => cfg.audio_enabled = en,
            Ok(Some(OutgoingInput::SetClipboardSync(en))) => cfg.clipboard_sync_enabled = en,
            Ok(Some(OutgoingInput::SetMaxBitrateKbps(kbps))) => cfg.video.max_bitrate_kbps = kbps,
            Ok(Some(OutgoingInput::SetResolution(res))) => cfg.video.res_preset = res,
            Ok(Some(OutgoingInput::SetLockBitrate(l))) => cfg.video.lock_bitrate = l,
            Ok(Some(OutgoingInput::SetConstantFps(c))) => cfg.video.constant_fps = c,
            Ok(Some(OutgoingInput::SetCodec(cp))) => cfg.video.codec_pref = cp,
            Ok(Some(_)) => {}
            Err(_) => return true,
        }
    }
}

/// Connects Client via Signaling Server with Birthday-Paradox 256-Socket Direct UDP P2P +
/// Encrypted WSS Relay fallback + Parsec-style Seamless Auto-Reconnect on Wi-Fi switch or Host restart!
pub async fn run_client_session_wan(
    signaling_url: String,
    target_host_id: String,
    shared_secret: String,
    mode: StreamMode,
    video_prefs: ClientVideoPrefs,
    shared: Arc<Mutex<SharedStreamState>>,
    mut input_rx: mpsc::Receiver<OutgoingInput>,
    on_frame_ready: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<()> {
    let mut cfg = ClientRuntimeSettings {
        audio_enabled: true,
        clipboard_sync_enabled: true,
        video: video_prefs,
    };
    let mut attempt = 0u32;
    let mut has_connected_once = false;

    {
        let mut st = shared.lock().unwrap();
        st.client_running = true;
        st.reconnecting = false;
        st.reconnect_status.clear();
    }

    loop {
        attempt = attempt.saturating_add(1);
        let connect_res: Result<(RustsecTransport, String, String, f32, String)> = async {
            let mut sig = SignalingClient::connect(&signaling_url).await?;
            let my_id = format!("client-{}", rand::random::<u32>());
            sig.send(&ClientToSignal::Authenticate {
                account_token: shared_secret.clone(),
                peer_id: my_id,
                display_name: "Rustsec-Desktop".into(),
                is_host: false,
            })
            .await?;
            let _ = sig.recv().await?;

            // Bind fresh UDP socket on currently active Wi-Fi/Ethernet interface & probe STUN
            let sock = Arc::new(rustsec_net::bind_streaming_udp("0.0.0.0:0")?);
            let local_port = sock.local_addr()?.port();
            let lan_ip = detect_local_lan_ipv4();
            let stun = probe_nat(&sock).await;
            let stun_addrs_log = format!("{:?}", stun.public_addrs);
            let my_cands = build_candidates(lan_ip, local_port, &stun);

            {
                let mut st = shared.lock().unwrap();
                st.nat_type = stun.nat_type;
                st.public_addr = stun.primary_public;
                st.log(format!(
                    "Negotiating Zero-VPN P2P session with '{target_host_id}' ({:?}) via {signaling_url}...",
                    stun.nat_type
                ));
            }

            sig.send(&ClientToSignal::RequestSession {
                target_host_id: target_host_id.clone(),
                client_nat: stun.nat_type,
                client_candidates: my_cands,
            })
            .await?;

            let (session_id, host_candidates, relay_addr) = match sig.recv().await? {
                SignalToClient::SessionReady {
                    session_id,
                    host_candidates,
                    relay_addr,
                    ..
                } => (session_id, host_candidates, relay_addr),
                SignalToClient::Error { message } => {
                    return Err(anyhow!("signaling error: {message}"))
                }
                other => return Err(anyhow!("unexpected signaling message: {other:?}")),
            };

            let (transport, path_label, remote_label, initial_rtt) =
                match establish_p2p_birthday_client(
                    sock,
                    session_id,
                    &shared_secret,
                    &host_candidates,
                    stun.nat_type,
                    relay_addr,
                    Duration::from_millis(2800),
                )
                .await
                {
                    Ok((win_sock, outcome)) => (
                        RustsecTransport::new(
                            win_sock,
                            outcome.remote_addr,
                            outcome.path_kind,
                            session_id,
                            &shared_secret,
                            PeerRole::Client,
                            mode,
                        ),
                        outcome.path_kind.to_string(),
                        outcome.remote_addr.to_string(),
                        outcome.rtt_ms,
                    ),
                    Err(e) if relay_addr.is_none() => {
                        shared.lock().unwrap().log(format!(
                            "Direct UDP blocked ({e}) — falling back to Encrypted WSS Relay..."
                        ));
                        let (wtx, wrx) = sig.into_binary_relay_channels();
                        let mut link = WssRelayLink { tx: wtx, rx: wrx };
                        let rtt = establish_wss_relay_path(
                            &mut link,
                            session_id,
                            &shared_secret,
                            PeerRole::Client,
                            Duration::from_secs(6),
                        )
                        .await?;
                        (
                            RustsecTransport::new_wss_relay(
                                link,
                                session_id,
                                &shared_secret,
                                PeerRole::Client,
                                mode,
                            ),
                            PathKind::WssRelay.to_string(),
                            format!("WSS Relay #{session_id}"),
                            rtt,
                        )
                    }
                    Err(e) => return Err(e),
                };

            Ok((transport, path_label, remote_label, initial_rtt, stun_addrs_log))
        }
        .await;

        match connect_res {
            Ok((transport, path_label, remote_label, initial_rtt, stun_addrs_log)) => {
                has_connected_once = true;
                attempt = 0;
                match run_client_loop(
                    transport,
                    path_label,
                    remote_label,
                    initial_rtt,
                    Some(stun_addrs_log),
                    Arc::clone(&shared),
                    &mut cfg,
                    &mut input_rx,
                    on_frame_ready.clone(),
                )
                .await
                {
                    ClientLoopExit::UserDisconnected => break,
                    ClientLoopExit::LinkLost(reason) => {
                        let mut st = shared.lock().unwrap();
                        st.hud.connected = false;
                        st.reconnecting = true;
                        st.reconnect_status = format!("Connection interrupted ({reason}) — reconnecting...");
                        st.log(format!("Link lost ({reason}) — auto-reconnecting (Wi-Fi roaming / host recovery)..."));
                    }
                }
            }
            Err(e) => {
                if !has_connected_once && attempt >= 3 {
                    let mut st = shared.lock().unwrap();
                    st.client_running = false;
                    st.reconnecting = false;
                    st.reconnect_status.clear();
                    return Err(e);
                }
                let mut st = shared.lock().unwrap();
                st.hud.connected = false;
                st.reconnecting = true;
                st.reconnect_status = format!("Reconnecting (attempt #{attempt}) — waiting for network/host...");
                st.log(format!("Reconnect attempt #{attempt} failed ({e}) — retrying in 1.5s..."));
            }
        }

        if let Some(cb) = &on_frame_ready {
            cb();
        }
        if !wait_reconnect_backoff(Duration::from_millis(1400), &mut input_rx, &mut cfg).await {
            break;
        }
    }

    let mut st = shared.lock().unwrap();
    st.client_running = false;
    st.reconnecting = false;
    st.reconnect_status.clear();
    st.hud.connected = false;
    st.hud.audio_active = false;
    st.log("Disconnected from host.");
    Ok(())
}

/// Connects Client directly to a Host address (LAN or direct IP:Port) with zero VPN & seamless auto-reconnect.
pub async fn run_client_session(
    target_addr: SocketAddr,
    shared_secret: String,
    mode: StreamMode,
    video_prefs: ClientVideoPrefs,
    shared: Arc<Mutex<SharedStreamState>>,
    mut input_rx: mpsc::Receiver<OutgoingInput>,
    on_frame_ready: Option<Arc<dyn Fn() + Send + Sync>>,
) -> Result<()> {
    let mut cfg = ClientRuntimeSettings {
        audio_enabled: true,
        clipboard_sync_enabled: true,
        video: video_prefs,
    };
    let mut attempt = 0u32;
    let mut has_connected_once = false;

    {
        let mut st = shared.lock().unwrap();
        st.client_running = true;
        st.reconnecting = false;
        st.reconnect_status.clear();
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

    loop {
        attempt = attempt.saturating_add(1);
        let connect_res: Result<(RustsecTransport, String, String, f32)> = async {
            let sock = Arc::new(rustsec_net::bind_streaming_udp("0.0.0.0:0")?);
            let sid = rand::random::<u32>().max(1);
            let outcome = establish_p2p_path(
                &sock,
                sid,
                &shared_secret,
                PeerRole::Client,
                &cands,
                None,
                Duration::from_secs(4),
            )
            .await?;
            let transport = RustsecTransport::new(
                sock,
                outcome.remote_addr,
                outcome.path_kind,
                sid,
                &shared_secret,
                PeerRole::Client,
                mode,
            );
            Ok((
                transport,
                outcome.path_kind.to_string(),
                outcome.remote_addr.to_string(),
                outcome.rtt_ms,
            ))
        }
        .await;

        match connect_res {
            Ok((transport, path_label, remote_label, rtt_ms)) => {
                has_connected_once = true;
                attempt = 0;
                match run_client_loop(
                    transport,
                    path_label,
                    remote_label,
                    rtt_ms,
                    None,
                    Arc::clone(&shared),
                    &mut cfg,
                    &mut input_rx,
                    on_frame_ready.clone(),
                )
                .await
                {
                    ClientLoopExit::UserDisconnected => break,
                    ClientLoopExit::LinkLost(reason) => {
                        let mut st = shared.lock().unwrap();
                        st.hud.connected = false;
                        st.reconnecting = true;
                        st.reconnect_status = format!("Connection interrupted ({reason}) — reconnecting...");
                        st.log(format!("Direct link lost ({reason}) — auto-reconnecting..."));
                    }
                }
            }
            Err(e) => {
                if !has_connected_once && attempt >= 2 {
                    let mut st = shared.lock().unwrap();
                    st.client_running = false;
                    st.reconnecting = false;
                    st.reconnect_status.clear();
                    return Err(e);
                }
                let mut st = shared.lock().unwrap();
                st.hud.connected = false;
                st.reconnecting = true;
                st.reconnect_status = format!("Reconnecting to {target_addr} (attempt #{attempt})...");
            }
        }

        if let Some(cb) = &on_frame_ready {
            cb();
        }
        if !wait_reconnect_backoff(Duration::from_millis(1400), &mut input_rx, &mut cfg).await {
            break;
        }
    }

    let mut st = shared.lock().unwrap();
    st.client_running = false;
    st.reconnecting = false;
    st.reconnect_status.clear();
    st.hud.connected = false;
    st.hud.audio_active = false;
    st.log("Disconnected from host.");
    Ok(())
}

async fn run_client_loop(
    mut transport: RustsecTransport,
    path_label: String,
    remote_label: String,
    initial_rtt_ms: f32,
    stun_addrs_log: Option<String>,
    shared: Arc<Mutex<SharedStreamState>>,
    cfg: &mut ClientRuntimeSettings,
    input_rx: &mut mpsc::Receiver<OutgoingInput>,
    on_frame_ready: Option<Arc<dyn Fn() + Send + Sync>>,
) -> ClientLoopExit {
    let (res_w, res_h) = cfg.video.res_preset.resolve_dims();
    let (client_gpu_name, requested_codec_str) = {
        let mut st = shared.lock().unwrap();
        let gpu_name = st
            .gpu
            .as_ref()
            .map(|g| g.adapter_name.clone())
            .unwrap_or_else(|| "Unknown GPU".into());
        let req = resolve_codec_request(cfg.video.codec_pref, st.gpu.as_ref());
        st.hud.connected = true;
        st.reconnecting = false;
        st.reconnect_status.clear();
        st.hud.path_label = path_label.clone();
        st.hud.remote_addr = remote_label.clone();
        st.hud.rtt_ms = initial_rtt_ms;
        st.log(format!(
            "Connected via {} ({}) — RTT {:.1} ms | Codec: {} | Max: {:.1} Mbps | Res: {} ({})",
            path_label,
            remote_label,
            initial_rtt_ms,
            req,
            cfg.video.max_bitrate_kbps as f32 / 1000.0,
            cfg.video.res_preset.label(),
            gpu_name
        ));
        (gpu_name, req)
    };
    if let Some(cb) = &on_frame_ready {
        cb();
    }

    // Immediately inform Host of client GPU, codec, Max Bitrate, Native Resolution, Lock Bitrate & Constant FPS!
    {
        let mut hello = vec![1u8];
        let stun_str = stun_addrs_log.unwrap_or_else(|| "[]".into());
        let msg = format!(
            "{{\"codec\":\"{}\",\"gpu\":\"{}\",\"os\":\"Windows\",\"stun\":\"{}\",\"max_kbps\":{},\"res_w\":{},\"res_h\":{},\"lock_br\":{},\"const_fps\":{}}}",
            requested_codec_str,
            client_gpu_name.replace('"', ""),
            stun_str.replace('"', ""),
            cfg.video.max_bitrate_kbps,
            res_w,
            res_h,
            cfg.video.lock_bitrate,
            cfg.video.constant_fps
        );
        hello.extend_from_slice(msg.as_bytes());
        let _ = transport.send_bridge_payload(&hello).await;
    }

    // 32-frame decode queue + zero-alloc recycled RGBA buffer + burst skip-readback!
    let (dec_tx, dec_rx) = std::sync::mpsc::sync_channel::<IncomingEncodedFrame>(32);
    let (aud_tx, aud_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(16);
    let audio_enabled = Arc::new(AtomicBool::new(cfg.audio_enabled));
    let last_decode_us = Arc::new(AtomicU32::new(0));
    let current_fps_x10 = Arc::new(AtomicU32::new(0));
    let fallback_h264_flag = Arc::new(AtomicBool::new(false));

    // 1. Dedicated OS Video Decode Thread (D3D11 DXVA GPU Decode + Zero-Alloc GPU NV12->RGBA)
    let dec_thread = {
        let shared_dec = Arc::clone(&shared);
        let dec_us_atomic = Arc::clone(&last_decode_us);
        let fps_atomic = Arc::clone(&current_fps_x10);
        let fallback_h264_t = Arc::clone(&fallback_h264_flag);
        let repaint_cb = on_frame_ready.clone();

        std::thread::Builder::new()
            .name("rustsec-dxva-decoder".into())
            .spawn(move || {
                #[cfg(windows)]
                let mut hw_decoder: Option<rustsec_capture::hw_decoder::HwVideoDecoder> = None;
                let mut frames_in_window = 0u32;
                let mut fps_window = Instant::now();

                while let Ok(first_frame) = dec_rx.recv() {
                    let mut batch = Vec::with_capacity(4);
                    batch.push(first_frame);
                    while let Ok(more) = dec_rx.try_recv() {
                        batch.push(more);
                    }
                    let batch_len = batch.len();

                    for (idx, frame) in batch.into_iter().enumerate() {
                        // Fast burst catch-up: keep 100% smooth 60fps on normal 1-3 frame arrivals,
                        // skip wasted 8.3 MB GPU->CPU readbacks on obsolete queued frames during TCP bursts!
                        let skip_readback = batch_len > 3 && idx + 2 < batch_len;
                        let mut spare_buf = if skip_readback {
                            None
                        } else {
                            shared_dec.lock().unwrap().spare_rgba_buf.take()
                        };
                        let decoded_frames: Vec<(usize, usize, Vec<u8>, u32)> = match frame.codec {
                            VideoCodec::RawBgraScaledLz4 | VideoCodec::LosslessTileLz4 => {
                                if skip_readback {
                                    Vec::new()
                                } else {
                                    let t0 = Instant::now();
                                    decode_rgba_lz4(&frame.data)
                                        .ok()
                                        .map(|rgba| {
                                            vec![(
                                                frame.width as usize,
                                                frame.height as usize,
                                                rgba,
                                                t0.elapsed().as_micros() as u32,
                                            )]
                                        })
                                        .unwrap_or_default()
                                }
                            }
                            VideoCodec::H264 | VideoCodec::Hevc10Bit | VideoCodec::Hevc444 => {
                                #[cfg(windows)]
                                {
                                    let need_init = match &hw_decoder {
                                        Some(d) => {
                                            d.codec != frame.codec
                                                || d.display_width() != frame.width as u32
                                                || d.display_height() != frame.height as u32
                                        }
                                        None => true,
                                    };
                                    if need_init {
                                        match rustsec_capture::hw_decoder::HwVideoDecoder::new(
                                            frame.codec,
                                            frame.width as u32,
                                            frame.height as u32,
                                        ) {
                                            Ok(dec) => {
                                                let tag = if dec.is_dxva_gpu { "DXVA GPU" } else { "CPU" };
                                                shared_dec.lock().unwrap().hud.codec_label =
                                                    format!("{} ({tag})", dec.decoder_name);
                                                hw_decoder = Some(dec);
                                            }
                                            Err(e) => {
                                                shared_dec
                                                    .lock()
                                                    .unwrap()
                                                    .log(format!("HW Decoder init error for {:?} ({e}) — requesting H.264 fallback!", frame.codec));
                                                if frame.codec != VideoCodec::H264 {
                                                    fallback_h264_t.store(true, Ordering::Relaxed);
                                                }
                                            }
                                        }
                                    }
                                    if let Some(dec) = hw_decoder.as_mut() {
                                        dec.decode_frame_all_reusing(
                                            &frame.data,
                                            skip_readback,
                                            &mut spare_buf,
                                        )
                                        .unwrap_or_default()
                                        .into_iter()
                                        .map(|df| {
                                            (df.width as usize, df.height as usize, df.rgba, df.decode_us)
                                        })
                                        .collect()
                                    } else {
                                        Vec::new()
                                    }
                                }
                                #[cfg(not(windows))]
                                Vec::new()
                            }
                        };
                        if let Some(unused) = spare_buf {
                            shared_dec.lock().unwrap().spare_rgba_buf = Some(unused);
                        }

                        for (w, h, rgba, dec_us) in decoded_frames {
                            dec_us_atomic.store(dec_us, Ordering::Relaxed);
                            frames_in_window += 1;
                            let mut fps_val = fps_atomic.load(Ordering::Relaxed) as f32 / 10.0;
                            if fps_window.elapsed() >= Duration::from_millis(500) {
                                fps_val = frames_in_window as f32 / fps_window.elapsed().as_secs_f32();
                                fps_atomic.store((fps_val * 10.0) as u32, Ordering::Relaxed);
                                frames_in_window = 0;
                                fps_window = Instant::now();
                            }
                            let dec_ms = dec_us as f32 / 1000.0;
                            {
                                let mut st = shared_dec.lock().unwrap();
                                // Recycle overwritten unconsumed frame buffer immediately (zero VirtualFree!)
                                if let Some(prev) = st.latest_frame.replace(DecodedRemoteFrame {
                                    width: w,
                                    height: h,
                                    rgba,
                                    frame_id: frame.frame_id,
                                }) {
                                    if st.spare_rgba_buf.is_none() {
                                        st.spare_rgba_buf = Some(prev.rgba);
                                    }
                                }
                                st.hud.fps = fps_val;
                                st.hud.resolution_label = format!("{w}x{h}");
                                st.hud.capture_or_decode_ms = dec_ms;
                                if dec_ms > st.hud.max_decode_ms {
                                    st.hud.max_decode_ms = dec_ms;
                                }
                            }
                            if let Some(cb) = &repaint_cb {
                                cb();
                            }
                        }
                    }
                }
            })
            .ok()
    };

    // 2. Dedicated OS WASAPI Audio Playback Thread (10ms 48kHz Stereo IMA-ADPCM)
    let aud_thread = {
        let shared_aud = Arc::clone(&shared);
        let aud_enabled = Arc::clone(&audio_enabled);
        std::thread::Builder::new()
            .name("rustsec-wasapi-play".into())
            .spawn(move || {
                #[cfg(windows)]
                if let Ok(player) = rustsec_capture::audio_wasapi::WasapiAudioPlayer::new() {
                    shared_aud.lock().unwrap().hud.audio_active = true;
                    while let Ok(pkt) = aud_rx.recv() {
                        if aud_enabled.load(Ordering::Relaxed) {
                            if let Some(pcm) = decode_stereo_adpcm(&pkt) {
                                player.push_pcm16(&pcm);
                            }
                        }
                    }
                }
            })
            .ok()
    };

    let mut ack_interval = tokio::time::interval(Duration::from_millis(120));
    let mut clip_interval = tokio::time::interval(Duration::from_millis(250));
    let mut telemetry_interval = tokio::time::interval(Duration::from_secs(2));
    let mut watchdog_interval = tokio::time::interval(Duration::from_secs(1));
    let mut last_host_seen = Instant::now();
    let mut last_client_clip_seq = rustsec_capture::clipboard::clipboard_sequence_number();
    let mut last_client_clip_hash = [0u8; 32];
    let mut client_clip_tid = 0u32;
    let mut client_img_reassembler = ClipboardImageReassembler::new();
    let mut ack_ticks = 0u32;
    let mut pending_echo_ts: Option<(u32, Instant)> = None;
    let mut rx_frames_in_window = 0u32;
    let mut rx_bytes_in_window = 0u64;
    let mut rx_window = Instant::now();
    let mut dec_queue_drops = 0u64;
    let mut need_idr_recovery = false;
    let exit_reason: ClientLoopExit;

    'client_loop: loop {
        tokio::select! {
            biased;
            inp_opt = input_rx.recv() => {
                let Some(inp) = inp_opt else {
                    exit_reason = ClientLoopExit::UserDisconnected;
                    break 'client_loop;
                };
                // Coalesce stale back-to-back pure mouse moves sitting in input_rx so dragging stays crisp!
                let mut pending = Some(inp);
                while let Some(cur) = pending.take() {
                    match cur {
                        OutgoingInput::Mouse(mut m) => {
                            let mut next_deferred: Option<OutgoingInput> = None;
                            while let Ok(next_ev) = input_rx.try_recv() {
                                match next_ev {
                                    OutgoingInput::Mouse(m2)
                                        if m2.buttons == m.buttons
                                            && m2.wheel_delta == 0
                                            && m.wheel_delta == 0 =>
                                    {
                                        m = m2;
                                    }
                                    other => {
                                        next_deferred = Some(other);
                                        break;
                                    }
                                }
                            }
                            let _ = transport.send_input_mouse(&m).await;
                            pending = next_deferred;
                        }
                        OutgoingInput::Key(k) => {
                            let _ = transport.send_input_key(&k).await;
                        }
                        OutgoingInput::SetAudioEnabled(en) => {
                            cfg.audio_enabled = en;
                            audio_enabled.store(en, Ordering::Relaxed);
                        }
                        OutgoingInput::SetClipboardSync(en) => {
                            cfg.clipboard_sync_enabled = en;
                        }
                        OutgoingInput::FlushClipboardNow => {
                            if cfg.clipboard_sync_enabled {
                                let seq = rustsec_capture::clipboard::clipboard_sequence_number();
                                if seq != last_client_clip_seq {
                                    last_client_clip_seq = seq;
                                    if let Some(content) =
                                        rustsec_capture::clipboard::get_clipboard_content(
                                            48_000, 20_000_000,
                                        )
                                    {
                                        let h = hash_clipboard_content(&content);
                                        if h != last_client_clip_hash {
                                            last_client_clip_hash = h;
                                            let _ = send_clipboard_content(
                                                &mut transport,
                                                &content,
                                                &mut client_clip_tid,
                                            )
                                            .await;
                                        }
                                    }
                                }
                            }
                        }
                        OutgoingInput::SetMaxBitrateKbps(kbps) => {
                            cfg.video.max_bitrate_kbps = kbps;
                            let mut pkt = [0u8; 5];
                            pkt[0] = 5u8;
                            pkt[1..5].copy_from_slice(&kbps.to_be_bytes());
                            let _ = transport.send_bridge_payload(&pkt).await;
                        }
                        OutgoingInput::SetResolution(preset) => {
                            cfg.video.res_preset = preset;
                            let (w, h) = preset.resolve_dims();
                            let mut pkt = [0u8; 6];
                            pkt[0] = 7u8;
                            pkt[1] = 1u8;
                            pkt[2..4].copy_from_slice(&w.to_be_bytes());
                            pkt[4..6].copy_from_slice(&h.to_be_bytes());
                            let _ = transport.send_bridge_payload(&pkt).await;
                        }
                        OutgoingInput::SetLockBitrate(locked) => {
                            cfg.video.lock_bitrate = locked;
                            let _ = transport
                                .send_bridge_payload(&[7u8, 2u8, u8::from(locked)])
                                .await;
                        }
                        OutgoingInput::SetConstantFps(const_fps) => {
                            cfg.video.constant_fps = const_fps;
                            let _ = transport
                                .send_bridge_payload(&[7u8, 3u8, u8::from(const_fps)])
                                .await;
                        }
                        OutgoingInput::SetCodec(cp) => {
                            cfg.video.codec_pref = cp;
                            let gpu_opt = shared.lock().unwrap().gpu.clone();
                            let req = resolve_codec_request(cp, gpu_opt.as_ref());
                            let code = if req == "hevc" { 2u8 } else { 1u8 };
                            let _ = transport.send_bridge_payload(&[7u8, 4u8, code]).await;
                        }
                        OutgoingInput::SwitchMonitor => {
                            let _ = transport.send_bridge_payload(&[4u8]).await;
                        }
                        OutgoingInput::Disconnect => {
                            let _ = transport.send_disconnect().await;
                            exit_reason = ClientLoopExit::UserDisconnected;
                            break 'client_loop;
                        }
                    }
                }
            }
            _ = watchdog_interval.tick() => {
                if last_host_seen.elapsed() > Duration::from_millis(4500) {
                    exit_reason = ClientLoopExit::LinkLost("Network timeout (Wi-Fi switch or drop)".into());
                    break 'client_loop;
                }
            }
            _ = clip_interval.tick() => {
                if cfg.clipboard_sync_enabled {
                    let seq = rustsec_capture::clipboard::clipboard_sequence_number();
                    if seq != last_client_clip_seq {
                        last_client_clip_seq = seq;
                        if let Some(content) =
                            rustsec_capture::clipboard::get_clipboard_content(48_000, 20_000_000)
                        {
                            let h = hash_clipboard_content(&content);
                            if h != last_client_clip_hash {
                                last_client_clip_hash = h;
                                let _ = send_clipboard_content(
                                    &mut transport,
                                    &content,
                                    &mut client_clip_tid,
                                )
                                .await;
                            }
                        }
                    }
                }
            }
            _ = telemetry_interval.tick() => {
                let line = {
                    let st = shared.lock().unwrap();
                    let h = &st.hud;
                    format!(
                        "gpu={} codec={} res={} dec={:.1}ms(max={:.1}ms) rx_fps={:.1} out_fps={:.1} br={}kbps avg={:.1}KB drops={} net_drop={} loss={:.1}%",
                        client_gpu_name,
                        h.codec_label,
                        h.resolution_label,
                        h.capture_or_decode_ms,
                        h.max_decode_ms,
                        h.rx_fps,
                        h.fps,
                        h.bitrate_kbps,
                        h.avg_frame_kb,
                        dec_queue_drops,
                        h.frames_dropped,
                        h.loss_percent
                    )
                };
                append_live_perf_log(&format!("CLIENT-LOCAL {line}"));
                let mut pkt = vec![2u8];
                pkt.extend_from_slice(line.as_bytes());
                let _ = transport.send_bridge_payload(&pkt).await;
            }
            _ = ack_interval.tick() => {
                ack_ticks += 1;
                if fallback_h264_flag.swap(false, Ordering::Relaxed) {
                    cfg.video.codec_pref = CodecPreference::H264;
                    let _ = transport.send_bridge_payload(&[7u8, 4u8, 1u8]).await;
                }
                let fps_x10 = current_fps_x10.load(Ordering::Relaxed) as u16;
                let has_decoded = shared.lock().unwrap().hud.resolution_label != "-";
                let echoed_ts = match pending_echo_ts.take() {
                    Some((ts, recv_at)) => ts.wrapping_add(recv_at.elapsed().as_micros() as u32),
                    None => 0,
                };
                let mut loss_pm = transport.estimated_loss_permille();
                if need_idr_recovery {
                    loss_pm = loss_pm.max(100);
                    need_idr_recovery = false;
                }
                let ack = AckFeedback {
                    highest_seq: 0,
                    echoed_send_ts_us: echoed_ts,
                    receiver_ts_us: now_us_u32(),
                    loss_permille: loss_pm,
                    jitter_us: 0,
                    decode_us: last_decode_us.load(Ordering::Relaxed),
                    recv_fps_x10: if has_decoded { fps_x10.max(1) } else { 0 },
                };
                if let Err(e) = transport.send_ack_feedback(&ack).await {
                    exit_reason = ClientLoopExit::LinkLost(format!("send failed: {e}"));
                    break 'client_loop;
                }
                let tel = transport.telemetry();
                let mut st = shared.lock().unwrap();
                st.hud.loss_percent = transport.estimated_loss_permille() as f32 / 10.0;
                st.hud.fec_recoveries = tel.fec_recoveries;
                st.hud.frames_ok = tel.frames_ok;
                st.hud.frames_dropped = tel.frames_dropped;
                st.hud.dec_queue_drops = dec_queue_drops;
                if ack_ticks % 16 == 0 {
                    transport.reset_loss_window();
                }
            }
            res = transport.recv_event() => {
                match res {
                    Ok(Some(ev)) => {
                        last_host_seen = Instant::now();
                        match ev {
                            ReceivedEvent::VideoFrame { frame, sender_ts_us, .. } => {
                                pending_echo_ts = Some((sender_ts_us, Instant::now()));
                                rx_frames_in_window += 1;
                                rx_bytes_in_window += frame.data.len() as u64;
                                if rx_window.elapsed() >= Duration::from_millis(500) {
                                    let dt = rx_window.elapsed().as_secs_f32();
                                    let rx_fps = rx_frames_in_window as f32 / dt;
                                    let avg_kb = (rx_bytes_in_window as f32 / rx_frames_in_window.max(1) as f32) / 1024.0;
                                    let rx_kbps = ((rx_bytes_in_window as f32 * 8.0) / dt / 1000.0) as u32;
                                    rx_frames_in_window = 0;
                                    rx_bytes_in_window = 0;
                                    rx_window = Instant::now();
                                    let mut st = shared.lock().unwrap();
                                    st.hud.rx_fps = rx_fps;
                                    st.hud.avg_frame_kb = avg_kb;
                                    st.hud.bitrate_kbps = rx_kbps;
                                }
                                if dec_tx
                                    .try_send(IncomingEncodedFrame {
                                        frame_id: frame.frame_id,
                                        codec: frame.codec,
                                        width: frame.width,
                                        height: frame.height,
                                        data: frame.data,
                                    })
                                    .is_err()
                                {
                                    dec_queue_drops += 1;
                                    need_idr_recovery = true;
                                }
                            }
                            ReceivedEvent::AudioData(audio_pkt) => {
                                let _ = aud_tx.try_send(audio_pkt);
                            }
                            ReceivedEvent::BridgePayload(payload) => {
                                if cfg.clipboard_sync_enabled {
                                    if let Some((&tag, body)) = payload.split_first() {
                                        match tag {
                                            3 => {
                                                if let Ok(text) = std::str::from_utf8(body) {
                                                    let h = hash_clipboard_text(text);
                                                    if h != last_client_clip_hash {
                                                        last_client_clip_hash = h;
                                                        if rustsec_capture::clipboard::set_clipboard_text(text) {
                                                            last_client_clip_seq =
                                                                rustsec_capture::clipboard::clipboard_sequence_number();
                                                        }
                                                    }
                                                }
                                            }
                                            6 => {
                                                if let Some(dib) = client_img_reassembler.push_chunk(body) {
                                                    let h = hash_clipboard_dib(&dib);
                                                    if h != last_client_clip_hash {
                                                        last_client_clip_hash = h;
                                                        if rustsec_capture::clipboard::set_clipboard_dib(&dib) {
                                                            last_client_clip_seq =
                                                                rustsec_capture::clipboard::clipboard_sequence_number();
                                                        }
                                                    }
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                }
                            }
                            ReceivedEvent::Disconnect => {
                                exit_reason = ClientLoopExit::LinkLost("Host restarted or closed session".into());
                                break 'client_loop;
                            }
                            _ => {}
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        exit_reason = ClientLoopExit::LinkLost(e.to_string());
                        break 'client_loop;
                    }
                }
            }
        }
    }

    drop(dec_tx);
    drop(aud_tx);
    if let Some(t) = dec_thread {
        let _ = t.join();
    }
    if let Some(t) = aud_thread {
        let _ = t.join();
    }
    exit_reason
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
    run_client_session(
        target,
        secret,
        StreamMode::GameLan,
        ClientVideoPrefs::default(),
        shared,
        rx,
        None,
    )
    .await
}
