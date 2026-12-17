use crate::packet::{VideoCodec, VideoShardHeader, VIDEO_SHARD_HEADER_SIZE};
use crate::MAX_VIDEO_SHARD_BYTES;
use reed_solomon_erasure::galois_8::ReedSolomon;
use std::collections::BTreeMap;
use thiserror::Error;

/// Maximum data shards per Reed-Solomon GF(2^8) block.
/// Keeping each block <= 48 shards (~56 KB) keeps RS matrix math ultra-fast AND supports frames up to ~14 MB!
pub const MAX_DATA_SHARDS_PER_BLOCK: usize = 48;
pub const MAX_BYTES_PER_BLOCK: usize = MAX_DATA_SHARDS_PER_BLOCK * MAX_VIDEO_SHARD_BYTES;

#[derive(Debug, Error)]
pub enum FecError {
    #[error("empty frame payload")]
    EmptyFrame,
    #[error("frame too large for multi-block FEC: {0} bytes")]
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

/// Multi-Block Striped Adaptive Reed-Solomon frame shard encoder.
/// - Supports arbitrarily large 1080p/1440p/4K IDR keyframes (up to ~14 MB) by striping into fast <=48-shard RS blocks.
/// - On LAN (`fec_ratio == 0.0`): emits 0 parity shards (zero CPU / zero bandwidth overhead).
/// - On WAN (`fec_ratio > 0.0`): computes proportional parity shards per block so packet loss recovers immediately.
pub fn encode_frame_shards(
    frame_id: u32,
    codec: VideoCodec,
    width: u16,
    height: u16,
    frame_bytes: &[u8],
    fec_ratio: f32,
) -> Result<Vec<EncodedShard>, FecError> {
    encode_frame_shards_with_mtu(
        frame_id,
        codec,
        width,
        height,
        frame_bytes,
        fec_ratio,
        MAX_VIDEO_SHARD_BYTES,
    )
}

/// Like `encode_frame_shards`, but lets reliable transports (WSS Relay) use large 60 KB chunks
/// (1 whole video frame per WebSocket binary message instead of 50+ tiny 1.2 KB shards!).
/// 100% wire-compatible with `FecFrameCollector::push_shard` on all Windows & Android clients.
pub fn encode_frame_shards_with_mtu(
    frame_id: u32,
    codec: VideoCodec,
    width: u16,
    height: u16,
    frame_bytes: &[u8],
    fec_ratio: f32,
    max_shard_bytes: usize,
) -> Result<Vec<EncodedShard>, FecError> {
    if frame_bytes.is_empty() {
        return Err(FecError::EmptyFrame);
    }

    // Clamp each block's byte length to u16::MAX so `block_orig_bytes: u16` never overflows!
    let shard_cap = max_shard_bytes.clamp(512, 60_000);
    let max_bytes_per_block = (MAX_DATA_SHARDS_PER_BLOCK * shard_cap).min(60_000);
    let total_blocks = frame_bytes.len().div_ceil(max_bytes_per_block);
    if total_blocks > 255 {
        return Err(FecError::FrameTooLarge(frame_bytes.len()));
    }

    let orig_frame_bytes = frame_bytes.len() as u32;
    let mut out = Vec::new();

    for (block_idx, block_slice) in frame_bytes.chunks(max_bytes_per_block).enumerate() {
        let data_shards = block_slice.len().div_ceil(shard_cap).max(1);
        let parity_shards = if fec_ratio <= 0.001 {
            0usize
        } else {
            let p = ((data_shards as f32) * fec_ratio).ceil() as usize;
            p.clamp(1, (255 - data_shards).min(48))
        };

        let shard_len = block_slice.len().div_ceil(data_shards);
        let mut shards: Vec<Vec<u8>> = Vec::with_capacity(data_shards + parity_shards);

        for i in 0..data_shards {
            let start = i * shard_len;
            let end = (start + shard_len).min(block_slice.len());
            let mut s = vec![0u8; shard_len];
            if start < block_slice.len() {
                s[..(end - start)].copy_from_slice(&block_slice[start..end]);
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

        for (idx, shard_data) in shards.into_iter().enumerate() {
            let hdr = VideoShardHeader {
                frame_id,
                block_index: block_idx as u8,
                total_blocks: total_blocks as u8,
                shard_index: idx as u8,
                data_shards: data_shards as u8,
                parity_shards: parity_shards as u8,
                codec,
                width,
                height,
                block_orig_bytes: block_slice.len() as u16,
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

struct PendingBlock {
    data_shards: usize,
    parity_shards: usize,
    block_orig_bytes: usize,
    shards: Vec<Option<Vec<u8>>>,
    received_count: usize,
    completed: Option<Vec<u8>>,
    recovered_with_fec: bool,
}

struct PendingFrame {
    header: VideoShardHeader,
    blocks: Vec<Option<PendingBlock>>,
    completed_blocks: usize,
    any_fec_recovery: bool,
}

/// Ultra-low-latency Multi-Block FEC frame reassembler.
/// Reconstructs each stripe block as soon as K of K+P shards arrive, then emits the full frame immediately.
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
    pub fn push_shard(&mut self, payload: &[u8]) -> Result<Option<ReassembledFrame>, FecError> {
        let hdr = VideoShardHeader::decode(payload)
            .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
        let shard_body = &payload[VIDEO_SHARD_HEADER_SIZE..];

        if let Some(last) = self.last_completed_frame {
            if hdr.frame_id <= last {
                return Ok(None);
            }
        }

        let total_blocks = hdr.total_blocks as usize;
        let block_idx = hdr.block_index as usize;
        let data_n = hdr.data_shards as usize;
        let parity_n = hdr.parity_shards as usize;
        let total_shards = data_n + parity_n;
        let shard_idx = hdr.shard_index as usize;

        if total_blocks == 0 || block_idx >= total_blocks || data_n == 0 || shard_idx >= total_shards {
            return Ok(None);
        }

        let pf = self.pending.entry(hdr.frame_id).or_insert_with(|| PendingFrame {
            header: hdr,
            blocks: (0..total_blocks).map(|_| None).collect(),
            completed_blocks: 0,
            any_fec_recovery: false,
        });

        if pf.blocks.len() != total_blocks {
            return Ok(None);
        }

        let blk = pf.blocks[block_idx].get_or_insert_with(|| PendingBlock {
            data_shards: data_n,
            parity_shards: parity_n,
            block_orig_bytes: hdr.block_orig_bytes as usize,
            shards: vec![None; total_shards],
            received_count: 0,
            completed: None,
            recovered_with_fec: false,
        });

        if blk.completed.is_none() && blk.shards.len() == total_shards {
            if blk.shards[shard_idx].is_none() {
                blk.shards[shard_idx] = Some(shard_body.to_vec());
                blk.received_count += 1;
            }

            if blk.received_count >= blk.data_shards {
                let missing_data = (0..blk.data_shards).any(|i| blk.shards[i].is_none());
                if missing_data {
                    if blk.parity_shards == 0 {
                        return Ok(None);
                    }
                    let rs = ReedSolomon::new(blk.data_shards, blk.parity_shards)
                        .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
                    rs.reconstruct(&mut blk.shards)
                        .map_err(|e| FecError::ReedSolomon(e.to_string()))?;
                    blk.recovered_with_fec = true;
                    pf.any_fec_recovery = true;
                }

                let mut block_bytes = Vec::with_capacity(blk.block_orig_bytes);
                for i in 0..blk.data_shards {
                    if let Some(s) = &blk.shards[i] {
                        block_bytes.extend_from_slice(s);
                    }
                }
                block_bytes.truncate(blk.block_orig_bytes);
                blk.completed = Some(block_bytes);
                pf.completed_blocks += 1;
            }
        }

        if pf.completed_blocks == total_blocks {
            let pf = self.pending.remove(&hdr.frame_id).unwrap();
            let orig_len = pf.header.orig_frame_bytes as usize;
            let mut assembled = Vec::with_capacity(orig_len);
            for blk_opt in pf.blocks {
                if let Some(blk) = blk_opt {
                    if let Some(bytes) = blk.completed {
                        assembled.extend_from_slice(&bytes);
                    }
                }
            }
            assembled.truncate(orig_len);

            self.last_completed_frame = Some(pf.header.frame_id);
            self.total_frames_ok += 1;
            if pf.any_fec_recovery {
                self.total_fec_recoveries += 1;
            }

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
                recovered_with_fec: pf.any_fec_recovery,
            }));
        }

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
        let shards =
            encode_frame_shards(1, VideoCodec::Hevc10Bit, 2400, 1080, &original, 0.25).unwrap();
        assert!(shards.iter().any(|s| s.is_parity));

        let mut collector = FecFrameCollector::default();
        let mut recovered = None;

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

    #[test]
    fn handles_large_350kb_1080p_hevc_keyframe_with_multi_block_loss() {
        let original: Vec<u8> = (0..350_000u32).map(|i| ((i * 31) % 251) as u8).collect();
        let shards =
            encode_frame_shards(7, VideoCodec::Hevc10Bit, 1920, 1080, &original, 0.20).unwrap();
        assert!(shards[0].header.total_blocks >= 6);

        let mut collector = FecFrameCollector::default();
        let mut recovered = None;

        // Drop 1 packet from every single block (~2% burst loss across 350 KB IDR keyframe!)
        for shard in &shards {
            if shard.header.shard_index == 1 {
                continue;
            }
            if let Some(frame) = collector.push_shard(&shard.payload).unwrap() {
                recovered = Some(frame);
                break;
            }
        }

        let frame = recovered.expect("Multi-block FEC must reconstruct 350 KB keyframe");
        assert!(frame.recovered_with_fec);
        assert_eq!(frame.data, original);
    }
}
