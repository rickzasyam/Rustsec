# Rustsec Architecture & Roadmap

## Core Design Principles

1. **Zero-VPN Networking (Direct Userspace UDP):**
   - No Tailscale, no Windows Wintun, no Android `VpnService` conflict with corporate VPNs.
   - Single multiplexed UDP socket with MTU-safe packets (`<= 1240 bytes`) to eliminate 4G/5G IP fragmentation.
   - Happy-Eyeballs path selection: `Direct LAN (<1ms)` > `Direct P2P IPv6` > `Direct P2P IPv4 (STUN Hole Punching)` > `Emergency Relay (Jakarta/SG VPS)`.
2. **Parsec BUD-Style WAN Resilience:**
   - Delay-gradient + packet-loss `CongestionController` prevents 4G/5G bufferbloat spikes by lowering bitrate immediately when queuing delay exceeds 14 ms.
   - Inter-shard `PacketPacer` spreads frame bursts evenly across 65% of the frame interval.
   - Adaptive Reed-Solomon FEC (`0%` on LAN, `10%–35%` on lossy WAN) recovers lost packets in-flight without waiting for TCP retransmits or IDR keyframe freezes.
3. **Tailored for RTX 3070 + Xiaomi 11T (Dimensity 1200-Ultra) + EasySMX M15:**
   - **RTX 3070 (Ampere NVENC Gen-7):** Optimal codecs are **HEVC 10-bit** (gaming) and **HEVC/H.264 4:4:4** (office work). Dynamic bitrate reconfigure without restarting sessions.
   - **Xiaomi 11T (2400×1080 @ 120Hz):** Requires `MediaFormat.KEY_LOW_LATENCY = 1`, MediaTek vendor low-latency flag, `preferredDisplayModeId` 120Hz lock, and OpenGL ES `SurfaceView` renderer for BOTH sub-frame gaming latency and smooth Chrome Remote Desktop-style **pinch-to-zoom & pan**.

---

## Phased Delivery Roadmap

### Phase 1 (Implemented) — Zero-VPN P2P Core, Crypto, Adaptive FEC & Signaling
- `rustsec-protocol`: Binary framing, ChaCha20-Poly1305 AEAD + 128-packet replay window, Reed-Solomon FEC, Congestion Controller & Packet Pacer.
- `rustsec-net`: LAN broadcast discovery, RFC 5389 STUN + Cone/Symmetric NAT detector, concurrent UDP Hole Puncher, UDP Relay Envelope, and optional Apollo/Sunshine Zero-VPN UDP Bridge.
- `rustsec-signaling`: Standalone WebSocket Signaling + zero-knowledge UDP Relay Server.

### Phase 2 (Implemented ✅) — Unified Windows App + Zero-Copy NVENC + ViGEmBus
- **Done (Phase 2A & 2B):**
  1. Single 7.5 MB native `eframe/egui` app (Host + Client + Zoom/Pan + Telemetry HUD + `diag`/`bench` CLI).
  2. **Zero-Copy D3D11 DXGI Desktop Duplication** → **GPU BGRA→NV12 (`0.05 ms` VRAM `VideoProcessorBlt`)** → **Hardware NVENC HEVC/H.264 MFT (`3.52 ms` @ 1080p)** on dedicated OS thread!
  3. **Live Mid-Stream Dynamic Bitrate Reconfigure** wired directly from WAN `CongestionController` → `HwVideoEncoder::set_bitrate_kbps()`.
  4. **Multi-Block Striped Adaptive Reed-Solomon FEC** supporting up to ~14 MB IDR keyframes (`0.35 ms` AEAD+FEC+UDP in release).
  5. **Low-Latency Media Foundation Video Decoder** on dedicated OS thread + fast unrolled BT.709 NV12→RGBA converter.
  6. **Active `vigem-rust` ViGEmBus Xbox 360 Virtual Controller + Game Rumble Forwarding** (`PacketType::GamepadRumble`) ready for EasySMX M15!
- **Next Optional Tuning (Phase 2C):**
  1. Attach `IMFDXGIDeviceManager` + direct D3D11 swapchain render on `HwVideoDecoder` to shave client decode from ~11 ms down to ~2–3 ms (GPU NVDEC zero-copy).
  2. Direct **Virtual Display Driver (VDD)** automation so PC monitor can stay off while dynamically matching client resolution (2400×1080@120Hz for Xiaomi 11T, 16:10 for office laptop).
  3. Native audio streaming (WASAPI Loopback → Opus low-latency 10ms frames).

### Phase 3 — Native Android Client (Xiaomi 11T + EasySMX M15)
- Compile `rustsec-protocol` + `rustsec-net` as `librustsec_android.so` via `cargo-ndk` (`aarch64-linux-android`).
- Kotlin shell + `MediaCodec` (`video/hevc`, `KEY_LOW_LATENCY = 1`, `KEY_OPERATING_RATE = Short.MAX_VALUE`, `vendor.mtk.ext.vdec.low-latency = 1`) -> OpenGL ES `SurfaceView` locked at **120Hz**.
- **Auto-Switch UX:**
  - **EasySMX M15 plugged in (USB-C):** Fullscreen 20:9 @ 120Hz Game Mode, raw `InputDevice` polling -> `InputGamepadEvent` packets + haptic rumble feedback.
  - **Unplugged / Touch Mode:** Chrome Remote Desktop-style **pinch-to-zoom & pan**, trackpad cursor mode, quick keyboard shortcut bar (`Ctrl/Alt/Win/Esc`).
