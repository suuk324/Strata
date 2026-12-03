# LumaDesk 2.0（流光远程）

专为 **Windows 电脑 ↔ iPad 平板 ↔ iPhone 手机** 打造的零月费商业级超低延迟远程桌面与游戏串流套件，1:1 对齐网易 UU 远程 4.0 界面美学与全场景交互体验，全部高阶画质与功能永久免费开放。

## 核心亮点

- **零开机黑屏承诺**：全程不禁用或改写 Windows 物理显示器拓扑；多屏防窥幕布采用 `WDA_EXCLUDEFROMCAPTURE` 纯用户态透明遮罩，支持全局 `Ctrl + Alt + Home` 一键紧急解锁，关机重启永不黑屏。
- **V5 单 UDP 端口全复用（`UDP 47990`）**：控制信令（3 路 ARQ 可靠流：控制 / 文件 / 终端）、2K/4K 视频流、音频流、键鼠手柄输入、120Hz 硬件光标、NACK/FEC、NAT 打洞全部复用单一 UDP 端口；本机桌面 UI 采用 `wry` 自定义协议（`http://lumadesk.localhost/`），本机 0 个开放 TCP 端口。
- **零信任加密与防中间人（MITM）**：X25519 临时会话密钥交换（每次连接/重连强制换钥）+ Ed25519 主机身份签名（Windows DPAPI 加密持久化 + iPad/iPhone TOFU 指纹钉扎）+ AES-256-GCM AEAD + RFC 6479 256-bit 滑动防重放窗口 + 配对码防爆破指数锁定。
- **RTX D3D11 真零拷贝硬件编码与色彩科学**：Windows 端通过 `MFCreateDXGIDeviceManager` + `MFCreateDXGISurfaceBuffer` 全程显存直通 NVENC（实测 RTX 4060 2560×1440 HEVC 编码 **3.94 ms/帧**，约 254 FPS 吞吐），支持显式 BT.709 Full-Range SDR、10-bit P010 HDR10 与 DXGI 硬件指针分离（120Hz 零拖影）。
- **10 指原生游戏键位映射与全外设支持**：单层 UIKit `MultiTouchGameOverlayUIView` 独立追踪每根手指（10 指并发不冲突），内置 7 大控件（WASD 外圈冲刺摇杆、透明 3D 视角区、点按/切换/连发按钮、MOBA 轮盘施法+红区取消、组合键、一键宏、准星）与 6 套预设方案 + JSON 导入/导出；支持 Apple Pencil 自动直触、妙控键盘 `Cmd+.` / `Ctrl+[` / `fn→Esc`、`prefersPointerLocked` FPS 鼠标锁、Xbox/PS 手柄双马达震动。
- **零月费外网穿透**：内置 4 模式外网直连（公共 EMQX WSS 端到端加密信令 + 隐藏 HMAC 主题、自部署 Cloudflare Workers Durable Object 中继、直连公网 IPv6、RFC 5389 STUN Cone/Symmetric NAT 穿透），无需购买公网服务器。
- **跨端文件传输、远程终端与画中画**：单 UDP ARQ 断点续传文件管理（`.part` 原子落盘 + SHA-256 校验）、Windows Job Object 托管远程 PowerShell 终端、原生 iOS `AVPictureInPictureController` 画中画小窗、Wake-on-LAN 局域网唤醒。
- **100% 兼容免费 Apple ID 侧载**：iPad + iPhone 通用单 App Target（仅占 1 个 App ID，零第三方 Swift 依赖），支持 SideStore 订阅源一键无线安装与自动续签。

## 快速上手

1. **Windows 电脑端**：直接双击根目录下的独立软件 **`流光远程.exe`**（无控制台黑框、自带蓝底闪电应用图标与系统托盘；详细安装与可选 SYSTEM 服务见 [使用指南.md](使用指南.md)）。
2. **iPad / iPhone 客户端（SideStore 无线订阅源，推荐）**：
   - 在 SideStore 的 **Sources** 中添加订阅源：
     ```text
     https://raw.githubusercontent.com/suuk324/LumaDesk-Releases/main/source.json
     ```
   - 或直接下载最新无签名 IPA（用于 Sideloadly / AltStore / SideStore 手动导入）：
     ```text
     https://github.com/suuk324/LumaDesk-Releases/releases/latest/download/LumaDesk.ipa
     ```

## 仓库结构

| 目录 | 说明 |
| :--- | :--- |
| `host-windows/` | Windows Rust 工作空间（8 个 Crate：`lumadesk-proto` / `lumadesk-capture` / `lumadesk-encode` / `lumadesk-audio` / `lumadesk-input` / `lumadesk-net` / `lumadesk-host` / `lumadesk-svc`） |
| `client-ipad/` | iPadOS + iOS 通用原生 SwiftUI + Metal + VideoToolbox + UIKit 客户端与跨端协议单元测试 |
| `protocol/` | Rust ↔ Swift 跨端黄金测试向量（`golden_vectors.json`），CI 自动逐字节校验 |
| `workers/signal-worker/` | 可选免费自托管 Cloudflare Workers + Durable Objects 零知识信令中继 |
| `installer/` | Inno Setup 6 Windows 一键安装包脚本（`LumaDeskSetup.iss`） |
| `.github/workflows/` | GitHub Actions macOS 自动化流水线（`swift test` 黄金向量校验 + Release `.ipa` 与 SideStore `source.json` 生成） |

## 客观说明与边界

- **无开机黑屏**：未安装虚拟显卡驱动，不使用会触发黑屏的物理显示器卸载方案。
- **系统服务（可选）**：仅需远程解锁 Windows 锁屏界面、操作 UAC 管理员弹窗或发送 `Ctrl+Alt+Del` 时，以管理员身份运行 `lumadesk-svc.exe --install` 安装可选 SYSTEM 服务即可；普通桌面与游戏串流直接双击 `lumadesk-host.exe` 即可运行。
- **外接手柄与反作弊**：默认使用零风险用户态键鼠输入；如需 Xbox 360 虚拟手柄直通，可在电脑端自行安装开源 `ViGEmBus` 驱动（`lumadesk-input` 动态探测桥接）。运行含内核级反作弊（如 Vanguard / ACE）的游戏前，建议按游戏官方规范关闭第三方虚拟手柄驱动。
- **AirPods 音质与被控端静音**：默认采用 `.playback` + `.default` 模式保护 AirPods 48kHz A2DP 立体声不降频；电脑端“被控端静音”通过 COM `IPolicyConfig` 自动将扬声器路由至本机 `Steam Streaming Speakers` 或 `VB-Cable` 并在断开/异常重启时自动恢复。
