# Strata v4.0.1 (Build 19) 实现与本机回归进度

2026-12-08（UTC+8）。全部 4 个核心模块按模块顺序提交到本地 `main`。

## 模块 1 · 根治 WebRTC `webrtc timeout`（提交 `2d050e5`）

- **过滤非公网 TURN 中继目标**：`host-windows/crates/lumadesk-proto/src/turn.rs` 新增 `is_turn_relayable_ip(ip)` 统一校验（仅放行公网单播 IPv4，剔除 RFC1918 私网、环回、169.254 链路本地、CGNAT、TUN 虚网及非 IPv4 映射的 IPv6）；`lumadesk-net/src/server.rs`（`send_webrtc_datagram`）、`lumadesk-net/src/turn.rs`（`permits_target` / `allows_relay_target`，单测回环TURN server 场景除外）与客户端 `strata-core-ffi/src/turn.rs` 均落地相同过滤规则。
- **保护主 Allocation 与 TLS 443 回退记忆**：`lumadesk-net/src/turn.rs` 仅在 `RelayRequest::Refresh` 收到 `401`/`437` 时清空主 allocation，单目标 `CreatePermission` / `ChannelBind` 报错仅注销该目标交易不销毁主中继会话；UDP `3478` `437` 回退 `TURN-TLS443` 立即记录 `prefer_tls_turn_until` 避免循环重试 `437`。
- **防 Cloudflare 2 分钟 `early eof`**：服务端 TURN 流保活周期收敛为 `90s`（`STREAM_REFRESH_INTERVAL`）并启用 `socket2` TCP keepalive（30s/10s），`strata-core-ffi/src/turn.rs` 保活钳位从 `120s` 下调至 `90s`。
- **同设备/未认证 Offer 热替换与诊断日志**：`lumadesk-host/src/device_group.rs` 抽取 `should_replace_webrtc_session` 允许同设备重连或未完成认证会话直接替换；`group_session.rs` 对齐中继地址族（IPv4/IPv6）并记录候选计数、选中路由及认证阶段诊断。

## 模块 2 · 零配置主二维码一码入组直连（提交 `66e1c9d`）

- **宿主启动自动个人设备组**：`lumadesk-host/src/device_group.rs` 新增 `ensure_default_group()`（由 `main.rs::run_app()` 在首次启动或未配置设备组时静默生成加密同步码、设置 `allow_direct = true`，DPAPI 密文存入无 UTF-8 BOM 的 `host_config.json`）及 `qr_credentials()`。
- **实时主二维码内嵌群组凭据**：`PairingQrPayload`（`lumadesk-proto/src/control.rs` 与 `client-ipad/Sources/Protocol/LumaProtocol.swift`）新增可选字段 `group_code` / `group_worker`，`main.rs` 在构建及 `qr_dirty` 检查中随 `allow_direct`/Worker 状态实时刷新二维码；`ui.html` `#group-direct` 默认勾选且配置状态下切换即自动保存。
- **iOS 扫码一键入组直连**：`AppState.swift` 新增 `ensureGroupJoined(code:worker:)` 与多面板 `groupDeviceId` 自动映射，`QRScannerSheet` 解析到 `group_code` 后自动入组持久化到 Keychain 并直连标准 WebRTC。`DeviceCard` 同时透传 9 位 `device_code`。

## 模块 3 · 统一 iOS「我的设备」主页与消除冷启动闪屏（提交 `bee535a`）

- **卡片与状态体系统一**：移除 `StrataGroupDeviceCard` 与「叠境设备组」独立分组，`HomeView.swift` 通过统一 `unifiedDeviceEntries` 合并去重已保存设备与同组设备并统一渲染为同一套 `DeviceCardView`（状态显示「局域网在线」/「在线」/「离线」）；`DeviceDetailView` 同样支持群组直连设备进入详情与快捷面板。
- **冷启动零闪屏缓存**：`StrataGroupDevice` 实现 `Codable, Equatable`，`AppState` 仅缓存非敏感设备卡片列表至 `UserDefaults`（同步码密钥仍只存 Keychain），冷启动优先渲染缓存卡片并在重连初期对瞬态空快照延迟 2.0s 清理，彻底消除首页闪屏。

## 模块 4 · 补齐 WebRTC `strata-control` 全功能与背压缓冲（提交 `05bad1d`）

- **连接与断开回执确认**：iOS 主动退出使用 `SessionCloseAttempt(supportsConfirmation: true)` 发送 `{"type":"disconnect"}`，宿主 `group_session.rs` 执行 `cleanup_resources`（停止并 `join()` 采集线程、关闭终端、撤回隐私遮罩、恢复系统扬声器与虚拟麦克风端点、按设置锁屏）后回发 `{"type":"disconnected_ack","audio_restored":...}`。
- **控制通道发送队列与能力同步**：为 `strata-core-ffi/src/rtc.rs`（`control_queue`）与 `group_session.rs`（`outbound_control`）增加 FIFO 背压队列；认证后推送 `capabilities` 与 `host_state`，并补全窗口捕获同步、显示切换、快捷应用清单/启动、桌面缩略图、电源动作及游戏模式英文输入法切换。
- **双向图片剪贴板**：复用共享 `spawn_clipboard_watcher`，对 ≤ 4 MiB PNG 按 96 KiB 切片通过 `{"type":"image_clipboard"}` 双向同步并带回环防回声哈希去重。
- **跨端文件传输**：`group_session.rs` 直接复用 `lumadesk_net::file_transfer::{list_directory, ActiveDownload, FileTransferManager}`；iOS 与宿主通过 `file_list_req`/`file_list_resp`、`file_download_req`/`file_chunk`/`file_complete` 及带 4 分片滑动窗口确认的 `file_upload_init`/`file_chunk_ack` 完成双向目录浏览、断点续传、取消与 SHA-256 校验。
- **ConPTY 远程终端 & 双向麦克风**：开放并用回 `TerminalWorker` 与 `MicUplinkController`，通过 `terminal_open`/`terminal_data`/`terminal_resize`/`terminal_close`/`terminal_status` 及 `mic_audio`/`mic_stop`/`mic_status` 完成 ConPTY 交互终端与虚拟麦克风上行语音回传。

## 本机回归结果（全部在最终提交代码基础上执行）

| 检查项 | 实测结果 |
| --- | --- |
| Rust 非捕获全套 crate（`--lib --bins -- --test-threads=1`） | 通过（`lumadesk-audio` 5、`lumadesk-encode` 5、`lumadesk-host` 9、`lumadesk-input` 5+1 ignored、`lumadesk-net` 65+6 ignored、`lumadesk-proto` 37、`lumadesk-svc` 0、`strata-core` 7、`strata-core-ffi` 4；0 失败） |
| `lumadesk-capture` 单包实机捕获单测（`--lib -- --test-threads=1`） | 5 通过，0 失败 |
| `lumadesk-proto --features controller-wan` + Golden Vectors | 37 + 1 通过，0 失败 |
| Apple Assist ABI (`client-ipad/native-assist`) | 2 通过，0 失败 |
| `strata-core` & `strata-core-ffi` 6 目标加密依赖树 | `aarch64-apple-ios` / `x86_64-pc-windows-msvc` / `aarch64-linux-android` 全部 CLEAN（零 OpenSSL / AWS-LC / native-tls） |
| Windows `ui_status_fixture.py` 全 8 组 | 43/43 场景全部 `PASS` + `DONE` |
| Windows `ui_controller_fixture.py` | PASS（旧主控配对、H.264、请求关键帧、输入释放、标注、恢复、断开、可选中继） |
| Windows `group_webrtc_fixture.py`（停旧宿主后实机 WebView2） | PASS（安全源、DTLS/SCTP、H.264、Opus、ICE Restart、控制链路） |
| Signal Worker (`npm test --prefix workers/signal-worker`) | 1 通过，0 失败 |
| Android 离线构建 + JUnit（ASCII 临时目录 init-script） | `:app:assembleDebug :app:testDebugUnitTest` BUILD SUCCESSFUL，18 通过，0 失败，0 skipped |
| Swift AST & Apple Red Lines | `tree_sitter_swift` 扫描 62 个 `.swift` 文件 0 语法错误；`test-build-strata-core-ios.sh` PASS；`project.yml` 单 Target `com.strata.app`、iOS 16.0、零第三方 Swift 包、Liquid Glass 双重保护 |
| Windows `host_config.json` 编码 | 确认实际配置及单元临时配置无 UTF-8 BOM |
