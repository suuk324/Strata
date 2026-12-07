# Strata（叠境）v4.0 大换血 · 阶段 2 任务书：iOS / iPadOS 接入 `libstrata_core.a`（`str0m` 标准 WebRTC）+ 叠境设备组实时在线一键直连

> **核心目标**：让 iOS / iPadOS 客户端正式接入阶段 1 建好的纯 Rust 共享核心 **`strata-core`（`str0m` RFC 8445 完整 Trickle ICE + DTLS + SRTP + SCTP + `GroupHub` 设备组）**，以静态库 `libstrata_core.a` 方式集成到单 Target 主 App 中，彻底替代老旧手搓的 Wi-Fi/5G 穿透路径，同时保留全部 Metal 渲染、4:4:4/HDR10、按键映射、单窗口全屏、外设与 Liquid Glass UI。
> 请按 3 个模块依次实现、跑通全部本机验证并按模块干净提交到本地 `main`（**不要自动 `git push`**），最终结果写入 `STRATA_V400_PHASE2_PROGRESS.md`。

---

## 硬性红线（严禁违反）
1. **iOS SideStore 免费 Apple ID 兼容底线**：
   - `client-ipad/project.yml` 必须严格保持 **单 Target（`com.strata.app`）、最低部署目标 iOS 16.0、零第三方 Swift Package 依赖**；
   - `.glassEffect()` 等 iOS 26 API 必须继续保持 `#if compiler(>=6.2)` + `if #available(iOS 26.0, *)` 双重保护；
   - ReplayKit 广播扩展继续严格隔离在 `client-ipad/project-sharing.yml`；
2. **零 OpenSSL / AWS-LC / native-tls 依赖**：`strata-core` 与新 FFI crate 必须保持纯 Rust 加密栈，确保 `aarch64-apple-ios` 静态交叉编译零外部 C 库依赖；
3. **零月费 / 零假开关 / `host_config.json` 严禁 UTF-8 BOM**；
4. **保留全部既有功能与回归测试**：不破坏 Windows 宿主、WebView2 WebRTC、Android 与现有 Swift 单测。

---

## 模块 2.1：为 `strata-core` 补齐线程安全的 C ABI 静态库层

- 位置：`host-windows/crates/strata-core-ffi`（或 `strata-core` 内 `staticlib` target）+ C 头文件 `client-ipad/Sources/CoreFFI/StrataCoreFFI.h`
- 要求：
  1. **设备组（`GroupHub`）C ABI**：
     - 生成/校验 256-bit 设备组同步码（`STRATA-GRP-...`）；
     - 创建/启停 `GroupHubClient` 常驻连接（支持自定义 Cloudflare Worker URL，留空自动回退 EMQX 隐藏组主题）；
     - 通过线程安全回调向 Swift 推送最新设备列表 JSON（含 `device_id`, `device_code`, `host_name`, `os`, `gpu_name`, `resolution`, `online`, `mac_addr`, `identity_pub_b64`, `updated_at`）以及毫秒级在线状态变更。
  2. **标准 WebRTC（`str0m`）客户端会话 C ABI**：
     - 发起连接：支持按同组 `target_device_id` 一键直连（自动走 `group_proof` 同组安全免密认证），也支持携带手动/已保存主机信息；
     - 完整 RFC 8445 Trickle ICE：在单一永不关闭的双栈 UDP Socket 上采集并交换 **本机 Wi-Fi 私网 IPv4 + 公网 IPv6 + STUN `srflx` + Cloudflare TURN TLS 443 `relay`**，通过 `GroupHub` 毫秒级交换 SDP Offer/Answer 与 Trickle ICE 候选；
     - 切网恢复接口：`strata_rtc_network_changed(handle)`，供 iOS `NWPathMonitor` 在 Wi-Fi ↔ 5G 切换时立刻刷新本地接口地址并触发标准 **ICE Restart**；
     - 媒体回调：
       - `on_video_au`：回传组装完整的 Annex-B H.264 / HEVC 访问单元（含 `is_keyframe`, `codec`, `pts_us`, `width`, `height`），直接送入 iOS `HardwareVideoDecoder`；
       - `on_audio_opus`：回传 48kHz 双声道 Opus 帧，直接送入 iOS `LowLatencyAudioPlayer`；
     - 双向通道发送：
       - `strata_rtc_send_input(...)`：走 `strata-input` 无序零重传 SCTP DataChannel（透传鼠标/触控/键盘/手柄/Apple Pencil 事件，与 Windows 宿主阶段 1 格式完全一致）；
       - `strata_rtc_send_control(...)`：走 `strata-control` 有序可靠 SCTP DataChannel（承载画质/4:4:4/HDR10/多屏/单窗口全屏/剪贴板/系统快捷键/隐私黑屏等控制消息）；
     - 状态与线路回调：`on_state` 回报真实阶段、选中的 ICE 候选对类型（`host` 局域网 / `srflx` P2P 打洞 / `prflx` / `relay` TURN 中继）、真实 ICE RTT（ms）与码率/丢包统计；
     - 内存安全：明确的 `destroy` 销毁语义，确保停止会话后不再触发悬垂回调、无内存泄漏。
  3. **本机 Rust FFI 回环单测**：
     - 覆盖创建/加入设备组、C ABI 完整建连（对接 Windows 宿主 `strata-core` 引擎）、收发视频/音频/双 DataChannel、调用 `strata_rtc_network_changed` 触发 ICE Restart 恢复、安全销毁。

---

## 模块 2.2：iOS 静态库构建脚本 + XcodeGen 单 Target 接入 + macOS CI 同步

- 文件：`client-ipad/Scripts/build-strata-core-ios.sh`、`client-ipad/project.yml`、`client-ipad/project-sharing.yml`、`.github/workflows/build-ipad-ipa.yml`
- 要求：
  1. 编写 `client-ipad/Scripts/build-strata-core-ios.sh`：支持编译 `aarch64-apple-ios`（真机）及 `aarch64-apple-ios-sim`/`x86_64-apple-ios`（模拟器）的 `libstrata_core_ffi.a`（启用 `--locked --release`），输出到 `client-ipad/Libs/<platform>/libstrata_core_ffi.a`（并加入 `.gitignore` 避免二进制进仓库）；
  2. 更新 `client-ipad/project.yml`（及 `project-sharing.yml`）：
     - 通过 Bridging Header 或 modulemap 引入 `StrataCoreFFI.h`，静态链接 `libstrata_core_ffi.a`；
     - **严禁新增任何 Swift Package 依赖，严禁增加第二个 Target 到 `project.yml`**；
  3. 更新 `.github/workflows/build-ipad-ipa.yml`：
     - 在 macOS runner 上安装 `rustup target add aarch64-apple-ios`（以及跑模拟器单测所需的 sim target），在 `xcodebuild` 前执行 `build-strata-core-ios.sh`；
     - 确保 3 个门禁（Xcode 16.4 单 Target IPA、ReplayKit 扩展、Xcode 26 Liquid Glass）均能完整编过。

---

## 模块 2.3：iOS 客户端接入 `strata-core` + 叠境设备组实时在线绿点与一键直连

- 文件：`client-ipad/Sources/CoreFFI/StrataCoreBridge.swift`、`AppState.swift`、`HomeView.swift`、`DeviceCardView.swift`、`StreamSession.swift`、`StreamView.swift`
- 要求：
  1. **「叠境设备组」iOS UI 与 Keychain 持久化**：
     - 同步码 `STRATA-GRP-...` 安全存入 iOS Keychain（不存明文 UserDefaults）；
     - 「设置」页新增 **「叠境设备组」** 区块：支持一键创建设备组、扫码（复用现有 `QRScannerSheet` 识别设备组二维码）或粘贴同步码加入、查看与复制同步码、可选填自定义免费 Cloudflare Worker 地址、退出设备组；
     - 「我的设备」页自动合并展示设备组内全部设备，实时显示 **在线绿点（在线 / 局域网在线 / 离线）**、OS / GPU / 分辨率信息，点击任意在线设备 **一键直连进入桌面**（免输 IP、免输 16 位指纹、免输 6 位验证码）。
  2. **薄桥接层接入标准 WebRTC（`StrataCoreBridge.swift` + `StreamSession.swift`）**：
     - 对设备组内的 Windows 宿主默认通过 `StrataCoreBridge` 走标准 `str0m` WebRTC（RFC 8445 Trickle ICE + DTLS + SRTP + SCTP）；
     - 完整接通现有全部上层体验：
       - `HardwareVideoDecoder` + `MetalVideoRenderer`（H.264/HEVC、4:4:4、HDR10、全范围 SDR）；
       - `LowLatencyAudioPlayer`（48kHz Opus 音频播放）；
       - `ControlCenterOverlay`（画质/码率切换、单窗口全屏、多屏切换、隐私黑屏、按键映射、右侧 3.5s 自动收起、系统快捷键）；
       - 全部外设（妙控键盘、物理鼠标/触控板左右中键与拖拽、手柄、Apple Pencil）；
     - 接入 `NWPathMonitor`：监听 Wi-Fi ↔ 5G 切换，调用 `strata_rtc_network_changed` 触发标准 ICE Restart 实现切网快速恢复；
     - HUD 实时展示当前 WebRTC 真实路线（`P2P 局域网` / `P2P 直连` / `TURN 中继`）与实时 RTT；
     - 保留对非设备组旧宿主及移动被协助的兼容路径，确保既有 Swift 单测全部继续通过并补充 `StrataCoreBridge` / 设备组解析单测。

---

## 本机验证与交接要求
完成后请运行以下验证并将详细结果写入 `STRATA_V400_PHASE2_PROGRESS.md`：
1. `cargo test --locked --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1`（全部通过，含 `strata-core-ffi` C ABI 与回环单测）；
2. `cargo tree` 验证 `strata-core` 与 `strata-core-ffi` 在 `aarch64-apple-ios` / `x86_64-pc-windows-msvc` / `aarch64-linux-android` 均零 OpenSSL / AWS-LC / native-tls 依赖；
3. `ui_status_fixture.py`（43 场景）、`ui_controller_fixture.py`、`group_webrtc_fixture.py` 全部通过；
4. `npm test --prefix workers/signal-worker` 通过；
5. Android 离线 JUnit（18+）与构建通过；
6. Swift 全部源文件语法扫描 0 错误 + `client-ipad/project.yml` 单 Target / iOS 16.0 / 零第三方 Swift 依赖 / Liquid Glass 双重保护静态校验通过 + Apple ABI 2 项通过；
7. 按模块干净提交到本地 `main`，保持 `git status` 干净，**不要自动 `git push`**。
