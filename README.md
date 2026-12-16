# Rustsec

Ultra-lightweight, **Zero-VPN**, low-latency remote gaming & desktop streaming engine built in Rust — designed specifically for:

- **Host:** Windows PC (optimized for **NVIDIA RTX 3070 NVENC** — HEVC 10-bit & 4:4:4 + DXGI Desktop Duplication)
- **Desktop Client:** 1 unified native app (**Host + Client in ONE binary**, zero Electron/Chromium bloat!) with **Work Mode (4:4:4 sharp text)** and **Game Mode**
- **Android Client (Phase 3):** **Xiaomi 11T (Dimensity 1200-Ultra 120Hz)** + **EasySMX M15** USB-C controller — combining **Chrome Remote Desktop-style pinch-to-zoom/pan** for desktop use with auto-switch **120Hz Fullscreen Game Mode**!
- **Any-Network Zero-VPN P2P:** Auto LAN (`<1 ms`), RFC 5389 STUN + NAT classification, Happy-Eyeballs UDP Hole Punching, ChaCha20-Poly1305 E2E encryption, Adaptive Reed-Solomon FEC, WAN Bufferbloat Congestion Control + Packet Pacing, and optional Jakarta/SG UDP relay fallback.

---

## Workspace Crates

| Crate | Purpose |
|---|---|
| `rustsec-protocol` | Cross-platform wire framing, ChaCha20-Poly1305 AEAD, Adaptive Reed-Solomon FEC, WAN Congestion Controller + Pacer, Signaling JSON |
| `rustsec-net` | Zero-VPN P2P transport: LAN auto-discovery, RFC 5389 STUN + Cone/Symmetric NAT detector, Happy-Eyeballs UDP hole punching, UDP port bridge (can also tunnel Apollo/Sunshine!) |
| `rustsec-signaling` | Standalone <10 MB Signaling + Emergency Zero-Knowledge UDP Relay Server |
| `rustsec-capture` | Windows Host Engine: DXGI Desktop Duplication, direct `nvEncodeAPI64.dll` RTX 3070 probe, fast 4:4:4 LZ4 codec, raw `SendInput` + EasySMX M15 / ViGEmBus input hooks |
| `rustsec-app` | Unified Native GUI App (Host + Client + Zoom/Pan Viewport + Telemetry HUD) + CLI (`diag`, `bench`, `host`, `connect`) |

---

## Quick Start

```powershell
# 1. Build entire workspace (release for max FPS & lowest latency)
cargo build --release

# 2. Check RTX 3070 NVENC, DXGI Capture, ViGEmBus & your ISP's NAT type!
cargo run --release -p rustsec-app -- diag

# 3. Run live end-to-end pipeline benchmark (DXGI -> 4:4:4 -> AEAD -> Adaptive FEC -> UDP under 5% WAN loss)
cargo run --release -p rustsec-app -- bench --frames 40 --sim-loss 5.0

# 4. Launch Unified Parsec-Style Native GUI (Host + Client in 1 app)
cargo run --release -p rustsec-app

# 5. (Optional WAN) Run your own mini Signaling + Emergency Relay server on a Jakarta/SG VPS
cargo run --release -p rustsec-signaling -- --ws-bind 0.0.0.0:8443 --relay-bind 0.0.0.0:8444 --token your-secret
```

See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the full roadmap including Hardware NVENC HEVC 10-bit/4:4:4 bitstream integration and Phase 3 Android Client (Xiaomi 11T + EasySMX M15).
