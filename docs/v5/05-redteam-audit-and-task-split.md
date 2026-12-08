# Strata Remote v5.0 — 深度红队复核、现网非网络缺陷清单与 Codex / Antigravity 分工指南

> 本文档为开干前最后一轮架构红队复核结果：把现网已埋雷的非网络 Bug、v5 新增技术风险、以及最省额度/最高品质的 **Codex + Antigravity 双线协作与模型选型方案** 全部落盘。

---

## 一、现网（v4.0.6）已核实的 5 个非网络功能缺陷（v5.0 必须一并根治）

| # | 现网缺陷（源码实证） | 实际危害 | v5.0 根治方案与归属阶段 |
|---|---|---|---|
| **B1** | **240Hz 硬件光标彻底失踪**：`group_capture.rs:164` 开启 `hardware_cursor=true` 隐藏了 WGC 画面内光标，但 `group_session.rs` 从未发送 `take_cursor_update()`，`StrataCoreBridge.swift` 也无光标回调 | WGC 捕获或单窗口下鼠标直接隐身/冻住 | **M2 + M4a**：DXGI 读取 `take_cursor_update()`、WGC 回落 Win32 `GetCursorInfo` 同步，经 Stream 0 `MSG_CURSOR` → FFI `kind=5` → 全三端硬件光标叠层渲染 |
| **B2** | **iOS 视频回调丢弃色彩元数据**：`StrataCoreBridge.swift:78` 丢弃 `pts_us / width / height` 且未传 `isHdr10 / isYuv444 / isFullRange` | 动态切换 HDR10 / 4:4:4 / 全色域时 `HardwareVideoDecoder` 像素格式错配导致偏色或黑屏 | **M4a**：`Callbacks::video` 扩展位标志 `flags`（`bit0=keyframe, bit1=full_range, bit2=hdr10, bit3=yuv444`）并透传 `pts_us/w/h` |
| **B3** | **麦克风上行走 Base64 JSON 控制通道**：`group_session.rs:251` `MicAudio { packet_b64 }` | 带宽膨胀 33%，传图/传文件时语音卡顿数秒 | **M1 + M2**：麦克风 Opus 包迁入 **Stream 0 二进制无序低延迟通道** |
| **B4** | **自动静音电脑（`host_mute_enabled`）连接时不自动生效**：`group_capture.rs:399` 仅在收到客户端显式命令后触发，不读取宿主本地初始设置 | 宿主勾选「连接时自动静音电脑」后实际仍外放（半假开关） | **M2**：会话建立时按宿主 `settings.host_mute_enabled` 自动触发静音并在 `Drop` 时无条件恢复原音频设备 |
| **B5** | **Cloudflare Worker `GroupHub` 缺少移除设备接口**：`workers/signal-worker/src/index.ts` 只有写入 `cards`，没有删除记录接口 | 无法实现「踢出丢失设备」和清理废弃幽灵卡片 | **M0**：给 `GroupHub` 补齐 `remove_card`（仅允许组内 E2EE 成员操作）与超时清理 |

---

## 二、v5.0 施工前 4 大高危新坑预防红线（提前锁死，严禁踩雷）

1. **新坑 1 · Windows Media Foundation 首帧黑屏陷阱（M3a 必测）**：
   - `MSH264DecoderMFT` / `HEVCVideoExtension` MFT 绑定 `IMFDXGIDeviceManager` 后，输入首个 SPS/PPS/VPS+IDR 时必定返回 `MF_E_TRANSFORM_STREAM_CHANGE`；必须规范处理重新枚举输出类型（选 `NV12` 或 HDR10 `P010`）+ 重新 `SetOutputType` + `CODECAPI_AVLowLatencyMode = TRUE`，并且确保关键帧 Annex-B 头自带 SPS/PPS/(VPS)，严禁丢弃参数集。
2. **新坑 2 · 单窗口内嵌 D3D11 子窗与 WebView2 焦点/滚轮抢夺（M3a/M3b 必守）**：
   - 切入串流态时**直接隐藏 WebView2 子窗 (`SW_HIDE`)**，由原生 D3D11 子 `HWND` 独占主窗口客户区；顶部 3.5 秒自动隐藏控制条作为独立轻量顶层子窗/透明层叠加，退出串流再 `SW_SHOW` WebView2——彻底消灭滚轮被劫持、DPI 缩放撕裂与额外 GPU 合成开销。
3. **新坑 3 · 5G CGNAT 空闲超时 + 切网风暴（M1 + M4a 必守）**：
   - 移动 5G NAT 映射空闲 25–45 秒即回收：即使在 `headless` 或静止画面，也必须维持 **每 8 秒双向 16B 轻量心跳**。
   - iOS `NWPathMonitor` / Android `ConnectivityManager` 必须加 **600ms 防抖 + 仅真实主出口 IP/网络类型变更时触发重连**，严禁复发 v4 的每 3 秒断连风暴。
4. **新坑 4 · 纯离线 LAN 模式安全边界（M1 必守）**：
   - 离线局域网模式（Mode 1）不经云端，必须直接用已配对的 **256-bit `GroupSecret`** 对首包做 `AES-256-GCM` 认证（临时协助则用 6 位 PIN 派生密钥），兼得 **0 外网 `<20ms` 秒连** 与 **局域网零窃听/防中间人**。

---

## 三、Codex + Antigravity 协同分工与模型选型策略（省 70% 额度 + 审美与工程双天花板）

> **核心铁律**：
> - **视觉、UI、交互动效、图标精修、中英双语 README —— 100% 由 Antigravity（Pro）制作**，严禁交给 Codex 写视觉界面。
> - **纯 Rust 底层网络/协议/Win32 D3D11 解码/C-FFI/JNI/Worker 逻辑与单元测试 —— 由 Codex 桌面端执行**（消耗独立 Codex 额度，几乎零消耗 Antigravity 额度），每阶段结束后回 Antigravity 新对话做 **Gate 审查与真机验收**。

| 阶段 | 负责方 | 推荐模型 & 思考强度 | 交付边界（严禁越界） |
|---|---|---|---|
| **M0**（清 `str0m`、STUN 池、`strata-core` 骨架、Worker `remove_card`） | **Codex** | `GPT-5.3-Codex` / `GPT-5.4` (Medium) | 仅改 Rust Cargo/骨架与 `signal-worker` |
| **M1**（`strata-core` v5 全 7 连接模式 + 5G 抽屉生日悖论 + TURN/FEC/NACK/Pacer + 单测） | **Codex** | `GPT-5.3-Codex` / `GPT-5.4` (**High**) | 必须自带 `cargo test` 全绿；不碰 UI |
| **M1 Gate 验收**（代码红线审查 + 双网卡 5G P2P 实盘压测） | **Antigravity 新对话** | **Pro (Medium)** | 看 diff、跑实盘验证、放行 M2 |
| **M2**（Windows 宿主切 v5 + 采集根治 + 修复 B1/B3/B4 + 保活 ViGEm/隐私/输入法/单窗/VDD） | **Codex** | `GPT-5.3-Codex` / `GPT-5.4` (High) | 仅改 `lumadesk-host` 后端 Rust，不动 `ui.html` 视觉 |
| **M3a**（`strata-win-player` 纯 Rust D3D11 + MF D3D11VA + NVDEC 4:4:4 + 音频 + `WH_KEYBOARD_LL`） | **Codex** | `GPT-5.3-Codex` / `GPT-5.4` (**High**) | 仅做解码/渲染/输入/嵌入底层库与本地验证 |
| **M3b**（Windows 主窗 `ui.html` 视觉焕新 + 3.5s 悬浮控制条 + 场景/无画面/一键诊断/空间弹窗） | **Antigravity 新对话** | **Pro (High 视觉审美)** | **视觉与交互全权由 Antigravity 操刀** |
| **M4a**（`strata-core-ffi` v5 + `StrataCoreBridge.swift` 修 B1/B2 + 清 6,920 行旧网络栈 + mDNS） | **Codex** | `GPT-5.3-Codex` (Medium-High) | 仅改 FFI 与 Swift 网络桥，不动 SwiftUI 视觉布局 |
| **M4b**（iOS Liquid Glass 视觉精修 + 真实 HUD + 场景/副屏/空间防覆盖 UI + 真机 5G P2P 验收） | **Antigravity 新对话** | **Pro (Medium-High)** | 视觉打磨 + 真机闭环验收 |
| **M5a**（Android JNI 接 v5 + MediaCodec HEVC/HDR10 + 双向音频 + 安卓被控协助切 v5） | **Codex** | `GPT-5.3-Codex` (High) | 仅做 NDK/JNI/媒体服务底层，不写 Compose 界面 |
| **M5b**（Android Material 3 / Compose 全面视觉重建，1:1 复刻 iOS 3-Tab/抽屉/虚拟按键） | **Antigravity 新对话** | **Pro (High 视觉审美)** | **安卓视觉 1:1 对齐 iOS，全权由 Antigravity 操刀** |
| **M6**（折纸 S 三端图标精修、`Strata Remote` 更名、双语 README、迁仓 `StrataRemote` 与发版） | **Antigravity 新对话** | 图标/README 用 **Pro**；批量改名/CI/`source.json` 切 **Flash** | 兼顾最高品牌审美与最低额度消耗 |

### 最高效的协同工作流（零返工秘诀）
1. **进 Antigravity 新对话先做指挥官**：每到一个 Codex 阶段（M0 / M1 / M2 / M3a / M4a / M5a），让新对话花 1 轮（用 **Flash** 或 **Pro Medium**）生成一份**精确到文件名与验收命令的 Codex 提示词**，你直接粘进 Codex 桌面端跑完。
2. **Codex 跑完后回 Antigravity 新对话验收**：我核查 diff + 跑真实 Gate，不留隐患再做视觉层或进入下一阶段。
3. **长对话及时 `/compact` 或按里程碑切对话**：M0–M2 一个对话，M3–M4 一个对话，M5–M6 一个对话，彻底杜绝长上下文烧额度。
