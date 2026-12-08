<div align="center">
  <img src="assets/strata-icon-1024.png" width="104" height="104" alt="Strata Remote" />
  <h1>Strata Remote（Strata 远程）</h1>
  <p><strong>零月费、单 UDP 端到端加密、5G 秒穿直连的全平台 4K 120Hz 远程桌面与游戏串流套件</strong></p>
  <p>
    <a href="README.md">English</a> · <strong>简体中文</strong>
  </p>
  <p>
    <a href="https://github.com/suuk324/StrataRemote/releases/latest"><img src="https://img.shields.io/badge/Release-v5.0.0-111827?style=flat-square&logo=github" alt="Release v5.0.0" /></a>
    <img src="https://img.shields.io/badge/Platforms-Windows%2010%2F11%20%7C%20iOS%2016%2B%20%7C%20Android%208%2B-10B981?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/Engine-Pure%20Rust%20v5%20(零OpenSSL%20%2F%20零str0m)-2563EB?style=flat-square" alt="Pure Rust v5 Engine" />
    <img src="https://img.shields.io/badge/Protocol-单%20UDP%2047990%20E2EE-6366F1?style=flat-square" alt="Single UDP 47990 E2EE" />
    <img src="https://img.shields.io/badge/iOS-免费%20SideStore%20单%20Target-F59E0B?style=flat-square" alt="SideStore Ready" />
    <img src="https://img.shields.io/badge/Android-3%20ABI%20%2B%2016%20KiB%20对齐-059669?style=flat-square" alt="Android 16 KiB" />
  </p>
  <p>
    <a href="#真实实测硬核数据">实测数据</a> ·
    <a href="#全场景-7-大连接模式">7 大连接模式</a> ·
    <a href="#系统架构与核心特性">系统架构</a> ·
    <a href="#快速安装与上手">快速上手</a> ·
    <a href="#零月费-3-分钟免费自建指南">免费自建引导</a> ·
    <a href="#从源码构建">源码编译</a>
  </p>
</div>

---

**Strata Remote（Strata 远程）** 是一款完全免费、零会员订阅的全平台低延迟远程桌面与游戏串流套件，全面覆盖 **Windows（被控宿主 + 原生 D3D11 主控）**、**iOS / iPadOS（免费 Apple ID / SideStore 无线侧载）** 与 **Android（3 ABI + 16 KiB 页面对齐）**。

**v5.0.0** 彻底移除旧版 `str0m`、OpenSSL、AWS-LC 与 `native-tls`，全端统一切入自研纯 Rust **`strata-core` v5 传输内核**：实现校园网 NAT3 ↔ 中国移动 5G NAT4 **72 ms 抽屉+生日悖论 P2P 秒穿**、Windows 原生 D3D11/MF/NVDEC **0.65 ms HDR10 / 2.39 ms 4:4:4 零拷贝硬解**、**240Hz 独立硬件光标**，并在拔掉外网线时依然支持纯离线局域网与 USB 有线直连。

---

## 真实实测硬核数据

以下数字全部来自双端真机与跨运营商实网现场压测，零虚标（详见 [docs/v5/01-empirical-baseline.md](docs/v5/01-empirical-baseline.md)）：

| 测试项目 | 实测环境与条件 | 真实实测表现 |
| :--- | :--- | :--- |
| **校园网 ↔ 5G 跨网 P2P 打穿** | 校园网有线 NAT3（含 TUN 代理 `198.18.0.1` 物理网卡旁路）↔ 中国移动 5G NAT4 对称型（`512` 步长 126 抽屉网格 × `128` Socket） | **72 ms** 轻量首轮穿透（`512 × 256` 连续 5 轮对撞 **5/5 全通**，耗时 `63–98 ms`） |
| **5G 真 P2P 端到端延迟** | 跨网 P2P 打通后双向 Ping vs Cloudflare TURN TLS 443 中继 | **最低 15.4 ms / 均值 31.4 ms RTT**（对比 TLS 中继 `408 ms` 延迟直降 **10 倍以上**） |
| **5G P2P 12 Mbps 下行视频压测** | 电脑 → 5G，`1200 B` 包平滑突发发包 `1,500` 包 | **1,500 / 1,500（0.00% 丢包）**，实测有效吞吐 **12.03 Mbps** |
| **Windows 原生零拷贝硬解+呈现** | 纯 Rust `strata-win-player`（D3D11 + MF D3D11VA 全显卡通用 + 动态 NVDEC 4:4:4/HDR10） | **0.65 ms**（HDR10 10-bit）· **2.39 ms**（YUV 4:4:4 原彩） |
| **独立硬件光标与抗丢包引擎** | 独立 `MSG_CURSOR` + 动态 `GF(2⁸)` Cauchy RS-FEC + `6 ms` 快速 NACK + NVENC RFI | **240 Hz 独立硬件指针** · 彻底根治 `7×RTT` 帧级冻结 |
| **外网 MTU 与内核缓冲红线** | Windows / iOS / Android 全端强制 `SO_RCVBUF = 4 MiB` / `SO_SNDBUF = 2 MiB` | LAN `≤ 1360 B` · WAN/5G `≤ 1180 B` · Relay `≤ 1100 B`（实测 5G `1450 B` 100% 黑洞） |

---

## 全场景 7 大连接模式

全端统一走 `strata-core` v5 连接矩阵，再也不用担心“断了外网连不上同一 Wi-Fi 的电脑”：

| 模式 | 名称 | 适用场景 | 技术路径 | 预期性能 |
| :--- | :--- | :--- | :--- | :--- |
| **Mode 1** | **纯离线局域网直连** | 同 Wi-Fi / 宿舍 / 公司内网 / **完全断外网** | Bonjour mDNS 自动发现（`_strata-remote._udp.local.` 兼容 `_lumadesk._udp.local.`）→ 直连 `:47990` 1.5-RTT E2EE UDP，**零云端依赖** | 建连 `< 20 ms`<br/>RTT `1–5 ms` |
| **Mode 2** | **USB 有线零延迟直连** | iPhone/iPad USB 共享（`172.20.10.x`）、Android RNDIS（`192.168.42.x`）、USB-C 网卡 | 自动将 USB 共享/有线网卡置为最高优先级，零丢包直连 | RTT `0.5–2 ms`<br/>带宽 `100+ Mbps` |
| **Mode 3** | **设备空间 6 路并发 WAN P2P** | 跨省 / 5G / 校园网 / 家庭宽带（覆盖绝大多数外网场景） | `GroupHub` DO WebSocket（或 EMQX E2EE）1.5-RTT 交换候选后 **6 路并发竞速**：同内网 IPv4 · Mesh（`Tailscale`/`EasyTier`/`ZeroTier`/`WireGuard`）· 公网 IPv6 · UPnP/NAT-PMP · Cone STUN · **抽屉网格 + 生日悖论 5G 对撞** | 5G 打穿 `72 ms`<br/>RTT `15–45 ms` |
| **Mode 4** | **多协议自适应中继 + 15s 热升直连** | 极端双端 NAT4（无 IPv6）或严苛企业 UDP 防火墙 | `900 ms` 直连保护窗后激活，按自定义 `coturn` > Cloudflare TURN 并行竞速 **UDP 3478 / TCP 3478 / TLS 443**；进入中继后每 `15 s` 后台静默探测，打通即无缝原子热升直连 | 自建国内 `~25 ms`<br/>CF 中继 `183–250 ms` |
| **Mode 5** | **9 位码临时远程协助** | 临时帮亲友修电脑或 **控制安卓手机**（绝不污染「我的设备」） | 支持 Win/iOS/Android → Windows 电脑，以及 Win/iOS/Android → **安卓手机被控端**（`AssistCaptureService` + `AssistGestureService`）；强制人工确认或一次性 PIN | 跨网同享 5G P2P 与 FEC |
| **Mode 6** | **手动 IP / DDNS 直连** | 禁 mDNS 企业网、端口映射、私有 WireGuard / DDNS | 收纳于「远程协助 → 手动 IP / DDNS 直连」，不打扰极简主界面 | 零云端依赖 |
| **Mode 7** | **无画面极速模式（Headless）** | 只想传文件或敲终端命令，不想唤醒录屏/解码器 | 握手携带 `mode = "headless"`，跳过 DXGI/NVENC 与端侧解码，直达 Stream 1/2 文件与终端 | 极低功耗 / 省 5G 流量 |

---

## 系统架构与核心特性

```text
+-----------------------------------------------------------------------------------+
|                          零月费发现与端到端加密信令面                             |
|    纯离线 Bonjour mDNS (_strata-remote._udp)    |   CF DO GroupHub / 公共 EMQX    |
+-------------------------------------------------+---------------------------------+
                                                  | 1.5-RTT X25519 + Ed25519 + HKDF
+-------------------------------------------------v---------------------------------+
|             统一纯 Rust 核心层 (strata-core + lumadesk-proto + strata-core-ffi)   |
|  * 三路严格优先级隔离：                                                           |
|      Stream 0 (最高优实时): 键鼠/触控/手柄、240Hz 光标、Opus+RED 音频、NACK/RFI   |
|      Stream 1 (高优 SACK):  显示/窗口切换、场景模式、真实 HUD、PTY 终端、文本剪贴板|
|      Stream 2 (限速大块):   SHA-256 断点续传文件、96KB 图片剪贴板、窗口缩略图     |
|  * 专用 OS 线程 strata-udp-pacer (10 KB 微秒平滑发包) + 动态 Cauchy RS-FEC         |
+---------+------------------------+---------------------------+--------------------+
          |                        |                           |
+---------v---------+    +---------v---------+       +---------v---------+
| Windows 被控宿主  |    | Windows 原生主控  |       | 移动端原生客户端  |
| (lumadesk-host)   |    | (strata-win-player|       | iOS 16+ (Metal)   |
| DXGI/WGC + NVENC  |    | D3D11 + MF D3D11VA|       | Android 8+ (3-ABI |
| HDR10/4:4:4/隐私  |    | + 动态 NVDEC 4:4:4|       |  + 16 KiB 对齐)   |
| 自动英文输入法/VDD|    | Flip HDR10 + 热键 |       | 1:1 全套交互+协助 |
+-------------------+    +-------------------+       +-------------------+
```

- **Windows 宿主与原生主控双强**：宿主机采用 `HighResFrameTimer` 绝对节拍、`sync_channel(1)` 覆写背压与单次 DXGI+NVENC 初始化，彻底杜绝 WGC 意外回落；原生 `strata-win-player` 将 D3D11 画面无缝嵌入唯一主窗口，3.5 秒自动隐藏控制栏，支持 **办公 4:4:4 / 游戏 120Hz / 5G 省流** 一键场景切换、隐私黑屏/壁纸（`Ctrl+Alt+Home` 一键解锁锁屏）、自动切英文输入法与虚拟副屏切换。
- **iOS / iPadOS 旗舰体验**：严格单 App Target（`com.strata.app`）、零第三方 Swift 依赖、iOS 16.0+、`.glassEffect()` 双守卫（iOS 26 原生液态玻璃 + iOS 16–18 光学玻璃回退）、Metal EDR HDR10 / 4:4:4、Apple Pencil 压感倾斜、妙控键盘映射、系统画中画与自定义游戏虚拟键位。
- **Android 1:1 对齐 iOS + 保留安卓被控**：Material 3 / Compose 3-Tab 架构、3 ABI（`arm64-v8a / armeabi-v7a / x86_64`）+ **16 KiB 页面对齐**、MediaCodec HEVC/HDR10、240Hz 光标叠层、虚拟游戏按键与手柄映射，并完整保留安卓本机屏幕共享与无障碍手势被控远程协助。
- **大白话网络诊断 & 防误操作设计**：全端内置一键大白话网络体检；离线设备卡片置灰禁点、WOL 唤醒按钮严格按条件展示；扫码/粘贴加入新设备空间时提供「合并保留 / 切换新空间」防误覆盖确认弹窗。

---

## 快速安装与上手

### 1. Windows 电脑端（被控与主控二合一）
1. 前往 [Releases 最新版本](https://github.com/suuk324/StrataRemote/releases/latest) 下载单文件绿色版 **`Strata.exe`** 或安装包 **`StrataRemote-Setup-5.0.0-x64.exe`**。
2. 启动 **Strata Remote**，如顶部出现网络待配置提示，进入 **设置 → 高级网络** 点击 **一键修复**，自动放行 `UDP 47990` 并开启物理网卡 IPv6。
3. 点击首页 **管理设备空间** 展示空间同步二维码，手机/平板扫码即可免密码一键连接；或点击 **一键大白话网络诊断** 实时查看 NAT 类型、IPv6 与中继状态。

### 2. iOS / iPadOS 端（免费 Apple ID + SideStore 一键安装与自动续签）
- **方式 A · SideStore 官方源（强烈推荐，Wi-Fi 无线自动续签）**
  1. 在 iPhone / iPad 上安装 [SideStore](https://sidestore.io/)。
  2. 打开 SideStore → **Sources（软件源）** → 右上角 **`+`** → 添加订阅源：
     ```text
     https://raw.githubusercontent.com/suuk324/StrataRemote/main/source.json
     ```
  3. 搜索安装 **「Strata 远程」**，在 iOS「设置 → 通用 → VPN 与设备管理」信任证书并开启「开发者模式」。
- **方式 B · Sideloadly / AltStore 手动导入**
  ```text
  https://github.com/suuk324/StrataRemote/releases/latest/download/Strata.ipa
  ```

### 3. Android 端（Android 8.0+）
1. 从 [Releases 最新版本](https://github.com/suuk324/StrataRemote/releases/latest) 下载 Android APK（已内置 `arm64-v8a / armeabi-v7a / x86_64` 三架构并完成 16 KiB 页面对齐）。
2. 安装后即可通过局域网 mDNS、USB 共享或设备空间同步码连接电脑；如需让别人协助控制本机安卓屏幕，在「远程协助」页开启辅助触控无障碍权限即可。

---

## 零月费 3 分钟免费自建指南

默认开箱即用无需任何付费配置。如果你希望完全掌控信令通道，或在双端对称 NAT4 严苛校园网/企业网下自建国内低延迟中继：

### A. 3 分钟免费部署 Cloudflare Worker 私人信令中心（`workers/signal-worker`）
免费版每天提供 **10 万次请求额度**，基于 Durable Objects（`SignalRoom` & `GroupHub`），**无需任何外部数据库**，且全链路只转发端到端加密密文：
```bash
cd workers/signal-worker
npm install
npx wrangler deploy
```
部署完成后，将获得的 `https://your-worker.workers.dev` 地址填入任意一端 **高级网络 → 专属 Worker 地址** 即可全端共用。

### B. 免费 Cloudflare TURN（1 TB/月）或 1 行 Docker 自建国内 `coturn`
- **Cloudflare TURN（每月 1 TB 免费流量）**：登录 [Cloudflare 控制台](https://dash.cloudflare.com/) → **Calls / Realtime → TURN App** 创建凭据，填入电脑端 **设置 → 高级网络**（由 Windows DPAPI 硬件加密保存）。
- **自有国内服务器 1 行 Docker 启动 `coturn`**（放行公网 UDP/TCP `3478` 与 TCP `443`）：
  ```bash
  docker run -d --name strata-turn --restart unless-stopped --network host \
    coturn/coturn -n --log-file=stdout --lt-cred-mech \
    --user=strata:your-strong-secret \
    --realm=turn.example.com --listening-port=3478 --tls-listening-port=443
  ```

---

## 仓库结构

| 目录 | 说明 |
| :--- | :--- |
| `host-windows/` | Rust 工作空间（`lumadesk-proto`、`strata-core`、`strata-core-ffi`、`strata-win-player`、`lumadesk-host`、`lumadesk-net`、`lumadesk-capture`、`lumadesk-encode`、`lumadesk-audio`、`lumadesk-input`、`lumadesk-svc`） |
| `client-ipad/` | iOS / iPadOS 原生 SwiftUI + Metal + VideoToolbox 客户端（单 Target `com.strata.app`）与 `native-assist` |
| `client-android/` | Android Kotlin + Jetpack Compose + Rust JNI 客户端（`com.strata.remote`，3 ABI + 16 KiB） |
| `workers/signal-worker/` | 零数据库 Cloudflare Worker + Durable Objects（`SignalRoom` & `GroupHub`）信令中继脚本 |
| `installer/` | Inno Setup 6 Windows 安装包脚本（`StrataRemoteSetup.iss`） |
| `protocol/` | Rust ↔ Swift 跨端协议规范与 `golden_vectors.json` 黄金测试向量 |
| `docs/v5/` | v5.0 前置实测基线报告、架构与协议规范、M0–M6 执行计划 |

---

## 从源码构建

- **Windows 端（Rust stable MSVC，Windows 10/11 内置 WebView2）**：
  ```powershell
  cargo test --manifest-path host-windows/Cargo.toml --workspace
  cargo build --manifest-path host-windows/Cargo.toml --release -p lumadesk-host
  ```
- **iOS / iPadOS 端（macOS + Xcode 16 + XcodeGen + Rust iOS targets）**：
  ```bash
  sh client-ipad/Scripts/build-strata-core-ios.sh all
  swift test --package-path client-ipad
  cd client-ipad && xcodegen generate
  xcodebuild -project Strata.xcodeproj -scheme Strata -configuration Release -sdk iphoneos CODE_SIGNING_ALLOWED=NO build
  ```
- **Android 端（JDK 21 + Android SDK 36 + NDK `28.2.13676358` + `cargo-ndk`）**：
  ```powershell
  cd client-android
  .\gradlew.bat :app:testDebugUnitTest :app:assembleDebug
  ```

---

## 工程边界与无缝升级说明

- **老用户配置 100% 无缝继承**：Windows 配置文件路径保持 `%APPDATA%\Strata\host_config.json`（严格纯 UTF-8 无 BOM），iOS Bundle ID 保持 `com.strata.app`，Android Application ID 保持 `com.strata.remote`。
- **锁屏与 UAC 管理员界面（可选系统服务）**：日常绿色运行在当前登录用户权限下；如需在 Windows 锁屏输入密码、点击 UAC 提权弹窗或发送 `Ctrl+Alt+Del`，将 `lumadesk-svc.exe` 放在程序同目录并以管理员执行 `.\lumadesk-svc.exe --install`。
- **虚拟手柄与内核反作弊**：默认使用零风险用户态键鼠输入；如需 Xbox 360 手柄震动支持可按需安装开源 `ViGEmBus` 驱动，游玩强内核反作弊网游前请按游戏官方规范卸载或停用虚拟驱动。
