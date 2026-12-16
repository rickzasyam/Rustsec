<p align="center">
  <img src="assets/rustsec-logo.png" width="128" alt="Rustsec Logo" />
</p>

# Rustsec

Ultra-lightweight (**7.67 MB** unified native `rustsec.exe` — zero Electron!), **Zero-VPN**, low-latency remote gaming & desktop streaming engine built in Rust.

📱 **Android APK (ARM64 — Xiaomi 11T 120Hz / EasySMX M15 / Chrome-RD Pinch-to-Zoom):** [Download latest `rustsec-android.apk`](https://github.com/rickzasyam/Rustsec/releases/tag/android-latest)

- **Host:** Windows PC — **Zero-Copy D3D11 DXGI Desktop Duplication (`0.48 ms`)** → **GPU BGRA→NV12 (`0.07 ms`)** → **Hardware NVENC HEVC / H.264 MFT** with live mid-stream dynamic bitrate adaptation + **10ms 48 kHz Stereo WASAPI Loopback Audio** (zero-lookahead IMA-ADPCM ~392 kbps) + **Active ViGEmBus Xbox 360 Controller & Rumble Feedback** (for EasySMX M15 / Android controllers)
- **Desktop Client:** 1 unified native app (**Host + Client in ONE `rustsec.exe`!**) with **D3D11 DXVA GPU Hardware Decoding (`HEVCVideoExtension` / `MSH264DecoderMFT`)**, **Chrome Remote Desktop-style Zoom/Pan**, full Keyboard + Mouse + Wheel input forwarding, WASAPI audio playback, and real-time Latency HUD
- **Any-Network Zero-VPN P2P:** Auto LAN (`<1 ms`), RFC 5389 STUN + Cone/Symmetric NAT detector, Happy-Eyeballs UDP Hole Punching, ChaCha20-Poly1305 E2E encryption, **Multi-Block Striped Adaptive Reed-Solomon FEC** (handles multi-MB 1080p/1440p/4K IDR keyframes), WAN Bufferbloat Congestion Control + Packet Pacing, and a **2.24 MB** standalone Signaling + Emergency UDP Relay server.

---

## Verified Real-World Benchmark (RTX 3070, Live 1920×1080 HEVC, `--release`, 5% Simulated WAN Loss)

| Stage / Metric | Measured Result |
|---|---|
| Unified Desktop Binary (`rustsec.exe`) | **7.67 MB** (Host + Client + Native GUI + Audio) |
| Signaling + Relay Binary (`rustsec-signaling.exe`) | **2.24 MB** |
| Zero-Copy DXGI VRAM Capture | **0.48–0.79 ms** |
| GPU BGRA → NV12 (`D3D11 VideoProcessorBlt`) | **0.07 ms** |
| Hardware NVENC HEVC 1080p Encode | **3.5–4.8 ms** |
| ChaCha20-Poly1305 AEAD + Multi-Block RS-FEC + UDP | **0.35–0.65 ms** |
| D3D11 DXVA GPU Decode + GPU NV12→RGBA | **6.62 ms** (`59/60` frames 1:1 low-latency!) |
| **Total Local Pipeline Latency** | **12.16 ms** *(sub-1 frame @ 60Hz)* |
| Avg Compressed 1080p HEVC Frame | **9.6 KB** (**844× compression** vs 8.1 MB raw) |
| System Audio | **48 kHz Stereo, 10 ms frames, >30 dB SNR, ~392 kbps** |

---

## Workspace Crates

| Crate | Purpose |
|---|---|
| `rustsec-protocol` | Cross-platform wire framing, ChaCha20-Poly1305 AEAD, Multi-Block Striped Adaptive Reed-Solomon FEC, 10ms Stereo IMA-ADPCM Audio Codec, WAN Congestion Controller + Packet Pacer, Signaling JSON |
| `rustsec-net` | Zero-VPN P2P transport: LAN auto-discovery, RFC 5389 STUN + NAT classifier, Happy-Eyeballs UDP hole punching, Audio + Gamepad rumble channels, and optional UDP port bridge |
| `rustsec-signaling` | Standalone 2.24 MB WebSocket Signaling + Emergency Zero-Knowledge UDP Relay Server |
| `rustsec-capture` | Windows Media & Input Engine: Zero-Copy DXGI Capture, GPU BGRA↔NV12/RGBA VideoProcessors, Hardware NVENC MFT Encoder, D3D11 DXVA GPU Video Decoder, WASAPI Loopback/Playback Audio, `SendInput`, and active `vigem-rust` ViGEmBus Xbox 360 + rumble backend |
| `rustsec-app` (`rustsec.exe`) | Unified Native GUI App (Host + Client + WAN Signaling Connect + Zoom/Pan + Full Input + Telemetry HUD) + CLI (`diag`, `bench`, `host`, `connect`) |
| `rustsec-android-ffi` + `android/` | Native Android ARM64 Client (`rustsec-android.apk`) — 120Hz MediaTek/Android `KEY_LOW_LATENCY` MediaCodec, 48kHz AudioTrack, Chrome Remote Desktop Pinch-to-Zoom & Trackpad, Auto **EasySMX M15** Game Mode + Rumble |

---

## Quick Start

```powershell
# 1. Build optimized release binaries (7.67 MB rustsec.exe + 2.24 MB signaling server)
cargo build --release

# 2. Check GPU NVENC, Media Foundation Hardware MFTs, WASAPI Audio, ViGEmBus & ISP NAT type
.\target\release\rustsec.exe diag

# 3. Run live 1080p Zero-Copy Hardware NVENC + DXVA GPU Decode benchmark (5% WAN loss)
.\target\release\rustsec.exe bench --frames 60 --sim-loss 5.0

# 4. Launch Unified Native GUI (Parsec-style: Host + Client in 1 app)
.\target\release\rustsec.exe

# 5. (Optional WAN) Run your own Signaling + Emergency Relay server on a Jakarta/SG VPS
.\target\release\rustsec-signaling.exe --ws-bind 0.0.0.0:8443 --relay-bind 0.0.0.0:8444 --token your-secret
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full roadmap including **Phase 3 Native Android Client (Xiaomi 11T Dimensity 1200-Ultra 120Hz + EasySMX M15 + Chrome Remote Desktop pinch-to-zoom)**.
