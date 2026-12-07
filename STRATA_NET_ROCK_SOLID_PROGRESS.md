# Strata 网络连接重构进度

2026-12-07（UTC+8）。三个模块按顺序提交至本地 `main`。

## 模块 1 · 宿主 TURN 全双工与发送优先级

提交 `b43a914`。宿主 TCP/TLS 中继使用 Tokio TCP、`TCP_NODELAY` 和异步 TLS，分离读取与写入任务。写任务优先处理心跳、控制、音频和光标。限长视频队列满载时报告反压并丢弃视频，单次写暂停超过旧的 250 ms 阈值仍可继续收发。底层断流或写入连续停滞 10 秒触发中继重建。Cloudflare 的 UDP Allocate 超时状态按配置记忆 30 分钟，运行中的流式中继在凭证轮换时继续优先尝试 TLS。

TCP/TLS 回环分别验证 Allocate 鉴权、CreatePermission、ChannelBind 和连续双向帧。队列单测验证写入暂停 300 ms 期间仍可读，并在视频队列已满时优先交付全部 64 个 `UdpPong` 和 ReliableControl 测试帧。另有 UDP 失败偏好及过期测试。

## 模块 2 · 流式中继控流与 IPv6 MTU

提交 `b3288d6`。流式路径按最高 3.5 Mbps 起步、上限 8 Mbps 和 1.05 倍发送速率运行。发送队列反压触发 0.75 倍降码率，并抑制连续队列满信号重复触发。流式中继关闭 Reed–Solomon 冗余和 Opus 重复包。模块 3 的认证消息补充了客户端侧流式 TURN 信息，使宿主可识别客户端单侧使用 TLS 的中继路径。

iOS 开启 TCP no-delay，已建立的流式 TURN Refresh 和续绑采用 8 秒超时并允许一次重试。流式路径关闭 NACK，采用 250 ms 视频重排时间窗和 400 ms 遥测周期。协议分片上限为 1100 B。Rust MTU 测试验证最大分片经 TURN SendIndication 和 IPv6/UDP 后，IPv4 对端为 1240 B，IPv6 对端为 1252 B。共享 Rust 控制端兼容接收旧宿主的 1144 B 分片。仍按旧分片数严格校验的旧 Windows 或 Android 主控需要随宿主更新。

## 模块 3 · 直连优先与会话热切换

提交 `33b43e4`。同一次连接使用同一条已收到 MQTT CONNACK 的 EMQX WebSocket 拉取信标、发布直连打洞候选和发布中继地址。STUN 并行解析并在同一 UDP 端口探测，收到两个有效回包或达到 350 ms 探测预算后返回。直连已知节点与信标候选并发探测。TURN 可后台预分配，直连优先窗口为 2.0 秒，只有明确识别为对称型 NAT 且无可用公网 IPv6 候选才提前放行中继握手。UDP `.waiting` 由现有静默看门狗和路径监测处理。

中继认证后，客户端在前 15 秒每 3 秒探测尚可用的直连候选。宿主先向候选端点回送已认证探测，再根据来自同一端点的提交报文迁移路径。回环测试用同一个会话恢复双向控制，验证伪造探测、未经探测的提交和来自其他端点的提交不能迁移会话，并验证提交确认可重试。Swift 单测覆盖 MQTT 分帧、直连优先策略和探测报文编码。

## Rust 工作区回归

`cargo test --locked --offline --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1` 按模块分别通过 115、117、118 项。各轮均有 7 项为仓库原有的显式 ignored，0 项失败。独立运行 `lumadesk-proto` 黄金向量测试，1 项通过。另行编译检查 `lumadesk-net` 集成测试目标通过。

## Windows 状态页回归

`ui_status_fixture.py` 的 8 个测试组、43 个场景通过，覆盖断开、线路、WAN、自检、撤销、设置、TURN 和保存状态对账。三个模块的状态页、主控 DOM 及其测试文件均与任务前版本一致，完整场景复核覆盖三个提交。

## Windows 主控 DOM 回归

`ui_controller_fixture.py` 通过，覆盖配对、H.264、输入释放、恢复、断开和选择中继。

## Android 离线单测

`gradlew.bat :app:assembleDebug :app:testDebugUnitTest --offline --no-daemon` 通过。Windows 中文工作区使用临时 Gradle init script 将 app 构建输出定位到 ASCII 路径。最终轮显式重跑 JUnit，18 项通过。

## Android APK 验签与 16 KiB 对齐

调试 APK 通过 Android Build Tools 35.0.0 的 `apksigner verify --verbose`（v2）及 `zipalign -c -P 16 4`。检查 APK 内 `armeabi-v7a`、`arm64-v8a`、`x86_64` 三个 ABI 的 ELF LOAD 段，全部满足 16 KiB 对齐。

## Swift 语法与 iOS 工程约束

最终轮的 59 个 Swift 文件经 Tree-sitter 语法扫描通过。静态检查确认 `project.yml` 仅含 `com.strata.app` 对应的单 Target、iOS 16.0 部署下限、零第三方 Swift 依赖和 Liquid Glass 双重保护。当前本机为 Windows，Swift XCTest 执行及 iOS 完整编译待 Xcode 环境验证。

## Apple ABI

`cargo test --locked --offline --manifest-path client-ipad/native-assist/Cargo.toml` 通过，2 项成功。

## 配置与实机边界

本机 Strata 与旧 LumaDesk 配置目录中的 `host_config.json` 均通过 UTF-8 BOM 检查。实际 Wi-Fi、5G 和公网 TURN-TLS443 的首帧时延及连续出画仍需使用 iOS 真机验收。本机记录采用 TCP/TLS 回环、协议与路径迁移测试，不将其计为公网时延实测。

## 版本控制

模块提交和本交接记录均保存在本地 `main`。两份原先未跟踪的任务输入文件原地保留，并通过本仓库的 `.git/info/exclude` 排除，以便 `git status` 保持干净。未执行 `git push`。
