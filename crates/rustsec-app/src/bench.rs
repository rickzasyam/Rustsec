use anyhow::Result;
use rustsec_protocol::congestion::CongestionController;
use rustsec_protocol::crypto::{PeerRole, SessionCipher};
use rustsec_protocol::fec::{encode_frame_shards, FecFrameCollector};
use rustsec_protocol::packet::{AckFeedback, PacketHeader, PacketType, StreamMode};
use std::time::Instant;
use tokio::net::UdpSocket;

/// Benchmarks the REAL Phase 2B Full-1080p Zero-Copy GPU NVENC Pipeline end-to-end:
/// DXGI VRAM -> D3D11 VideoProcessor (BGRA->NV12) -> Hardware NVENC MFT (with live bitrate reconfigure) ->
/// ChaCha20-Poly1305 AEAD -> Adaptive RS-FEC (under simulated WAN loss) -> UDP Socket ->
/// Hardware Media Foundation Decoder MFT!
pub async fn run_pipeline_benchmark(frames: u32, sim_loss_percent: f32) -> Result<()> {
    println!("============================================================");
    println!(
        "  RUSTSEC HARDWARE NVENC + DXVA BENCHMARK ({frames} frames, sim WAN loss = {sim_loss_percent:.1}%)"
    );
    println!("============================================================");

    #[cfg(not(windows))]
    {
        return Err(anyhow!("Hardware NVENC MFT benchmark requires Windows"));
    }

    #[cfg(windows)]
    {
        use rustsec_capture::dxgi::DxgiCapturer;
        use rustsec_capture::gpu_convert::GpuBgraToNv12;
        use rustsec_capture::hw_decoder::HwVideoDecoder;
        use rustsec_capture::hw_encoder::HwVideoEncoder;

        let mut capturer = DxgiCapturer::new(0)?;
        let width = capturer.width;
        let height = capturer.height;

        // Grab a live desktop GPU texture (or create a crisp 1080p GPU test texture if screen is completely idle)
        let mut live_tex = None;
        let mut capture_ms = 0.0f32;
        for _ in 0..4 {
            if let Ok(Some((tex, cap_us))) = capturer.capture_gpu_texture(80) {
                live_tex = Some(tex);
                capture_ms = cap_us as f32 / 1000.0;
                break;
            }
        }

        let gpu_bgra = if let Some(t) = live_tex {
            println!("  Source Surface          -> LIVE DXGI VRAM {width}x{height} (captured in {capture_ms:.2} ms)");
            t
        } else {
            let t = capturer.create_test_bgra_texture()?;
            println!("  Source Surface          -> Synthetic VRAM {width}x{height} (desktop was idle)");
            t
        };

        let gpu_conv = GpuBgraToNv12::new(
            capturer.device(),
            capturer.context(),
            width,
            height,
            width,
            height,
        )?;
        let mut hw_enc = HwVideoEncoder::new(
            capturer.device(),
            gpu_conv.out_width,
            gpu_conv.out_height,
            60,
            18_000,
            true,
        )?;
        let mut hw_dec = HwVideoDecoder::new(hw_enc.codec, gpu_conv.out_width, gpu_conv.out_height)?;

        println!(
            "  Active Hardware Encoder -> {} ({:?}, hw={})",
            hw_enc.encoder_name, hw_enc.codec, hw_enc.is_hardware
        );
        println!(
            "  Active Video Decoder    -> {} (DXVA GPU={})",
            hw_dec.decoder_name, hw_dec.is_dxva_gpu
        );

        let tx_sock = UdpSocket::bind("127.0.0.1:0").await?;
        let rx_sock = UdpSocket::bind("127.0.0.1:0").await?;
        let rx_addr = rx_sock.local_addr()?;

        let host_cipher = SessionCipher::from_shared_secret("bench-secret", 999, PeerRole::Host);
        let mut client_cipher =
            SessionCipher::from_shared_secret("bench-secret", 999, PeerRole::Client);
        let mut fec_collector = FecFrameCollector::default();
        let mut cc = CongestionController::new(StreamMode::GameWan);

        let sim_ack = AckFeedback {
            echoed_send_ts_us: 100_000,
            loss_permille: (sim_loss_percent * 10.0) as u16,
            jitter_us: 4_000,
            ..Default::default()
        };
        let snap = cc.on_feedback(128_000, &sim_ack);
        // Exercise live mid-stream NVENC bitrate reconfigure!
        hw_enc.set_bitrate_kbps(snap.target_bitrate_kbps);
        hw_enc.force_keyframe();

        println!(
            "  WAN Congestion Adapt    -> live NVENC bitrate={} kbps, FEC={:.0}%, RTT={:.1} ms",
            hw_enc.current_bitrate_kbps,
            snap.fec_ratio * 100.0,
            snap.rtt_ms
        );

        let fec_ratio = (sim_loss_percent / 100.0 * 2.5 + 0.12).clamp(0.15, 0.35);
        let drop_stride = if sim_loss_percent > 0.1 {
            (100.0 / sim_loss_percent).round().max(6.0) as usize
        } else {
            usize::MAX
        };

        let mut total_conv_us = 0u64;
        let mut total_enc_us = 0u64;
        let mut total_net_us = 0u64;
        let mut total_dec_us = 0u64;
        let mut encoded_count = 0u32;
        let mut decoded_count = 0u32;
        let mut recovered_count = 0u32;
        let mut total_bitstream_bytes = 0usize;
        let mut seq = 1u64;
        let mut buf = [0u8; 4096];

        // Prime + encode `frames` frames
        for f in 1..=(frames + 2) {
            // Grab fresh live desktop frame if desktop updated, else re-encode current VRAM frame
            let src_tex = match capturer.capture_gpu_texture(0) {
                Ok(Some((fresh, _))) => fresh,
                _ => gpu_bgra.clone(),
            };

            let t_conv = Instant::now();
            let nv12_tex = gpu_conv.convert(&src_tex)?;
            total_conv_us += t_conv.elapsed().as_micros() as u64;

            let Some(bitstream) = hw_enc.encode_nv12_texture(&nv12_tex, f as u64)? else {
                continue;
            };
            encoded_count += 1;
            total_enc_us += bitstream.encode_us as u64;
            total_bitstream_bytes += bitstream.data.len();

            // Mid-run test of dynamic bitrate reconfiguration without restarting NVENC
            if encoded_count == frames / 2 {
                hw_enc.set_bitrate_kbps(12_000);
            }

            let t_net = Instant::now();
            let shards = encode_frame_shards(
                encoded_count,
                bitstream.codec,
                width as u16,
                height as u16,
                &bitstream.data,
                fec_ratio,
            )?;

            let mut reassembled_opt = None;
            for (i, shard) in shards.iter().enumerate() {
                // Only drop when there are enough parity shards to recover
                if drop_stride != usize::MAX
                    && shards.len() >= 4
                    && (i + encoded_count as usize) % drop_stride == 0
                {
                    continue;
                }
                seq += 1;
                let ptype = if shard.is_parity {
                    PacketType::VideoFec
                } else {
                    PacketType::VideoData
                };
                let hdr = PacketHeader::new(ptype, 0, 999, seq, 0, 0);
                let wire = host_cipher.seal_packet(hdr, &shard.payload)?;
                tx_sock.send_to(&wire, rx_addr).await?;

                let (n, _) = rx_sock.recv_from(&mut buf).await?;
                let (_rhdr, plain) = client_cipher.open_packet(&buf[..n])?;
                if let Some(reassembled) = fec_collector.push_shard(&plain)? {
                    reassembled_opt = Some(reassembled);
                    break;
                }
            }
            total_net_us += t_net.elapsed().as_micros() as u64;

            if let Some(frame) = reassembled_opt {
                if frame.recovered_with_fec {
                    recovered_count += 1;
                }
                if let Ok(Some(dec_frame)) = hw_dec.decode_frame(&frame.data) {
                    decoded_count += 1;
                    total_dec_us += dec_frame.decode_us as u64;
                }
            }

            if encoded_count >= frames {
                break;
            }
        }

        let n_enc = encoded_count.max(1) as f64;
        let n_dec = decoded_count.max(1) as f64;
        let avg_conv = (total_conv_us as f64 / n_enc) / 1000.0;
        let avg_enc = (total_enc_us as f64 / n_enc) / 1000.0;
        let avg_net = (total_net_us as f64 / n_enc) / 1000.0;
        let avg_dec = (total_dec_us as f64 / n_dec) / 1000.0;
        let avg_kb = (total_bitstream_bytes as f64 / n_enc) / 1024.0;
        let est_total = avg_conv + avg_enc + avg_net + avg_dec;

        println!("\n  [FULL-RES {width}x{height} END-TO-END RESULTS]");
        println!("  Frames Encoded / Decoded: {} / {} (FEC recovered: {})", encoded_count, decoded_count, recovered_count);
        println!("  Avg GPU BGRA->NV12 Time : {:.2} ms (Zero-Copy VRAM)", avg_conv);
        println!("  Avg Hardware NVENC Time : {:.2} ms", avg_enc);
        println!("  Avg AEAD+FEC+UDP Time   : {:.2} ms", avg_net);
        println!("  Avg HW Decode+RGBA Time : {:.2} ms", avg_dec);
        println!("  Total Pipeline Latency  : {:.2} ms (excluding WAN wire RTT)", est_total);
        println!("  Avg Compressed Frame    : {:.1} KB (raw 1080p = 8100 KB -> {:.0}x compression!)", avg_kb, 8100.0 / avg_kb.max(0.1));
        println!("============================================================\n");
        Ok(())
    }
}
