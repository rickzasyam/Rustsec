/// Ultra-low-latency 48 kHz Stereo IMA-ADPCM audio codec (4:1 compression, 0 ms lookahead).
/// - 10 ms stereo @ 48 kHz = 480 stereo frames (960 i16 samples = 1920 bytes raw PCM)
/// - Encoded packet = 10-byte header + 480 bytes ADPCM = 490 bytes total (~392 kbps), fits in 1 UDP packet!
/// - Zero external C/CMake dependencies; runs identically on Windows host/client and Android NDK.

pub const AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: u16 = 2;
pub const AUDIO_FRAME_SAMPLES_PER_CH: usize = 480; // exactly 10 ms at 48 kHz

const INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];

const STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

#[derive(Debug, Clone, Copy, Default)]
struct ChannelState {
    predictor: i32,
    step_index: i32,
}

impl ChannelState {
    #[inline]
    fn encode_sample(&mut self, sample: i16) -> u8 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut diff = (sample as i32) - self.predictor;
        let mut nibble = 0u8;
        if diff < 0 {
            nibble = 8;
            diff = -diff;
        }
        let mut delta = step >> 3;
        if diff >= step {
            nibble |= 4;
            diff -= step;
            delta += step;
        }
        let half = step >> 1;
        if diff >= half {
            nibble |= 2;
            diff -= half;
            delta += half;
        }
        let quarter = step >> 2;
        if diff >= quarter {
            nibble |= 1;
            delta += quarter;
        }
        if (nibble & 8) != 0 {
            self.predictor = (self.predictor - delta).clamp(-32768, 32767);
        } else {
            self.predictor = (self.predictor + delta).clamp(-32768, 32767);
        }
        self.step_index = (self.step_index + INDEX_TABLE[nibble as usize]).clamp(0, 88);
        nibble
    }

    #[inline]
    fn decode_nibble(&mut self, nibble: u8) -> i16 {
        let step = STEP_TABLE[self.step_index as usize];
        let mut delta = step >> 3;
        if (nibble & 4) != 0 {
            delta += step;
        }
        if (nibble & 2) != 0 {
            delta += step >> 1;
        }
        if (nibble & 1) != 0 {
            delta += step >> 2;
        }
        if (nibble & 8) != 0 {
            self.predictor = (self.predictor - delta).clamp(-32768, 32767);
        } else {
            self.predictor = (self.predictor + delta).clamp(-32768, 32767);
        }
        self.step_index = (self.step_index + INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
        self.predictor as i16
    }
}

/// Picks an optimal initial IMA-ADPCM step index from the first few sample deltas so loud
/// transients/explosions at packet boundaries never suffer slope-overload distortion.
fn pick_initial_step_index(pcm: &[i16], channel_offset: usize) -> i32 {
    let frames = (pcm.len() / 2).min(16);
    if frames < 2 {
        return 16;
    }
    let mut max_delta = 0i32;
    for f in 1..frames {
        let prev = pcm[(f - 1) * 2 + channel_offset] as i32;
        let cur = pcm[f * 2 + channel_offset] as i32;
        max_delta = max_delta.max((cur - prev).abs());
    }
    let target_step = (max_delta / 2).max(7);
    STEP_TABLE
        .iter()
        .position(|&s| s >= target_step)
        .unwrap_or(88) as i32
}

/// Encodes interleaved stereo PCM16 `[L0, R0, L1, R1, ...]` into a self-contained packet
/// (immune to UDP packet loss because each packet carries its own initial predictor & step index!).
pub fn encode_stereo_adpcm(pcm: &[i16]) -> Vec<u8> {
    let stereo_frames = pcm.len() / 2;
    if stereo_frames == 0 {
        return Vec::new();
    }

    // Header (10 bytes):
    // [0..2] frame_count (u16)
    // [2..4] left_init_pred (i16)
    // [4]    left_step_index (u8)
    // [5..7] right_init_pred (i16)
    // [7]    right_step_index (u8)
    // [8..10] reserved (sample_rate_khz = 48, channels = 2)
    let mut left = ChannelState {
        predictor: pcm[0] as i32,
        step_index: pick_initial_step_index(pcm, 0),
    };
    let mut right = ChannelState {
        predictor: pcm[1] as i32,
        step_index: pick_initial_step_index(pcm, 1),
    };

    let remaining = stereo_frames - 1;
    let mut out = Vec::with_capacity(10 + remaining);
    out.extend_from_slice(&(stereo_frames as u16).to_be_bytes());
    out.extend_from_slice(&(pcm[0]).to_be_bytes());
    out.push(left.step_index as u8);
    out.extend_from_slice(&(pcm[1]).to_be_bytes());
    out.push(right.step_index as u8);
    out.push(48);
    out.push(2);

    // Pack 1 stereo frame (L nibble + R nibble) into 1 byte!
    for f in 1..stereo_frames {
        let ln = left.encode_sample(pcm[f * 2]);
        let rn = right.encode_sample(pcm[f * 2 + 1]);
        out.push((ln & 0x0F) | ((rn & 0x0F) << 4));
    }

    out
}

/// Decodes a self-contained stereo IMA-ADPCM packet back to interleaved stereo PCM16 `[L0, R0, ...]`.
pub fn decode_stereo_adpcm(packet: &[u8]) -> Option<Vec<i16>> {
    if packet.len() < 10 {
        return None;
    }
    let stereo_frames = u16::from_be_bytes([packet[0], packet[1]]) as usize;
    if stereo_frames == 0 || packet.len() < 10 + (stereo_frames - 1) {
        return None;
    }

    let l0 = i16::from_be_bytes([packet[2], packet[3]]);
    let l_idx = (packet[4] as i32).clamp(0, 88);
    let r0 = i16::from_be_bytes([packet[5], packet[6]]);
    let r_idx = (packet[7] as i32).clamp(0, 88);

    let mut left = ChannelState {
        predictor: l0 as i32,
        step_index: l_idx,
    };
    let mut right = ChannelState {
        predictor: r0 as i32,
        step_index: r_idx,
    };

    let mut pcm = Vec::with_capacity(stereo_frames * 2);
    pcm.push(l0);
    pcm.push(r0);

    for &byte in &packet[10..10 + (stereo_frames - 1)] {
        let ln = byte & 0x0F;
        let rn = (byte >> 4) & 0x0F;
        pcm.push(left.decode_nibble(ln));
        pcm.push(right.decode_nibble(rn));
    }

    Some(pcm)
}

/// Returns true if all samples in the PCM slice are effectively silent (saves WAN bandwidth).
pub fn is_silent_pcm(pcm: &[i16]) -> bool {
    pcm.iter().all(|&s| s.unsigned_abs() < 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_adpcm_10ms_roundtrip_high_snr() {
        let mut pcm = Vec::with_capacity(AUDIO_FRAME_SAMPLES_PER_CH * 2);
        for i in 0..AUDIO_FRAME_SAMPLES_PER_CH {
            let t = i as f32 / AUDIO_SAMPLE_RATE as f32;
            let l = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 20000.0) as i16;
            let r = ((2.0 * std::f32::consts::PI * 880.0 * t).sin() * 18000.0) as i16;
            pcm.push(l);
            pcm.push(r);
        }

        let pkt = encode_stereo_adpcm(&pcm);
        assert_eq!(pkt.len(), 10 + AUDIO_FRAME_SAMPLES_PER_CH - 1);
        assert!(pkt.len() < 512);

        let dec = decode_stereo_adpcm(&pkt).unwrap();
        assert_eq!(dec.len(), pcm.len());

        let mut sig_pow = 0.0f64;
        let mut err_pow = 0.0f64;
        for (&a, &b) in pcm.iter().zip(dec.iter()) {
            sig_pow += (a as f64) * (a as f64);
            let e = (a as f64) - (b as f64);
            err_pow += e * e;
        }
        let snr_db = 10.0 * (sig_pow / err_pow.max(1.0)).log10();
        assert!(snr_db > 30.0, "expected SNR > 30 dB, got {snr_db:.2} dB");
    }
}
