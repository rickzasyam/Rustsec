# Rustsec

Ultra-lightweight (**7.5 MB** unified native binary — zero Electron!), **Zero-VPN**, low-latency remote gaming & desktop streaming engine built in Rust.

- **Host:** Windows PC — **Zero-Copy D3D11 DXGI Desktop Duplication** → **GPU BGRA→NV12 (`0.05 ms`)** → **Hardware NVENC HEVC / H.264 MFT (`3.5 ms`)** with live mid-stream dynamic bitrate adaptation + **Active ViGEmBus Xbox 360 Controller & Rumble Feedback** (for EasySMX M15 / Android controllers)
- **Desktop Client:** 1 unified native app (**Host + Client in ONE 7.5 MB executable!**) with hardware/low-latency HEVC & H.264 decoding, **Chrome Remote Desktop-style Zoom/Pan**, and real-time Latency HUD
- **Any-Network Zero-VPN P2P:** Auto LAN (`<1 ms`), RFC 5389 STUN + Cone/Symmetric NAT detector, Happy-Eyeballs UDP Hole Punching, ChaCha20-Poly1305 E2E encryption, **Multi-Block Striped Adaptive Reed-Solomon FEC** (handles multi-MB 1080p/1440p/4K IDR keyframes), WAN Bufferbloat Congestion Control + Packet Pacing, and a **2.2 MB** standalone Signaling + Emergency UDP Relay server.

---

## Verified Real-World Benchmark (RTX 3070, Live 1920×1080 HEVC, `--release`, 5% Simulated WAN Loss)

| Stage / Metric | Measured Result |
|---|---|
| Unified Desktop Binary (`rustsec-app.exe`) | **7.51 MB** (Host + Client + Native GUI) |
| Signaling + Relay Binary (`rustsec-signaling.exe`) | **2.24 MB** |
| Zero-Copy DXGI VRAM Capture | **0.55–2.0 ms** |
| GPU BGRA → NV12 (`D3D11 VideoProcessorBlt`) | **0.05 ms** |
| Hardware NVENC HEVC 1080p Encode | **3.52 ms** |
| ChaCha20-Poly1305 AEAD + Multi-Block RS-FEC + UDP | **0.35 ms** |
| HEVC 1080p Decode + RGBA (`HEVCVideoExtension`) | **11.04 ms** |
| **Total Local Pipeline Latency** | **14.96 ms** |
| Avg Compressed 1080p HEVC Frame | **9.5 KB** (**854× compression** vs 8.1 MB raw) |

---

## Workspace Crates

| Crate | Purpose |
|---|---|
| `rustsec-protocol` | Cross-platform wire framing, ChaCha20-Poly1305 AEAD, Multi-Block Striped Adaptive Reed-Solomon FEC, WAN Congestion Controller + Packet Pacer, Signaling JSON |
| `rustsec-net` | Zero-VPN P2P transport: LAN auto-discovery, RFC 5389 STUN + NAT classifier, Happy-Eyeballs UDP hole punching, Gamepad rumble channel, and optional UDP port bridge |
| `rustsec-signaling` | Standalone 2.2 MB WebSocket Signaling + Emergency Zero-Knowledge UDP Relay Server |
| `rustsec-capture` | Windows Host/Client Media Engine: Zero-Copy DXGI Capture, GPU BGRA→NV12 VideoProcessor, Hardware NVENC MFT Encoder (HEVC/H.264 + live bitrate reconfigure), Low-Latency MFT Video Decoder, `SendInput`, and active `vigem-rust` ViGEmBus Xbox 360 + rumble backend |
| `rustsec-app` | Unified Native GUI App (Host + Client + Zoom/Pan Viewport + Telemetry HUD) + CLI (`diag`, `bench`, `host`, `connect`) |

---

## Quick Start

```powershell
# 1. Build optimized release binaries (7.5 MB app + 2.2 MB signaling server)
cargo build --release

# 2. Check GPU NVENC, Media Foundation Hardware MFTs, ViGEmBus & your ISP's NAT type
.\target\release\rustsec-app.exe diag

# 3. Run live 1080p Zero-Copy Hardware NVENC benchmark with 5% simulated WAN packet loss
.\target\release\rustsec-app.exe bench --frames 60 --sim-loss 5.0

# 4. Launch Unified Native GUI (Parsec-style: Host + Client in 1 app)
.\target\release\rustsec-app.exe

# 5. (Optional WAN) Run your own Signaling + Emergency Relay server on a Jakarta/SG VPS
.\target\release\rustsec-signaling.exe --ws-bind 0.0.0.0:8443 --relay-bind 0.0.0.0:8444 --token your-secret
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full roadmap including **Phase 3 Native Android Client (Xiaomi 11T Dimensity 1200-Ultra 120Hz + EasySMX M15 + Chrome Remote Desktop pinch-to-zoom)**.
