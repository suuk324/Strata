# Strata Remote v5.0 — 全量规范施工计划（M0 → M6）与量化验收门禁

> **核心纪律**：一次性把全部 7 大连接模式、全端功能、iOS/Android 1:1 对齐与品牌焕新排清排透；每阶段严格通过**量化 Gate**后独立 Commit，严禁跨阶段抢跑或遗忘功能。

---

## 总里程碑总览（7 阶段完整闭环）

| 阶段 | 名称 | 核心交付 | 硬性验收门禁（不通过不得进入下一阶段） |
|---|---|---|---|
| **M0** | 清理 `str0m` 与地基重构 | 移除 `str0m` 与 `vendor/str0m-rust-crypto`；更新实测极速 STUN 池；确立 `strata-core` v5 模块边界（含 7 大连接模式与 `V5Signal`） | `cargo check --workspace` 全绿；`Cargo.lock` 零 `str0m` / `openssl` / `aws-lc` |
| **M1** | `strata-core` v5 全模式传输与 5G 穿透核 | 完整实现 **Mode 1–7**：离线 LAN/mDNS/USB 直连、6 路 WAN P2P（LAN/Mesh/IPv6/UPnP/STUN/抽屉+生日悖论 5G 对撞）、多协议自适应 TURN（自定义 `coturn` > CF 3 协议竞速）+ 15s 热升直连、临时远程协助通道、手动 IP/DDNS、Headless 无画面模式、RS-FEC + 6ms NACK + RFI + 10KB Pacer + 3-Stream ARQ + 4MB/2MB 缓冲 + 一键网络诊断引擎 | 1. `cargo test -p lumadesk-proto -p strata-core` 全绿（FEC 恢复、3 流零阻塞、TURN 回环、离线 LAN 直连、NAT3↔NAT4 顺序+随机双模型 20/20 通过、MTU 红线断言）；<br/>2. 双网卡实盘测试（校园网 NAT3 ↔ 5G NAT4）：穿透 `< 300ms`、12Mbps 丢包 `< 0.5%` |
| **M2** | Windows 宿主全量接入、采集根治与王牌保活 | `lumadesk-host` 切换 `strata-core` v5；移植 `HighResFrameTimer`、清零 2ms 锁风暴、`sync_channel(1)`、单次 DXGI+NVENC 初始化、240Hz 光标、`SetThreadExecutionState`、修复自定义 `coturn`；**100% 保活并接入** ViGEm、Touch、隐私黑屏/壁纸、自动英文输入法、断开锁屏、单应用窗口捕获、虚拟副屏（VDD 检测切换）、无画面文件/终端、大白话一键网络诊断 | 1. `cargo build --release -p lumadesk-host` 零警告通过；<br/>2. 2K@120fps 压测实测输出 `>= 118fps`、零 WGC 意外回落、零双次 NVENC 初始化日志、空闲 CPU `< 2%`；<br/>3. 拔外网线纯离线 LAN 直连验证通过 |
| **M3** | 纯 Rust 原生 Windows 主控（`strata-win-player`） | 新建 `strata-win-player`：D3D11 + MF D3D11VA（全显卡通用）+ 动态 NVDEC 4:4:4 + Flip-Model HDR10 + 240Hz 光标 + 主窗无边框嵌入 + 3.5s 悬浮条 + `WM_INPUT` + `WH_KEYBOARD_LL` 全局热键 + WASAPI 双向音频 + 一键场景模式 + 无画面文件/终端 + 真实 HUD + 删除旧割裂弹窗 | 1. 本地与跨网 Win 控 Win 实测 H.264 / HEVC 8-bit / HEVC 10-bit HDR10 / HEVC 4:4:4 全硬解通过（并测试无 NVDEC 回落 4:2:0）；<br/>2. 解码+呈现 `< 4ms`，连续 10 分钟 120fps 零卡死、失焦无卡键 |
| **M4** | iOS / iPadOS 对接 `strata-core-ffi` v5 + 清零旧网络栈 | 更新 `strata-core-ffi` 接入 v5 全 7 模式（4MB `SO_RCVBUF` + CLAT 修复 + mDNS 离线发现 + 真实 HUD + 240Hz 光标 + 网络诊断）；精简 `StreamSession.swift` 彻底删除 6,920 行旧手搓网络代码；**100% 保留** `VirtualControls`、Apple Pencil、妙控键鼠、Metal HDR10/4:4:4、Liquid Glass 双守卫；补齐一键场景模式、无画面文件/终端、iPad 120Hz 无线副屏入口 | 1. GitHub Actions macOS CI 编译 SideStore 单 Target IPA 全绿（iOS 16.0+、零第三方 Swift 依赖）；<br/>2. **真机实测**：断外网离线 LAN `< 20ms` 秒连；Wi-Fi 120Hz 满帧无卡顿；**移动 5G ↔ 校园网 PC `route=P2P-5G`、RTT `< 60ms`、零冻结** |
| **M5** | Android 全面重建 1:1 对齐 iOS | Android JNI 接入 `strata-core-ffi` v5；Material 3 / Compose 全面重构对齐 iOS（3-Tab、设备空间扫码入组 & 在线绿点、离线 LAN/USB 发现、MediaCodec HEVC/HDR10、240Hz 光标叠层、真实 HUD、双向音频/麦克风、文字+图片剪贴板、文件传输、远程终端、3.5s 右侧控制抽屉、一键场景模式、触控板/直触双模式、虚拟游戏按键与手柄映射）；**完整保留安卓被控端远程协助**（`AssistCaptureService` + `AssistGestureService` 接入 v5 传输） | 1. GitHub Actions Android CI 3-ABI (`arm64-v8a / armeabi-v7a / x86_64`) + 16 KiB 页面对齐 APK 全绿；<br/>2. 功能核对表与 iOS 逐项 1:1 对齐验证通过，安卓被控远程协助回归通过 |
| **M6** | `Strata Remote` 品牌焕新、大众自建引导与 `v5.0.0` 发布 | 全端换装折纸 S 新图标（`assets/brand/strata-remote-icon-source.png`）、更名 `Strata Remote / Strata 远程`；落实离线禁点、WOL 条件显示、空间防误覆盖弹窗、Worker/coturn 大白话引导；重写双语 `README.md` / `README.zh-CN.md`；GitHub 仓库迁移 `suuk324/StrataRemote` 并发布 `v5.0.0`（`source.json` 单独 commit 带 `[skip ci]`） | 1. 三端安装图标无白边、应用名/无假开关/离线与 WOL/空间防覆盖全项通过；<br/>2. `v5.0.0` 三端 Release 资产与 SideStore 源可正常下载安装 |

---

## 永不违背的 10 条项目不变量（Anti-Regression Guardrails）

1. **零月费**：所有默认功能（设备空间、离线 LAN/USB、5G P2P、默认兜底）零月费开箱可用。
2. **全大众通用**：不写死任何单一运营商或单一显卡假设（打洞同时覆盖顺序+随机 CGNAT；Win 解码全显卡通用 + N 卡 4:4:4 自动加速；支持公共 EMQX 开箱与 3 分钟免费 Worker 自建）。
3. **零假开关 / 零假数据**：每个 UI 开关真实生效，HUD 100% 来自引擎实测遥测。
4. **无 Windows 桌面悬浮球**：宿主机桌面严禁常驻悬浮窗。
5. **配置文件无 UTF-8 BOM**：所有 JSON 读写统一纯 UTF-8 无 BOM。
6. **iOS SideStore 红线**：严格单 Target (`com.strata.app`)、iOS 16.0+、零第三方 Swift 依赖、`.glassEffect()` 双守卫（`#if compiler(>=6.2)` + `if #available(iOS 26.0, *)`）。
7. **Android 红线**：Android 8.0+、3 ABI、16 KiB 对齐、完整保留安卓被控端远程协助能力。
8. **纯 Rust 零 C-TLS 依赖**：`lumadesk-proto` / `strata-core` / `strata-core-ffi` 严禁引入 OpenSSL / AWS-LC / native-tls / `str0m`。
9. **外网 MTU 与缓冲红线**：WAN/5G `<= 1180B`、Relay `<= 1100B`、LAN `<= 1360B`；全端强制 `SO_RCVBUF = 4 MiB` / `SO_SNDBUF = 2 MiB`。
10. **先验再进，禁止猜测**：每阶段必须通过本阶段量化 Gate 才允许进入下一阶段；遇到物理环境不确定点，先跑最小探针拿实测数据。
