<div align="center">
  <img src="assets/strata-icon-1024.png" width="104" height="104" alt="Strata Remote" />
  <h1>Strata Remote</h1>
  <p><strong>Zero-subscription, single-UDP end-to-end encrypted cross-platform remote desktop &amp; 4K 120Hz game streaming suite</strong></p>
  <p>
    <strong>English</strong> · <a href="README.zh-CN.md">简体中文</a>
  </p>
  <p>
    <a href="https://github.com/suuk324/StrataRemote/releases/latest"><img src="https://img.shields.io/badge/Release-v5.0.0-111827?style=flat-square&logo=github" alt="Release v5.0.0" /></a>
    <img src="https://img.shields.io/badge/Platforms-Windows%2010%2F11%20%7C%20iOS%2016%2B%20%7C%20Android%208%2B-10B981?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/Engine-Pure%20Rust%20v5%20(No%20OpenSSL%20%2F%20No%20str0m)-2563EB?style=flat-square" alt="Pure Rust v5 Engine" />
    <img src="https://img.shields.io/badge/Transport-Single%20UDP%2047990%20E2EE-6366F1?style=flat-square" alt="Single UDP 47990 E2EE" />
    <img src="https://img.shields.io/badge/iOS-Free%20SideStore%20Single%20Target-F59E0B?style=flat-square" alt="SideStore Ready" />
    <img src="https://img.shields.io/badge/Android-3%20ABI%20%2B%2016%20KiB%20Aligned-059669?style=flat-square" alt="Android 16 KiB" />
  </p>
  <p>
    <a href="#empirical-performance-baseline">Benchmarks</a> ·
    <a href="#7-connection-modes">7 Connection Modes</a> ·
    <a href="#architecture--media-pipeline">Architecture</a> ·
    <a href="#quick-start">Quick Start</a> ·
    <a href="#3-minute-free-self-hosting">Self-Hosting</a> ·
    <a href="#build-from-source">Build</a>
  </p>
</div>

---

**Strata Remote** is a pure-Rust, zero-subscription remote desktop and low-latency streaming suite spanning **Windows (Host & Native Player)**, **iOS / iPadOS (SideStore free-signing ready)**, and **Android (3-ABI + 16 KiB page aligned)**.

Built from the ground up in **v5.0.0** on the unified **`strata-core`** transport engine—completely free of `str0m`, OpenSSL, AWS-LC, and `native-tls`—Strata Remote punches directly across campus NAT3 and mobile 5G NAT4 CGNAT in **72 ms**, decodes **HDR10 & YUV 4:4:4 in sub-millisecond to 2.4 ms**, and works out of the box with **zero monthly fees** even completely offline over LAN or USB tethering.

---

## Empirical Performance Baseline

All metrics below are measured directly on real hardware & cross-carrier networks (see [docs/v5/01-empirical-baseline.md](docs/v5/01-empirical-baseline.md)):

| Metric | Test Environment & Configuration | Measured Result |
| :--- | :--- | :--- |
| **5G Symmetric NAT4 Traversal** | Campus Wired NAT3 (behind TUN bypass) ↔ China Mobile 5G NAT4 (`512` stride-`126` grid × `128` sockets) | **72 ms** lightweight punch (`5/5` continuous collision tests passed in `63–98 ms`) |
| **5G P2P Round-Trip Latency** | Real cross-carrier P2P vs Cloudflare TURN TLS 443 | **15.4 ms min / 31.4 ms avg RTT** (over **10× faster** than `408 ms` TLS relay) |
| **5G P2P 12 Mbps Burst Stability** | Host → 5G downlink (`1200 B` packets, `1,500` packets) | **1,500 / 1,500 received (`0.00%` loss)** at **12.03 Mbps** |
| **Windows Native Decode + Present** | Pure-Rust `strata-win-player` (D3D11 + MF D3D11VA + dynamic NVDEC zero-copy) | **0.65 ms** (HDR10) · **2.39 ms** (YUV 4:4:4) |
| **Hardware Cursor & Recovery** | Dedicated `MSG_CURSOR` + `GF(2⁸)` Cauchy RS-FEC + `6 ms` NACK + NVENC RFI | **240 Hz** decoupled cursor · **Zero `7×RTT` frame stalls** |
| **Production MTU & Socket Buffers** | Enforced across Windows, iOS, and Android (`SO_RCVBUF = 4 MiB` / `SO_SNDBUF = 2 MiB`) | LAN `≤ 1360 B` · WAN/5G `≤ 1180 B` · Relay `≤ 1100 B` |

---

## 7 Connection Modes

Every client connects through the unified `strata-core` v5 matrix—no cloud dependency is ever required on local or wired links:

| Mode | Name | Trigger & Use Case | Transport & Security | Target Latency |
| :--- | :--- | :--- | :--- | :--- |
| **Mode 1** | **Zero-Internet Offline LAN** | Same Wi-Fi / dorm / corporate intranet / **no internet** | Bonjour mDNS (`_strata-remote._udp.local.` + `_lumadesk._udp.local.`) → direct 1.5-RTT E2EE UDP `:47990` | `< 20 ms` connect · `1–5 ms` RTT |
| **Mode 2** | **USB Zero-Latency Wired** | iPhone/iPad USB tethering (`172.20.10.x`), Android RNDIS (`192.168.42.x`), USB-C NIC | Automatically prioritizes wired/tether interfaces over wireless/cloud routes | `0.5–2 ms` RTT · `100+ Mbps` |
| **Mode 3** | **6-Path WAN P2P (Device Space)** | Cross-province / 5G / campus / home broadband | `GroupHub` DO WebSocket (or EMQX E2EE) 1.5-RTT exchange racing: **LAN IPv4 · Mesh (`Tailscale`/`EasyTier`/`ZeroTier`/`WireGuard`) · IPv6 · UPnP/NAT-PMP · Cone STUN · Pigeonhole + Birthday-Paradox 5G Punch** | `72 ms` punch · `15–45 ms` RTT |
| **Mode 4** | **Adaptive Multi-Proto TURN + 15s Hot-Upgrade** | Dual symmetric NAT4 (no IPv6) or strict UDP-blocked firewalls | Activates after `900 ms` direct-first window; races custom `coturn` > Cloudflare TURN across **UDP 3478 / TCP 3478 / TLS 443**; probes direct every `15 s` for zero-drop upgrade | Custom `~25 ms` · CF `183–250 ms` |
| **Mode 5** | **9-Digit Temporary Assist** | Ad-hoc support for PC or **Android controlled device** (never pollutes Device Space) | Win/iOS/Android → Windows or Android (`AssistCaptureService` + `AssistGestureService`); gated by manual approval or one-time 6-digit PIN | Full v5 P2P & RS-FEC |
| **Mode 6** | **Manual IP / DDNS Direct** | Non-multicast enterprise networks, port forwarding, private VPNs | Tucked cleanly under Remote Assist → Manual Direct (`host:port`) | Zero cloud dependency |
| **Mode 7** | **Headless File / Terminal** | Fast file access or shell commands without waking GPU capture/decode | Same v5 tunnel with `mode = "headless"`, jumping straight to Stream 1/2 PTY & file service | Minimal battery & 5G data |

---

## Architecture & Media Pipeline

```text
+-----------------------------------------------------------------------------------+
|                        Zero-Subscription Discovery & Signaling                    |
|   Offline Bonjour mDNS (_strata-remote._udp)   |   CF DO GroupHub / EMQX E2EE     |
+------------------------------------------------+----------------------------------+
                                                 | 1.5-RTT X25519 + Ed25519 + HKDF
+------------------------------------------------v----------------------------------+
|            Pure Rust v5 Engine (strata-core + lumadesk-proto + strata-core-ffi)   |
|  * 3-Stream Priority Isolation:                                                   |
|      Stream 0 (Realtime): Input, 240Hz Hardware Cursor, Opus+RED Audio, NACK/RFI  |
|      Stream 1 (Reliable): Control, Display/Window Switch, PTY, Text Clipboard     |
|      Stream 2 (Bulk):     SHA-256 Chunked Files, 96KB Image Clipboard, Thumbs     |
|  * Dedicated OS UDP Pacer (10 KB microsecond burst cap) + Dynamic RS-FEC          |
+---------+------------------------+---------------------------+--------------------+
          |                        |                           |
+---------v---------+    +---------v---------+       +---------v---------+
| Windows Host      |    | Windows Player    |       | Mobile Clients    |
| (lumadesk-host)   |    | (strata-win-player|       | iOS 16+ (Metal)   |
| DXGI/WGC + NVENC  |    | D3D11 + MF D3D11VA|       | Android 8+ (3-ABI |
| HDR10 / 4:4:4 /   |    | + dynamic NVDEC   |       |  + 16 KiB aligned)|
| Privacy / ViGEm   |    | Flip HDR10 + LL   |       | Touch/Pad/Assist  |
+-------------------+    +-------------------+       +-------------------+
```

### Key Engineering Highlights
- **Zero-Copy Windows Host & Native Player**: Windows Host uses `HighResFrameTimer` (rolling absolute beat, `sync_channel(1)` backpressure, single DXGI+NVENC init, `SetThreadExecutionState`). The native `strata-win-player` renders seamlessly inside a single borderless window via Flip-Model `IDXGISwapChain3` (`ALLOW_TEARING`, `WaitableObject`), supporting Intel/AMD/NVIDIA universal MF D3D11VA plus dynamic `nvcuvid.dll` NVDEC 4:4:4/HDR10 acceleration, `WM_INPUT` raw mouse, and focus-safe `WH_KEYBOARD_LL` hotkeys.
- **Zero-Black-Screen Privacy Curtain**: Pure user-mode `WDA_EXCLUDEFROMCAPTURE` window overlay with instant hardware hotkey unlock & workstation lock (`Ctrl + Alt + Home`), never altering physical monitor topology or installing unstable display filter drivers.
- **iOS / iPadOS Flagship Craft**: Strictly single Target (`com.strata.app`), zero third-party Swift dependencies, iOS 16.0+, dual-guarded native Liquid Glass (`#if compiler(>=6.2)` + `#available(iOS 26.0, *)`), Metal EDR HDR10 & YUV 4:4:4, Apple Pencil pressure/tilt, Magic Keyboard remapping, Picture-in-Picture, and customizable Virtual Game Controls.
- **Android 1:1 Parity + Controlled Assist**: Rebuilt in Material 3 / Compose with 3-ABI (`arm64-v8a`, `armeabi-v7a`, `x86_64`) + **16 KiB ELF page alignment**, MediaCodec HEVC/HDR10, 240 Hz cursor overlay, gamepad/touchpad/direct-touch modes, and full Android-as-host screen/accessibility remote assist (`AssistCaptureService` + `AssistGestureService`).

---

## Quick Start

### 1. Windows (Host & Controller)
1. Download the portable **`Strata.exe`** or the installer **`StrataRemote-Setup-5.0.0-x64.exe`** from [Releases](https://github.com/suuk324/StrataRemote/releases/latest).
2. Launch **Strata Remote**. If prompted in **Settings → Advanced Network**, click **One-Click Fix** once to allow UDP `47990` in Windows Firewall and enable IPv6 on physical NICs.
3. Click **Manage Device Space** to scan/sync with your phone, tablet, or other Windows PCs—or run **One-Click Plain-Language Diagnostics** to check NAT type, IPv6, and relay readiness.

### 2. iOS / iPadOS (Free Apple ID via SideStore)
- **Option A — SideStore Wireless Source (Recommended, Wi-Fi auto-refresh)**
  1. Install [SideStore](https://sidestore.io/) on your iPhone or iPad.
  2. Open **SideStore → Sources → `+`** and add:
     ```text
     https://raw.githubusercontent.com/suuk324/StrataRemote/main/source.json
     ```
  3. Install **Strata 远程 / Strata Remote**, trust your developer certificate under **Settings → General → VPN & Device Management**, and enable **Developer Mode**.
- **Option B — Manual IPA Sideload (Sideloadly / AltStore)**
  ```text
  https://github.com/suuk324/StrataRemote/releases/latest/download/Strata.ipa
  ```

### 3. Android (Android 8.0+ / API 26+)
1. Download the universal 3-ABI APK (`arm64-v8a`, `armeabi-v7a`, `x86_64`, 16 KiB page aligned) from [Releases](https://github.com/suuk324/StrataRemote/releases/latest).
2. Install and grant local network / camera permissions as needed for LAN discovery and QR pairing.

---

## 3-Minute Free Self-Hosting

Strata Remote works out of the box with zero configuration. When you want a dedicated signaling endpoint or fallback relay under strict symmetric NATs:

### A. Free Cloudflare Worker Signaling (`workers/signal-worker`)
Provides **100,000 free requests/day** using Durable Objects (`SignalRoom` & `GroupHub`) with **zero database setup**. All payloads remain end-to-end encrypted ciphertext.
```bash
cd workers/signal-worker
npm install
npx wrangler deploy
```
Paste your `https://your-worker.workers.dev` URL into **Advanced Network → Worker URL** across your devices.

### B. Free Cloudflare TURN or 1-Line Docker `coturn`
- **Cloudflare TURN (1 TB/month free)**: In [Cloudflare Dashboard](https://dash.cloudflare.com/) → **Calls / Realtime → TURN App**, create a key/token and enter it under **Settings → Advanced Network** (encrypted at rest via Windows DPAPI / platform Keystore).
- **1-Line Docker `coturn` on your own VPS** (open UDP/TCP `3478` and TCP `443`):
  ```bash
  docker run -d --name strata-turn --restart unless-stopped --network host \
    coturn/coturn -n --log-file=stdout --lt-cred-mech \
    --user=strata:your-strong-secret \
    --realm=turn.example.com --listening-port=3478 --tls-listening-port=443
  ```

---

## Repository Structure

| Path | Description |
| :--- | :--- |
| `host-windows/` | Rust workspace (`lumadesk-proto`, `strata-core`, `strata-core-ffi`, `strata-win-player`, `lumadesk-host`, `lumadesk-net`, `lumadesk-capture`, `lumadesk-encode`, `lumadesk-audio`, `lumadesk-input`, `lumadesk-svc`) |
| `client-ipad/` | Native iOS/iPadOS SwiftUI + Metal + VideoToolbox app (`com.strata.app`, single target) + `native-assist` |
| `client-android/` | Native Android Kotlin + Jetpack Compose + Rust JNI client (`com.strata.remote`, 3 ABI + 16 KiB) |
| `workers/signal-worker/` | Zero-DB Cloudflare Worker + Durable Objects (`SignalRoom` & `GroupHub`) signaling relay |
| `installer/` | Inno Setup 6 Windows installer script (`StrataRemoteSetup.iss`) |
| `protocol/` | Cross-platform protocol spec & `golden_vectors.json` verified across Rust & Swift |
| `docs/v5/` | Empirical baseline measurements, architecture spec, and M0–M6 execution plan |

---

## Build from Source

- **Windows (Rust stable MSVC, WebView2 built into Windows 10/11)**:
  ```powershell
  cargo test --manifest-path host-windows/Cargo.toml --workspace
  cargo build --manifest-path host-windows/Cargo.toml --release -p lumadesk-host
  ```
- **iOS / iPadOS (macOS + Xcode 16 + XcodeGen + Rust iOS targets)**:
  ```bash
  sh client-ipad/Scripts/build-strata-core-ios.sh all
  swift test --package-path client-ipad
  cd client-ipad && xcodegen generate
  xcodebuild -project Strata.xcodeproj -scheme Strata -configuration Release -sdk iphoneos CODE_SIGNING_ALLOWED=NO build
  ```
- **Android (JDK 21 + Android SDK 36 + NDK `28.2.13676358` + `cargo-ndk`)**:
  ```powershell
  cd client-android
  .\gradlew.bat :app:testDebugUnitTest :app:assembleDebug
  ```

---

## Engineering & Compatibility Notes

- **Seamless Upgrade Compatibility**: Windows configuration continues using `%APPDATA%\Strata\host_config.json` (strictly UTF-8 without BOM), iOS keeps `com.strata.app`, and Android keeps `com.strata.remote`.
- **Optional Lock-Screen / UAC Service**: Portable `Strata.exe` runs unprivileged in the active user session. To unlock Windows lock screens, interact with UAC prompts, or send `Ctrl+Alt+Del`, place `lumadesk-svc.exe` beside the host binary and run `.\lumadesk-svc.exe --install` as Administrator.
- **Gamepad & Kernel Anti-Cheat**: Keyboard/mouse input uses standard user-mode APIs. Optional Xbox 360 gamepad emulation uses open-source `ViGEmBus`; disable virtual gamepad drivers before launching kernel-level anti-cheat games (e.g., Vanguard / ACE).
