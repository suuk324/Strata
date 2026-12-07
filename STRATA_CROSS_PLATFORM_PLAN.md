# Strata 跨平台远控调研与实施方案

2026 年 12 月 7 日。以 Strata 3.0.1 的现有工程为基线，优先补齐 Windows 控制 Windows 和安卓控制 Windows，再为移动设备增加被协助能力。首批电脑平台按 Windows 规划，安卓被控采用机主在场、逐次同意的模式，iPhone 和 iPad 被控方向先定义为共享屏幕和指导操作。[现有两端角色](README.md#快速上手) · [3.0.1 稳定化验收计划](STRATA_3_0_1_VALIDATION_PLAN.md)

## 各方向可以交付什么

| 发起端 → 接收端 | 建议交付 | 前置条件 |
| --- | --- | --- |
| Windows → Windows | 远程桌面、鼠标、键盘、退出和重连 | 新增 Windows 主控客户端，沿用现有 Windows 宿主。 |
| 安卓 → Windows | 触控、虚拟鼠标、系统输入法和远程桌面 | 新增安卓主控客户端，沿用现有 Windows 宿主。主控模式无需屏幕分享或无障碍权限。 |
| Windows → 安卓 | 观看屏幕，机主明确授权后提供点按、滑动和滚动 | 安卓必须新增被控端。先共用一套安卓被协助会话，再逐端接入。 |
| iPhone、iPad 或另一台安卓 → 安卓 | 与 Windows → 安卓共用被控能力 | 分别验收触控输入和坐标映射。安卓作为主控和被控由用户明确选择。 |
| Windows 或移动设备 → iPhone、iPad | 经机主启动的屏幕共享，可在观看端标注并口头指导 | iOS/iPadOS 暂缺可用于第三方通用跨应用控制的公开接口依据。引导用户分享屏幕，操作由机主执行。 |
| Mac、Linux 参与的电脑远控 | 独立评估支持范围和测试设备 | “电脑”首批指 Windows。Mac 和 Linux 的主控与被控分别评估。 |

### 安卓被协助的边界

公开途径分为屏幕和操作两项授权。屏幕使用 MediaProjection，并按 Android 要求处理前台服务与系统授权。每次新投屏都需用户同意，Android 15 QPR1 及以上锁屏会结束投屏。操作使用机主手动启用的 AccessibilityService，首版只接收当前授权会话里的即时、人工操作。任何一项授权被撤回时立即停止对应能力。只开屏幕授权时可以继续观看。被系统保护的画面、锁屏解锁、受保护输入以及无人值守纳入能力边界。Google Play 对无障碍 API 有用途披露、明确同意及申报审核要求，上架结果需要实际验证。[Android 投屏文档](https://developer.android.com/media/grow/media-projection) · [Android 无障碍服务 API](https://developer.android.com/reference/android/accessibilityservice/AccessibilityService) · [Google Play 审核说明](https://support.google.com/googleplay/android-developer/answer/10964491)

### iPhone 和 iPad 被协助的边界

FaceTime 的远控属于苹果内建通话功能。苹果从 Mac 操作 iPhone 的功能有同 Apple 账户、设备在附近等条件。第三方 Strata 的可行产品目标是用户主动屏幕共享。苹果的 iOS 27 样例采用 ScreenCaptureKit 和系统选择器。较早系统可评估 ReplayKit 广播扩展，安装签名、续签、后台运行、系统停止和实际可见范围要在 iPhone、iPad 分别验证。先试 iOS/iPadOS 27 的共享路径，再根据对低版本共享的需求决定是否维护扩展。对观察到的共享画面可以在观看端显示标注，iPhone/iPad 上其它 App 的操作继续由机主执行。[iOS 27 屏幕采集样例](https://developer.apple.com/documentation/screencapturekit/capturing-screen-content-on-ios) · [ReplayKit 安全与广播](https://support.apple.com/en-gb/guide/security/seca5fc039dd/web) · [FaceTime 远控](https://support.apple.com/guide/iphone/iph5d70f34a3/ios) · [苹果 iPhone 镜像](https://support.apple.com/en-la/120421) · [AnyDesk 对 iOS 的能力说明](https://support.anydesk.com/docs/anydesk-for-ios-ipados-tvos)

## 实现怎么拆

沿用 Strata 的 UDP 协议版本 2、已配对设备身份和现有 Windows 宿主。把 Rust 端已有的协议编解码、加密、可靠消息和视频分片恢复继续放在通用层。从现有 Swift 会话和 Rust 隔离客户端提取主控状态的测试依据，先实现可维护的 Rust 出站会话，再供 Windows 和安卓主控共用。Windows 托盘、抓屏、系统音频、输入注入和设备设置保持在 Windows 宿主侧。现有 Swift 客户端通过跨语言测试向量验证互通。现有协议文档仍有 TCP 分帧旧章节，新增实现前以实际 UDP 源码和现有向量为准，把握手、能力与通道编号核对进同一份规范。[协议版本与通用模块](host-windows/crates/lumadesk-proto/src/lib.rs) · [Windows 配对回环](host-windows/crates/lumadesk-net/src/server/loopback_tests.rs) · [iOS 会话实现](client-ipad/Sources/Network/StreamSession.swift) · [协议文档](protocol/PROTOCOL.md)

在认证后的会话里分别表达设备角色和可用能力，同时区分设备已配对、当前会话允许观看、当前会话允许操作。旧 Windows 宿主缺少新字段时沿用已支持的旧版 Windows 行为及默认权限。新增移动被控端仅在双方协商确认后开放相应功能。手机的方向和画面尺寸改变时一起更新输入映射。关闭、授权撤回和失联要结束当前会话的能力，旧消息不能恢复控制。测试用只具备观看能力的设备复核客户端和宿主两边的权限判断。移动被控先验证局域网，既有信令和中继是否适用由授权会话的直连、转中继和断点恢复测试确定。

同类产品提供了三条实用参考。Moonlight 的各客户端共用协议核心，各平台保留各自的媒体和交互。RustDesk 的安卓被控端把屏幕和输入授权分开。AnyDesk 给 iOS/iPadOS 提供远程观看，直接操作仍受系统限制。借鉴这些架构和授权流程，代码沿用 Strata 自己的协议与实现。[Moonlight 共用核心](https://github.com/moonlight-stream/moonlight-common-c) · [RustDesk 安卓文档](https://rustdesk.com/docs/en/client/android/) · [AnyDesk iOS 文档](https://support.anydesk.com/docs/anydesk-for-ios-ipados-tvos)

## 开发顺序及通过标准

1. **固定兼容基线。** 在原 Windows 工作区保留 3.0.1 现有实现及测试证据。以当前宿主和已发布旧宿主作为后续互通样本，记录版本、协议和能力字段。已有 iPhone/iPad 路径按原计划做 Xcode 构建和回归。通过标准是协议向量与隔离回环通过，现有组合的编译和真机结果有各自记录，不以旧 CI 推定新版本。
2. **先交付 Windows → Windows。** 用两台授权 Windows 电脑跑局域网。主控新增连接界面、Media Foundation 解码与 D3D11 呈现、键鼠映射，先以单屏 H.264 SDR 打通首次配对、记住设备、首帧、窗口缩放、键盘鼠标、正常退出和失联重连。先用 720p30 验证链路，再以 1080p60 进行验收。通过后补同一套正常操作的外网互通测试。通过标准是旧宿主能正常使用基础功能，两端退出后无粘键，无新会话被旧回执关闭，断网有明确结果。[微软 D3D11 视频解码](https://learn.microsoft.com/en-us/windows/win32/medfound/supporting-direct3d-11-video-decoding-in-media-foundation)
3. **交付安卓 → Windows。** 安卓界面和平台生命周期用 Kotlin，连接状态与协议优先复用已通过的 Rust 主控核心。用 MediaCodec 解码并输出到原生 Surface，按实际设备能力协商画质。先做 H.264、直连、触控、虚拟鼠标、中文输入和旋转，再做已有中继互通与真实切网。最低安卓版本暂以 Android 12 为验证起点，最终以构建和真机矩阵确定。通过标准是至少两种厂商的安卓手机成功连接同一现有 Windows 宿主，横竖屏触控无错位，切网后恢复或给出可操作提示。[Android 媒体格式](https://developer.android.com/media/platform/supported-formats) · [Android 解码能力查询](https://developer.android.com/reference/kotlin/android/media/MediaCodecInfo.CodecCapabilities)
4. **交付安卓被协助。** 先做 Windows → 安卓观看，再做机主同意后的点按、滑动和滚动。保持 720p30 起步，优先验证权限和停止。通过后让 iPhone、iPad 和另一台安卓连接同一个安卓被控端。通过标准包括拒绝录屏时无画面、撤回操作权限后点击不再生效、停止共享或锁屏会清理会话、重新共享需要新授权、旋转后四角点击正确、两种厂商的设备通过。若分发审核或设备兼容性未满足，安卓主控和已验证的只读协助仍可作为独立交付。
5. **交付 iPhone/iPad 屏幕共享。** 先由 iPhone/iPad 机主通过系统界面启动共享，Windows 接收。再让 iOS/iPadOS 和安卓主控观看。通过标准是在真实安装包上覆盖用户拒绝、开始、切换应用、主动停止、连接中断和恢复，两个机型能明确看到共享状态。旧系统若需 ReplayKit，扩展必须单独通过签名、生命周期和侧载续签检查。

文件、剪贴板、音频和多屏在对应核心链路通过后逐项补齐。手机被协助首版按屏幕与有限人工操作验收，桌面终端和远程文件管理权限不自动延伸到手机。

## 把性能测量纳入每一阶段

从 Windows 主控开始测「连接到首帧」「按键到画面」「失联到恢复」和控制消息往返耗时。记录编解码路径、帧率、队列深度、丢包和重传。细分抓屏、编码、网络、解码和呈现的耗时，端到端输入延迟用同一录像时间基准或两端时钟已校准的专用夹具。测试固定分辨率、编码、网络和硬件，P50/P95 按路线记录，超时单列。每种主要局域网条件至少采 30 轮首帧和退出样本，稳定局域网的首帧 P95 暂用原计划的 3 秒目标，1080p60 通过后做一小时稳定性回归。安卓被控和 iOS 共享按相同方法单列结果。[3.0.1 的性能验收目标](STRATA_3_0_1_VALIDATION_PLAN.md#真机验收安排)

如果反复出现控制消息排队或重传造成的迟滞，先改调度并复测。如果瓶颈持续出现在编码、解码或呈现，再在同设备、同画质下评估相关升级。QUIC、AV1 和更换抓屏路径各自用可重复的对照测试立项。

## 本轮交付与反重力交接

本轮交付能运行的 Windows 主控、安卓主控和安卓被协助端，以及 iPhone/iPad 屏幕共享。首批支持矩阵按上表逐项验收。新入口沿用现有 Strata 的布局、用词和操作习惯，视觉统一交给反重力。每个新界面交接页面入口、可操作控件、状态图和对应测试。连接中、等待本机授权、仅观看、正在控制、断开未确认、失败原因和重试都属于功能状态，换视觉后用原用例复验。

[当前调试包、页面状态图和设备验收矩阵](STRATA_CROSS_PLATFORM_HANDOFF.md) 集中列出各路线的现有证据、复跑入口与下一步真机通过条件。

| 交付物 | 开发验收 | 设备验收 |
| --- | --- | --- |
| 通用主控会话 | 现有协议向量通过。协议回环覆盖签名与已配对身份校验、授权拒绝、记住设备重连、画面分片重组、输入消息和有界退出等待。 | 两台 Windows 上验证旧、新宿主各一次，现有 iPhone 和 iPad 控制 Windows 路径做冒烟回归。 |
| Windows 主控 | 正常入口能打开主控界面并启动真实会话。隔离测试用实际宿主协议和可识别的合成画面验证配对、首帧、键鼠消息、退出与重连。 | 两台授权机在局域网各做 10 次配对后重连和退出，测试拖拽、滚轮、组合键及焦点离开后的释放。以 1080p60 跑一小时，记录性能和恢复。 |
| 安卓主控 | 使用项目固定的 Gradle Wrapper 产出可安装包，单测覆盖坐标变换、方向变化、输入和连接错误。 | 两个厂商至少各一台安卓连接同一测试宿主，验证触控、虚拟鼠标、中文输入、旋转、后台返回和 Wi-Fi ↔ 蜂窝网。 |
| 安卓被协助 | 同一被控会话支持 Windows、iPhone、iPad 和安卓发起。回归覆盖只读、拒绝、会话内启停操作、停止共享、锁屏和过期输入。 | 两个厂商手机验证用户授权提示、旋转四角点按、滑动和滚动。关闭操作权限后观看仍可继续，停止共享后旧会话不能重新输入。 |
| iPhone/iPad 屏幕共享 | 含共享入口的构建在 Xcode 通过，测试权限状态、观看与终止。观看端支持 Windows、安卓和 iOS/iPadOS。 | 一台 iPhone 和一台 iPad 验证已签名测试包、主动共享、切 App、拒绝和停止。播放器停止展示旧画面，远端只能看与标注。 |

## 复跑、记录和结项

- Windows 基线从原工作区的 [3.0.1 验证记录](host-windows/target/stabilization-301/replay-20261207-024736-final/validation-and-reproduction.txt) 复跑，沿用其中的离线测试、隔离页面和配对回环命令。先跑当前改动对应的用例，阶段末再跑相关全套。
- 安卓项目建立后，由版本库固定构建 Wrapper 和依赖。以 Wrapper 执行单测和 assembleDebug，记录 SDK、JDK、APK 路径和设备覆盖。设备可用时再执行 connectedDebugAndroidTest 及上表的人工操作。iOS 使用 swift test --package-path client-ipad，应用构建参考现有工作流，记录实际 Xcode 和设备 SDK。
- 每个阶段保存版本、构建产物路径、命令、退出码、日志、实测设备以及未过项。实际设备和目标系统按上表跑完才记为已验收。缺设备或工具链时，先完成源码、可运行的自动化测试和独立阶段，保留对应的真机待验收项。
- 全部范围的 Goal 以兼容基线、四个产品交付阶段及对应测试通过为完成条件。保留源码、说明、证据和视觉交接所需内容。默认使用原目录、授权设备、隔离回环和现有网络。发布、SideStore 更新、安装驱动及更改系统设置另行安排。

测试优先使用本机命令和可重复的夹具。保留一次可复跑的基线，平时只重跑受改动影响的用例，阶段末全量回归。设备缺口有明确证据时先做独立工作，待外部条件变化才重试该项。

## 本机交付与设备验收

验收基于 `7d56ef31890a356fd11b06ffb7c29348c2793d95` 加原工作区改动。Windows 主控入口在宿主页的「控制其他电脑」，Android 的「添加设备」支持电脑地址和协助邀请。移动协助仅通过授权局域网地址。Windows 和 Android 的新主控支持手工输入 IPv4、IPv6 或已有可达地址，并通过记住的设备手动重连。外网中继互通、真实切网、持续性能仍待完成。

Windows 当前通过 WebView2 的 WebCodecs 接收 H.264。保留 Media Foundation/D3D11 为有同硬件性能对照后再决定的升级项。Apple 被协助先实现支持 iOS 16 起的可选 ReplayKit 扩展，以便沿用现有应用配置。ScreenCaptureKit 和可选扩展的实际签名、侧载续签及生命周期仍需在 Mac 和真机验证。

### 操作入口与视觉交接

| 页面 | 正常操作和应保留的状态 |
| --- | --- |
| Windows 主控 | 从宿主页点「控制其他电脑」。输入被控设备显示的地址、16 位设备指纹和验证码。支持已配对 Windows、画质选择、等待机主批准、等待画面、仅观看、键鼠和文字输入、断开与失联。只读画面可在观看端画线、清除。应用同一 EXE 也可用 `--controller` 打开此页。 |
| Android 主控 | 从「添加设备」填入地址、16 位指纹和验证码。Windows 配对可记住，手指点按、拖动、虚拟鼠标和系统输入法用于有输入权限的会话。等待机主批准可取消。只读画面提供「本机标注」和清除。 |
| Android 被协助 | 从「让别人协助这台设备」发起共享，完成系统投屏许可。把本次地址、指纹和验证码告诉在同一局域网的协助者。看到请求后允许观看；确需操作时再启用系统协助服务并开启本次操作。撤回操作应保持观看，无需关闭共享。 |
| iPhone/iPad 主控 | 从手动地址入口填本次 IP、端口、验证码和设备指纹，带指纹的手动邀请使用一次性会话。使用现有桌面触控页观看。仅观看时可在本机标注和清除。既有 Windows 入口沿用原流程。 |
| iPhone/iPad 被协助 | 使用含扩展的安装包打开「共享这台设备」，从系统面板开始共享，再批准指定观看者。可在应用或系统面板停止。机主执行其它 App 的操作。 |

视觉交接覆盖五个页面的初始、等待机主、拒绝、已配对等待首帧、仅观看、可操作、失联和退出状态。站在机主一侧，还需要保留屏幕共享与操作许可各自的可见状态和停止入口。Windows 测试包可在桌面打开，安卓产物为调试签名。仓库中的 Swift 界面和广播扩展需在 Xcode 验证后再作为安装包交接。

### 复跑与产物

- Windows 从仓库根目录按 [3.0.1 隔离环境说明](host-windows/target/stabilization-301/replay-20261207-024736-final/validation-and-reproduction.txt) 建立临时配置，执行其中的离线工作区测试和三项受控网络专项。主控构建在 `host-windows` 下执行 `cargo build --locked --offline -p lumadesk-host`。本机 [调试 EXE](host-windows/target/debug/lumadesk-host.exe) 是独立构建产物。
- 主控新增隔离测试从根目录跑 `python host-windows/crates/lumadesk-host/tests/ui_controller_fixture.py --chrome "C:/Program Files/Google/Chrome/Application/chrome.exe"`，使用 FFmpeg 生成可识别的 H.264 测试画面。配对与启动专项用 `cargo test -p lumadesk-net --locked --offline production_`，移动协助网络回归用 `cargo test -p lumadesk-proto --locked --offline paired_assistance_keeps_video_after_owner_revokes_input`，Rust 命令均从 `host-windows` 运行。
- Android 从 `client-android` 运行 `./gradlew.bat :app:assembleDebug :app:testDebugUnitTest --no-daemon`。此工作机用 JDK 21、SDK 36、Build Tools 35.0.0、NDK 27.0.12077973、Rust 1.95.0 和 cargo-ndk 4.1.2。此中文路径环境还需给 Wrapper 加 PowerShell 参数 `'-Dorg.gradle.jvmargs=-Xmx1g -Dfile.encoding=GBK'`，让 Java 测试进程能读取 Gradle 的类路径参数文件。最终验收加 `--rerun-tasks` 并检查 APK 内容，避免增量打包成功但沿用之前的 DEX。[调试 APK](client-android/app/build/outputs/apk/debug/app-debug.apk) 同时含 arm64-v8a 与 x86_64。
- Apple 在有 Xcode 的 Mac 先执行 `swift test --package-path client-ipad`。在 `client-ipad` 生成日常客户端用 `xcodegen generate --spec project.yml`，生成含共享扩展的版本用 `xcodegen generate --spec project-sharing.yml`。含扩展的工程需要 Rust iOS 目标 `aarch64-apple-ios`，需要模拟器时还要相应的 `aarch64-apple-ios-sim` 或 `x86_64-apple-ios`。先执行 `xcodebuild -project Strata.xcodeproj -scheme Strata -configuration Debug -destination 'generic/platform=iOS' CODE_SIGNING_ALLOWED=NO build`。真机包需要由获授权的 Apple 开发团队为应用和扩展配置同一个 App Group，再用 Xcode 签名并安装到验收机。原客户端及含共享扩展的构建各记录 Xcode、SDK、SHA 和签名结果。
- 本轮 [证据目录](host-windows/target/cross-platform/20261207-031904) 包含 Windows 离线、隔离页、弱网、原生主控、Android 构建与签名、Apple 语法检查。自动化和真机的证据分别记录在 [本轮复跑记录](host-windows/target/cross-platform/20261207-031904/validation-and-reproduction.txt)。

### 真机放行条件

1. **两台授权 Windows。** 分别用旧宿主和本轮宿主配对并记住，首次验证码正确后可重连；更换身份要重新授权。两端观察正常退出有确认、失联时有提示且宿主释放长按，快速重连后旧会话回执不会关闭新会话。组合键、滚轮、拖拽、中文输入及全屏退出都要实际操作。
2. **两种厂商的 Android。** 每台连同一 Windows，测横竖屏、触控四角、虚拟鼠标、系统输入法、锁屏恢复和 Wi-Fi／蜂窝切换。再分别作为协助端，由 Windows、Android、iPhone 和 iPad 发起。拒绝观看无画面。允许观看后操作默认关闭。开启后点按、滑动和滚动正常；撤回后不再发起新操作且画面仍更新；停止共享或系统结束录屏后旧会话退出，重新共享需重新同意。记录每台手机和系统版本，以及撤回时已提交给系统的手势实际何时结束。
3. **iPhone 和 iPad 各一台。** 先复验已有到 Windows 的配对和远控，再各自作为被协助端用含扩展的签名包共享。Windows、Android 和 iOS/iPadOS 观看端分别验证画面、方向和本地标注。拒绝或停止后旧画面退出，接收端不出现可操作手机的控件。覆盖切 App、锁屏、系统共享停止、断网和重新邀请，同时记录 App Group、签名以及授权安装的结果。
4. **每条受支持的线路测性能。** 至少 30 轮局域网首帧和退出样本，写出 P50、P95、失败数，首帧 P95 目标 3 秒。以 1080p60 跑一小时桌面串流，收集帧率、丢帧、控制往返、CPU/GPU 和恢复。按键/触控到画面用同一外部录像时基验收。已有授权外网路线单测，真实 Wi-Fi／蜂窝切换记录恢复时间或可操作提示。回环丢包和文件吞吐只作为实验数据。

## 续验记录

- 补齐移动协助的请求结束状态。观看端取消或机主批准超时后清除旧请求。一次丢包时仍可收到重发的超时拒绝或退出确认，重复确认只让会话结束一次。Android 撤回操作再立即授权时，之前排队的输入仍然失效。新增 APK 单独保存在续验目录，保留上轮 APK 和 EXE。[续验复跑记录](host-windows/target/cross-platform/20261207-assist-lifecycle/validation-and-reproduction.md)
- 在 Windows 上跑 30 组授权配对回环，使用 640×360 合成 H.264 并丢弃一个数据分片。收到首个完整编码帧 P50 145.668 ms、P95 182.971 ms，正常退出确认 P50 0.879 ms、P95 1.164 ms，已配对重连 P50 22.763 ms、P95 34.314 ms。首帧以协议重组完成计时，物理抓屏、显示呈现、用户操作和跨网延迟仍需设备验收。[原始样本](host-windows/target/cross-platform/20261207-assist-lifecycle/timings/timings.csv)
- 核对了 iOS 既有中继流程。iOS 用已配对完整公钥和设备码验证宿主公告，再根据其中的地址和凭据选择线路并通知宿主放行。新主控沿用该流程，先做本机回环，再使用已有且获授权的外网路线验收。[Windows 信令源码](host-windows/crates/lumadesk-net/src/signaling.rs) · [iOS 中继使用方](client-ipad/Sources/Network/StreamSession.swift)

### Windows 与安卓中继续验

Windows 和 Android 主控已接入现有默认 MQTT/WSS 信令和 TURN UDP 后备线路。先在局域网配对 Windows，使主控保存完整身份、设备码和配对令牌。再次连接前可勾选「直连失败时使用电脑已有中继」。只有直接握手不可达时才读取既有信令，并验证公告来自同一宿主且未过期。随后申请自己的中继地址并发给宿主，宿主用既有机制放行。身份不匹配或授权失败时会按原错误返回。移动设备被协助继续走授权局域网。

本机隔离信令验证了公告签名、设备码、时效校验和客户端中继地址通告。TURN UDP 回环通过了丢包重发、正常配对、H.264 传输、续期和正常退出。该阶段记录了默认信令与 UDP 中继，TCP/TLS 的续验结果见下节。这台已检测到的小米手机按机主要求保留待验。新构建单独保存。[中继复跑记录](host-windows/target/cross-platform/20261207-relay/validation-and-reproduction.md)

### Windows 与安卓连接恢复续验

Windows 与 Android 主控在串流失联或等待首个编码帧超时时，用已保存的配对身份和令牌自动重新连接一次。首帧超时先尝试关闭旧会话。已启用中继且直连迟迟无帧时，恢复优先试中继。主动退出、宿主明确关闭和一次性移动协助遵循原流程。

恢复期间清除旧画面、标注和待发输入，恢复后首个新画面出现才重新接收操作。Windows 的键鼠请求和安卓的待发输入都有会话代号，旧代号的输入被丢弃。隔离回环分别模拟首帧未送达和串流中停止收包。两端切换 Wi-Fi／蜂窝、接收端解码失败后的表现、真实输入到画面以及连续多次掉线仍需按设备矩阵测量。[恢复复跑记录](host-windows/target/cross-platform/20261207-recovery/validation-and-reproduction.md)

### TURN TCP 与 TLS 续验

已配对并显式启用中继的 Windows 与安卓主控，按已验签宿主公告中的 TURN 地址选择 UDP、TCP 或 TLS。UDP 不可达时沿用同一中继服务器的 TLS 443。明确的凭据或绑定拒绝会直接给出错误。TLS 校验服务器证书链和主机名，中继另一段沿用宿主的现有 UDP 分配。

隔离回环分别跑通 UDP、TCP 和 TLS 的配对、画面、续期和退出，覆盖错误 TLS 主机名、分段收包、通道填充和超长帧。真机上的实际公网路线、会话中切网以及 TCP/TLS 的持续性能仍待设备验收。私有 CA 和自定义信令仍是后续项。[复跑记录和调试包](host-windows/target/cross-platform/20261207-turn-tls/validation-and-reproduction.md)

### 移动共享横竖屏续验

iPhone/iPad 广播扩展在 ReplayKit 回调返回前把原始画面写入自有缓冲区，再交给 VideoToolbox。编码缓冲区有数量上限。安卓被协助和 Apple 共享使用同一格式确认流程。尺寸变化后先发送带新帧编号下限的格式消息，收到有序确认后从新关键帧恢复。等待期间不继续下发画面和执行远端输入。Windows、安卓、iOS/iPadOS 观看端按新边界丢弃迟到旧帧，观看标注随格式变化清除。

本机协议回归覆盖丢失格式消息后重传、单独收到选择确认仍等待、旧帧迟到、新关键帧以及输入门控。Windows 隔离页面解码了不同尺寸的实际 H.264 横屏和竖屏帧。新版苹果扩展的真机采集、性能和签名仍待 Xcode 验收。[复跑记录和调试包](host-windows/target/cross-platform/20261207-share-format/validation-and-reproduction.md)

### Windows 主控原生回环复验

用 Windows 3.0.1 调试 EXE 和真实 UDP 宿主代码跑了 30 组首次配对与跨进程重连。每次会话加密传输 640×360 H.264，刻意丢弃首个数据分片。实际 WebView2 解码并绘制了可识别的图案，确认退出后清空画面。宿主更换验证码后，客户端使用原来保存的设备资料正常重连，界面仍保持只读。30 组全部通过。

从测试点击到画布像素的首帧 P95，首次配对为 444 ms，已配对重连为 337 ms。界面显示退出确认的 P95 分别为 129 ms 和 384 ms。这些数据含页面状态刷新和自动化观测，适用于本机合成画面回环。真实桌面抓屏、双机输入到画面、1080p60 一小时以及跨网恢复按「真机放行条件」验收。[复跑命令和日志](host-windows/target/cross-platform/20261207-native-flow/validation-and-reproduction.md)

当前 Windows 离线工作区 98 项、宿主隔离页面 43 项、主控隔离页面和三个授权弱网专项均复跑通过。[本机回归日志](host-windows/target/cross-platform/20261207-native-flow/validation-and-reproduction.md#结果和测试范围)

### Apple 屏幕共享首次授权续验

共享页复用主应用的 Bonjour 检查。在局域网浏览未就绪时，区分等待系统权限、未获准和网络不可用，并提供设置或重试入口。共享已经启动时仍保留停止按钮。分享版的局域网权限说明位于主应用，应用和广播扩展同时加入同一 App Group。Apple 的本地网络规则规定后台扩展在权限未决定时可能无法送出局域网数据。[Apple 本地网络隐私说明](https://developer.apple.com/documentation/technotes/tn3179-understanding-local-network-privacy)

20 个改动 Swift 文件通过语法扫描，项目静态核对通过。Apple 原生传输在 Windows 授权回环通过两项回归，覆盖拒绝后重新请求、只读画面载荷、旧请求不能批准以及机主停止后观看端收到关闭。Xcode 构建、实际权限弹窗、ReplayKit 画面和真实观看端仍按设备矩阵验收。[复跑命令及真机步骤](host-windows/target/cross-platform/20261207-apple-share/validation-and-reproduction.md)

### 移动共享的机主批准、首帧与主动停止续验

iPhone/iPad 观看端在「等待机主批准」阶段可处理最终授权结果，包括同意、拒绝和请求到期。Windows 主控页面只提取与当前页面状态匹配的画面，防止页面状态刷新前取走新关键帧。移动端机主主动停止后，已观看或已提交有效邀请的观看端会收到单独的加密结束通知。关闭通知不依赖之前的可靠控制消息，重复通知只处理一次。现有控制通道的断开消息仍发送给旧观看端。

重新构建的 Windows 调试 EXE 在隔离回环中实际经过等待批准、显示已解码的只读合成画面和主动停止。刻意丢掉一条格式消息与第一条停止通知后，页面仍清空画面并显示机主停止。Android 新 APK 通过构建、6 项单测与两种架构的包内检查。Apple 新增用例和安装包仍待 Xcode 及签名真机验证。[复跑命令和调试包](host-windows/target/cross-platform/20261207-sharing-stop/validation-and-reproduction.md)

### Windows 主控原生键鼠续验

Windows 调试 EXE 的隔离宿主记录到拖动位置先于左键按下。修正后，按住任意鼠标键时，移动与按钮事件走同一有序通道。新版 EXE 实际配对并显示合成图案后，连续五组确认了 Ctrl+C、按下后拖动、失焦同时松开控制键和左键、滚轮、中文与 emoji 文本、撤回权限后只读画面仍在和后续输入被拦截。断开、记住设备重连、移动共享方停止和两项宿主释放专项均复验通过。[新版 Windows EXE、复跑命令和日志](host-windows/target/cross-platform/20261207-native-input/validation-and-reproduction.md)

从测试发出按键到宿主工作进程记录事件，五组为 23.331–35.997 ms。夹具在系统输入注入之前记录事件。真实 Windows 应用收到按键、屏幕更新并显示出来的耗时依照双机验收步骤测量。

### Android 主控触控顺序续验

安卓直接触控的按下、拖动和松手共用有序通道，并合并等待发送的连续拖动位置。虚拟鼠标的悬停继续保留最新位置，点按前清除旧悬停。切换模式、窗口失焦及触摸取消时结束长按。收到宿主撤回权限时停止新的输入并清空队列，恢复授权时只接受新的操作。

新版调试 APK 重建通过，10 项 JUnit 通过。在 Windows JVM 加载安卓实际 Kotlin 类和 JNI 实现，经过合法配对收到合成编码帧后，隔离 Windows 宿主按顺序记录按下、拖动、松手与中文文本。撤回权限与关闭确认也通过。Android 真机的触控、虚拟鼠标、MediaCodec、输入法和切网仍待设备验证。[新版 APK、复跑命令和日志](host-windows/target/cross-platform/20261207-android-input/validation-and-reproduction.md)

### Android 被协助手势收尾续验

尚未提交给系统的手势绑定本次操作授权与画面方向。撤回、停止共享和转屏抛弃相应的旧手势，迟到的清理消息只针对它原属的授权与方向。设备进入休眠或系统停止录屏时结束共享，申请启动和提交手势时也检查本机屏幕状态。Android 15 QPR1 起系统本身会在锁屏时结束投屏，应用的休眠处理补充该流程。[Android 屏幕共享](https://developer.android.com/media/grow/media-projection) · [系统休眠通知](https://developer.android.com/reference/android/content/Intent#ACTION_SCREEN_OFF)

新版 APK 验证了 14 项 JUnit 和 9 项协助协议检查。当前 Android 主控的 JVM 配对回归仍通过。两种厂商手机上的系统休眠广播、已经提交给 Android 的手势实际结束时点，以及录屏范围与触控坐标对齐仍按真机标准验证。[新版 APK、复跑命令和日志](host-windows/target/cross-platform/20261207-android-assisted-lifecycle/validation-and-reproduction.md)

### Windows 1080p60 持续性能续验

用真实 Windows 3.0.1 调试 EXE 接收本机授权隔离宿主发送的 H.264 1080p60 合成流。两个 60 秒样本各发送、解码并绘制了 3,600 帧。包含固定省略 150 个数据分片的样本，画布帧间隔 P95 为 29.8 ms。最早 8 秒样本少绘制了 60 帧，该轮缺少解码入口计数，原因留待定位。该结果记录接收与画布基线，真实采集、生产发包、显示表现和输入延迟仍按双机标准验收。[测量结果、原始数据与命令](host-windows/target/cross-platform/20261207-video-benchmark/validation-and-reproduction.md)

### Android 解码能力与画质选择续验

安卓主控根据本机解码器声明的能力决定是否发出 1080p60 请求。未声明支持时改请求 720p30 并提示。收到宿主实际的尺寸和帧率后，按实际格式选择常规 H.264 解码器。调试 APK 构建、17 项单测、授权 Windows 宿主的 JNI 配对专项通过。厂商解码器的实际能耗、首帧、画质和连续帧率仍按真机表验收。[当前 APK、真机步骤和复跑日志](host-windows/target/cross-platform/20261207-android-decoder-quality/validation-and-reproduction.md)

### Windows 宿主画面格式与旧版兼容续验

Windows 和安卓主控现在明确请求 SDR 4:2:0。新版宿主在本次会话中跳过全局 HDR 与 4:4:4 偏好，保留既有客户端的协商行为。旧宿主若返回 4:4:4，客户端按 v3.0.0 的实际界面名称提示机主检查「文字超清锐利模式」。旧版报文形状的隔离回环覆盖验证码、记住设备后重连和「电脑未确认」退出。发布版旧宿主搭配真实设备，以及启用 4:4:4 的实体采集，继续列入双机验收。[产物、回归和实测步骤](host-windows/target/cross-platform/20261207-controller-color/validation-and-reproduction.md)
