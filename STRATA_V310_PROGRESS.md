# Strata v3.1.0 整改进度

## 阶段 1 · P0

| 模块 | 变更 |
| --- | --- |
| Windows TURN | 权限成功后才进入 180 秒确认缓存，按事务确认 ChannelBind，收到 438 后带新 nonce 重发所有待确认操作。控制响应由事件循环即时消费。Cloudflare allocation 满 10 小时轮换，匹配的 401 使当前 allocation 立即失效并触发重签。EMQX 立即发布 allocation 变化及与地址对应的 TURN 凭证。 |
| iOS 外网 | 双栈 STUN、IPv6 打洞候选、严格等待 MQTT CONNACK、5 秒 MQTT 超时、蜂窝和外网并行预热 TURN、约 15 秒握手预算、首次自动重试及换网与前台恢复。 |
| Android 安装和启动 | API 26 起步、版本 3.1.0（15）、三种 ABI、16 KiB 原生库链接设置、五档品牌图标、通知权限及 API 兼容分支。配对库解密失败时重置并提示，Keystore 持续不可用时降级为内存配对。 |
| Windows / iOS 色彩 | 采用客户端请求和实际编码能力，宿主报告所选显示器的 Windows HDR 状态。iOS 显示 SDR 回退提示和实际全范围状态，更新 HUD 分隔符。 |
| iOS 操作 | 抽屉选键位方案，按主机记忆，编辑器可新建、复制、重命名和删除自定义方案。只读退出编辑态。右侧窄栏使用持久偏好，3.5 秒后收起。 |

### Android 签名与覆盖安装

发布构建须连续使用同一签名证书（已有安装包应使用它原来的签名密钥）。本地可以传入如下四个环境变量，或者在用户级 Gradle 配置文件中设置同一行对应的属性。Keystore 与密码留在仓库之外。

| 环境变量 | 用户级 Gradle 属性 |
| --- | --- |
| `STRATA_ANDROID_KEYSTORE` | `strataAndroidKeystore` |
| `STRATA_ANDROID_STORE_PASSWORD` | `strataAndroidStorePassword` |
| `STRATA_ANDROID_KEY_ALIAS` | `strataAndroidKeyAlias` |
| `STRATA_ANDROID_KEY_PASSWORD` | `strataAndroidKeyPassword` |

CI 使用 `STRATA_ANDROID_KEYSTORE_BASE64` 和三个同名密码/别名 Secret 生成已签名 Release APK。没有发布密钥时，CI 验证并上传单独标记的 Debug APK。本地重复使用同一个 Gradle Debug keystore 可覆盖安装已有同证书测试包。临时 CI runner 的 Debug APK 适合干净安装测试，需跨 runner 覆盖时应使用配置了同一密钥的 Release。构建步骤不将私钥打包进 APK 或上传为制品。

### 本机验证

- Windows Rust：`cargo test --locked --offline --manifest-path host-windows/Cargo.toml --lib --bins`，107 项通过，0 失败，7 项仓库原有的手动/专项用例保持忽略。包含 438、401、凭证轮换时限及客户端显式关闭色彩模式的回归。
- Windows DOM：状态页 fixture 在本机 Chrome 执行全部 8 组、43 个场景，主控 fixture 的配对、解码、输入、重连、退出及中继测试通过。
- Android：SDK 36、Build Tools 35.0.0、NDK 28.2.13676358。缓存预热后执行 `gradlew.bat :app:testDebugUnitTest :app:assembleDebug --offline --no-daemon --rerun-tasks '-Dorg.gradle.jvmargs=-Xmx1g -Dfile.encoding=GBK'`，完整重跑 46 个 Gradle 任务，17 项 JUnit 通过。中文工作区路径沿用既有 GBK 参数，否则 Gradle 测试 worker 找不到已编译类。
- Android 调试 APK：`client-android/app/build/outputs/apk/debug/app-debug.apk`。apksigner v2、ZIP 16 KiB 对齐及三种 ABI 的 ELF LOAD 16 KiB 对齐通过。SHA-256 为 `890C807CC29EF64739248685B86C26DD3D5DD44B92487C06DA1D685C47EABF63`。
- Apple：56 个 Swift 源文件语法扫描通过；日常工程仍是 iOS 16、单 Target、零第三方 Swift 依赖；隔离工程保留 ReplayKit。Rust native-assist 的 2 项 ABI 测试通过。真机 iOS、5G 和发布证书覆盖安装由后续设备验收确认。
- 工作区保持在本地 `main`。阶段 1 分为宿主 TURN、宿主色彩/iOS 协议返回、iOS 和 Android 四个实现提交。

## 阶段 2

- 2.1 已实现。iOS 主页只对有设备码及固定身份公钥的已绑定设备轮询 EMQX 保留心跳，验签解密后按 120 秒窗口显示外网在线，Bonjour 优先显示局域网在线。Cloudflare 自定义信令使用独立的加密文本 WebSocket 帧，Worker 按房间保留宿主信标并将打洞请求交给宿主。Cloudflare 部署及客户端选用自定义服务仍待后续接入。
- 本机验证：Rust 信令单测 3 项通过（含现有真实 EMQX WSS 往返），模拟 Worker 房间路由、保留消息、打洞转发和到期清理通过，Swift 56 个源文件的语法扫描通过。尚无 iOS 真机外网验证。
- 2.2 已实现。Windows 只枚举可见的顶级应用窗口，返回 HWND、标题、进程和尺寸。WGC 使用 `CreateForWindow` 采集窗口，并在窗口尺寸变化时重建采集。iOS 提供独立窗口选择、刷新和恢复桌面入口；画面铺满/原始比例仍独立可调。
- 2.2 本机验证：宿主 Rust 整套 109 项通过，包含窗口枚举和 Cloudflare 房间地址测试，保持原有 7 项忽略。Swift 语法扫描通过。iOS 真机的窗口切换、实时拖动和调整大小待验。
- 2.3 已接通桌面模式鼠标左右中键和拖拽、系统指针隐藏、FPS 滚动方向及侧键、外接键盘 Esc 组合键隔离和额外键位、锁定状态同步。控制中心暂停手柄，组合键进入本地抽屉，Guide 可转发。Apple Pencil 使用系统合并采样、悬停和双击/轻捏橡皮擦切换。
- 阶段 2 复验：Rust 109 项通过、7 项原有忽略；状态页 43 场景与 Windows 主控 DOM 通过；Android 离线 17 项 JUnit 与 Debug APK 构建、验签和 ZIP 16 KiB 检查通过；Swift 56 文件语法扫描通过、Apple ABI 2 项通过。APK SHA-256 为 `923245BA1027746229563B30C3854F3E11F6725F2E0D7BA486B5368F9A9EDC66`。
- iPadOS 真机外设验收待做。小键盘和锁定同步通过现有协议，手柄组合键成员有 90 ms 识别窗口，已独立按下的按键继续作为游戏输入。Apple Pencil 实际采样率由硬件与系统提供。

## 阶段 3 · 部分完成

- Android 主控：右侧操作栏及 3.5 秒细拉条、抽屉内退出/旋转/静音/画质/隐私黑屏/窗口选择/Windows 快捷键。串流工作线程用 AudioTrack 非阻塞播放 48 kHz 双声道 PCM。首页支持相机拍照或相册识别配对二维码、NSD 局域网设备发现及基于网卡 MAC 的 WOL。二维码由 ZXing Core 在设备本地解码。
- Windows 主控：宿主「我的设备」显示主控配对卡片，可按保存的指纹一键启动或唤起主控窗口。加入原生无边框全屏、鼠标移至顶部唤出工具栏且 3.5 秒自动隐藏、PCM 播放、多显示器切换、双向手动文本剪贴板。主控画质沿用 H.264 720p30 和 1080p60。
- 待续：Windows 主控 HEVC、更高帧率和 `WH_KEYBOARD_LL` 系统热键透传。设备验收需覆盖 iOS/Android 真机、5G、窗口关闭和切换、外设、音频、扫码与 WOL，以及用上一版的发布密钥覆盖安装正式 APK。

### 最终本机验证

| 检查 | 结果 |
| --- | --- |
| Windows Rust 离线 `--lib --bins` | 109 项通过，0 失败，7 项原有手动/专项用例保持忽略。 |
| Windows DOM | 43 个状态页场景、Windows 主控 fixture、保存设备卡片按指纹发起连接通过。 |
| Android Gradle 离线 | 18 项 JUnit 通过，包含新增的 PCM 消息拆包回归。API 26 起步，三种 ABI 的 Debug APK 构建、apksigner v2、ZIP 及每个 ELF LOAD 的 16 KiB 对齐均通过。 |
| Apple | 56 个 Swift 文件语法扫描和项目约束检查通过，两项 native-assist ABI 单测通过。 |
| Cloudflare Worker | 本机房间路由、保留消息、打洞转发与到期行为模拟通过。 |

验签后的 Debug APK：`client-android/app/build/outputs/apk/debug/app-debug.apk`。SHA-256 为 `47274A55DED732EBEFC68A075F8E9F171E2BB7775C6FA5CA6A24B6DAD1C5AD47`。本机验证使用 Debug 签名。正式 Release 签名使用本文前述配置。

阶段 3 实现提交：`bf8509c`（Android 和共享客户端协议）、`f100e87`（Windows 主控）。所有提交保留在本地 `main`，未推送。
