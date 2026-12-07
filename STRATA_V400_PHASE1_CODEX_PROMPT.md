# Strata（叠境）v4.0 大换血 · 阶段 1 任务书：`GroupHub` 常驻控制面 + `strata-core`（`str0m` 标准 WebRTC）+ Windows 宿主 & WebView2 闭环

> **核心目标**：用纯 Rust 标准 WebRTC 引擎 **`str0m`（RFC 8445 完整 Trickle ICE + DTLS + SRTP + SCTP）** + 零月费 **Cloudflare Durable Objects `GroupHub`**，建立三端未来共享的新一代传输核 `strata-core`，并率先在 **Windows 宿主 + WebView2 原生 `RTCPeerConnection`** 跑通首个满血 P2P/中继闭环。
> **平滑过渡原则**：阶段 1 **保留现有旧 UDP 协议与现有全部回归测试不破坏**（现有 iOS v3.1.1 仍可照常连接），待阶段 2 iOS 切到 `libstrata_core.a` 后再逐步淘汰旧网络栈。
> 请按 3 个模块依次实现、跑通全部本机验证并按模块干净提交到本地 `main`（**不要自动 `git push`**），最终结果写入 `STRATA_V400_PHASE1_PROGRESS.md`。

---

## 硬性红线（严禁违反）
1. **零月费 / 零假开关 / Windows 零桌面常驻悬浮窗 / `host_config.json` 严禁 UTF-8 BOM**；
2. **交叉编译友好（为阶段 2 iOS `.a` 和阶段 4 Android `.so` 铺路）**：`strata-core` 必须保持纯 Rust、**严禁引入 OpenSSL C 依赖**（为 `str0m` 选择与仓库现有 `ring` / `rustls` / 纯 Rust crypto 兼容的 feature，不依赖 Windows GUI crate，清晰隔离平台 Socket 与 C ABI 边界）；
3. **iOS 单 Target 约束不破坏**；
4. **现有全部回归测试继续保持 100% 全绿**（Rust 118+ 单测、Windows 43 场景 + 主控 DOM、Android 18 JUnit、Swift 语法扫描、Apple ABI 2 项）。

---

## 模块 1.1：升级 `workers/signal-worker` 为零月费 Cloudflare Durable Objects `GroupHub`

- 文件：`workers/signal-worker/src/index.ts`、`workers/signal-worker/wrangler.toml`、`protocol/PROTOCOL.md`
- 要求：
  1. **向后兼容**：保留原有 `/<roomKey>` 单设备信令路由；
  2. **新增 `/group/<room_id>` 端点**（使用 Durable Objects **WebSocket Hibernation API** `ctx.acceptWebSocket(server, [deviceId])` + 内置 **DO SQLite** `ctx.storage.sql`，免费额度内空闲零计费）：
     - 建连：`WS /group/<room_id>?device_id=<id>&role=host|client`；
     - 建连后立刻下发 SQLite 中该组全部加密 `DeviceCard`，每条附带实时 `online: ctx.getWebSockets(deviceId).length > 0`；
     - `upsert_card`：持久化 `{device_id, ciphertext, updated_at}` 并向同组其他在线客户端广播 `card_updated`；
     - `remove_card`：删除并广播 `card_removed`；
     - `webSocketClose` / `webSocketError`：即时广播 `presence { device_id, online: false }`；
     - `rtc_signal { target_device_id, session_id, ciphertext }`：毫秒级定向转发给 `ctx.getWebSockets(target_device_id)`（承载 E2EE 封装的 SDP Offer / Answer / Trickle ICE Candidate / ICE Restart）。
  3. 编写本地自动化测试验证 `GroupHub` 的卡片持久化、实时上下线广播、定向 `rtc_signal` 转发与异常断连清理。

---

## 模块 1.2：新建统一传输核 `host-windows/crates/strata-core`（基于 `str0m`）

- 目录：`host-windows/crates/strata-core/`（加入 `host-windows/Cargo.toml` workspace，允许联网拉取 `str0m` 并锁定 `Cargo.lock`）
- 要求：
  1. **个人设备组零知识密钥体系（类 UU 账号，零密码库）**：
     - 256-bit `group_secret`（编码为可复制 `STRATA-GRP-...` 同步码及二维码载荷）；
     - `room_id = hex(HMAC-SHA256(group_secret, "strata-group-room-v1"))[0..32]`；
     - `group_key = SHA256("strata-group-aead-v1" || group_secret)`（AES-256-GCM 加密 `DeviceCard` 与 `rtc_signal`）；
     - `group_auth_key = HMAC-SHA256(group_secret, "strata-group-auth-v1")`（同组安全免密认证证明）。
     - 实现 `GroupHubClient` 常驻 WebSocket 客户端（自动指数退避重连 + 心跳；未配置自定义 Cloudflare Worker URL 时提供 EMQX 隐藏组主题兜底，配置免费 Worker URL 后走 Durable Objects 毫秒级实时在线）。
  2. **基于 `str0m` 的完整 RFC 8445 Trickle ICE + DTLS + SRTP + SCTP 引擎**：
     - **单 Socket 永不关闭 + TUN 绕过**：持有常驻双栈/独立 IPv4 & IPv6 UDP Socket（Windows 下复用已有 `IP_UNICAST_IF` / `IPV6_UNICAST_IF` 物理网卡绕过代理 TUN），全生命周期绝不关闭重绑；
     - **全候选采集注入 `str0m::Rtc`**：
       - Host 私网 LAN IPv4（如 `10.100.221.43`）与全局单播 IPv6；
       - STUN `srflx` 公网映射；
       - Cloudflare TURN TLS 443 `relay` 候选（复用已验证稳定的全双工异步 `TURN-TLS443` 分配，把中继收发数据包无缝喂给 `str0m` I/O 循环！）；
     - **媒体轨与双 DataChannel**：
       - Video Track（H.264 必通，按 SDP 协商支持 HEVC），接入 `str0m` 内置 BWE/TWCC 带宽估计与 PLI/FIR 关键帧请求回调；
       - Audio Track（Opus 48kHz stereo）；
       - `strata-input` DataChannel（`ordered=false, maxRetransmits=0`）：低延迟鼠键/触控/手柄/Pencil 事件；
       - `strata-control` DataChannel（`ordered=true`）：同组认证、画质/码率调节、多屏/单窗口选择、剪贴板、系统快捷指令；
     - **实时路线回报**：暴露 `str0m` 当前选中的活跃候选对类型（`host` 局域网 / `srflx` P2P 打洞 / `prflx` 对等反射 / `relay` TURN 中继）与真实 RTT。
  3. **完整本机回环单测**：
     - 两个 `strata-core` 实例（Host + Client）通过本地信令完成 Trickle ICE + DTLS 握手、SRTP 视频/音频帧收发、双 SCTP DataChannel 双向通信、模拟切网 `ICE Restart` 恢复，以及设备组密钥加密与同组认证单测。

---

## 模块 1.3：Windows 宿主挂载 `strata-core` + WebView2 原生 `RTCPeerConnection` 首个满血闭环

- 文件：`host-windows/crates/lumadesk-host/src/main.rs`、`ui.html`、`controller.rs`、`controller.html`（及必要胶水模块）
- 要求：
  1. **Windows 宿主并行挂载 `strata-core`**：
     - 宿主页「设置 → 网络与同步」新增 **「叠境设备组」** 配置卡片（创建设备组 / 粘贴同步码加入 / 查看复制同步码与二维码 / 可选填免费 Cloudflare Worker 地址 / 退出设备组 / 同组设备免验证码一键直连开关，密钥以 Windows DPAPI 加密存盘）；
     - 宿主启动后通过 `GroupHubClient` 自动上报本机 E2EE `DeviceCard`（主机名、OS、GPU、分辨率、公钥指纹、MAC），收到同组客户端的 `rtc_signal` Offer 后拉起 `strata-core` WebRTC 会话，直接把 DXGI/WGC + NVENC 视频帧与 WASAPI Opus 音频喂入 `str0m` SRTP，并把 `strata-input`/`strata-control` DataChannel 指令对接现有 `lumadesk-input` 与宿主控制逻辑！
  2. **WebView2 原生 `RTCPeerConnection` 满血 Win 控 Win 闭环**：
     - 在 `ui.html`「我的设备」页展示同组在线设备卡片（实时在线绿点、OS/GPU/分辨率徽章）；
     - 点击在线设备上的 **「WebRTC 极速连接」**（一键直连，无需手输 IP/16 位指纹/验证码），直接打开纯净 WebView2 `RTCPeerConnection` 观看界面：
       - 通过 `GroupHub` 与宿主交换 Trickle ICE（自带浏览器原生全量私网+公网+IPv6+Cloudflare TURN 443 候选！）；
       - 用 `<video autoplay playsinline>` 直接走 Chromium/Edge 原生硬件解码与音频播放；
       - 通过 `strata-input` / `strata-control` DataChannel 发送鼠键输入、请求关键帧、切换多屏/窗口与同步剪贴板；
       - 顶部状态条实时显示当前真实 ICE 线路（`P2P 局域网` / `P2P 打洞直连` / `TURN 中继`）与 RTT；
     - **严禁破坏**现有 `ui_status_fixture.py`（43 场景）与 `ui_controller_fixture.py` 的全部既有 DOM 契约。

---

## 本机验证与交接要求
完成后请运行以下验证并把详细结果写入 `STRATA_V400_PHASE1_PROGRESS.md`：
1. `cargo test --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1`（全部通过，含 `strata-core` 全部 ICE/DTLS/SRTP/SCTP/设备组单测）；
2. `workers/signal-worker` `GroupHub` 本地路由/SQLite/上下线/转发测试通过；
3. `ui_status_fixture.py`（43 场景）与 `ui_controller_fixture.py` 全部通过；
4. Android 离线 JUnit（18+）与 Swift 全部源文件语法扫描、Apple ABI 2 项均保持通过；
5. `host_config.json` 无 UTF-8 BOM，`strata-core` 无 OpenSSL C 依赖验证通过；
6. 按模块干净提交到本地 `main`，保持 `git status` 干净，**不要自动 `git push`**。
