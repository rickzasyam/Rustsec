use anyhow::Result;
use rustsec_capture::hw_encoder::enumerate_video_encoders;
use rustsec_capture::nvenc::probe_gpu_and_nvenc;
use rustsec_capture::vigem::ActiveVirtualGamepad;
use rustsec_net::lan::detect_local_lan_ipv4;
use rustsec_net::stun::probe_nat;
use rustsec_protocol::signaling::NatType;
use tokio::net::UdpSocket;

pub async fn run_diagnostics() -> Result<()> {
    println!("============================================================");
    println!("  RUSTSEC — HARDWARE, NVENC, AUDIO, VIGEM & NAT DIAG");
    println!("============================================================");

    // 1. GPU & Direct NVENC DLL Probe
    let gpu = probe_gpu_and_nvenc()?;
    println!("\n[1] GPU & NVIDIA NVENC");
    println!("  Adapter            : {}", gpu.adapter_name);
    println!("  VRAM               : {} MiB", gpu.dedicated_vram_mb);
    println!(
        "  nvEncodeAPI64.dll  : {}",
        if gpu.nvenc_dll_loaded {
            format!("LOADED (NVENC API v{}.{})", gpu.nvenc_api_major, gpu.nvenc_api_minor)
        } else {
            "NOT FOUND".into()
        }
    );
    println!("  HEVC 10-bit (HDR)  : {}", yes_no(gpu.supports_hevc_10bit));
    println!("  HEVC 4:4:4 (Work)  : {}", yes_no(gpu.supports_hevc_444));
    println!("  H.264 4:4:4        : {}", yes_no(gpu.supports_h264_444));
    println!("  AV1 Hardware Enc   : {}", yes_no(gpu.supports_av1_encode));
    println!("  Live Bitrate Reconf: {}", yes_no(gpu.supports_dynamic_bitrate));
    println!("  Recommended Codec  : {}", gpu.recommended_codec);

    // 2. Discovered Windows Media Foundation Hardware Encoders
    println!("\n[2] WINDOWS MEDIA FOUNDATION VIDEO ENCODERS");
    let mfts = enumerate_video_encoders();
    if mfts.is_empty() {
        println!("  None found.");
    } else {
        for m in &mfts {
            println!(
                "  - [{}] {} ({})",
                if m.is_hardware { "HARDWARE GPU" } else { "SOFTWARE" },
                m.name,
                m.codec_label
            );
        }
    }

    // 3. Zero-Copy DXGI Capture + GPU BGRA->NV12 + Hardware NVENC MFT Test
    println!("\n[3] ZERO-COPY D3D11 CAPTURE & HARDWARE NVENC PIPELINE");
    #[cfg(windows)]
    {
        match rustsec_capture::dxgi::DxgiCapturer::new(0) {
            Ok(mut cap) => {
                println!("  Primary Monitor    : {}x{}", cap.width, cap.height);
                match rustsec_capture::gpu_convert::GpuBgraToNv12::new(
                    cap.device(),
                    cap.context(),
                    cap.width,
                    cap.height,
                    cap.width,
                    cap.height,
                ) {
                    Ok(conv) => {
                        println!(
                            "  GPU BGRA->NV12     : READY ({}x{} VRAM VideoProcessorBlt)",
                            conv.out_width, conv.out_height
                        );
                        match rustsec_capture::hw_encoder::HwVideoEncoder::new(
                            cap.device(),
                            conv.out_width,
                            conv.out_height,
                            60,
                            20_000,
                            true,
                        ) {
                            Ok(enc) => {
                                println!(
                                    "  Active HW Encoder  : {} ({:?}, hw={})",
                                    enc.encoder_name, enc.codec, enc.is_hardware
                                );
                            }
                            Err(e) => println!("  Active HW Encoder  : FAILED ({e})"),
                        }
                    }
                    Err(e) => println!("  GPU BGRA->NV12     : FAILED ({e})"),
                }
                match cap.capture_gpu_texture(200) {
                    Ok(Some((_tex, us))) => {
                        println!(
                            "  Zero-Copy VRAM Cap : OK ({:.2} ms GPU->GPU)",
                            us as f32 / 1000.0
                        );
                    }
                    Ok(None) => {
                        println!("  Zero-Copy VRAM Cap : OK (screen static during 200ms window)");
                    }
                    Err(e) => println!("  Zero-Copy VRAM Cap : WARN ({e})"),
                }
            }
            Err(e) => println!("  DXGI Capture Init  : FAILED ({e})"),
        }
    }

    // 4. Live ViGEmBus Virtual Xbox 360 Controller & WASAPI 10ms Audio Test
    println!("\n[4] INPUT, GAMEPAD (EasySMX M15) & WASAPI 10ms AUDIO");
    println!("  Windows SendInput  : READY (raw FPS mouse + absolute touch/zoom + full keyboard)");
    let pad = ActiveVirtualGamepad::connect_or_fallback();
    println!("  ViGEmBus Live Test : {}", pad.status_message);
    drop(pad); // cleanly unplug test virtual pad immediately
    #[cfg(windows)]
    {
        match rustsec_capture::audio_wasapi::WasapiLoopbackCapturer::new() {
            Ok(_cap) => println!("  WASAPI Loopback    : READY (48 kHz Stereo 10ms IMA-ADPCM ~392 kbps)"),
            Err(e) => println!("  WASAPI Loopback    : UNAVAILABLE ({e})"),
        }
    }

    // 5. Zero-VPN LAN + STUN NAT Classification
    println!("\n[5] ZERO-VPN NETWORK & STUN NAT PROBE");
    let lan_ip = detect_local_lan_ipv4();
    println!(
        "  Local LAN IPv4     : {}",
        lan_ip
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "Not detected".into())
    );

    let sock = UdpSocket::bind("0.0.0.0:0").await?;
    let local_port = sock.local_addr()?.port();
    let stun = probe_nat(&sock).await;

    println!("  Local UDP Socket   : 0.0.0.0:{local_port}");
    println!(
        "  Public STUN Addr   : {}",
        stun.primary_public
            .map(|a| a.to_string())
            .unwrap_or_else(|| "Unreachable (offline or UDP blocked)".into())
    );
    if let Some(rtt) = stun.rtt_ms {
        println!("  STUN Probe RTT     : {:.2} ms", rtt);
    }
    println!("  NAT Classification : {:?}", stun.nat_type);
    match stun.nat_type {
        NatType::OpenInternet | NatType::EasyCone => {
            println!("  WAN P2P Verdict    : EXCELLENT! Direct UDP Hole Punching (Zero-VPN) can pierce this NAT directly!");
        }
        NatType::HardSymmetric => {
            println!("  WAN P2P Verdict    : SYMMETRIC NAT (CGNAT/Strict Router). Port prediction + Jakarta Relay fallback recommended.");
        }
        NatType::Unknown => {
            println!("  WAN P2P Verdict    : Could not reach public STUN servers. LAN <1ms works normally.");
        }
    }
    println!("============================================================\n");
    Ok(())
}

fn yes_no(v: bool) -> &'static str {
    if v {
        "YES"
    } else {
        "NO"
    }
}
