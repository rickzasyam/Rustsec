use crate::packet::{AckFeedback, StreamMode};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CongestionConfig {
    pub min_bitrate_kbps: u32,
    pub max_bitrate_kbps: u32,
    pub initial_bitrate_kbps: u32,
    pub target_fps: u32,
    pub max_fec_ratio: f32,
}

impl CongestionConfig {
    pub fn for_mode(mode: StreamMode) -> Self {
        match mode {
            StreamMode::Work444 => Self {
                min_bitrate_kbps: 2_500,
                max_bitrate_kbps: 45_000,
                initial_bitrate_kbps: 15_000,
                target_fps: 60,
                max_fec_ratio: 0.20,
            },
            StreamMode::GameLan => Self {
                min_bitrate_kbps: 6_000,
                max_bitrate_kbps: 80_000,
                initial_bitrate_kbps: 20_000,
                target_fps: 120,
                max_fec_ratio: 0.25,
            },
            StreamMode::GameWan => Self {
                min_bitrate_kbps: 3_000,
                max_bitrate_kbps: 45_000,
                initial_bitrate_kbps: 16_000,
                target_fps: 90,
                max_fec_ratio: 0.35,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CongestionSnapshot {
    pub target_bitrate_kbps: u32,
    pub fec_ratio: f32,
    pub rtt_ms: f32,
    pub min_rtt_ms: f32,
    pub queuing_delay_ms: f32,
    pub jitter_ms: f32,
    pub loss_percent: f32,
    pub is_lan_fastpath: bool,
}

/// Delay-gradient + loss adaptive bitrate & packet pacing controller.
/// Prevents 4G/5G bufferbloat spikes (Parsec BUD-style) while unlocking full bitrate on LAN.
#[derive(Debug, Clone)]
pub struct CongestionController {
    cfg: CongestionConfig,
    target_bitrate_kbps: f32,
    fec_ratio: f32,
    smoothed_rtt_us: f32,
    min_rtt_us: f32,
    jitter_us: f32,
    loss_rate: f32,
    initialized: bool,
    stable_ticks: u32,
}

impl CongestionController {
    pub fn new(mode: StreamMode) -> Self {
        let cfg = CongestionConfig::for_mode(mode);
        Self {
            target_bitrate_kbps: cfg.initial_bitrate_kbps as f32,
            fec_ratio: match mode {
                StreamMode::GameLan => 0.0,
                StreamMode::Work444 => 0.05,
                StreamMode::GameWan => 0.12,
            },
            cfg,
            smoothed_rtt_us: 0.0,
            min_rtt_us: f32::MAX,
            jitter_us: 0.0,
            loss_rate: 0.0,
            initialized: false,
            stable_ticks: 0,
        }
    }

    /// Dedicated WSS Relay profile tuned for Indonesia <-> Cloudflare Singapore:
    /// Starts crisp at 8 Mbps and adapts smoothly up to the user's configured cap (default 10 Mbps).
    pub fn new_wss_relay() -> Self {
        let cfg = CongestionConfig {
            min_bitrate_kbps: 3_500,
            max_bitrate_kbps: 10_000,
            initial_bitrate_kbps: 8_000,
            target_fps: 60,
            max_fec_ratio: 0.0,
        };
        Self {
            target_bitrate_kbps: cfg.initial_bitrate_kbps as f32,
            fec_ratio: 0.0,
            cfg,
            smoothed_rtt_us: 0.0,
            min_rtt_us: f32::MAX,
            jitter_us: 0.0,
            loss_rate: 0.0,
            initialized: false,
            stable_ticks: 0,
        }
    }

    pub fn set_mode(&mut self, mode: StreamMode) {
        self.cfg = CongestionConfig::for_mode(mode);
        self.target_bitrate_kbps = self
            .target_bitrate_kbps
            .clamp(self.cfg.min_bitrate_kbps as f32, self.cfg.max_bitrate_kbps as f32);
    }

    /// Applies a live user-configured bitrate ceiling (e.g., 5 / 8 / 10 / 15 / 25 / 50 Mbps).
    /// Immediately nudges target bitrate toward the new ceiling so quality changes are instant!
    pub fn set_max_bitrate_kbps(&mut self, max_kbps: u32) {
        let clamped_max = max_kbps.clamp(2_000, 100_000);
        let prev_max = self.cfg.max_bitrate_kbps;
        self.cfg.max_bitrate_kbps = clamped_max;
        self.cfg.min_bitrate_kbps = self.cfg.min_bitrate_kbps.min(clamped_max / 2).max(1_500);
        if clamped_max > prev_max {
            // Instant sharpness bump when the user raises Max Bitrate mid-stream!
            self.target_bitrate_kbps = self
                .target_bitrate_kbps
                .max((clamped_max as f32) * 0.88)
                .min(clamped_max as f32);
        } else {
            self.target_bitrate_kbps = self
                .target_bitrate_kbps
                .clamp(self.cfg.min_bitrate_kbps as f32, clamped_max as f32);
        }
    }

    /// Updates congestion state from receiver feedback and observed round-trip time.
    pub fn on_feedback(&mut self, now_us: u32, ack: &AckFeedback) -> CongestionSnapshot {
        // Ignore idle ACKs where no new video frame arrived since the previous ACK!
        // Previously, echoing a stale timestamp caused fake 1000ms+ RTT spikes that crushed bitrate to potato quality.
        if ack.echoed_send_ts_us == 0 {
            return self.snapshot();
        }
        let raw_rtt = now_us.wrapping_sub(ack.echoed_send_ts_us);
        // Guard against clock wrap or stale idle timestamps (> 2.5s)
        if raw_rtt > 2_500_000 {
            return self.snapshot();
        }
        let rtt_us = raw_rtt.max(200) as f32;
        if !self.initialized {
            self.initialized = true;
            self.smoothed_rtt_us = rtt_us;
            self.min_rtt_us = rtt_us;
        } else {
            self.smoothed_rtt_us = self.smoothed_rtt_us * 0.8 + rtt_us * 0.2;
            if rtt_us < self.min_rtt_us {
                self.min_rtt_us = rtt_us;
            } else {
                // Slow baseline drift so route changes don't permanently pin stale min RTT
                self.min_rtt_us += 2.0;
            }
        }

        self.jitter_us = ack.jitter_us as f32;
        self.loss_rate = (ack.loss_permille as f32) / 1000.0;
        let queuing_delay_us = (self.smoothed_rtt_us - self.min_rtt_us).max(0.0);

        let is_lan = self.min_rtt_us < 3_500.0 && self.loss_rate < 0.002;

        if is_lan {
            // Fast LAN path: zero FEC overhead, ramp smoothly toward LAN ceiling
            self.fec_ratio = 0.0;
            self.target_bitrate_kbps = (self.target_bitrate_kbps * 1.08 + 1500.0)
                .min(self.cfg.max_bitrate_kbps as f32);
            self.stable_ticks += 1;
        } else {
            // WAN path: tolerate normal 15-40ms internet/Cloudflare jitter so bitrate stays sharp!
            // Only cut bitrate when real queuing bloat exceeds 55ms or packet loss > 1.5%.
            let high_queue = queuing_delay_us > 55_000.0;
            let high_loss = self.loss_rate > 0.015;

            if high_queue || high_loss {
                self.stable_ticks = 0;
                let cut_factor = if self.loss_rate > 0.05 || queuing_delay_us > 120_000.0 {
                    0.82
                } else {
                    0.91
                };
                // Keep crisp minimum quality (3.5 Mbps floor on WAN) unless severe packet loss occurs
                let effective_min = if self.min_rtt_us > 15_000.0 {
                    self.cfg.min_bitrate_kbps.min(3_500) as f32
                } else {
                    self.cfg.min_bitrate_kbps as f32
                };
                self.target_bitrate_kbps = (self.target_bitrate_kbps * cut_factor).max(effective_min);

                // Scale FEC dynamically above observed loss rate
                let desired_fec = (self.loss_rate * 2.5 + 0.08).min(self.cfg.max_fec_ratio);
                self.fec_ratio = self.fec_ratio.max(desired_fec);
            } else if queuing_delay_us < 28_000.0 && self.loss_rate < 0.005 {
                self.stable_ticks += 1;
                if self.stable_ticks >= 2 {
                    // Smooth ramp back up toward crisp peak bitrate
                    self.target_bitrate_kbps = (self.target_bitrate_kbps * 1.07 + 450.0)
                        .min(self.cfg.max_bitrate_kbps as f32);
                    self.fec_ratio = (self.fec_ratio * 0.92).max(0.04);
                }
            }
        }

        self.snapshot()
    }

    pub fn snapshot(&self) -> CongestionSnapshot {
        let min_rtt = if self.initialized {
            self.min_rtt_us
        } else {
            0.0
        };
        let queue = (self.smoothed_rtt_us - min_rtt).max(0.0);
        CongestionSnapshot {
            target_bitrate_kbps: self.target_bitrate_kbps.round() as u32,
            fec_ratio: self.fec_ratio,
            rtt_ms: self.smoothed_rtt_us / 1000.0,
            min_rtt_ms: min_rtt / 1000.0,
            queuing_delay_ms: queue / 1000.0,
            jitter_ms: self.jitter_us / 1000.0,
            loss_percent: self.loss_rate * 100.0,
            is_lan_fastpath: self.initialized && min_rtt < 3_500.0 && self.loss_rate < 0.002,
        }
    }

    /// Computes inter-shard packet pacing delay so a large keyframe doesn't burst-drop on 4G/5G.
    pub fn pacing_interval(&self, shard_count: usize) -> Duration {
        if shard_count <= 2 || self.snapshot().is_lan_fastpath {
            return Duration::ZERO;
        }
        // Spread shards across 65% of one frame interval so packets arrive smoothly without bursting
        let frame_us = 1_000_000u64 / (self.cfg.target_fps.max(30) as u64);
        let spread_us = (frame_us * 65) / 100;
        let per_shard_us = (spread_us / shard_count as u64).min(1_200);
        Duration::from_micros(per_shard_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wan_bufferbloat_reduces_bitrate_and_raises_fec() {
        let mut cc = CongestionController::new(StreamMode::GameWan);
        // Baseline 25ms WAN RTT
        let base = AckFeedback {
            echoed_send_ts_us: 100_000,
            loss_permille: 0,
            ..Default::default()
        };
        let s0 = cc.on_feedback(125_000, &base);
        let initial = s0.target_bitrate_kbps;

        // Sudden 4G congestion: RTT jumps to 85ms (+60ms queue!) + 4% packet loss
        let congested = AckFeedback {
            echoed_send_ts_us: 200_000,
            loss_permille: 40,
            jitter_us: 15_000,
            ..Default::default()
        };
        let s1 = cc.on_feedback(285_000, &congested);
        assert!(s1.target_bitrate_kbps < initial);
        assert!(s1.fec_ratio >= 0.15);
    }

    #[test]
    fn lan_fastpath_disables_fec_and_ramps_bitrate() {
        let mut cc = CongestionController::new(StreamMode::GameLan);
        let lan_ack = AckFeedback {
            echoed_send_ts_us: 10_000,
            loss_permille: 0,
            ..Default::default()
        };
        let s = cc.on_feedback(10_800, &lan_ack); // 0.8 ms RTT
        assert!(s.is_lan_fastpath);
        assert_eq!(s.fec_ratio, 0.0);
        assert!(s.target_bitrate_kbps > 20_000);
    }
}
