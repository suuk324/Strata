# Strata v4.0 阶段 1 进度

2026-12-08（UTC+8）。三个模块已按顺序提交到本地 `main`，本机回归通过。真实公网线路的验收范围见文末。

## 模块 1.1 · GroupHub

- `e7bd571` 实现 `/group/<room_id>`、SQLite 卡片和 WebSocket Hibernation。设备首次上线和最后一个连接离线时广播在线状态。卡片更新、删除与按设备标签定向转发的 RTC 信令在同一组内处理。旧版 `/<roomKey>` 信令路由保留。
- `npm test --prefix workers/signal-worker` 通过。Miniflare/workerd 测试覆盖两组隔离、SQLite 重启保留、正常关闭、异常断线、重复设备连接、卡片删除、定向转发和旧路由保留信标。
- Wrangler 4.171.1 的 `deploy --dry-run` 通过，识别 `SignalRoom` 和 `GroupHub` 两个绑定。此次打包验证在本机执行。空闲 WebSocket 的生命周期采用 Cloudflare Hibernation API。 [Cloudflare WebSocket Hibernation 文档](https://developers.cloudflare.com/durable-objects/best-practices/websockets/)

## 模块 1.2 · strata-core

- `9066db3` 新增 Rust Workspace crate 和锁文件。256 位同步码派生组房间、AES-256-GCM 信封及挑战应答密钥。GroupHub 客户端使用 WSS 心跳和指数退避，Worker 地址留空时使用 EMQX 隐藏组主题，按心跳租期更新在线状态。
- RTC 核使用 str0m 的 Trickle ICE、DTLS、SRTP 与 SCTP。接入共享 UDP 收发的 Windows 适配器，延用物理网卡的 IPv4/IPv6 出站选择及现有 TURN 收发和维护任务。媒体支持 H.264、协商可用的 HEVC 和 48 kHz 双声道 Opus。一路有序可靠控制，下行画质使用 BWE/TWCC，另一路无序且零重传输入。核心按已选候选对报告候选类型和 ICE RTT。
- 7 项核心单测通过。两个实例用真实 UDP 回环验证候选交换、DTLS、H.264 与 Opus 负载、两条 SCTP 通道双向传输、真实候选对 RTT，以及在应用 UDP socket 原地址保持绑定时模拟外部 NAT 端口变化并经 ICE Restart 恢复。其余用例验证密钥和密文上下文、挑战证明、WebSocket 重连重发和 MQTT 卡片租期。
- TURN 原有凭据更新测试改用未来时钟点，避免本机开机不足 10 小时时回拨 `Instant` 发生溢出。

## 模块 1.3 · Windows 宿主与 WebView2

- `76e504f` 接入设备组设置、DPAPI 持久化、同步码与二维码、在线设备列表和 WebRTC 一键连接。宿主在验证同组证明后才打开 DXGI/WGC 捕获与 WASAPI 音频源，并通过现有编码器和输入注入器处理媒体和控制。设备组开关服从宿主原有远控与手动审批设置。新主控使用独立普通 WebView2 窗口和原生 `RTCPeerConnection`、`<video>`，按实际所选 ICE 候选对显示线路和 RTT。
- Windows 集成时将上游 RustCrypto provider 的 DTLS 证书生成改为 rcgen/ring，保留 RustCrypto 的 WebRTC 密码处理。Windows x64、iOS arm64 和 Android arm64 三个目标的 `cargo tree` 均未引入 OpenSSL、AWS-LC 或 native-tls 到 `strata-core`。源码、许可证与上游版本记录在 `host-windows/vendor/str0m-rust-crypto`。
- 新增 2 项宿主单测，覆盖 DPAPI 配置重载、旧配置兼容的默认状态、无 BOM、无明文同步码、卡片/信令的标识绑定与退出设备组。
- `python host-windows/crates/lumadesk-host/tests/group_webrtc_fixture.py` 通过。使用独立临时配置、两个 Windows 进程和本地 GroupHub，在真实 WebView2 内测到认证完成、H.264 帧解码、48 kHz 双声道 Opus SDP、P2P 线路、ICE 重启、捕获来源回包和断开。输入权限在该用例中关闭，避免向测试机桌面注入鼠键。

## 本机回归

| 检查 | 结果 |
| --- | --- |
| `cargo test --locked --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1` | 127 通过，0 失败，7 项仓库原有的显式忽略。覆盖本地 TURN-UDP、TURN-TCP 和 TURN-TLS 验证。 |
| Windows 宿主页 `ui_status_fixture.py` | 8 组共 43 场景通过。 |
| Windows 旧主控 `ui_controller_fixture.py` | 配对、H.264、键鼠释放、本地标注、恢复、断开和中继 DOM 契约通过。 |
| Windows 旧协议原生 `windows_native_controller_e2e.py --samples 1` | WebView2 验证 PIN 配对、已保存设备重连、解码像素和宿主确认断开。 |
| Android `:app:assembleDebug :app:testDebugUnitTest --offline --no-daemon` | 构建通过，18 项 JUnit 通过。临时 Gradle init script 将 app 输出指向 ASCII 路径。 |
| Android arm64 核心交叉检查 | cargo check --locked -p strata-core --target aarch64-linux-android 通过，使用 NDK 的 API 24 Clang。 |
| Swift 语法扫描 | Tree-sitter 扫描 59 个 Swift 文件，零语法错误。`project.yml` 仍定义单一 iOS 应用 Target，Bundle ID `com.strata.app`，部署目标 iOS 16.0。 |
| Apple ABI | `cargo test --locked --offline --manifest-path client-ipad/native-assist/Cargo.toml` 的 2 项测试通过。 |
| Windows 配置编码 | 本机现有 `host_config.json` 和测试生成的新配置均通过 UTF-8 BOM 检查。 |

## 外网和设备验收范围

- 本机配置的 TURN 模式为 `off`。真实 Cloudflare Worker 部署、强制 Cloudflare TURN TLS 443 中继、独立外网的 STUN 打洞与公网 IPv6 路线仍待带凭据的双网络验收。此次验证覆盖本地 GroupHub、Windows 原生 P2P 和本地 TURN TLS 流协议。EMQX 仅运行了本地自动化用例，未使用公共 broker 验收。
- 本机原生闭环验收了 H.264 帧和 Opus 轨协商。HEVC 硬件解码、实际扬声器出声、实体手柄/触控和双独立设备的输入体验仍待实机验收。iOS 真机编译和签名仍需要 Xcode。
- 所有提交均在本地。未执行 `git push`。开始前未跟踪的任务书随交接文档原样纳入版本控制，以满足工作区干净要求。
