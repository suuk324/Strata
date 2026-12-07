# Strata（叠境）v3.1.0 全面整改任务书（Codex 执行指令）

> **执行原则**：先彻底完成 **阶段 1（P0 止血）** 并通过全部本机测试；若额度充足，继续推进 **阶段 2（真·单窗口全屏 + 外设补全 + 外网在线状态）** 和 **阶段 3（Windows Win控Win + Android 侧栏对齐）**。每完成一个阶段请按模块干净提交到本地 `main` 分支（**不要自动 `git push`**，并在文末更新 `STRATA_V310_PROGRESS.md` 交接进度，方便主控 Agent 接续跑云端 CI 与发版）。

---

## 硬性红线（全阶段严禁违反）
1. **零月费 / 零假开关 / Windows 零桌面常驻悬浮窗**；
2. **`host_config.json` 严禁写入 UTF-8 BOM**；
3. **iOS 日常单 Target 免费 Apple ID 兼容底线**：`client-ipad/project.yml`（`com.strata.app`）必须严格保持**单 Target、零第三方 Swift 依赖、iOS 16.0 起步**，`.glassEffect()` 等 iOS 26 API 必须用 `#if compiler(>=6.2)` + `if #available(iOS 26.0, *)` 保护；ReplayKit 广播扩展保持隔离在 `client-ipad/project-sharing.yml`；
4. **保留全部既有回归测试与 DOM 契约**：Rust 105+ 单测、`ui_status_fixture.py`、`ui_controller_fixture.py`、Android 17+ JUnit、Apple ABI 单测必须全部通过。

---

## 阶段 1（P0 核心止血 — 必须优先 100% 完成）

### 1.1 5G 断连 + TURN 中继失效 + 远程稳定性大修
1. **修复 Host TURN `438 Stale Nonce` 静默丢包 3 分钟**：
   - 文件：`host-windows/crates/lumadesk-net/src/turn.rs`（约 L744-749, L972-983）
   - 问题：`build_permission_packet(peer_ip)` 在收到服务器确认前就写入 `permitted_ips` 并抑制重试 180 秒；收到 `438 Stale Nonce` 后仅重试 `Refresh`，从不重试 `CreatePermission` / `ChannelBind`。
   - 修复：区分 pending 与 confirmed permission；仅在收到 `CreatePermission` 成功响应后写入 180s 确认缓存；收到 `438 Stale Nonce` 更新 `nonce` 后，立即重发所有 pending 的 `CreatePermission` 与 `ChannelBind` 请求。
2. **修复 Cloudflare TURN 12 小时凭证过期不重签 & 忽略 `401`**：
   - 文件：`host-windows/crates/lumadesk-net/src/turn.rs`（约 L965-1018）
   - 修复：记录 `ice` 签发时间，超过 10 小时自动重新请求新 TURN 凭证并刷新 allocation + 广播新 `turn_ice`；在 `turn_ctrl_rx` 中处理 `401 Unauthorized`（立刻标记当前 allocation 失效并触发重签，而非在 `_ => {}` 中忽略）。
3. **消除 Host `turn_ctrl_rx` 2 秒轮询延迟**：
   - 文件：`host-windows/crates/lumadesk-net/src/turn.rs`（约 L929, L961）
   - 修复：改为 `tokio::select!` 事件驱动（立即响应 `turn_ctrl_rx` 与 `Refresh` 定时器），避免延迟 `ChannelBindSuccess` 导致大包以 `SendIndication` 发出超 1200B MTU 在 5G 上丢包。
4. **修复 iOS 5G IPv6/NAT64 STUN + MQTT 流水线 + 握手超时截断**：
   - 文件：`client-ipad/Sources/Network/WanTraversal.swift`（约 L188-228, L291-314, L353-388）
     - STUN 支持双栈（`AF_UNSPEC` / 解析 `0x01` IPv4 与 `0x02` IPv6 `XOR-MAPPED-ADDRESS`），并收集本机公网 IPv6 上报至 `SignalPunchOffer`，让家庭路由器 SPI 防火墙能收到宿主双向打洞包；
     - EMQX MQTT 严格先等 `0x20 CONNACK` 再发 `SUBSCRIBE` / `PUBLISH`；将 EMQX 3.0s 超时放宽至 5.0s。
   - 文件：`client-ipad/Sources/Network/StreamSession.swift`（约 L523, L605-612, L716-726, L837-856, L971, L1036-1046, L1852-1871）
     - 5G 中继路径握手预算从 7.2s 放宽至 15s，且在检测到仅有外网/蜂窝路径时提前并行启动中继预热（不再白等 2s 后才开始分配）；
     - 首次连接失败支持至少 1 次自动重试（`!hasAuthenticated` 不再 0 重试直接报错）；
     - 接入 `NWPathMonitor` 监听 Wi-Fi ↔ 5G 切换，并在 `promoteWinningRacer` 后监控 `winner.conn` 状态与 `receiveUdpLoop` 错误，断网/切网立即触发 `scheduleReconnectOrFail`；
     - 修复 `handleForegroundResume()`：若挂起时处于 `.connecting`/`.reconnecting`，回前台也主动触发重连。
   - 补充 Rust 单元测试覆盖 TURN `438 Stale Nonce` 重试 `CreatePermission` 与 `401` 重签逻辑。

### 1.2 Android 彻底修好“坏包 + 缺图标 + 启动容错”
1. **补齐 Strata 品牌应用图标**：
   - 从仓库已有图标资源（检查 `client-ipad/Resources/Assets.xcassets/AppIcon.appiconset/` 或 `host-windows/crates/lumadesk-host/assets/`）生成标准 `mipmap-mdpi` / `hdpi` / `xhdpi` / `xxhdpi` / `xxxhdpi`（含 `ic_launcher.png` 与 `ic_launcher_round.png`），并在 `client-android/app/src/main/AndroidManifest.xml` `<application>` 上配置 `android:icon="@mipmap/ic_launcher"` 和 `android:roundIcon="@mipmap/ic_launcher_round"`。
2. **修复“坏包 / 解析失败 / 无法覆盖安装 / 16KB 页对齐”**：
   - `client-android/app/build.gradle.kts`：
     - 将 `minSdk` 从 `31` 降至 **`26`**（Android 8.0+，兼容 Android 8~16 及鸿蒙；对 API 34+ 的 `MediaProjectionConfig`、API 30+ 的 `WindowInsets` 做好 `Build.VERSION.SDK_INT` 分支保护）；
     - `versionCode = 15`，`versionName = "3.1.0"`（同步 `MainActivity.kt` 中版本号显示，不再硬编码 `3.0.1`）；
     - 补齐 `armeabi-v7a`（与 `arm64-v8a`、`x86_64` 并存），并在 `cargo ndk` 中传递 `RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384"` 满足 Android 15/16 16KB 页对齐；
     - 添加稳定的签名配置：支持从环境变量/本地固定 keystore 签名 Release APK（无环境变量时使用仓库/CI 可复现的安全 fallback 说明），更新 `.github/workflows/verify-android.yml` 输出已签名可覆盖安装的 APK。
3. **修复启动与权限隐患**：
   - `client-android/app/src/main/AndroidManifest.xml`：补充 `<uses-permission android:name="android.permission.POST_NOTIFICATIONS" />`；
   - `client-android/app/src/main/java/com/strata/remote/MainActivity.kt`：
     - 将 `applySystemBars()` 移到 `setContentView(root)` 之后调用；
     - `DeviceBook(this)` 若发生 KeyStore 异常，自动降级重置并弹出清晰提示，不再 `return` 白屏死胡同。

### 1.3 iOS 远控 3 处立竿见影 Bug 修复
1. **修复 4:4:4 与 HDR10 关不掉 + 提示缺失 + HUD 乱码**：
   - `host-windows/crates/lumadesk-net/src/server.rs`（约 L2884-2900）：`resolve_stream_color` 不再用 `request.yuv444 || settings.true_color_444` 强行覆盖客户端关掉的偏好；客户端显式请求 `yuv444`/`hdr10` 时以客户端请求为准（仅在硬件不支持或 Windows 桌面未开 HDR 时回退）；
   - `client-ipad/Sources/Views/ControlCenterOverlay.swift`（约 L717-752）：当请求开启 HDR10 但宿主因桌面未开 HDR 回退 SDR 时，弹出明确 Toast（如“电脑端尚未开启 Windows HDR，已保持 SDR”）；`全范围 SDR` 绑定真实生效状态（HDR10 开启时置灰提示）；
   - `client-ipad/Sources/Network/StreamSession.swift`（约 L1303）：将乱码分隔符 `" ? "` 改为 `" · "`。
2. **修复按键映射选方案 + 补齐方案 CRUD + 修只读编辑卡死**：
   - `client-ipad/Sources/Views/ControlCenterOverlay.swift`（约 L350-369）：启用按键映射后，直接在抽屉内展示**可横向滑动/下拉切换的方案选择器**（6 套内置方案 + 自定义方案一键切换，并读写 `PerHostPreference.keymapProfileName` 记住每台主机上次用的方案）；在 `viewOnly == true` 时禁用/隐藏「编辑键位 ›」按钮，彻底杜绝进入编辑态后无法退出的卡死陷阱；
   - `client-ipad/Sources/VirtualControls/VirtualOverlayModels.swift`（约 L367-450）：在 `VirtualProfileStore` 中补齐**新建/复制方案、重命名方案、删除自定义方案**方法，并在编辑器顶部栏提供对应入口。
3. **修复右侧窄栏无法持续自动收起（对齐 UU）**：
   - `client-ipad/Sources/App/AppState.swift`：新增持久化偏好 `autoCollapseRightRail: Bool = true`（清理未使用的旧字段 `hideBallInFullscreen`/`autoDimFloatingBall`）；
   - `client-ipad/Sources/Views/StreamView.swift` & `ControlCenterOverlay.swift`：开关绑定到 `appState.preferences.autoCollapseRightRail`；开启后，展开右侧栏或关闭控制中心后 3.5 秒无操作自动收起为边缘细拉条，点开细拉条不会把开关永久关掉。

---

## 阶段 2（若额度允许，继续推进）

### 2.1 外网设备在线状态（零月费，先基于现有 EMQX 保留心跳立即可用）
- 在 `client-ipad/Sources/Views/HomeView.swift` & `DeviceCardView.swift` 中，对已保存的绑定设备订阅/拉取宿主每 20 秒发布的 E2EE 保留心跳（`timestamp_unix <= 120s` 即判定**外网在线**），主页卡片实时显示绿点（区分「局域网在线」/「外网在线」/「离线」），不再只看 Bonjour！
- 同时修复 `host-windows/crates/lumadesk-net/src/signaling.rs` 与 `workers/signal-worker/src/index.ts` 的 `cloudflare_custom` 协议不匹配，为后续一键切换零月费 Cloudflare Durable Objects 设备组打好基础。

### 2.2 真·「选择窗口全屏」（对齐 UU）
- Windows 端：`lumadesk-capture` 实现 `EnumWindows`（过滤可见顶级应用窗口，返回 `hwnd`、标题、进程名、宽高）与 `WgcBackend` `CreateForWindow(hwnd)` 单窗口独占采集；
- 协议层（`control.rs` + `LumaProtocol.swift`）：新增 `WindowListReq`、`WindowListResp`、`SelectCaptureWindow(hwnd: Option<u64>)`（`None` 表示恢复整个桌面）；
- iOS 端：`ControlCenterOverlay` 中把原「全屏窗口」改名为「画面铺满 / 原始比例」，新增真正的 **「窗口全屏」** 入口——点击拉取电脑运行中的窗口列表，选择任意窗口（或恢复整个桌面）即可独占全屏串流该窗口。

### 2.3 外设完整补全（妙控键盘 / 触控板 / 蓝牙鼠标 / 手柄 / Apple Pencil）
- **普通桌面模式物理鼠标 & 妙控键盘触控板**（`StreamTouchView.swift`）：解析 `touch.type == .indirectPointer` 与 `event?.buttonMask`（`.primary` / `.secondary` / `.tertiary`），完整修复**右键、中键、左键按住拖拽**；添加 `UIPointerInteraction` 隐藏 iPadOS 系统光标，消除双重光标；
- **妙控键盘**（`HardwareInputManager.swift`）：修复 `Cmd+.` / `Ctrl+[` 漏出 `Win+Esc`/`Ctrl+Esc` 误弹开始菜单；补全小键盘、`PrintScreen`、`ScrollLock`、`Pause`、`Menu` 键码；补发 `lockStateSync`；把 `fnMapsToEsc` / `cmdMapsToWin` 同步露在远控「外设」子页；FPS 模式支持 `naturalScrolling`、Mouse4/5 侧键；
- **手柄**（`HardwareInputManager.swift` + `StreamView.swift`）：打开控制中心时暂停手柄透传；触发 `L1+R1+Menu` 组合键时不向游戏漏传按键；补齐 `buttonHome`（Xbox Guide）；
- **Apple Pencil**（`StreamTouchView.swift`）：接入 `event?.coalescedTouches(for:)` 恢复 240Hz 笔迹采样；接入悬停 Hover（`phase == 4`）；接入 `UIPencilInteraction`（Pencil 2 双击 / Pro 轻捏切换橡皮擦 `PEN_FLAG_ERASER`）。

---

## 阶段 3（若额度仍充足，继续推进）
1. **Android 端远控侧栏与首页能力对齐 iOS**：新增可自动收起右侧细拉条 + 抽屉式控制中心（退出/旋转/声音/画质切换/隐私黑屏/窗口选择/系统快捷键）+ 音频播放 + 扫码绑定/局域网 NSD 发现/WOL；
2. **Windows Win 控 Win 体验升级**：在 `ui.html`「我的设备」展示可一键连接的设备卡片，远控窗升级为可全屏 + 自动隐藏顶部悬浮工具栏，并补齐音频播放、HEVC/高帧率、多屏切换、剪贴板同步与 `WH_KEYBOARD_LL` 全局热键透传。

---

## 本机验证与交接要求
每完成一个阶段后，请运行并记录结果到 `STRATA_V310_PROGRESS.md`：
1. `cargo test --locked --offline --manifest-path host-windows/Cargo.toml --lib --bins`（全部通过 + 新增 TURN/4:4:4/窗口枚举单测）；
2. `host-windows/crates/lumadesk-host/tests/ui_status_fixture.py` 与 `ui_controller_fixture.py`；
3. Android Gradle 离线单测（17+ JUnit）与 APK 构建 + `apksigner verify`；
4. Swift 语法静态扫描与 `client-ipad/native-assist` ABI 单测；
5. 本地分批提交，保持 `git status` 干净，**不要自动 `git push`**。
