use anyhow::Result;
use rustsec_capture::input::check_vigem_installed;
use rustsec_capture::nvenc::probe_gpu_and_nvenc;
use rustsec_net::lan::detect_local_lan_ipv4;
use rustsec_net::stun::probe_nat;
use rustsec_protocol::signaling::NatType;
use tokio::net::UdpSocket;

pub async fn run_diagnostics() -> Result<()> {
    println!("============================================================");
    println!("  RUSTSEC — HARDWARE & ZERO-VPN NAT DIAGNOSTICS");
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

    // 2. DXGI Desktop Duplication Probe
    println!("\n[2] WINDOWS DXGI DESKTOP DUPLICATION");
    #[cfg(windows)]
    {
        match rustsec_capture::dxgi::DxgiCapturer::new(0) {
            Ok(mut cap) => {
                println!("  Primary Monitor    : {}x{}", cap.width, cap.height);
                match cap.capture_rgba(250, 2) {
                    Ok(Some(frame)) => {
                        println!(
                            "  Live Capture Test  : OK ({}x{} scaled in {:.2} ms)",
                            frame.width,
                            frame.height,
                            frame.capture_us as f32 / 1000.0
                        );
                    }
                    Ok(None) => {
                        println!("  Live Capture Test  : OK (screen static during 250ms window — 0 wasted bandwidth!)");
                    }
                    Err(e) => println!("  Live Capture Test  : WARN ({e})"),
                }
            }
            Err(e) => println!("  DXGI Capture Init  : FAILED ({e})"),
        }
    }

    // 3. Gamepad Driver (EasySMX M15 -> ViGEmBus)
    println!("\n[3] INPUT & GAMEPAD (EasySMX M15 Ready)");
    println!("  Windows SendInput  : READY (raw FPS mouse + absolute touch/zoom + scancode keys)");
    println!(
        "  ViGEmBus Driver    : {}",
        if check_vigem_installed() {
            "INSTALLED (virtual Xbox 360 / DualSense ready!)"
        } else {
            "NOT INSTALLED (install ViGEmBus when ready for EasySMX M15 Android gaming)"
        }
    );

    // 4. Zero-VPN LAN + STUN NAT Classification
    println!("\n[4] ZERO-VPN NETWORK & STUN NAT PROBE");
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
            println!("  WAN P2P Verdict    : SYMMETRIC NAT (CGNAT/Strict Router). Direct P2P works against Cone peers via port prediction; Jakarta Relay fallback recommended for Hard-to-Hard.");
        }
        NatType::Unknown => {
            println!("  WAN P2P Verdict    : Could not reach public STUN servers (check internet/firewall). LAN <1ms works normally.");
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
