# Strata v3.2.0 任务 A 进度

记录日期 2026-12-07（UTC+8）。执行顺序为网络修复、叠境设备组、Windows 主控升级。

## 第一部分 · 网络修复

- Windows 防火墙，`e304756`。启动与网络体检按 `current_exe()` 和当前媒体端口核对启用的允许规则。放行操作更新程序入站、程序出站及独立的 UDP 媒体与发现规则，覆盖 Domain、Private、Public。已用本机防火墙只读检查复现当前 `Strata.exe` 缺规则，提权脚本通过 PowerShell 语法检查。
- TURN 与 IPv6，`56f2aa3`。UDP 通过媒体套接字和物理 IPv4 网卡探测，Allocate 等待窗口为 2.5 秒。Cloudflare 的宿主分配按 UDP、TLS 443、TCP 3478 顺序回退，通过同一条 TCP/TLS 连接处理控制帧和媒体帧。日志和 `/api/status` 暴露可用的中继传输类型。Cloudflare 凭证签发继续使用默认 HTTPS 路由。
- IPv6 按独立的物理网卡索引配置 `IPV6_UNICAST_IF`，仅对 `2000::/3` 单播目的地启用。Winsock 要求主机字节序，代码按该 API 行为实现。Windows 与 Android 共用的原生连接路径读取已验证的信令候选后，在中继之前尝试公网 IPv6，并通过信令发送同一个 UDP 套接字的公网源地址以触发宿主打洞。
- 真实外网验收待完成。本机物理 WLAN（IF 22）断开，仅剩 Deprecated 的公网 IPv6。已连接的两个 ADB 端点都经模拟器网关出站，无法提供独立的 5G 链路。本机到 `turn.cloudflare.com:443` 的 TLS 1.3 握手和证书验证通过。待实际执行提权放行、验证公网 IPv6 双向打洞优先，以及强制 UDP 3478 不可用后经 TLS 443 传输媒体。官方公开 TURN 服务有按流量计费条款，本次公网探测仅做 TLS 握手。 [Cloudflare TURN 服务说明](https://developers.cloudflare.com/realtime/turn/) · [Winsock IPv6 套接字选项](https://learn.microsoft.com/en-us/windows/win32/winsock/ipproto-ipv6-socket-options)

### Rust 工作区回归

- `cargo test --locked --offline --manifest-path host-windows/Cargo.toml --lib --bins -- --test-threads=1`。113 项通过，7 项为仓库既有的显式 ignored，覆盖本机可执行的默认套件。新增 Windows IPv6 字节序、全局单播过滤、UDP 静默超时后 TCP/TLS 回环测试。回环涵盖 Allocate、CreatePermission、ChannelBind 和 ChannelData。一次并行运行中已有 TLS 回环用例超时，串行重跑通过。
- 防火墙探测改为 Windows 防火墙 COM 接口后，宿主 bin 两项单测单独复跑通过。

### Windows UI 回归

- `ui_status_fixture.py` 使用 CI 的 headless Chrome 驱动，43 场景通过。
- `ui_controller_fixture.py` 通过，覆盖配对、H.264、输入释放、恢复、断开及选用中继。现有 DOM fixture 保留。

### Android 离线单测

- `gradlew.bat :app:assembleDebug :app:testDebugUnitTest --offline --no-daemon`，18 项 JUnit 通过。在含中文的仓库路径中，初次运行的 Gradle 测试进程出现测试类加载错误。使用临时 Gradle init script 把 app 构建输出移到 ASCII 路径后，离线构建和 JUnit 验证通过。

### Android APK 验签和 16 KiB 对齐

- 调试 APK 通过 Android SDK Build Tools 35.0.0 的 `apksigner verify`（v2 签名）和 `zipalign -c -P 16 4`。从 APK 分别提取 `armeabi-v7a`、`arm64-v8a`、`x86_64` 的 `libstrata_android_client.so`，三个 ABI 的所有 ELF LOAD 段均为 16 KiB 对齐。

### Swift 和 Apple ABI

- Tree-sitter Swift 扫描 56 个 Swift 文件，零语法错误。本机执行的是语法扫描，iOS 编译及设备签名仍需 Xcode 环境。
- 静态验证 `project.yml` 的单 Target、`com.strata.app`、iOS 16.0、零第三方 Swift 依赖和 Liquid Glass 双重保护。ReplayKit 上传扩展在 `project-sharing.yml`。
- `cargo test --locked --offline --manifest-path client-ipad/native-assist/Cargo.toml`，Apple ABI 两项通过。
- 本机 `host_config.json` 检查为无 UTF-8 BOM。

## 第二部分 · 叠境设备组

尚未开始。依任务书指定顺序，等待第一部分外网实机验收。Durable Object 设备组、密钥和同组认证、EMQX 兜底与三端 UI 待实施和回归。

## 第三部分 · Windows 无缝主控

尚未开始。纯净远控窗、动态编码和画质、前台系统热键透传及远端窗口选择待实施和回归。

## 版本控制

上述模块提交均在本地 `main`，未执行 `git push`。任务输入文件 `STRATA_V320_CODEX_TASK_A.md` 保留为工作开始前已有的未跟踪文件。
