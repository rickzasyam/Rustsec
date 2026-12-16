use crate::punch::{unwrap_relay_envelope, wrap_relay_envelope, PathKind};
use crate::now_us_u32;
use anyhow::Result;
use rustsec_protocol::congestion::{CongestionController, CongestionSnapshot};
use rustsec_protocol::crypto::{PeerRole, SessionCipher};
use rustsec_protocol::fec::{encode_frame_shards, FecFrameCollector, ReassembledFrame};
use rustsec_protocol::packet::{
    AckFeedback, InputGamepadEvent, InputKeyEvent, InputMouseEvent, PacketHeader, PacketType,
    StreamMode, VideoCodec, FLAG_CHROMA_444, FLAG_HDR_10BIT, FLAG_KEYFRAME,
};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::UdpSocket;

#[derive(Debug)]
pub enum ReceivedEvent {
    VideoFrame {
        frame: ReassembledFrame,
        sender_ts_us: u32,
        is_keyframe: bool,
    },
    AudioData(Vec<u8>),
    InputMouse(InputMouseEvent),
    InputKey(InputKeyEvent),
    InputGamepad(InputGamepadEvent),
    GamepadRumble { large_motor: u8, small_motor: u8 },
    AckFeedback(AckFeedback),
    BridgePayload(Vec<u8>),
    KeepAlive,
    Disconnect,
}

#[derive(Debug, Clone)]
pub struct TransportTelemetry {
    pub path_kind: PathKind,
    pub remote_addr: SocketAddr,
    pub congestion: CongestionSnapshot,
    pub packets_sent: u64,
    pub packets_received: u64,
    pub frames_ok: u64,
    pub fec_recoveries: u64,
    pub frames_dropped: u64,
}

/// High-performance single-socket encrypted P2P streaming transport.
/// Combines ChaCha20-Poly1305 AEAD, Adaptive Reed-Solomon FEC, and WAN Bufferbloat Pacing.
pub struct RustsecTransport {
    socket: Arc<UdpSocket>,
    remote_addr: SocketAddr,
    path_kind: PathKind,
    session_id: u32,
    role: PeerRole,
    cipher: SessionCipher,
    congestion: CongestionController,
    fec_collector: FecFrameCollector,
    tx_seq: u64,
    rx_packets: u64,
    rx_highest_seq: u64,
    rx_expected_base: Option<u64>,
    recv_buf: Vec<u8>,
}

impl RustsecTransport {
    pub fn new(
        socket: Arc<UdpSocket>,
        remote_addr: SocketAddr,
        path_kind: PathKind,
        session_id: u32,
        shared_secret: &str,
        role: PeerRole,
        mode: StreamMode,
    ) -> Self {
        Self {
            socket,
            remote_addr,
            path_kind,
            session_id,
            role,
            cipher: SessionCipher::from_shared_secret(shared_secret, session_id, role),
            congestion: CongestionController::new(mode),
            fec_collector: FecFrameCollector::default(),
            tx_seq: 1000,
            rx_packets: 0,
            rx_highest_seq: 0,
            rx_expected_base: None,
            recv_buf: vec![0u8; 4096],
        }
    }

    pub fn set_mode(&mut self, mode: StreamMode) {
        self.congestion.set_mode(mode);
    }

    pub fn target_bitrate_kbps(&self) -> u32 {
        self.congestion.snapshot().target_bitrate_kbps
    }

    pub fn telemetry(&self) -> TransportTelemetry {
        TransportTelemetry {
            path_kind: self.path_kind,
            remote_addr: self.remote_addr,
            congestion: self.congestion.snapshot(),
            packets_sent: self.tx_seq.saturating_sub(1000),
            packets_received: self.rx_packets,
            frames_ok: self.fec_collector.total_frames_ok,
            fec_recoveries: self.fec_collector.total_fec_recoveries,
            frames_dropped: self.fec_collector.total_frames_dropped,
        }
    }

    async fn send_raw(&mut self, packet_type: PacketType, flags: u16, payload: &[u8]) -> Result<()> {
        self.tx_seq += 1;
        let hdr = PacketHeader::new(
            packet_type,
            flags,
            self.session_id,
            self.tx_seq,
            now_us_u32(),
            0,
        );
        let wire = self.cipher.seal_packet(hdr, payload)?;
        if self.path_kind == PathKind::Relayed {
            let wrapped = wrap_relay_envelope(self.session_id, self.role, &wire);
            self.socket.send_to(&wrapped, self.remote_addr).await?;
        } else {
            self.socket.send_to(&wire, self.remote_addr).await?;
        }
        Ok(())
    }

    /// Splits a compressed video frame into MTU-safe shards + adaptive FEC parity,
    /// encrypts each shard, and paces micro-bursts smoothly so Wi-Fi/4G queues never overflow.
    pub async fn send_video_frame(
        &mut self,
        frame_id: u32,
        codec: VideoCodec,
        width: u16,
        height: u16,
        is_keyframe: bool,
        frame_bytes: &[u8],
    ) -> Result<usize> {
        // Always guard Keyframes (VPS/SPS/PPS IDR) with >=15% RS-FEC even on Wi-Fi LAN so
        // a single lost Wi-Fi packet never blanks the decoder!
        let mut fec_ratio = self.congestion.snapshot().fec_ratio;
        if is_keyframe {
            fec_ratio = fec_ratio.max(0.18);
        } else if frame_bytes.len() > 16_000 {
            fec_ratio = fec_ratio.max(0.08);
        }

        let shards = encode_frame_shards(frame_id, codec, width, height, frame_bytes, fec_ratio)?;
        let count = shards.len();

        let mut base_flags = 0u16;
        if is_keyframe {
            base_flags |= FLAG_KEYFRAME;
        }
        if codec == VideoCodec::Hevc444 || codec == VideoCodec::LosslessTileLz4 {
            base_flags |= FLAG_CHROMA_444;
        }
        if codec == VideoCodec::Hevc10Bit {
            base_flags |= FLAG_HDR_10BIT;
        }

        // Micro-burst pacing: yield briefly every 6 shards (~7 KB) so neither Windows NIC
        // nor home Wi-Fi AP / Android SO_RCVBUF drops large IDR keyframes!
        for (idx, shard) in shards.iter().enumerate() {
            let ptype = if shard.is_parity {
                PacketType::VideoFec
            } else {
                PacketType::VideoData
            };
            self.send_raw(ptype, base_flags, &shard.payload).await?;
            if count > 8 && (idx + 1) % 6 == 0 && idx + 1 < count {
                // Fine-grained 120us spin-yield avoids Windows' 15ms sleep granularity while smoothing Wi-Fi bursts
                let pace_until = std::time::Instant::now() + std::time::Duration::from_micros(120);
                tokio::task::yield_now().await;
                while std::time::Instant::now() < pace_until {
                    std::hint::spin_loop();
                }
            }
        }
        Ok(count)
    }

    pub async fn send_input_mouse(&mut self, ev: &InputMouseEvent) -> Result<()> {
        self.send_raw(PacketType::InputMouse, 0, &ev.encode()).await
    }

    pub async fn send_audio_packet(&mut self, encoded_audio: &[u8]) -> Result<()> {
        self.send_raw(PacketType::AudioData, 0, encoded_audio).await
    }

    pub async fn send_input_key(&mut self, ev: &InputKeyEvent) -> Result<()> {
        self.send_raw(PacketType::InputKey, 0, &ev.encode()).await
    }

    pub async fn send_input_gamepad(&mut self, ev: &InputGamepadEvent) -> Result<()> {
        self.send_raw(PacketType::InputGamepad, 0, &ev.encode()).await
    }

    pub async fn send_gamepad_rumble(&mut self, large_motor: u8, small_motor: u8) -> Result<()> {
        self.send_raw(PacketType::GamepadRumble, 0, &[large_motor, small_motor]).await
    }

    pub async fn send_ack_feedback(&mut self, ack: &AckFeedback) -> Result<()> {
        self.send_raw(PacketType::AckFeedback, 0, &ack.encode()).await
    }

    pub async fn send_bridge_payload(&mut self, data: &[u8]) -> Result<()> {
        self.send_raw(PacketType::BridgePayload, 0, data).await
    }

    pub async fn send_keepalive(&mut self) -> Result<()> {
        self.send_raw(PacketType::KeepAlive, 0, &[]).await
    }

    pub async fn send_disconnect(&mut self) -> Result<()> {
        self.send_raw(PacketType::Disconnect, 0, &[]).await
    }

    pub fn estimated_loss_permille(&self) -> u16 {
        let Some(base) = self.rx_expected_base else {
            return 0;
        };
        let expected = self.rx_highest_seq.saturating_sub(base) + 1;
        if expected <= self.rx_packets || expected == 0 {
            return 0;
        }
        let lost = expected - self.rx_packets;
        ((lost * 1000) / expected).min(1000) as u16
    }

    /// Resets rolling loss counters periodically so HUD reflects current link health instead of stale startup spikes.
    pub fn reset_loss_window(&mut self) {
        self.rx_packets = 0;
        self.rx_expected_base = None;
    }

    /// Receives and authenticates the next event from the peer.
    pub async fn recv_event(&mut self) -> Result<Option<ReceivedEvent>> {
        let (n, _src) = self.socket.recv_from(&mut self.recv_buf).await?;
        let raw = &self.recv_buf[..n];

        let inner = if let Some((sid, _role, payload)) = unwrap_relay_envelope(raw) {
            if sid != self.session_id {
                return Ok(None);
            }
            payload
        } else {
            raw
        };

        let (hdr, payload) = match self.cipher.open_packet(inner) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };
        if hdr.session_id != self.session_id {
            return Ok(None);
        }

        self.rx_packets += 1;
        if self.rx_expected_base.is_none() {
            self.rx_expected_base = Some(hdr.seq);
        }
        if hdr.seq > self.rx_highest_seq {
            self.rx_highest_seq = hdr.seq;
        }

        match hdr.packet_type {
            PacketType::VideoData | PacketType::VideoFec => {
                if let Some(frame) = self.fec_collector.push_shard(&payload)? {
                    return Ok(Some(ReceivedEvent::VideoFrame {
                        frame,
                        sender_ts_us: hdr.timestamp_us,
                        is_keyframe: (hdr.flags & FLAG_KEYFRAME) != 0,
                    }));
                }
                Ok(None)
            }
            PacketType::AudioData => Ok(Some(ReceivedEvent::AudioData(payload))),
            PacketType::InputMouse => Ok(Some(ReceivedEvent::InputMouse(
                InputMouseEvent::decode(&payload)?,
            ))),
            PacketType::InputKey => Ok(Some(ReceivedEvent::InputKey(
                InputKeyEvent::decode(&payload)?,
            ))),
            PacketType::InputGamepad => Ok(Some(ReceivedEvent::InputGamepad(
                InputGamepadEvent::decode(&payload)?,
            ))),
            PacketType::GamepadRumble if payload.len() >= 2 => Ok(Some(
                ReceivedEvent::GamepadRumble {
                    large_motor: payload[0],
                    small_motor: payload[1],
                },
            )),
            PacketType::AckFeedback => {
                let ack = AckFeedback::decode(&payload)?;
                self.congestion.on_feedback(now_us_u32(), &ack);
                Ok(Some(ReceivedEvent::AckFeedback(ack)))
            }
            PacketType::BridgePayload => Ok(Some(ReceivedEvent::BridgePayload(payload))),
            PacketType::KeepAlive => Ok(Some(ReceivedEvent::KeepAlive)),
            PacketType::Disconnect => Ok(Some(ReceivedEvent::Disconnect)),
            _ => Ok(None),
        }
    }
}
