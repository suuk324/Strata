# Strata 跨平台交接与验收

2026 年 12 月 7 日。工作区基线 `7d56ef31890a356fd11b06ffb7c29348c2793d95` 加现有改动。Windows 与安卓的本机交付可供功能与视觉接续，跨平台真机验收继续保留。[总计划](STRATA_CROSS_PLATFORM_PLAN.md) · [3.0.1 稳定化计划](STRATA_3_0_1_VALIDATION_PLAN.md)

## 当前调试包与代码入口

| 交付 | 当前文件 | 打开方式与源码 |
| --- | --- | --- |
| Windows 宿主与主控 3.0.1 | [Windows 调试 EXE](host-windows/target/cross-platform/20261207-controller-color/windows-final/lumadesk-host.exe) | 宿主页「控制其他电脑」或同一 EXE 的 `--controller` 参数。[主控页](host-windows/crates/lumadesk-host/src/controller.html) · [主控会话与窗口](host-windows/crates/lumadesk-host/src/controller.rs) |
| Android 主控与被协助 0.1.0（Build 1） | [安卓调试 APK](host-windows/target/cross-platform/20261207-controller-color/android-build-145125305/outputs/apk/debug/app-debug.apk) | 「添加设备」进入主控，「让别人协助这台设备」进入共享。APK 适用 Android 12 起的 `arm64-v8a` 或 `x86_64` 测试机。[主页面](client-android/app/src/main/java/com/strata/remote/MainActivity.kt) · [共享服务](client-android/app/src/main/java/com/strata/remote/AssistCaptureService.kt) · [触控服务](client-android/app/src/main/java/com/strata/remote/AssistGestureService.kt) |
| iPhone/iPad 3.0.1（Build 15） | 日常版和可选共享版源码，安装包待 Xcode 构建与签名 | 主控从「远程协助」进入。共享版显示「共享这台设备」。[日常工程](client-ipad/project.yml) · [共享工程](client-ipad/project-sharing.yml) · [主控入口](client-ipad/Sources/Views/HomeView.swift) · [共享页](client-ipad/Sources/Views/SupportShareView.swift) · [广播扩展](client-ipad/Broadcast/SampleHandler.swift) · [观看页](client-ipad/Sources/Views/StreamView.swift) |

这批 Windows 包使用 WebView2 解码 H.264，安卓观看端使用 MediaCodec，iPhone/iPad 的共享实现走可选 ReplayKit 扩展。Media Foundation/D3D11 观看与 ScreenCaptureKit 仍是原计划中的技术候选。可安装的当前产物是 Windows EXE 与 Android 调试 APK。[当前 Windows 和安卓包校验值](host-windows/target/cross-platform/20261207-controller-color/validation-and-reproduction.md)

## 给反重力的页面状态

以下为功能状态，按钮名称沿用现有代码。Windows 与安卓主控都可在「仅观看」时进入本地标注，Apple 主控页面也有同类入口。标注留在观看设备。客户端标注、远端操作、共享方授权分别保有清晰入口和状态。

### 主控页与观看页

```mermaid
flowchart LR
    idle[添加设备或选择已配对电脑] --> linking[验证地址、身份与验证码]
    linking -->|移动邀请| owner[等待机主批准，可取消]
    linking -->|桌面授权| frame[等待首帧]
    owner -->|允许观看| frame
    owner -->|拒绝或超时| failed[显示原因，可回到设备页]
    linking -->|地址或身份有误| failed
    frame -->|只读| view[仅观看，可做本机标注]
    frame -->|有操作许可| control[可操作远端]
    frame -->|首帧超时且符合恢复条件| recovery[正在恢复，清空旧画面和输入]
    view -->|机主授予操作| control
    control -->|机主撤回操作| view
    view -->|主控主动断开| closing[等待宿主确认]
    control -->|主控主动断开| closing
    closing --> done[显示已确认或未确认]
    view -->|机主停止| done
    control -->|机主停止| done
    control -->|有恢复条件的桌面线路失联| recovery
    view -->|有恢复条件的桌面线路失联| recovery
    recovery -->|连接恢复| frame
    recovery -->|恢复失败| failed
    view -->|一次性共享失联| failed
```

可操作状态里，Windows 显示键鼠与文字输入，Android 显示直接触控、虚拟鼠标、滚轮与系统输入法。iPhone/iPad 继续用现有触控页面。只有支持清理回执的宿主才能显示「已确认」。主动停止共享由独立通知触发。移动协助的一次性邀请按当前会话结束。画面方向改变或正在重连时，保留等待状态并清空旧标注。Windows 与安卓新主控的中继选项用于记住的兼容 Windows 路线，默认关闭，按用户授权启用。[连接与恢复](host-windows/target/cross-platform/20261207-recovery/validation-and-reproduction.md) · [主控界面回归](host-windows/crates/lumadesk-host/tests/ui_controller_fixture.py)

安卓主控勾选 1080p60 时先查本机解码能力。若系统未报告支持，使用 720p30 请求并显示降档提示。完成协商后根据宿主回传的实际尺寸和帧率选择解码器。真机验收记录宿主收到的请求、客户端提示和实际出画。[安卓解码兼容与回归](host-windows/target/cross-platform/20261207-android-decoder-quality/validation-and-reproduction.md)

### Android 被协助页

```mermaid
flowchart LR
    setup[发起屏幕共享] --> os[系统投屏授权]
    os -->|拒绝| setup
    os -->|同意| invite[显示本次地址、指纹和验证码]
    invite --> request[显示协助人员的观看请求]
    request -->|拒绝或请求失效| invite
    request -->|仅允许观看| view[正在共享，对方仅可观看]
    view -->|机主允许本次操作| control[正在共享，允许触控操作]
    control -->|撤回操作| view
    view -->|停止共享、休眠或系统停止| stopped[结束分享，重新发起需重新授权]
    control -->|停止共享、休眠或系统停止| stopped
```

操作授权单独提示，并受系统协助服务与共享画面对齐状态约束。拒绝操作或关闭操作许可后，现有观看继续。停止共享后旧画面与邀请失效。视觉接续保留共享状态、机主批准按钮和随时停止入口。[Android 权限和手势收尾回归](host-windows/target/cross-platform/20261207-android-assisted-lifecycle/validation-and-reproduction.md)

### iPhone/iPad 共享页

```mermaid
flowchart LR
    support[共享这台设备] --> preflight[检查应用组与本地网络]
    preflight -->|权限或网络未就绪| help[显示设置、重试或安装包提示]
    preflight -->|可以共享| picker[打开系统共享面板]
    picker -->|机主启动| invite[发布邀请，等待观看请求]
    invite --> request[允许本次观看或拒绝]
    request -->|允许| view[正在共享，观看端可做本机标注]
    request -->|拒绝或请求失效| invite
    view -->|应用内或系统停止| stopped[结束共享]
```

播放侧在共享批准前保留等待提示。屏幕操作由 iPhone/iPad 机主执行。查看已有共享时，停止按钮始终可见。开启共享所需的权限说明、签名与 App Group 保留在功能流程里。[首次授权检查](host-windows/target/cross-platform/20261207-apple-share/validation-and-reproduction.md)

## 设备验收矩阵

| 路线 | 当前可核对的证据 | 真机通过条件 |
| --- | --- | --- |
| Windows → Windows，当前宿主 | 真实 EXE 和隔离宿主完成配对、解码、授权输入、撤回、退出确认和已配对重连。[原生键鼠](host-windows/target/cross-platform/20261207-native-input/validation-and-reproduction.md) | 两台授权 Windows。720p30 基础链路和 1080p60 连续一小时。组合键、滚轮、拖动、中文输入、失焦和断线恢复。 |
| Windows → 已发布旧 Windows 宿主 | 旧版报文夹具通过验证码、记住设备后重连、旧式退出和 4:4:4 错误提示。实际旧版本包和新版主控的双机组合待验。[兼容与回归](host-windows/target/cross-platform/20261207-controller-color/validation-and-reproduction.md) | 记录实际旧宿主版本。完成配对、首帧、输入、退出和重连。缺少清理回执能力时显示未确认。用支持 4:4:4 的宿主分别验证旧版提示和新版按会话发 SDR 4:2:0。 |
| Android → Windows | 安装包、安卓单测、Windows JVM 上的安卓 Kotlin/JNI 加真实宿主回环均通过。[主控输入](host-windows/target/cross-platform/20261207-android-input/validation-and-reproduction.md) · [解码能力和降档](host-windows/target/cross-platform/20261207-android-decoder-quality/validation-and-reproduction.md) | 两个厂商的安卓连接同一授权 Windows，验证 MediaCodec、高画质和标准画质请求、横竖屏和四角、触控及虚拟鼠标、真实输入法和 Wi-Fi／蜂窝切换。 |
| Windows → Android | Windows 真实观看端对接隔离移动宿主，另有安卓许可、手势和协议回归。移动宿主视频来源为合成图案。[Windows 移动回环](host-windows/target/cross-platform/20261207-sharing-stop/validation-and-reproduction.md) · [安卓手势](host-windows/target/cross-platform/20261207-android-assisted-lifecycle/validation-and-reproduction.md) | 观看拒绝、只读、另行授权操作、撤权后继续观看、锁屏停止和重新邀请，在两个厂商设备上分别通过。 |
| Android → Android | 双方各自有本机证据，共用移动协助协议。两台 Android 之间的采集、解码与操作待验。[安卓构建及手势](host-windows/target/cross-platform/20261207-android-assisted-lifecycle/validation-and-reproduction.md) | 一台安卓发起，一台安卓机主确认。开启操作、转屏、点按与滚动、撤权、锁屏及再邀请。交换设备角色复验。 |
| iPhone → Android 与 iPad → Android | Swift 授权状态修复及语法验证、移动协议和安卓宿主回归。Xcode 与两种 Apple 设备仍待验。[移动批准与主动停止](host-windows/target/cross-platform/20261207-sharing-stop/validation-and-reproduction.md) | iPhone 和 iPad 分别收到批准后显示画面，默认只读。机主开放操作后验证触控坐标、转屏与撤回。 |
| Windows、Android、iPhone、iPad → iPhone 或 iPad 屏幕观看 | Apple Rust 传输回环，Windows 真实观看端对接移动宿主，安卓 JNI 和 Swift 配置各有证据。iPhone/iPad 采集与签名安装仍待验。[Apple 构建和真机步骤](host-windows/target/cross-platform/20261207-apple-share/validation-and-reproduction.md) | 分别用签名的 iPhone 和 iPad 分享，每种观看端都实际测试。确保只读、标注留在本机、系统停止后旧画面退出。iOS 同平台组合用独立的观看设备。 |
| 既有 iPhone/iPad → Windows | Windows 原稳定化测试及当前 Swift 变更的语法和协议检查。旧 CI 指向旧提交。[3.0.1 稳定化计划](STRATA_3_0_1_VALIDATION_PLAN.md) | iPhone 和 iPad 分别连接 Windows。覆盖画面、触控、语言输入、退出与失联、麦克风的本机/蓝牙路由及终端拒绝或撤销。 |
| 已授权的 Windows 外网线路 | 本机签名信令与 TURN UDP/TCP/TLS 回归，以及首帧等待和失联恢复回环。[中继](host-windows/target/cross-platform/20261207-turn-tls/validation-and-reproduction.md) · [恢复](host-windows/target/cross-platform/20261207-recovery/validation-and-reproduction.md) | 只使用已有授权线路。两侧网络记录直连、中继和切网，失联恢复或给出可操作提示。移动被协助的验收使用局域网。 |

设备优先级依次是第二台授权 Windows、两种厂商的授权 Android、可签名的 Mac 与独立 iPhone 和 iPad。机主暂缓的那台小米留待验收。每条实测记录客户端和宿主设备、系统版本、双方软件构建及校验值、分辨率／帧率／编码器、连接模式、测试步骤、通过或失败与日志。

### 性能验收

当前隔离样本中，Windows 点击到合成画布首帧 P95 为首次配对 444 ms、已配对重连 337 ms。独立的原生输入回环测得按键到宿主工作进程记录的中位数约 24 ms。两类观测包含测试工具开销，且止于合成画布或系统注入前。[首帧记录](host-windows/target/cross-platform/20261207-native-flow/validation-and-reproduction.md) · [输入记录](host-windows/target/cross-platform/20261207-native-input/validation-and-reproduction.md)

持续 1080p60 合成流的两个 60 秒回环中，各有 3,600 帧进入 Windows 主控解码并绘制。固定丢 150 个数据分片的样本也全部绘制，画布间隔 P95 为 29.8 ms。早期 8 秒短跑少绘制 60 帧，原因尚未定位。[持续画面测量](host-windows/target/cross-platform/20261207-video-benchmark/validation-and-reproduction.md)

后续五组短跑均绘制全帧。受控丢弃一张关键帧时复现了相同长度的缺口，且缺口在页面收到的帧中已经出现。客户端发出关键帧请求并从下一预定关键帧恢复。实际抓屏端收到请求后何时出新帧仍需双机验证。[六组逐段观测](host-windows/target/cross-platform/20261207-video-trace/validation-and-reproduction.md)

本机实际 NVIDIA H.264 MFT 在三组实时合成回环中，读取请求到发出新关键帧耗时 2.6–3.0 ms，画布最长间隔 100.5–117.0 ms。简单输入图案的载荷约 0.05 Mbps。该证据用于校准编码器回补，真机仍需测采集、请求往返和生产发送。[实际编码器回补记录](host-windows/target/cross-platform/20261207-live-keyframe/validation-and-reproduction.md)

真机按主要路线各测至少 30 轮首帧和退出，记录 P50、P95 及失败数。局域网首帧 P95 目标 3 秒。以同一外部录像时基测按键或触控到可见变化，持续一小时 1080p60 记录帧率、丢帧、CPU/GPU、画面恢复和输入响应。另测独立的丢包与网络切换条件。保留分辨率、编码、硬件、网络和采样方法。技术升级取舍依据这些同条件数据。

## 复跑入口

[本机收尾回归与命令](host-windows/target/cross-platform/20261207-handoff/validation-and-reproduction.md) 汇总 Windows 离线、隔离页面、配对专项、Android 最新包核对和 Apple 本机检查。含 Apple 扩展的签名构建在获授权的 Mac 上执行。视觉调整后按三个状态图重新走各自的等待、权限撤回、退出确认和停止流程。

## 视觉统一与 CI 门禁续验（2026-12-07）

- **跨平台视觉统一（阶段 1）**：已完成 Windows 主控（[controller.html](host-windows/crates/lumadesk-host/src/controller.html)）、Android 主控与被协助（[MainActivity.kt](client-android/app/src/main/java/com/strata/remote/MainActivity.kt)）、iPhone/iPad 主控与共享（[HomeView.swift](client-ipad/Sources/Views/HomeView.swift)、[SupportShareView.swift](client-ipad/Sources/Views/SupportShareView.swift)、[StreamView.swift](client-ipad/Sources/Views/StreamView.swift)）共 5 个界面的视觉统一，保留全部功能状态机、权限流程与测试契约。
- **CI 门禁补齐（阶段 2）**：升级 [build-ipad-ipa.yml](.github/workflows/build-ipad-ipa.yml)（增加 `pull_request` 触发、构建清单、`verify-ios-sharing-extension` 广播扩展构建与 `verify-ios-xcode26-liquid-glass` Xcode 26 门禁），新增 [verify-windows.yml](.github/workflows/verify-windows.yml)（Rust 工作区/协议/Apple ABI 单测、构建清单与双隔离 UI Playwright 门禁）。
- **本机最新回归结果**：
  - Windows 工作区离线单测 105 项、协议黄金向量 1 项、Apple ABI 2 项、宿主与主控隔离 UI、原生输入与移动停止 E2E 全部通过。
  - Android 离线构建 + `apksigner verify` + 17 项 JUnit 全部通过。
  - Apple 22 个 Swift 文件语法扫描 0 错误，扩展与 App Group 配置静态校验通过。
- **最新本机调试产物 SHA-256**：
  - Windows 3.0.1（[lumadesk-host.exe](host-windows/target/debug/lumadesk-host.exe)）：`D2A741C5C7B2674AC4D727C0AF361E6014533EF5C8D807C8F0E328B51EC96195`
  - Android 0.1.0 Build 1（[app-debug.apk](host-windows/target/cross-platform/20261207-ui-unify/android-build/outputs/apk/debug/app-debug.apk)）：`AFB9E65B6CB1E4A121728B9E2C990011B956E06F358F56CA7EAA4259D4D1FE37`
