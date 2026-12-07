# Strata v4.0 阶段 2 进度

2026-12-08（UTC+8）。三个模块按顺序提交到本地 `main`。本机是 Windows，Apple 构建与公网、真机验收仍有待完成的项目。

## 模块 2.1 · C ABI 静态库

- `4c2275d` 新增 `strata-core-ffi` 和 C 头文件。C ABI 提供同步码生成与校验、GroupHub 启停、设备卡片与在线变化回调、设备 ID 建连、输入与控制发送、ICE Restart 和销毁。GroupHub 使用自定义 Worker 地址或留空时的 EMQX。Rust 在单个工作线程上串行交付回调，销毁等待线程退出。
- WebRTC 客户端使用阶段 1 的 str0m 引擎和同组双向挑战证明。会话 UDP 套接字在切网时保留，ICE 换代后重新采集候选。已接入接口地址、同套接字 STUN 和使用宿主所发凭据的 Cloudflare TURN TLS 443。路线和 RTT 使用 str0m 选中的 ICE 候选对，码率与丢包来自接收统计。
- 3 项 FFI 测试覆盖同步码与句柄生命周期、设备卡片信封绑定，以及本地 WebSocket 信令和真实 UDP 上的双向组证明、H.264、Opus、两条 SCTP 通道、线路回调、对端换端口后的 ICE Restart 与销毁。回环使用与 Windows 宿主相同的 `strata-core` Peer，宿主的生产捕获路径由独立 WebView2 回归覆盖。

## 模块 2.2 · iOS 构建和 macOS CI

- `cc04cc6` 新增 `build-strata-core-ios.sh`，按 `--locked --release` 构建 arm64 真机和 arm64/x86_64 模拟器静态库。产物路径为 `client-ipad/Libs/{iphoneos,iphonesimulator}/libstrata_core_ffi.a`，目录已加入 Git 忽略规则。
- 单 Target 主 App 使用 bridging header，按平台静态链接。ReplayKit 工程继承主 App 配置，并继续在 `project-sharing.yml` 定义扩展。Xcode 16.4 主 App 和 ReplayKit、Xcode 26 Liquid Glass 三个 job 在 Xcode 构建前生成静态库，并检查架构。Xcode 16.4 主 App job 另构建模拟器版本。
- 构建脚本的持久化单测用替身 `cargo` 和 `xcrun` 校验真机、模拟器、全量模式、非法参数、锁定构建参数、部署版本、架构和输出目录。Windows Git Bash 下通过，已加入 macOS CI。另用本机 NDK Clang 检查 C 头文件语法，通过。

## 模块 2.3 · iOS 设备组和桌面连接

- `cbadda2` 将成员配置存入仅本机可访问的 iOS Keychain。设置页支持创建、扫码或粘贴加入、查看、复制、配置 Worker、退出。我的设备按设备 ID 合并已保存设备和组卡片，显示 OS、GPU、分辨率及在线状态。允许直连的在线成员可通过组证明免密打开桌面。
- 设备组串流回调接入现有 VideoToolbox/Metal 和 Opus 播放路径。输入映射到阶段 1 的 SCTP 消息格式。已接通码率、分辨率、帧率和色彩请求、显示器和窗口、文本剪贴板发送、隐私遮罩、主机静音、锁屏及 Ctrl+Alt+Del。iOS 在网络路径变化后请求 ICE Restart，HUD 使用候选对、RTT 和接收统计。
- 新增 3 项 Swift 单测，覆盖设备卡片与可空身份字段、Apple Pencil 主机线协议字段、候选对和可空 RTT 的解析。非设备组和移动被协助由原有传输处理。组内已保存设备根据已知组设备 ID 选用 WebRTC。

## 本机回归

| 检查 | 结果 |
| --- | --- |
| Rust 全量 `cargo test --locked --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1` | 130 通过，0 失败，7 项仓库原有的显式忽略。一次中间运行的既有 TURN TLS 续期用例超时，随后两次全量运行通过。 |
| 加密依赖树 | `strata-core` 与 `strata-core-ffi` 在 iOS arm64、Windows MSVC x64、Android arm64 的 6 个 `cargo tree` 检查都未发现 OpenSSL、AWS-LC 或 native-tls。 |
| Windows `ui_status_fixture.py` | Playwright 执行 8 组共 43 个场景，全部通过。 |
| Windows `ui_controller_fixture.py` | 通过。覆盖旧主控配对、H.264、请求关键帧、输入释放、标注、恢复、断开及可选中继。 |
| Windows `group_webrtc_fixture.py` | 通过。最终宿主二进制在真实 WebView2 中通过认证、DTLS/SCTP、H.264、Opus 轨、ICE Restart 和控制回归。回归脚本先等待视频已解码的统计快照，修复立即读取尚未出现的 `codecId` 所致的间歇失败。 |
| `npm test --prefix workers/signal-worker` | 通过。覆盖 GroupHub 路由、SQLite 卡片、在线变化、定向信令和离线通知。 |
| Android 离线构建与 JUnit | `:app:assembleDebug :app:testDebugUnitTest --offline --no-daemon` 通过，18 项 JUnit 通过。复用已有临时 Gradle init script 将构建输出指向 ASCII 路径。 |
| Swift 和 XcodeGen 静态检查 | Tree-sitter 扫描 62 个 Swift 文件，0 语法错误。确认主工程只有一个 iOS 16.0 应用 Target，Bundle ID 为 `com.strata.app`，无第三方 Swift Package。ReplayKit 保持隔离，Liquid Glass 保留编译器和系统版本双重保护。 |
| Apple Assist ABI | `cargo test --locked --offline --manifest-path client-ipad/native-assist/Cargo.toml` 通过，2 项。 |
| Windows 配置编码 | 检查了 15 个本机和隔离测试的 `host_config.json`，均无 UTF-8 BOM。 |

## 待验收与未完成项

- Windows 本机缺少 Swift/Xcode 和 Apple SDK。Swift 单测、Apple 静态库实际出包、三个 macOS job 的 Xcode 构建及 IPA 签名均未执行。CI 已接线，本地测试只验证脚本行为和工程配置。
- 实际 iOS 到 Windows 的 WebRTC、Apple 外设、HEVC、4:4:4、HDR10、全范围 SDR、隐私遮罩及声音需要用兼容设备验收。公网 IPv6、STUN 打洞、Cloudflare TURN TLS 443 实际中继、公共 EMQX、Cloudflare Worker 和 Wi-Fi ↔ 5G 切换也未进行双网络实测。Windows WebView2 测试使用本地 GroupHub。
- 组外手动输入地址或单独的已保存凭据，目前仍由旧连接路径处理。C ABI 尚无组外的 WebRTC 信令和认证入口。组内以设备 ID 和同步码认证的连接已实现。
- 组会话目前提供文本剪贴板和锁屏等已接线的控制。图像剪贴板、文件、终端及麦克风回传仍依赖旧路径，组会话的断开结果也没有宿主回执确认。

原任务书原样纳入交接提交。未执行 `git push`。
