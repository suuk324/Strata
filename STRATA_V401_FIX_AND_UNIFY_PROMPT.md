# Strata（叠境）v4.0.1 关键修复与体验统一任务书（Codex 执行指令）

> **背景**：v4.0.0 实机测试抓出了 1 个导致 `webrtc timeout` 的致命底层 Bug + 3 个必须立刻根治的产品体验割裂点。请你按以下 3 个模块一次性修透并跑通本机全部回归，按模块本地提交到 `main`（**不要自动 `git push`**），结果写入 `STRATA_V401_PROGRESS.md`。

---

## 硬性红线
1. **iOS SideStore 免费 Apple ID 兼容底线**：`client-ipad/project.yml` 保持单 Target（`com.strata.app`）、iOS 16.0+、零第三方 Swift 依赖、`.glassEffect()` 双重保护；
2. **零 OpenSSL / AWS-LC / native-tls 依赖**（`strata-core` 与 `strata-core-ffi`）；
3. **零月费 / 零假开关 / `host_config.json` 严禁 UTF-8 BOM**；
4. **全量既有回归测试保持 100% 全绿**。

---

## 模块 1：根治实机 `webrtc timeout`（宿主 TURN-TLS443 每 2 秒反复销毁重建 8 次！）

> **实机 `strata.log` 铁证（`21:13:19`–`21:13:37`）**：
> 宿主 `21:13:19` 刚 `Accepted WebRTC offer`，紧接着在 15 秒内 `TURN-TLS443` 被销毁并换新端口重建了 **8 次**（`10871 → 48489 → 49630 → 39761 → 16274 → 58262 → 16063 → 28733`），导致 WebRTC ICE 永远完不成握手直接超时！
> 同时日志出现 `TURN-TLS443 stream ended: early eof` 与 `TURN Allocate auth conflict (437)` 循环。

### 修复要求
1. **严禁通过 TURN 中继向不可路由私网 IP 发 `CreatePermission` / `ChannelBind` / `SendIndication`**（`host-windows/crates/lumadesk-net/src/server.rs` `send_webrtc_datagram`、`host-windows/crates/lumadesk-net/src/turn.rs`、`host-windows/crates/strata-core-ffi/src/turn.rs`）：
   - 在 `send_webrtc_datagram`（以及客户端 `strata-core-ffi/src/turn.rs`）走 TURN relay 发送前，过滤掉 RFC1918 私网 IPv4（`10.0.0.0/8`、`172.16.0.0/12`、`192.168.0.0/16`）、环回、链路本地（`169.254.x.x` / `fe80::/10`）、ULA（`fc00::/7`）以及不支持的 IPv6 目标（Cloudflare IPv4 TURN 仅中继公网单播 IPv4 目标），直接忽略不发给 TURN 服务器，避免 Cloudflare TURN 返回错误或直接断流 `early eof`！
2. **单目标 `CreatePermission` / `ChannelBind` 报错绝不销毁整条主 TURN Allocation**（`host-windows/crates/lumadesk-net/src/turn.rs:855`）：
   - 只有 `Refresh` 收到 `401`/`437`（或底层连接真正 EOF）才清空整条 allocation；单次 `CreatePermission`/`ChannelBind` 收到 `403`/`440`/`437` 只清理该 target 的 pending 状态，绝不 `*g = None` 杀掉整个中继！
3. **`437` 回退 `TURN-TLS443` 后必须记忆 `prefer_tls_turn_until`**：
   - 在 `turn.rs` 中，UDP 3478 返回 `437` 切换至 `TURN-TLS443` 成功后，立刻设置 `prefer_tls_turn_until = Some(Instant::now() + UDP_FAILURE_MEMORY)`，杜绝 2 秒后又去撞 UDP 3478 报 437；
   - 调查并修复 `TURN-TLS443` 闲置约 2 分钟收到 `early eof` 的问题（确保 TLS443 保活 `Refresh` 间隔合理，如每 90 秒或检测到连接断开前主动续期，防止 Cloudflare 代理超时断开）。
4. **保留并单测验证同设备/未认证 WebRTC 会话自动替换**（`device_group.rs` & `group_session.rs` 已包含的本地改动，请核查并补充 Rust 单测，彻底消灭 `"宿主已有 WebRTC 会话"` 误拒）。
5. **在 `strata.log` 补充清晰的 WebRTC ICE 诊断日志**：记录远端 Candidate 注入数量、选中的 ICE 候选对类型（`host`/`srflx`/`relay`）、DTLS 连接成功、认证成功与断开原因。

---

## 模块 2：零配置「扫码一步进设备组」（彻底消灭手动创建/勾开关/点保存！）

> **用户痛点**：现在设备组藏在「设置 → 网络与同步」深处，还要手动点创建、手动勾选 `allow_direct`、手动点保存、再二次扫码，麻烦得要死！

### 修复要求
1. **Windows 宿主自动静默就绪（`host-windows/crates/lumadesk-host/src/device_group.rs`、`ui.html`）**：
   - 宿主启动时若尚未配置 `device_group`，**自动静默生成一个个人设备组并默认开启 `allow_direct = true`**（DPAPI 加密落盘，零弹窗、零手动步骤）；
   - 若用户之前已创建过设备组但 `allow_direct` 是旧默认值，UI 上 `group-direct` 开关改为 **切换即自动保存**（不再要求用户单独点「保存」按钮）。
2. **主二维码一键融合设备组（`host-windows/crates/lumadesk-host/src/main.rs`、`client-ipad/Sources/Protocol/LumaProtocol.swift`、`client-ipad/Sources/Views/HomeView.swift`）**：
   - Windows 宿主页点击「扫码绑定 iPad/手机」弹出的**同一个主二维码**（`PairingQrPayload`）新增可选字段 `group_code`（当前设备组同步码）和 `group_worker`（如已配置自定义 Worker）；
   - iOS 端用主页/远程协助的「扫一扫」扫这个主二维码时：
     - **一步自动加入该设备组**（存入 Keychain，若尚未加入设备组或扫描新组码自动生效）；
     - 同时把该电脑绑定为设备组设备并立刻发起 **v4.0 标准 WebRTC 连接**！
   - 保留设置页里的「叠境设备组」作为高级管理入口（给多台电脑互相加入同一设备组或配置免费 Cloudflare Worker URL 用），但**单电脑 + 手机/iPad 用户全程只需扫一次主二维码，零设置即享受设备组在线绿点 + 标准 WebRTC 一键连！**

---

## 模块 3：统一 iOS「我的设备」主页视觉，彻底消除启动闪屏与新旧两套割裂

> **用户痛点**：iOS 初次进去先显示旧的「我的设备」，几秒后又闪一下冒出另一套样式完全不同的「设备组」卡片；且换了新架构后不该让两套界面互相打架。

### 修复要求
- 文件：`client-ipad/Sources/Views/HomeView.swift`、`DeviceCardView.swift`、`AppState.swift`
1. **消除启动闪屏**：
   - 将设备组最后同步的设备卡片列表轻量缓存到本地（不含敏感密钥，密钥仍在 Keychain），App 冷启动瞬间直接渲染统一设备列表，不再“先空/先旧 → 几秒后突然闪出设备组”；
2. **彻底统一为同一套 Strata 卡片视觉**：
   - 删除「设备组」单独的异构卡片区块与不同样式，把设备组成员与本地已保存电脑**合并去重为同一个「我的设备」列表**，全部使用统一的 `DeviceCardView`（统一的圆角、品牌色、OS/GPU 信息、实时在线绿点「在线 / 局域网在线 / 离线」、桌面预览与「进入桌面」按钮）；
   - 同组在线电脑默认走 **v4.0 `str0m` 标准 WebRTC**，不再在主页露出两套重复设备或两套连接入口；旧协议仅在连接非设备组老版本宿主或移动被协助时静默兜底。

---

## 模块 4：补齐 v4.0 阶段 2 遗留的 WebRTC 组会话全功能（彻底清零 v4.0 iOS↔Windows 尾巴）

> 对应 `STRATA_V400_PHASE2_PROGRESS.md` 记录的遗留项：当前 WebRTC 组会话只接通了视频/音频/键鼠/文本剪贴板/窗口/锁屏，**图片剪贴板、文件传输、远程终端、麦克风语音回传、断开宿主回执**尚未接通到 `strata-control` SCTP DataChannel。

### 修复要求（`group_session.rs` + `strata-core-ffi` + `StrataCoreBridge.swift` + `StreamSession.swift`）
1. **断开宿主回执确认**：客户端主动退出远控时通过 `strata-control` 发送 `disconnect`，Windows 宿主清理会话/恢复物理音频/关闭隐私遮罩后回发 `disconnected_ack`，iOS 按现有 `SessionClose` 状态机收到回执再收尾；
2. **双向图片剪贴板**：通过 `strata-control`（分片或 base64 JSON/二进制帧）打通 iOS ↔ Windows 图片剪贴板同步，复用宿主与 iOS 现有剪贴板编解码逻辑；
3. **跨端文件传输**：通过 `strata-control` 有序可靠 SCTP DataChannel 对接宿主已有文件列表/上传/分块下载逻辑与 iOS `FileTransferSheet`（无需手搓 ARQ，SCTP 原生有序可靠）；
4. **远程终端（ConPTY）**：通过 `strata-control` 对接宿主已有 `lumadesk-net/src/terminal.rs`（`open` / `data` / `resize` / `close` / `status`）与 iOS `RemoteTerminalSheet`；
5. **双向麦克风语音回传**：通过 `strata-control`（或上行 Opus/ADPCM 数据包）将 iOS `MicrophoneUplink` 采集帧送入宿主已有虚拟麦克风渲染器，并同步返回真实状态回执。

---

## 本机验证与交接要求
1. `cargo test --locked --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1`（全部通过 + 新增：TURN 过滤私网目标单测、单目标 `CreatePermission` 报错不销毁主 allocation 单测、`437` 记忆 `prefer_tls_turn_until` 单测、同设备 WebRTC Offer 自动替换单测、宿主首次启动自动初始化 `device_group` 单测）；
2. `ui_status_fixture.py`（43 场景）、`ui_controller_fixture.py`、`group_webrtc_fixture.py` 全通过；
3. Android 离线构建 & 18 JUnit、Swift 全部源文件语法扫描、Apple ABI 2 项、`project.yml` 单 Target 校验全通过；
4. 按模块本地提交到 `main`，写入 `STRATA_V401_PROGRESS.md`，**不要自动 `git push`**。
