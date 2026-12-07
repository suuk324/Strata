# Strata 3.0.1 成熟度评估与稳定化验收计划

评估基线为 2026 年 12 月 7 日的 `7d56ef31890a356fd11b06ffb7c29348c2793d95`，Windows 3.0.1，iOS 3.0.1 Build 15。公开侧载源的提交状态与本次技术验收独立。

**判断：Strata 已具备可信的串流和文件传输基础，3.0.1 适合已配对设备的小范围试用。要达到日常跨网络依赖的成熟度，先解决退出、麦克风和终端的状态反馈与收尾，再用真机验收新功能。** 继续沿用 Rust / Swift、单 UDP 会话和现有硬件编解码路径。优先投入测试、诊断和维护成本最低的定向改进。

## 3.0.1 的改动和现有证据

从 3.0.0 发布源提交到本次基线，共改动 44 个文件。反重力原稿中的 C-01 至 C-27 用作回归索引。提交记录中的“修复”表示代码已落入版本，表中的具体检查决定能否结项。

| 功能和历史项 | 已具备的证据 | 还要验收的用户操作 |
| --- | --- | --- |
| 连接中和失败页、横竖屏、iPad 多任务、键盘避让、编辑布局（C-01–06） | 源码已有自适应布局、重连/退出入口与方向管理，Swift 测试覆盖部分缩放和避让计算 | 小屏横屏仍能取消，开键盘看得见正在编辑的区域，旋转和 iPad 分屏能恢复，编辑面板可触达 |
| 设备信息、状态栏、全局与单机画质、双端权限和 HUD（C-07–11） | 宿主状态变更回环测试通过，iOS 解码状态和串流实参已有回填路径 | 改名、改全局画质、对单机设置覆盖、切线路和显示器，逐一核对实际状态与界面并测前台刷新开销 |
| 虚拟鼠标、外设键鼠、Apple Pencil、映射、系统输入法（C-12–16） | 有四角命中、触控计算、释放事件和长 Unicode 向量测试，Windows 有触点和输入打包测试 | 四角任务栏、负坐标副屏、外设无双击和重字、中文候选与退格、Pencil 落笔和防误触、长按退出后释放 |
| 麦克风、音频路由、静音（C-17–18） | ADPCM 编解码通过，配对回环确认宿主禁用麦克风时返回拒绝。源码确认按钮可早于采集亮起 | 麦克风权限、内置与蓝牙切换、通话中断、静音/切屏/PiP 后持续录音、退出时 Windows 默认通信设备恢复 |
| PiP、FEC/NACK、HDR 和 4:4:4（C-19–21） | 合成媒体用 FFmpeg 验证能恢复一个丢失视频分片。iOS 有画中画、解码与颜色分支 | iPhone/iPad 的系统小窗和恢复，切编码/屏幕后的首帧，整帧丢失恢复，SDR/HDR10/4:4:4 的显示及降级 |
| STUN、NAT64、TURN、退出（C-22–25） | 直连和模拟中继回环、ARQ 弱网专项通过。定向丢包已复现宿主晚清理 | 真实 Wi-Fi、5G、IPv6-only/NAT64 和既有 TURN UDP/TLS；切网重连、续期和退出确认 |
| 剪贴板、配对入口、文件队列、终端（C-26–27） | 文件在回环通过续传、取消、重名保护和双向各 512 MiB 哈希比对。终端拒绝和关闭行为已有源码发现 | 扫码/直连/记住设备，系统粘贴权限、方向和关闭开关，相册/文件选择和失败提示，终端从启动到撤回权限 |

上一轮同一提交的 Windows 离线回归 73 项零失败，隔离页面两轮各 43 项通过，5 项配对连接与媒体专项通过。iOS CI 六关通过并产出了未签名 IPA。本轮重跑了宿主状态同步、禁控后释放、原配对重连和协议黄金向量，4 项通过。Swift Package 的目标只包含 `Sources/Protocol`，所以编译通过和协议测试通过无法覆盖 SwiftUI、真实采集、PiP、键盘或 iOS 后台生命周期。隔离页面运行真实 UI 源码与模拟 IPC，宿主回环使用真实协议与临时配对配置。 [Swift 测试范围](client-ipad/Package.swift) · [iOS CI](https://github.com/suuk324/Strata/actions/runs/47675510711) · [本轮重点复跑](host-windows/target/review-301-recheck-20261206-174112/maturity/focused-regression.log) · [上一轮命令和证据](host-windows/target/review-301-recheck-20261206-174112/recheck-commands.txt)

## 先修的四件事

| 优先级 | 问题与改动 | 交付验收 |
| --- | --- | --- |
| P0 · 退出确认 | 在能通信时增加**会话级关闭确认**，由宿主完成当前会话输入释放与必要恢复动作后给出结果。客户端发起关闭后停止新输入，留出有上限的重传窗口。把关键关闭信号与普通控制流缺口隔离，处理重复请求、旧会话回调和新旧版本互通。彻底断网时给出“宿主未确认”，宿主继续走安全兜底。 | 丢断开包、丢释放包、丢确认包、重复确认、快速重连及宿主主动结束均可测。丢包回环基线是约 3 秒才触发释放、约 20 秒才离线。 [客户端发送](client-ipad/Sources/Network/StreamSession.swift) · [宿主收尾](host-windows/crates/lumadesk-net/src/server.rs) · [定向丢包日志](host-windows/target/review-301-recheck-20261206-174112/paired-disconnect.log) |
| P0 · 麦克风实际状态 | 分开表示“等待系统权限 / 启动采集 / 等待宿主 / 传输中 / 暂停或失败”。首个有效采样证明手机在采集，宿主渲染真正启动且接收有效音频后再确认。把失败、音频中断和路由切换纳入这条状态链。 | 本机拒绝权限、无有效输入路由、Windows 无虚拟设备或渲染初始化失败，都有可读结果。实际录音机能录到声音，关麦、退出后收音停止且默认通信设备恢复。 [iOS 采集](client-ipad/Sources/Audio/LowLatencyAudioPlayer.swift) · [WASAPI 渲染](host-windows/crates/lumadesk-audio/src/mic_render.rs) · [Apple 路由变更](https://developer.apple.com/documentation/avfaudio/responding-to-audio-route-changes) |
| P1 · 终端拒绝与关闭 | 当前宿主禁用终端或创建失败时没有专门结果，iOS 等输出才能离开“正在连接”。关闭权限也未主动结束既有终端。给终端增加明确的启动/拒绝/关闭回执和超时，撤回权限时结束该终端，明确其与桌面查看权限的关系。把进程和同步管道操作移到有界工作队列，避免卡住控制循环。旧版 Windows 的 `ClosePseudoConsole` 可能等待退出。 | 宿主关权限时立即提示，进行中的终端停用后不能继续输入或更新输出，后台进程能够回收。用隔离测试进程覆盖普通关闭、宿主拒绝、慢操作和断线，期间会话状态及断开仍能响应。 [服务端终端处理](host-windows/crates/lumadesk-net/src/server.rs) · [终端页面](client-ipad/Sources/Views/RemoteTerminalSheet.swift) · [Windows 关闭语义](https://learn.microsoft.com/en-us/windows/console/closepseudoconsole) |
| P1 · CI 与协议依据 | 目前工作流固定 Xcode 16.4，原生 Liquid Glass 在 `compiler(>=6.2)` 分支。增加固定 Xcode 26 系列的构建，并保持 iOS 16 的最低版本及降级兼容验证。新增 Windows 离线和隔离页面门禁。更新协议文档中的旧 TCP、协议版本及通道编号，再把能力协商和黄金向量一起纳入 CI。 | Windows 与 iOS 产物记录同一 SHA、工具链、版本和哈希。双端在 3.0.0↔3.0.1 两个方向体验一次配对、基本控制、能力降级和退出，旧设备能得到准确提示。 [CI 配置](.github/workflows/build-ipad-ipa.yml) · [原生玻璃分支](client-ipad/Sources/App/StrataLiquidGlass.swift) · [现有协议文档](protocol/PROTOCOL.md) · [Apple SDK 与部署版本](https://developer.apple.com/xcode/system-requirements) |

## 哪些技术值得升级

**现在升级验证能力。** 给连接、首帧、断开、麦克风、终端和视频恢复事件加可导出的本地诊断。记录同一会话的版本、路由、耗时和原因码，避免收集 PIN、凭据、输入内容和音视频。分别测「点击连接到首帧」「控制 RTT」「设备到画面的输入延迟」「失联到恢复」「退出到宿主清理」。Rust 稳定工具链固定到经过验证的版本，依赖扫描以发包的目标和依赖树为准。

**定向处理依赖。** 查询了锁定文件里 455 个 crates.io 版本，OSV 命中 6 个版本。在 Windows x64 宿主普通依赖树中匹配到两个。其一是 `curve25519-dalek 4.1.3`，RustSec 公告对这一版本的影响限定于 nightly 的特定后端。本机稳定工具链复跑通过，正式包的编译工具链仍需要可追溯记录。优先固定稳定工具链并复验握手向量，再决定是否升级相关主版本。其二是 `tao` 带入的 `instant` 停止维护，安排在托盘、窗口生命周期和 WebView2 回归齐备后升级。其余四个锁文件命中未出现在所查 Windows 宿主普通或构建依赖树。 [扫描结果](host-windows/target/review-301-recheck-20261206-174112/maturity/dependency-osv.json) · [Windows 依赖树](host-windows/target/review-301-recheck-20261206-174112/maturity/dependency-windows-tree.log) · [RustSec 曲线库公告](https://rustsec.org/advisories/RUSTSEC-2026-0620.html) · [RustSec instant 公告](https://rustsec.org/advisories/RUSTSEC-2024-0384.html)

**明确外设和平台支持。** ViGEmBus 上游已停止维护，将游戏手柄和震动作为可选兼容项目，先验证无驱动时仍能正常使用键鼠及触控。Windows 11 作为首测平台。若继续承诺 Windows 10，需要单列版本、硬件、ConPTY 收尾和 WebView2 测试。微软对 Windows 10 Home/Pro 的常规支持已经结束。 [ViGEm 停止维护说明](https://docs.nefarius.at/projects/ViGEm/End-of-Life/) · [Windows 10 生命周期](https://learn.microsoft.com/en-us/lifecycle/products/windows-10-home-and-pro) · [WebView2 运行时分发](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution)

**保留现有传输，按数据立项。** 弱网回环中，单跑文件和并发媒体时的 8 次可靠控制 Ping 最大值分别为 52.50 ms 和 131.82 ms，后一次包含一条被丢弃后重传的 Ping。先扩大样本并记录控制队列、重传和文件吞吐，再决定是否拆调度。QUIC 可作为候选对照，但需要验证在项目实际的直连、TURN 和旧设备条件下是否有收益。AV1 先等 H.264/HEVC、HDR 和 4:4:4 的兼容基线，再对同硬件、同画质测输入延迟、带宽、功耗和回退。 [弱网并发日志](host-windows/target/review-301-recheck-20261206-174112/paired-weak-media.log) · [QUIC](https://www.rfc-editor.org/rfc/rfc9000.html) · [QUIC Datagram](https://www.rfc-editor.org/rfc/rfc9221.html) · [Sunshine 编解码配置](https://docs.lizardbyte.dev/projects/sunshine/v2026.214.30634/md_docs_2configuration.html) · [NVIDIA Video Codec SDK](https://developer.nvidia.com/video-codec-sdk)

Windows 抓屏也按复现决定投入。先在测试宿主上跑锁屏/解锁、双屏、全屏切换和休眠恢复，测何时收到 `DXGI_ERROR_ACCESS_LOST`、重建和恢复首帧耗时。若现有 DXGI 重建仍持续出现黑屏或兼容问题，再就同场景评估 Windows Graphics Capture。普通窗口与较高权限窗口的输入分别验证，保留系统权限边界及对应提示。 [Microsoft 桌面复制](https://learn.microsoft.com/en-us/windows/win32/direct3ddxgi/desktop-dup-api) · [Microsoft 输入边界](https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-sendinput)

## 真机验收安排

下面的数字是首轮验收目标。P95 表示约 95% 的样本在该耗时内完成，失败和超时另记并计入成功率。使用授权的测试宿主、已有网络和合成测试文件。基础矩阵至少覆盖一台 iPhone、一台 iPad 和一台 Windows 11。兼容承诺还需要单列最低支持的 iOS、原生 Liquid Glass 的 iOS 26、NVIDIA 与至少一种非 NVIDIA 编码路径。设备不足的组合保留为待测。

| 阶段 | 环境与操作 | 通过条件 |
| --- | --- | --- |
| A · 基础冒烟 | 每种移动设备做首次配对、回到首页重连、正常退出、宿主主动断开，各 10 次。冷启与已配对连接单独记时。 | 零崩溃、零粘键、零会话串错。稳定 LAN 下已配对的连接到首帧 P95 初始目标 3 秒，退出到宿主确认 P95 初始目标 0.5 秒。 |
| B · 异常与弱网 | 先跑回环定向丢包和网络抖动，再测真实 Wi-Fi↔5G、IPv6-only/NAT64、已有 TURN UDP 和 TLS。每种可用路线做 10 次重连，TURN 跑至少 45 分钟并确认一次实际续期。 | 完全失联时退出界面仍可响应且清楚显示宿主确认状态，输入释放测试目标 3.5 秒内触发。恢复可用网络后 10 秒内回到首帧或给出可操作原因。续期期间保持串流和控制可用。 [Apple IPv6-only](https://developer.apple.com/support/ipv6/) · [TURN 标准](https://www.rfc-editor.org/rfc/rfc8656.html) |
| C · 每天会用的操作 | 两端做四角/任务栏点选、右键、拖拽、滚动、中文与组合键、双向剪贴板、蓝牙外设、横竖屏和小窗。单独覆盖 iPad 触控、Apple Pencil 和外接键盘。 | 每个任务做 5 次，无错位、重字、粘键、重复粘贴或无法退出。保留设备型号、方向、操作步骤和结果。若有 UU 4.0.0 可用环境，用相同任务对比操作步骤、失败和恢复。 |
| D · 高负载与恢复 | 先用 1080p60 SDR 跑 60 分钟。切屏/切编码、上下行语音、PiP、后台返回和并发文件。随后只在支持的设备上开高帧率、HDR、4:4:4。测试退出后录音、输出端点、输入与防窥恢复。 | 60 分钟零崩溃、无持续黑屏或录音静默中止、文件哈希一致。界面准确显示实际编码和降级。记录控制 RTT P50/P95、丢帧、内存和温度，回归与同设备同条件的 3.0.0 比较。 |
| E · 混合版本与短期试用 | 同版本和两种跨版本组合，Windows 设置重开后仍写入，重复验证撤回配对、禁控、终端关闭和实际退出。关键链路通过后再做 3–7 天小范围使用记录。 | 受支持的组合可以使用核心功能，无法协商的功能能明确提示。试用记录中无已知未处理的输入残留、设备状态无法恢复、连接指向错误设备或文件损坏。 |

每条验收记录留 `提交/版本 · iOS 机型与系统 · Windows 版本和显卡 · 路线 · 步骤 · 预期 · 实际 · 复现次数 · 证据`。核心链路通过后，按设备和网络标注支持状态。已验证的 1080p SDR 基线、具备条件才启用的高画质与外设能力、暂缺真机证据的功能，在验收记录中分别有可核对的结论。维护顺序为 **退出与音频状态 → 终端和 CI → 真机矩阵 → 性能与兼容性专项**。
