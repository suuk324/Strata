# Strata Remote（Strata 远程）v5.0 — 完整架构、全连接模式、功能总表与技术规范

> **设计原则**：一次性把全部连接模式、全端功能、既有王牌特性与大众通用性全部纳入 v5.0 统一设计，避免“边做边漏、回头返工”。

---

## 1. 全场景 7 大连接模式总览（覆盖 0 外网到 5G 极端 NAT）

任何终端在发起连接时，均走 `strata-core` 统一连接矩阵，绝不再出现“断外网连不上局域网”或“5G 只能走中继”的割裂：

| 模式 | 名称 | 触发方式与适用场景 | 技术路径 | 预期性能 |
|---|---|---|---|---|
| **Mode 1** | **纯离线局域网直连（Zero-Internet LAN）** | 同 Wi-Fi / 宿舍 / 内网 / **彻底无外网（断网/飞机模式）** | 宿主通过 Bonjour mDNS 广播 `_strata-remote._udp.local.`（兼容探测 `_lumadesk._udp.local.`），客户端直接向 `:47990` 发 UDP 1.5-RTT E2EE 握手（凭 `GroupSecret` 或已固定 Ed25519 认证），**完全不经过任何云端信令**；有外网时也优先直走此路径跳过 240ms 云信令往返。 | 建连 `< 20ms`<br/>RTT `1–5ms`<br/>MTU `1360B` |
| **Mode 2** | **USB 有线零延迟直连** | iPhone/iPad USB 共享网络 (`172.20.10.x`)、Android USB RNDIS (`192.168.42.x`)、USB-C 有线网卡直连 | 网卡发现器将 USB 有线/共享网卡识别为最高优先级 LAN 接口，自动通过 mDNS/直连 UDP 建立零丢包有线串流（绝不误过滤 `172.20.10.x`）。 | RTT `0.5–2ms`<br/>带宽 `100+ Mbps` |
| **Mode 3** | **设备空间外网 P2P 一键直连（6 路并发竞速）** | 跨省/跨网/5G/校园网/家庭宽带（覆盖 **85–90% 大众外网场景**） | 通过 `GroupHub` DO WebSocket（或免费公共 EMQX E2EE 兜底）1.5-RTT 交换候选后，并行竞速：<br/>**3a.** 同内网私网 IPv4（跨子网/校园网同楼）<br/>**3b.** Mesh 组网 IP 自动发现（`Tailscale 100.64.0.0/10` / `EasyTier` / `ZeroTier` / `WireGuard`）<br/>**3c.** 公网 IPv6 直连（家宽+5G 主力）<br/>**3d.** UPnP IGD / NAT-PMP 自动映射<br/>**3e.** STUN 锥型直连（NAT1/2/3 ↔ NAT1/2/3）<br/>**3f.** **抽屉网格 + 生日悖论 5G 对撞**（NAT1/2/3 ↔ NAT4，同时兼容顺序 CGNAT 与随机 CGNAT） | 5G 实测：<br/>打穿 `72ms`<br/>RTT `15–45ms`<br/>`12Mbps 0%` 丢包 |
| **Mode 4** | **多协议自适应中继 + 15s 后台热升直连** | 极端双端 NAT4（且无 IPv6）或企业严管 UDP 防火墙（约 10% 场景） | 直连优先保护窗 `900ms` 后才激活，按优先级并发竞速：<br/>**4a.** 用户自建国内 `coturn`（UDP/TCP 3478 + TLS 443，约 20–35ms，彻底修复 v4 忽略自定义 TURN 的 Bug）<br/>**4b.** 免费 Cloudflare TURN（并行竞速 UDP 3478 / TCP 3478 / TLS 443，取最低 RTT 且丢包 `<5%` 者；`ChannelBind 400/403` 永久记忆降级）<br/>进入中继后每 `15s` 后台静默探测，一旦直连打通无缝原子热切换。 | 自建国内 `25ms`<br/>免费 CF `183–250ms` |
| **Mode 5** | **临时远程协助模式（9 位设备码 + 一次性 PIN）** | 临时帮亲友/陌生人修电脑或控安卓手机，**绝不污染「我的设备」列表** | 支持 **Win/iOS/Android → Windows 电脑** 与 **Win/iOS/Android → Android 手机被控端**（完整保留 `AssistCaptureService` + `AssistGestureService`）；底层统一切入 `strata-core` v5 享全部 5G P2P 与 RS-FEC；强约束人工确认或一次性 6 位 PIN，断开立即作废。 | 跨网同享 5G P2P |
| **Mode 6** | **手动 IP / DDNS 直连（高级连接）** | 禁组播 mDNS 的企业内网、公网 IP/端口转发、私有 WireGuard/DDNS 用户 | 收纳于「远程协助 → 手动直连 / 设置 → 高级网络」，输入 `host:port` 直接发起 v5 E2EE UDP 握手，不污染主页极简视觉。 | 零云端依赖 |
| **Mode 7** | **无画面极速模式（Headless 文件/终端）** | 仅需取电脑文件或敲终端命令，不想唤醒录屏/解码器 | 复用同一套 v5 穿透与加密会话，握手携带 `mode = "headless"`，跳过 DXGI/NVENC 与端侧视频解码器，毫秒直达 Stream 1/2 终端与文件服务。 | 极低功耗/省 5G 流量 |

---

## 2. 系统总架构与 Crate 分层

```mermaid
flowchart TB
    subgraph Control["零月费发现与信令面"]
        MDNS["本地 Bonjour mDNS (_strata-remote._udp.local.)<br/>纯离线 LAN / USB 零云端秒连"]
        HUB["Cloudflare DO GroupHub WebSocket<br/>(+ 公共 EMQX E2EE 开箱兜底)<br/>个人设备空间 · 实时在线绿点 · 远程协助 · 1.5-RTT 信令"]
    end

    subgraph Core["统一纯 Rust 核心层（零 OpenSSL / 零 AWS-LC / 零 native-tls / 零 str0m）"]
        PROTO["lumadesk-proto (8,188行已验证资产)<br/>X25519+AES-256-GCM+Ed25519 · GF(2^8) RS-FEC<br/>3-Stream SACK ARQ · GCC · Video/Audio/Cursor/Input Codec"]
        ENGINE["strata-core（v5 统一引擎）<br/>7 大连接模式 · 1.5-RTT 握手 · 抽屉+生日悖论 P2P<br/>多协议自适应 TURN · 15s 热升直连 · 10KB 微秒 Pacer · 网络诊断引擎"]
        FFI["strata-core-ffi（稳定 C ABI / JNI）<br/>Callbacks { event, video, audio } · 4MB SO_RCVBUF · iOS CLAT 修复"]
        PROTO --> ENGINE --> FFI
    end

    subgraph Endpoints["四大原生终端（100% 共享同一引擎，全大众通用不挑网络与显卡）"]
        WINH["Windows 宿主 (lumadesk-host)<br/>DXGI/WGC + HighResFrameTimer + NVENC Zero-Copy/444/HDR10/RFI<br/>240Hz 光标 · WASAPI · ViGEm · 隐私模式 · 自动英文输入法 · 虚拟副屏"]
        WINP["Windows 主控 (strata-win-player)<br/>纯 Rust D3D11 + MF D3D11VA (Intel/AMD/NVIDIA 全兼容) + 动态 NVDEC 4:4:4<br/>Flip-Model HDR10 嵌入主窗 · 3.5s 悬浮条 · WH_KEYBOARD_LL 全局热键"]
        IOS["iOS / iPadOS (SideStore 单 Target)<br/>libstrata_core.a · Metal HDR10/4:4:4 · Liquid Glass<br/>保留全套 VirtualControls / 键鼠 / 手柄 / Apple Pencil"]
        AND["Android 8.0+ (3 ABI + 16 KiB)<br/>libstrata_core.so · Material 3 / Compose 1:1 对齐 iOS<br/>HEVC/HDR10 · 虚拟按键 · 3.5s 抽屉 · 完整保留安卓被控远程协助"]
    end

    MDNS <--> ENGINE
    HUB <--> ENGINE
    ENGINE <--> WINH
    ENGINE <--> WINP
    FFI <--> IOS
    FFI <--> AND
```

---

## 3. 1.5-RTT 极速信令与密钥协商规范

- **通用化**：LAN 直连（Mode 1/2/6）直接通过 UDP 首包完成同结构交换；WAN 连接（Mode 3/4/5）经 `GroupHub`/`EMQX` E2EE 信封交换。
- **`SessionOffer`（主控 → 宿主）**：`session_id`, `client_device_id`, `client_ed25519_pub`, `client_x25519_pub`, `punch_token: [u8; 16]`, `nat_profile { mapping, port_stride }`, `candidates { lan_v4, usb_v4, mesh_ips, global_v6, srflx_v4, relay_v4 }`, **`initial_stream_profile`** (`codec, width, height, fps, bitrate_kbps, hdr, true_color_444, full_range_sdr, audio_enabled, hardware_cursor, scene_preset, mode: "stream" | "headless"`)。
- **`SessionAnswer`（宿主 → 主控）**：`accepted`, `reject_reason`, `host_ed25519_pub`, `host_x25519_pub`, `host_sig`（对 `session_id || client_x25519 || host_x25519 || punch_token` 签名）, `nat_profile`, `candidates`（含 UPnP/STUN/IPv6/LAN/Mesh/可用 `turn_servers`）, `negotiated_profile`。
- **0-RTT 媒体加密启动**：UDP 通路刚确认即用 `HKDF-SHA256(X25519, session_id, "strata-v5-aead")` 派生双向独立 `AES-256-GCM` 密钥，跳过 WebRTC 的 DTLS/SCTP 4-way/DCEP 握手（从 3.74s 压至 `< 120ms`）。

---

## 4. 全网通用 NAT 穿透状态机（大众全运营商适配）

- **实测极速 STUN 池**（自动健康剔除）：`stun.douyucdn.cn:18000` (12.5ms) · `stun.hitv.com:3478` (22.2ms) · `stun.chat.bilibili.com:3478` (33.8ms) · `stun.miwifi.com:3478` (37.5ms) · `stun.l.google.com:19302` (48.2ms)。
- **Windows TUN 绕过**：`IP_UNICAST_IF` / `IPV6_UNICAST_IF` 物理网卡强绑；同时识别并优先保留 USB 共享网卡 (`172.20.10.x` / `192.168.42.x`) 与 Mesh 虚拟内网 (`Tailscale` / `EasyTier` / `ZeroTier`)。
- **iOS 5G CLAT 规则**：`DualUdp` 保留 `AF_INET` + `AF_INET6 (IPV6_V6ONLY=1)`，严禁把 `192.0.0.0/24` 从本地收发身份移除，仅对外隐藏不作为 LAN 候选发送。
- **四阶段穿透竞速**：
  - **T0 (`0–150ms`)**：并发探 LAN / USB / Mesh / IPv6 / UPnP / Cone STUN。
  - **T1 (`30–800ms`)**：**抽屉网格 + 随机生日悖论双模混合对撞**（通用覆盖电信/联通/移动顺序型与随机型 NAT4）：
    - Cone 端（单持久 Socket）：Wave 1 (`t=0ms`) 按 `stride=126` 喷射 512 均匀全端口网格（对顺序 128 块 CGNAT 100% 必中）；Wave 2 (`t=240ms`) 偏移 `+63` 补 256 网格 + 256 随机端口（对随机 CGNAT 达 87%+）。
    - Symmetric 端：开 **128 个临时 UDP Socket**（安全不撑爆 NAT 表），在 `t=30ms` 与 `t=280ms` 两波齐射 Cone 端固定公网口；首对完成 `SYN → ACK → ACK2` 立即锁定并毫秒释放其余 127 个 Socket。
  - **T2 (`t=900ms`)**：多协议自适应 TURN（自定义 `coturn` > Cloudflare TURN，均并行竞速 UDP 3478 + TCP 3478 + TLS 443；`ChannelBind 400/403` 永久记忆；独立 `tokio::select!` 分支 + `1024` 容量通道）。
  - **T3 (`每 15s`)**：走中继期间后台静默尝试热升直连，成功即零断流原子切换。

---

## 5. 媒体引擎、三路隔离、发包预算与防卡顿契约

- **MTU 与 Socket 缓冲硬红线**：LAN `1360B` · WAN/5G **`1180B`**（实测 `1450B` 100% 黑洞）· Relay `1100B`；**全端（Win/iOS/Android）强制 `SO_RCVBUF = 4 MiB`（降级 2/1MiB）、`SO_SNDBUF = 2 MiB`**。
- **三路严格优先级隔离**：
  - **Stream 0（最高优 · 实时）**：键鼠/触控/手柄/Pencil 输入、240Hz 独立硬件光标 (`MSG_CURSOR`)、Opus 48kHz 双向音频（启用 RFC 2198 RED 冗余）、NACK/RFI/心跳；
  - **Stream 1（高优 · SACK 可靠控制）**：显示/窗口列表、场景与画质切换、电源/锁屏、真实 HUD 遥测、文字剪贴板、远程终端 PTY；
  - **Stream 2（低优 · 限速大块 SACK）**：文件传输、96KB 图片剪贴板分片、窗口缩略图（受带宽配额限制，绝不阻塞 Stream 0/1）。
- **发包与纠错**：专用 OS 线程 `strata-udp-pacer` + `timeBeginPeriod(1)` + `10 KB` 突发上限微秒平滑发包 + `sync_channel(1)` 覆写背压；动态 GF(2⁸) Cauchy RS-FEC（LAN 5–10% / 5G 12–20% / Relay 20–25%）+ `6ms` NACK（最多 2 次）+ NVENC RFI（严禁 `7×RTT` 帧级死等）。
- **宿主采集根治**：`HighResFrameTimer` 滚动绝对节拍、等待期零锁零克隆、首包单次初始化 DXGI+NVENC、切换前严格先 Drop 旧实例、`SetThreadExecutionState` 防休眠。

---

## 6. 纯 Rust 原生 Windows 播放器规范（`strata-win-player`）

- **无缝单窗口**：`tao` 唯一主窗口内无边框原生 D3D11 子 `HWND` 覆盖观看区 + 顶部 3.5s 自动隐藏悬浮控制栏（彻底删除旧割裂 `controller.html` / `group_controller.html`）。
- **全平台兼容零拷贝硬解**：
  - 主路径：`ID3D11Device(VIDEO_SUPPORT)` + `IMFDXGIDeviceManager` + `MSH264DecoderMFT` / `HEVCVideoExtension` MFT（**Intel / AMD / NVIDIA 全覆盖**，零 CPU 拷贝输出 GPU `NV12` / `P010` 10-bit HDR10）；
  - N 卡 4:4:4 快路径：运行时动态 `LoadLibraryW("nvcuvid.dll")` 探测，支持时直通 NVDEC 4:4:4/10-bit，非 N 卡自动回落 4:2:0。
- **呈现与输入**：Flip-Model `IDXGISwapChain3` (`ALLOW_TEARING`, `WaitableObject`, `MaxFrameLatency=1`, SDR BT.709 & HDR10 `R10G10B10A2` + `G2084_P2020`) + HLSL 240Hz 硬件光标叠层 + `WM_INPUT` 原始鼠标 + 全屏聚焦 `WH_KEYBOARD_LL` 全局热键（含紧急释放键 `Ctrl+Alt+Shift+Backspace` 与失焦自动释键）+ WASAPI Opus 双向音频。

---

## 7. 全端功能完整性与防丢失清单（零遗漏核对表）

| 能力域 | Windows 宿主 | Windows 主控 | iOS / iPadOS | Android（M5 1:1 对齐 iOS） |
|---|---|---|---|---|
| **7 大连接模式（离线 LAN / USB / 6 路 WAN P2P / 自适应 TURN / 协助 / 手动 IP / 无画面）** | ✅ 全支持 | ✅ 全支持 | ✅ 全支持 | ✅ 全支持 |
| **设备空间（扫码一步入组 / 在线绿点 / 防误覆盖弹窗 / 恢复码 / 踢人 / 重置密钥）** | ✅ | ✅ | ✅ | ✅ |
| **离线设备禁点 + WOL 条件展示 + 远程协助隔离** | ✅ | ✅ | ✅ | ✅（+ 保留安卓被控协助） |
| **画质引擎（4K 120Hz / HEVC / HDR10 / 4:4:4 / Full Range / 240Hz 光标）** | ✅ NVENC | ✅ D3D11/MF/NVDEC | ✅ Metal+VT | ✅ MediaCodec+Surface/GL |
| **一键场景模式（办公 4:4:4 / 游戏 120Hz / 5G 省流）** | ✅ 响应 | ✅ 一键切换 | ✅ 一键切换 | ✅ 一键切换 |
| **多屏切换 / 单应用窗口全屏 / 虚拟副屏（配开源 VDD 扩展屏）** | ✅ 全支持 | ✅ 全支持 | ✅（含 iPad 120Hz 副屏模式） | ✅ 全支持 |
| **隐私黑屏 / 自定义隐私壁纸 / 断开锁屏 / 自动英文输入法** | ✅ 全保留 | ✅ 远程开关 | ✅ 远程开关 | ✅ 远程开关 |
| **双向文字+图片剪贴板 / 文件传输 / 远程终端 PTY / 双向音频+麦克风** | ✅ 全支持 | ✅ 全支持 | ✅ 全支持 | ✅ 全支持 |
| **外设操控（ViGEm 手柄 / 触控板&直触双模式 / 实体键鼠 / 虚拟游戏按键映射）** | ✅ ViGEm+Touch | ✅ RawInput+全局热键 | ✅ 保留全套 VirtualControls + Pencil + 妙控 | ✅ 补齐虚拟游戏按键/手柄 + 双触控模式 |
| **真实 HUD（实测路线/RTT/FPS/码率/丢包/FEC）+ 大白话一键网络诊断 + Worker/coturn 自建引导** | ✅ 诊断引擎+引导 | ✅ 真实 HUD+诊断 | ✅ 真实 HUD+诊断 | ✅ 真实 HUD+诊断 |
| **品牌焕新（`Strata Remote / Strata 远程`、折纸 S 图标、3 模块统一视觉、零极客术语主页）** | ✅ | ✅ | ✅ SideStore 单 Target | ✅ Material 3 / Compose |

---

## 8. 稳定 C-FFI 契约（`strata-core-ffi`）

维持 `Callbacks { event, video, audio }` 3 回调 C ABI 兼容，事件类型规范如下：
- `kind = 1`：设备列表（在线绿点、`lan_reachable`、`wol_capable`、`source`: `"lan" | "group" | "both"`）
- `kind = 2`：会话状态（`connecting_lan / connecting_p2p / punching_5g / connected_lan / connected_p2p / connected_relay / upgrading_direct / reconnecting / disconnected`）
- `kind = 3`：Stream 1/2 可靠控制 JSON（显示/窗口/剪贴板/文件/终端/音频/隐私/场景模式）
- `kind = 4`：每 500ms 真实 HUD 遥测快照（`route, rtt_ms, jitter_ms, fps, bitrate_kbps, loss_pct, fec_recovered, codec, resolution`）
- `kind = 5`：240Hz 独立硬件光标更新
- `kind = 6`：大白话一键网络诊断报告结果
