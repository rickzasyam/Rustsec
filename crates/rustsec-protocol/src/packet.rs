use crate::{PACKET_HEADER_SIZE, PROTOCOL_MAGIC, PROTOCOL_VERSION};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const VIDEO_SHARD_HEADER_SIZE: usize = 20;

pub const FLAG_ENCRYPTED: u16 = 1 << 0;
pub const FLAG_KEYFRAME: u16 = 1 << 1;
pub const FLAG_CHROMA_444: u16 = 1 << 2;
pub const FLAG_HDR_10BIT: u16 = 1 << 3;

#[derive(Debug, Error)]
pub enum PacketError {
    #[error("packet too short: expected at least {expected} bytes, got {actual}")]
    TooShort { expected: usize, actual: usize },
    #[error("invalid protocol magic")]
    InvalidMagic,
    #[error("unsupported protocol version: {0}")]
    UnsupportedVersion(u8),
    #[error("unknown packet type: {0}")]
    UnknownPacketType(u8),
    #[error("payload length mismatch: header={header}, actual={actual}")]
    LengthMismatch { header: usize, actual: usize },
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PacketType {
    VideoData = 1,
    VideoFec = 2,
    AudioData = 3,
    InputMouse = 4,
    InputKey = 5,
    InputGamepad = 6,
    GamepadRumble = 7,
    AckFeedback = 8,
    PunchProbe = 9,
    PunchAck = 10,
    RelayEnvelope = 11,
    KeepAlive = 12,
    BitrateHint = 13,
    ModeSwitch = 14,
    BridgePayload = 15,
    Disconnect = 16,
}

impl TryFrom<u8> for PacketType {
    type Error = PacketError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::VideoData),
            2 => Ok(Self::VideoFec),
            3 => Ok(Self::AudioData),
            4 => Ok(Self::InputMouse),
            5 => Ok(Self::InputKey),
            6 => Ok(Self::InputGamepad),
            7 => Ok(Self::GamepadRumble),
            8 => Ok(Self::AckFeedback),
            9 => Ok(Self::PunchProbe),
            10 => Ok(Self::PunchAck),
            11 => Ok(Self::RelayEnvelope),
            12 => Ok(Self::KeepAlive),
            13 => Ok(Self::BitrateHint),
            14 => Ok(Self::ModeSwitch),
            15 => Ok(Self::BridgePayload),
            16 => Ok(Self::Disconnect),
            other => Err(PacketError::UnknownPacketType(other)),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    Hevc10Bit = 1,
    Hevc444 = 2,
    H264 = 3,
    LosslessTileLz4 = 4,
    RawBgraScaledLz4 = 5,
}

impl TryFrom<u8> for VideoCodec {
    type Error = PacketError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::Hevc10Bit),
            2 => Ok(Self::Hevc444),
            3 => Ok(Self::H264),
            4 => Ok(Self::LosslessTileLz4),
            5 => Ok(Self::RawBgraScaledLz4),
            other => Err(PacketError::UnknownPacketType(other)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StreamMode {
    /// Sharp 4:4:4 text, dynamic FPS for remote office work.
    Work444,
    /// Ultra-low-latency 120Hz LAN gaming (e.g., Xiaomi 11T + EasySMX M15).
    GameLan,
    /// Adaptive bitrate + packet pacing + FEC for unstable 4G/5G WAN gaming.
    GameWan,
}

/// Fixed 24-byte compact UDP packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PacketHeader {
    pub version: u8,
    pub packet_type: PacketType,
    pub flags: u16,
    pub session_id: u32,
    pub seq: u64,
    pub timestamp_us: u32,
    pub payload_len: u16,
}

impl PacketHeader {
    pub fn new(
        packet_type: PacketType,
        flags: u16,
        session_id: u32,
        seq: u64,
        timestamp_us: u32,
        payload_len: u16,
    ) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            packet_type,
            flags,
            session_id,
            seq,
            timestamp_us,
            payload_len,
        }
    }

    pub fn encode(&self) -> [u8; PACKET_HEADER_SIZE] {
        let mut buf = [0u8; PACKET_HEADER_SIZE];
        buf[0..2].copy_from_slice(&PROTOCOL_MAGIC);
        buf[2] = self.version;
        buf[3] = self.packet_type as u8;
        buf[4..6].copy_from_slice(&self.flags.to_be_bytes());
        buf[6..10].copy_from_slice(&self.session_id.to_be_bytes());
        buf[10..18].copy_from_slice(&self.seq.to_be_bytes());
        buf[18..22].copy_from_slice(&self.timestamp_us.to_be_bytes());
        buf[22..24].copy_from_slice(&self.payload_len.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < PACKET_HEADER_SIZE {
            return Err(PacketError::TooShort {
                expected: PACKET_HEADER_SIZE,
                actual: bytes.len(),
            });
        }
        if bytes[0..2] != PROTOCOL_MAGIC {
            return Err(PacketError::InvalidMagic);
        }
        let version = bytes[2];
        if version != PROTOCOL_VERSION {
            return Err(PacketError::UnsupportedVersion(version));
        }
        let packet_type = PacketType::try_from(bytes[3])?;
        let flags = u16::from_be_bytes([bytes[4], bytes[5]]);
        let session_id = u32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]);
        let seq = u64::from_be_bytes([
            bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15], bytes[16], bytes[17],
        ]);
        let timestamp_us = u32::from_be_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        let payload_len = u16::from_be_bytes([bytes[22], bytes[23]]);
        Ok(Self {
            version,
            packet_type,
            flags,
            session_id,
            seq,
            timestamp_us,
            payload_len,
        })
    }
}

/// 20-byte header prefixed to every video data/FEC shard payload.
/// Supports Multi-Block Striped FEC (up to 255 blocks × 48 shards ≈ 14.4 MB per frame!).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoShardHeader {
    pub frame_id: u32,
    pub block_index: u8,
    pub total_blocks: u8,
    pub shard_index: u8,
    pub data_shards: u8,
    pub parity_shards: u8,
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub block_orig_bytes: u16,
    pub orig_frame_bytes: u32,
}

impl VideoShardHeader {
    pub fn encode(&self) -> [u8; VIDEO_SHARD_HEADER_SIZE] {
        let mut buf = [0u8; VIDEO_SHARD_HEADER_SIZE];
        buf[0..4].copy_from_slice(&self.frame_id.to_be_bytes());
        buf[4] = self.block_index;
        buf[5] = self.total_blocks;
        buf[6] = self.shard_index;
        buf[7] = self.data_shards;
        buf[8] = self.parity_shards;
        buf[9] = self.codec as u8;
        buf[10..12].copy_from_slice(&self.width.to_be_bytes());
        buf[12..14].copy_from_slice(&self.height.to_be_bytes());
        buf[14..16].copy_from_slice(&self.block_orig_bytes.to_be_bytes());
        buf[16..20].copy_from_slice(&self.orig_frame_bytes.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < VIDEO_SHARD_HEADER_SIZE {
            return Err(PacketError::TooShort {
                expected: VIDEO_SHARD_HEADER_SIZE,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            frame_id: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            block_index: bytes[4],
            total_blocks: bytes[5],
            shard_index: bytes[6],
            data_shards: bytes[7],
            parity_shards: bytes[8],
            codec: VideoCodec::try_from(bytes[9])?,
            width: u16::from_be_bytes([bytes[10], bytes[11]]),
            height: u16::from_be_bytes([bytes[12], bytes[13]]),
            block_orig_bytes: u16::from_be_bytes([bytes[14], bytes[15]]),
            orig_frame_bytes: u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
        })
    }
}

/// Mouse event supporting both raw relative FPS deltas and absolute desktop/Android touch coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputMouseEvent {
    /// If true, `x` and `y` are normalized 0..65535 absolute coords; if false, raw relative pixels.
    pub absolute: bool,
    pub x: i32,
    pub y: i32,
    /// Bitmask: bit0=LMB, bit1=RMB, bit2=MMB, bit3=X1, bit4=X2.
    pub buttons: u8,
    pub wheel_delta: i16,
}

impl InputMouseEvent {
    pub fn encode(&self) -> [u8; 12] {
        let mut buf = [0u8; 12];
        buf[0] = u8::from(self.absolute);
        buf[1] = self.buttons;
        buf[2..6].copy_from_slice(&self.x.to_be_bytes());
        buf[6..10].copy_from_slice(&self.y.to_be_bytes());
        buf[10..12].copy_from_slice(&self.wheel_delta.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < 12 {
            return Err(PacketError::TooShort {
                expected: 12,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            absolute: bytes[0] != 0,
            buttons: bytes[1],
            x: i32::from_be_bytes([bytes[2], bytes[3], bytes[4], bytes[5]]),
            y: i32::from_be_bytes([bytes[6], bytes[7], bytes[8], bytes[9]]),
            wheel_delta: i16::from_be_bytes([bytes[10], bytes[11]]),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputKeyEvent {
    pub vk_code: u16,
    pub scan_code: u16,
    pub pressed: bool,
    pub extended: bool,
}

impl InputKeyEvent {
    pub fn encode(&self) -> [u8; 6] {
        let mut buf = [0u8; 6];
        buf[0..2].copy_from_slice(&self.vk_code.to_be_bytes());
        buf[2..4].copy_from_slice(&self.scan_code.to_be_bytes());
        buf[4] = u8::from(self.pressed);
        buf[5] = u8::from(self.extended);
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < 6 {
            return Err(PacketError::TooShort {
                expected: 6,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            vk_code: u16::from_be_bytes([bytes[0], bytes[1]]),
            scan_code: u16::from_be_bytes([bytes[2], bytes[3]]),
            pressed: bytes[4] != 0,
            extended: bytes[5] != 0,
        })
    }
}

/// Full XInput-compatible gamepad state tailored for EasySMX M15 USB-C / Xbox / DualSense controllers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct InputGamepadEvent {
    pub controller_index: u8,
    /// XInput button bitmask (DPad, Start, Back, LS, RS, LB, RB, Guide, A, B, X, Y).
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub thumb_lx: i16,
    pub thumb_ly: i16,
    pub thumb_rx: i16,
    pub thumb_ry: i16,
}

impl InputGamepadEvent {
    pub fn encode(&self) -> [u8; 13] {
        let mut buf = [0u8; 13];
        buf[0] = self.controller_index;
        buf[1..3].copy_from_slice(&self.buttons.to_be_bytes());
        buf[3] = self.left_trigger;
        buf[4] = self.right_trigger;
        buf[5..7].copy_from_slice(&self.thumb_lx.to_be_bytes());
        buf[7..9].copy_from_slice(&self.thumb_ly.to_be_bytes());
        buf[9..11].copy_from_slice(&self.thumb_rx.to_be_bytes());
        buf[11..13].copy_from_slice(&self.thumb_ry.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < 13 {
            return Err(PacketError::TooShort {
                expected: 13,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            controller_index: bytes[0],
            buttons: u16::from_be_bytes([bytes[1], bytes[2]]),
            left_trigger: bytes[3],
            right_trigger: bytes[4],
            thumb_lx: i16::from_be_bytes([bytes[5], bytes[6]]),
            thumb_ly: i16::from_be_bytes([bytes[7], bytes[8]]),
            thumb_rx: i16::from_be_bytes([bytes[9], bytes[10]]),
            thumb_ry: i16::from_be_bytes([bytes[11], bytes[12]]),
        })
    }
}

/// Receiver -> Sender telemetry feedback for congestion control & HUD latency tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AckFeedback {
    pub highest_seq: u64,
    pub echoed_send_ts_us: u32,
    pub receiver_ts_us: u32,
    /// Packet loss in permille (0..=1000, where 10 = 1.0%).
    pub loss_permille: u16,
    pub jitter_us: u32,
    pub decode_us: u32,
    /// Received FPS multiplied by 10 (e.g., 1200 = 120.0 fps).
    pub recv_fps_x10: u16,
}

impl AckFeedback {
    pub fn encode(&self) -> [u8; 28] {
        let mut buf = [0u8; 28];
        buf[0..8].copy_from_slice(&self.highest_seq.to_be_bytes());
        buf[8..12].copy_from_slice(&self.echoed_send_ts_us.to_be_bytes());
        buf[12..16].copy_from_slice(&self.receiver_ts_us.to_be_bytes());
        buf[16..18].copy_from_slice(&self.loss_permille.to_be_bytes());
        buf[18..22].copy_from_slice(&self.jitter_us.to_be_bytes());
        buf[22..26].copy_from_slice(&self.decode_us.to_be_bytes());
        buf[26..28].copy_from_slice(&self.recv_fps_x10.to_be_bytes());
        buf
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, PacketError> {
        if bytes.len() < 28 {
            return Err(PacketError::TooShort {
                expected: 28,
                actual: bytes.len(),
            });
        }
        Ok(Self {
            highest_seq: u64::from_be_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]),
            echoed_send_ts_us: u32::from_be_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]),
            receiver_ts_us: u32::from_be_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]),
            loss_permille: u16::from_be_bytes([bytes[16], bytes[17]]),
            jitter_us: u32::from_be_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]),
            decode_us: u32::from_be_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]),
            recv_fps_x10: u16::from_be_bytes([bytes[26], bytes[27]]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_header_and_events() {
        let h = PacketHeader::new(PacketType::VideoData, FLAG_ENCRYPTED | FLAG_KEYFRAME, 42, 9999, 123456, 1024);
        let raw = h.encode();
        assert_eq!(PacketHeader::decode(&raw).unwrap(), h);

        let gp = InputGamepadEvent {
            controller_index: 0,
            buttons: 0x1005,
            left_trigger: 200,
            right_trigger: 255,
            thumb_lx: -12000,
            thumb_ly: 32000,
            thumb_rx: 500,
            thumb_ry: -500,
        };
        assert_eq!(InputGamepadEvent::decode(&gp.encode()).unwrap(), gp);

        let ack = AckFeedback {
            highest_seq: 888,
            echoed_send_ts_us: 100_000,
            receiver_ts_us: 105_000,
            loss_permille: 15,
            jitter_us: 1200,
            decode_us: 2300,
            recv_fps_x10: 1200,
        };
        assert_eq!(AckFeedback::decode(&ack.encode()).unwrap(), ack);
    }
}
