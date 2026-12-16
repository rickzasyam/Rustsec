use crate::packet::{VideoCodec, VideoShardHeader, VIDEO_SHARD_HEADER_SIZE};
use crate::MAX_VIDEO_SHARD_BYTES;
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum FecError {
    #[error("empty frame payload")]
    EmptyFrame,
    #[error("frame too large for single FEC block: {0} bytes")]
    FrameTooLarge(usize),
    #[error("reed-solomon error: {0}")]
    ReedSolomon(String),
}

/// Encoded video shard ready for UDP packetization.
#[derive(Debug, Clone)]
pub struct EncodedShard {
    pub header: VideoShardHeader,
    pub is_parity: bool,
    pub payload: Vec<u8>,
}

/// Adaptive Reed-Solomon frame shard encoder.
/// - On LAN (`fec_ratio == 0.0`): emits 0 parity shards (zero CPU / zero bandwidth overhead).
/// - On WAN (`fec_ratio > 0.0`): computes proportional parity shards so packet loss recovers immediately without stalls.
pub fn encode_frame_shards(
    frame_id: u32,
    codec: VideoCodec,
    width: u16,
    height: u16,
    frame_bytes: &[u8],
    fec_ratio: f32,
) -> Result<Vec<EncodedShard>, FecError> {
    if frame_bytes.is_empty() {
        return Err(FecError::EmptyFrame);
    }

    let max_shard = MAX_VIDEO_SHARD_BYTES;
    let data_shards = frame_bytes.len().div_ceil(max_shard);
    if data_shards > 180 {
        return Err(FecError::FrameTooLarge(frame_bytes.len()));
    }

    let parity_shards = if fec_ratio <= 0.001 {
        0usize
    } else {
        let p = ((data_shards as f32) * fec_ratio).ceil() as usize;
        p.clamp(1, (255 - data_shards).min(64))
    };

    let shard_len = frame_bytes.len().div_ceil(data_shards);
    let mut shards: Vec<Vec<u8>> = Vec::with_capacity(data_shards + parity_shards);

    for i in 0..data_shards {
        let start = i * shard_len;
        let end = (start + shard_len).min(frame_bytes.len());
        let mut s = vec![0u8; shard_len];
        if start < frame_bytes.len() {
            s[..(end - start)].copy_from_slice(&frame_bytes[start..end]);
        }
        shards.push(s);
    }

    if parity_shards > 0 {
        for _ in 0..parity_shards {
            shards.push(vec![0u8; shard_len]);
        }
        let rs = ReedSolomon::new(data_shards, parity_shards)
            .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
        rs.encode(&mut shards)
            .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
    }

    let orig_frame_bytes = frame_bytes.len() as u32;
    let mut out = Vec::with_capacity(shards.len());
    for (idx, shard_data) in shards.into_iter().enumerate() {
        let hdr = VideoShardHeader {
            frame_id,
            shard_index: idx as u16,
            data_shards: data_shards as u16,
            parity_shards: parity_shards as u16,
            codec,
            reserved: 0,
            width,
            height,
            orig_frame_bytes,
        };
        let mut payload = Vec::with_capacity(VIDEO_SHARD_HEADER_SIZE + shard_data.len());
        payload.extend_from_slice(&hdr.encode());
        payload.extend_from_slice(&shard_data);
        out.push(EncodedShard {
            header: hdr,
            is_parity: idx >= data_shards,
            payload,
        });
    }

    Ok(out)
}

#[derive(Debug, Clone)]
pub struct ReassembledFrame {
    pub frame_id: u32,
    pub codec: VideoCodec,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
    pub recovered_with_fec: bool,
}

struct PendingFrame {
    header: VideoShardHeader,
    shards: Vec<Option<Vec<u8>>>,
    received_count: usize,
    parity_received: usize,
}

/// Ultra-low-latency FEC frame reassembler.
/// Keeps only a tiny bounded window of in-flight frames so stale frames never cause input-lag queues.
pub struct FecFrameCollector {
    pending: BTreeMap<u32, PendingFrame>,
    last_completed_frame: Option<u32>,
    max_pending_frames: usize,
    pub total_frames_ok: u64,
    pub total_fec_recoveries: u64,
    pub total_frames_dropped: u64,
}

impl Default for FecFrameCollector {
    fn default() -> Self {
        Self::new(4)
    }
}

impl FecFrameCollector {
    pub fn new(max_pending_frames: usize) -> Self {
        Self {
            pending: BTreeMap::new(),
            last_completed_frame: None,
            max_pending_frames: max_pending_frames.max(2),
            total_frames_ok: 0,
            total_fec_recoveries: 0,
            total_frames_dropped: 0,
        }
    }

    /// Feeds one raw video/FEC packet payload (starting with `VideoShardHeader`).
    /// Returns `Some(ReassembledFrame)` immediately once enough shards arrive.
    pub fn push_shard(&mut self, payload: &[u8]) -> Result<Option<ReassembledFrame>, FecError> {
        let hdr = VideoShardHeader::decode(payload)
            .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
        let shard_body = &payload[VIDEO_SHARD_HEADER_SIZE..];

        // Drop stale frames older than or equal to already completed frames (no backlog lag!)
        if let Some(last) = self.last_completed_frame {
            if hdr.frame_id <= last {
                return Ok(None);
            }
        }

        let total = (hdr.data_shards as usize) + (hdr.parity_shards as usize);
        let idx = hdr.shard_index as usize;
        if idx >= total || hdr.data_shards == 0 {
            return Ok(None);
        }

        let entry = self.pending.entry(hdr.frame_id).or_insert_with(|| PendingFrame {
            header: hdr,
            shards: vec![None; total],
            received_count: 0,
            parity_received: 0,
        });

        if entry.shards.len() != total {
            return Ok(None);
        }

        if entry.shards[idx].is_none() {
            entry.shards[idx] = Some(shard_body.to_vec());
            entry.received_count += 1;
            if idx >= hdr.data_shards as usize {
                entry.parity_received += 1;
            }
        }

        let ready = entry.received_count >= hdr.data_shards as usize;
        if ready {
            let mut pf = self.pending.remove(&hdr.frame_id).unwrap();
            let data_n = pf.header.data_shards as usize;
            let parity_n = pf.header.parity_shards as usize;

            let missing_data = (0..data_n).any(|i| pf.shards[i].is_none());
            let mut recovered_with_fec = false;

            if missing_data && parity_n > 0 {
                let rs = ReedSolomon::new(data_n, parity_n)
                    .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
                rs.reconstruct(&mut pf.shards)
                    .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
                recovered_with_fec = true;
                self.total_fec_recoveries += 1;
            } else if missing_data {
                return Ok(None);
            }

            let orig_len = pf.header.orig_frame_bytes as usize;
            let mut assembled = Vec::with_capacity(orig_len);
            for i in 0..data_n {
                if let Some(s) = &pf.shards[i] {
                    assembled.extend_from_slice(s);
                }
            }
            assembled.truncate(orig_len);

            self.last_completed_frame = Some(pf.header.frame_id);
            self.total_frames_ok += 1;

            // Drop all older incomplete frames immediately so display stays fresh
            let stale_ids: Vec<u32> = self
                .pending
                .keys()
                .copied()
                .filter(|&id| id < pf.header.frame_id)
                .collect();
            for stale in stale_ids {
                self.pending.remove(&stale);
                self.total_frames_dropped += 1;
            }

            return Ok(Some(ReassembledFrame {
                frame_id: pf.header.frame_id,
                codec: pf.header.codec,
                width: pf.header.width,
                height: pf.header.height,
                data: assembled,
                recovered_with_fec,
            }));
        }

        // Enforce strict pending frame limit
        while self.pending.len() > self.max_pending_frames {
            if let Some((&oldest, _)) = self.pending.iter().next() {
                self.pending.remove(&oldest);
                self.total_frames_dropped += 1;
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_lost_packets_on_wan_with_fec() {
        let original: Vec<u8> = (0..18_500u32).map(|i| (i % 251) as u8).collect();
        let shards = encode_frame_shards(1, VideoCodec::Hevc10Bit, 2400, 1080, &original, 0.25)
            .unwrap();
        assert!(shards.iter().any(|s| s.is_parity));

        let mut collector = FecFrameCollector::default();
        let mut recovered = None;

        // Simulate dropping first 3 data packets (4G/5G burst loss!)
        for (i, shard) in shards.iter().enumerate() {
            if i == 0 || i == 2 || i == 4 {
                continue;
            }
            if let Some(frame) = collector.push_shard(&shard.payload).unwrap() {
                recovered = Some(frame);
                break;
            }
        }

        let frame = recovered.expect("FEC must reconstruct frame despite 3 dropped packets");
        assert!(frame.recovered_with_fec);
        assert_eq!(frame.data, original);
        assert_eq!(collector.total_fec_recoveries, 1);
    }
}
