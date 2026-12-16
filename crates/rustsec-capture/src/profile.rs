use rustsec_protocol::packet::StreamMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamProfile {
    pub mode: StreamMode,
    pub label: String,
    pub target_fps: u32,
    pub chroma_444: bool,
    pub hdr_10bit: bool,
    pub max_bitrate_mbps: u32,
    /// Optional scale factor for instant software/tile preview fallback (1 = native, 2 = half-res).
    pub preview_downscale: u32,
}

impl StreamProfile {
    pub fn for_mode(mode: StreamMode) -> Self {
        match mode {
            StreamMode::Work444 => Self {
                mode,
                label: "Work Mode (4:4:4 Sharp Text)".into(),
                target_fps: 60,
                chroma_444: true,
                hdr_10bit: false,
                max_bitrate_mbps: 45,
                preview_downscale: 2,
            },
            StreamMode::GameLan => Self {
                mode,
                label: "Game LAN (120Hz Ultra-Low Latency)".into(),
                target_fps: 120,
                chroma_444: false,
                hdr_10bit: true,
                max_bitrate_mbps: 180,
                preview_downscale: 2,
            },
            StreamMode::GameWan => Self {
                mode,
                label: "Game WAN (4G/5G Adaptive + FEC)".into(),
                target_fps: 90,
                chroma_444: false,
                hdr_10bit: true,
                max_bitrate_mbps: 35,
                preview_downscale: 3,
            },
        }
    }
}
