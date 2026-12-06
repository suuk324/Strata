<div align="center">
  <img src="icon.png" width="96" height="96" alt="Strata（叠境）" style="border-radius: 22px;" />
  <h1>Strata（叠境）</h1>
  <p><strong>零月费、4K 120Hz 原画、单 UDP 端到端加密的 Windows ↔ iPad / iPhone 远程桌面与游戏串流套件</strong></p>
  <p>
    <a href="https://github.com/suuk324/Strata/releases/latest"><img src="https://img.shields.io/badge/Release-v2.10.0-007AFF?style=flat-square" alt="Release v2.10.0" /></a>
    <img src="https://img.shields.io/badge/Platforms-Windows%2010%2F11%20%7C%20iOS%20%2F%20iPadOS%2016%2B-10B981?style=flat-square" alt="Platforms" />
    <img src="https://img.shields.io/badge/Protocol-Single%20UDP%2047990%20E2EE-6366F1?style=flat-square" alt="Protocol" />
    <img src="https://img.shields.io/badge/Sideload-Free%20SideStore%20Ready-F59E0B?style=flat-square" alt="Free SideStore" />
  </p>
  <p>
    <a href="#核心亮点">核心亮点</a> ·
    <a href="#快速上手">快速上手</a> ·
    <a href="#外网穿透与-1-分钟免费中继">外网与免费中继</a> ·
    <a href="#仓库结构与源码编译">仓库与编译</a> ·
    <a href="使用指南.md">完整使用指南</a>
  </p>
</div>

---

**Strata（叠境）** 专为 **Windows 电脑 + iPad 平板 + iPhone 手机** 打造：画质与功能全面对标网易 UU 远程 4.0（高帧率 4K 120Hz、真 10-bit HDR10、真 YUV 4:4:4、移动端手势交互、双模原生虚拟键盘、系统画中画、10 指游戏键位映射），同时坚持 **零会员订阅、零开机黑屏风险、单一 UDP 端口端到端加密**，并支持使用普通 **免费 Apple ID 通过 SideStore 无线侧载与自动续签**。

---

## 核心亮点

- **零开机黑屏承诺（纯用户态防窥）**
  - 全程不安装虚拟显卡驱动、不禁用或改写 Windows 物理显示器拓扑；
  - 电脑端防窥遮罩采用 Windows 原生 `WDA_EXCLUDEFROMCAPTURE` 纯用户态透明幕布，支持全局 **`Ctrl + Alt + Home`** 一键紧急解锁与异常崩溃自动恢复，关机重启永不黑屏。

- **原生 NVENC 显存零拷贝 · 4K / 2K 120Hz 原画（v2.2+）**
  - 通过动态加载 `nvEncodeAPI64.dll`（非 NVIDIA 显卡自动回落硬件 MFT）实现 DXGI Desktop Duplication 全程显存直通：
    - **2K 8-bit HEVC 零拷贝**：实测 RTX 4060 约 `2.99 ms/帧`
    - **真 10-bit P010 HDR10 + Metal EDR**：PQ (SMPTE ST 2084) + BT.2020，实测约 `3.42 ms/帧`，iPad/iPhone OLED 屏幕自动触发 XDR/EDR 高光（SDR 设备自动 ACES Filmic 色调映射）
    - **真 YUV 4:4:4 文本锐利模式**：零色度抽样 + Reference Frame Invalidation（RFI）抗丢包帧恢复，实测约 `4.32 ms/帧`
    - 内置 **12 次连续建流/断流压测门禁**，彻底根除重连泄漏风险。

- **「全网必通」零成本高成功率穿透架构（v2.8.0 升级）**
  - **双栈独立物理网卡 TUN 旁路**：IPv4 与 IPv6 套接字彻底分离并在存在 Clash/Mihomo/Xxyun 等 `198.18.x.x` 代理虚拟网卡时，直接通过 `IP_UNICAST_IF` 将公网 STUN、打洞与流媒体流量绑定物理直出网卡（同时保留局域网与本地回环零干扰），确保公网映射端口 1:1 可达。
  - **3 秒高频双向打洞 + UPnP 自动端口映射**：电脑端启动纯 Rust SSDP/UPnP 路由器自动映射并公布直连端口，结合 3.0 秒高频双向 `PunchProbe` 与对称 NAT 生日悖论预测打洞；iPad/iPhone 端支持 0.20s×18 轮极速重发、打洞回包秒级触发握手、以及桌面端与移动端实时「连通性一键自检」。
  - **TURN-over-TLS 443 抗封锁兜底**：当校园网/企业网关屏蔽 UDP 3478 时，iOS 客户端与电脑端测速均自动平滑回落 RFC 5766 §11.5 TCP/TLS 443 端口通道。

- **深度对标 UU 远程 4.0 · 移动端全方位交互 & 全功能套件（v2.8.0）**
  - **无视系统竖屏锁的方向引擎**：iPhone 进入远控默认自动横屏（可在设置改为竖屏/跟随重力），悬浮菜单 1 键 **横/竖屏切换**、**翻转 180°**（躺床充电顺手）、**方向锁定**，退出自动回竖屏。
  - **紧凑毛玻璃快捷浮窗 & 修复版真机画中画（PiP）**：点悬浮球弹出高频快捷栏（键盘 / 触控 / 横竖屏 / 画质 / 小窗 / 截图）与 6 大消费者分类菜单；真机 `AVSampleBufferDisplayLayer` 稳定拉起 iOS 系统小窗挂机。
  - **双模虚拟键盘 & 虚拟鼠标**：① **系统输入法零中转直输**（拉起 iPhone 原生中文拼音/语音键盘 + `44pt` 扩展功能条 + 画面智能抬升）；② **多指半透明磨砂 65% PC 键盘**；③ 可拖放浮动 **「左/滑轮/右/拖拽锁」虚拟鼠标小窗**。
  - **大文件分块流式传输 & 真 ConPTY UTF-8 终端**：零内存暴涨、SHA-256 原子校验落盘、断点/暂停/取消与分享面板；原生 Windows `CreatePseudoConsole` (`ConPTY`) UTF-8 终端支持调整窗口尺寸与 `Ctrl+C` 快速中断。
  - **双向图片剪贴板、语音麦克风回传与 ViGEm 手柄震动**：支持 4 MB 以内 PNG / DIB 双向图片互传、可选移动端 48kHz 麦克风语音回传，以及动态加载 `ViGEmClient` 驱动 Xbox 360 虚拟手柄与双马达震动回传。
  - **UU 同款手感触控引擎**：双指缩放/滚轮互斥仲裁零打架、MacBook/UU 同款非线性指针加速、屏幕直触 `0.42s` 长按环形进度圈右键、指针模式长按拖拽 + 可选右下角「左/拖/右」虚拟鼠标浮钮、放大后自由平移与光标边缘 Auto-Pan、移动端 **光标清晰度放大（1.0x–2.2x）**、**一键无损纯净桌面截屏存相册**。
  - **10 指游戏键位大师 & 全外设支持**：7 大手势游戏控件（WASD 冲刺摇杆、3D 视角区、点按/切换/连发按钮、MOBA 轮盘取消施法、组合键、宏、准星）与 6 套预设；支持 Apple Pencil 直触、妙控键盘 `fn→Esc`/`Cmd→Win`、FPS 鼠标锁、Xbox/PS 手柄双马达震动。

- **V5 单 UDP `47990` 全复用 & 零信任安全协议**
  - 控制信令（3 路 ARQ 可靠流：控制 / 文件 / 终端）、视频分片、48kHz Opus/PCM/ADPCM 音频、键鼠手柄输入、120Hz 硬件指针、NACK/FEC、STUN/TURN 打洞全部复用 **单一 UDP 端口（默认 `47990`）**；Windows UI 基于本地无边框 `wry` 自定义协议，本机 **0 个开放 TCP 端口**。
  - 每次连接强制全新 **X25519** 临时会话协商 + **Ed25519** 主机身份签名（Windows DPAPI 加密持久化 + 移动端 TOFU 指纹钉扎防中间人）+ **AES-256-GCM AEAD** + RFC 6479 256-bit 滑动防重放窗口。

- **零心智负担外网直连（IPv6 + E2EE 信令 + STUN + BYOR 免费中继）**
  - Windows 端首页内置 **「一键网络初始化」**（首次自动体检物理网卡 `ms_tcpip6` 与防火墙规则，1 次点击永久写入系统）+ **「出门前外网可达性结论卡」**；
  - 客户端与主机采用 **Happy Eyeballs** 并发竞速：局域网 IPv4 / 公网 IPv6 / 虚拟组网（Tailscale/EasyTier）/ E2EE EMQX WSS 信令 + STUN 穿透 / **BYOR 自携免费 TURN 中继** 谁最快用谁。

---

## 快速上手

### 1. Windows 电脑端（被控主机）
1. 前往 [Releases 最新版本](https://github.com/suuk324/Strata/releases/latest) 下载单文件可执行程序 **`Strata.exe`**（无需安装、无控制台黑框、自带系统托盘）。
2. 双击运行后，如果首页上方出现 **「外网直连一键初始化」** 提示条，点击一次完成 **开启本机 IPv6 + 放行单端口 `UDP 47990`**（系统持久化配置，后续重启电脑无需再点）。
3. 确认首页展示绿灯状态 **「外网已就绪」**；如果所处网络无公网 IPv6 且为对称 NAT，可按下方指引 1 分钟免费接入 Cloudflare 中继兜底。

### 2. iPad / iPhone 客户端（免费 Apple ID 侧载）
- **方式 A · SideStore 无线订阅源（强烈推荐，支持 Wi-Fi 自动续签）**
  1. 在你的 iPad / iPhone 上安装 [SideStore](https://sidestore.io/)。
  2. 打开 SideStore → **Sources（软件源）** → 右上角 **`+`** → 添加官方唯一订阅源：
     ```text
     https://raw.githubusercontent.com/suuk324/Strata/main/source.json
     ```
  3. 搜索安装 **「叠境 (Strata)」**，在 iOS「设置 → 通用 → VPN 与设备管理」信任证书并开启「开发者模式」即可使用。
- **方式 B · Sideloadly / AltStore 手动导入**
  - 直接下载最新无签名安装包：
    ```text
    https://github.com/suuk324/Strata/releases/latest/download/Strata.ipa
    ```

---

## 外网穿透与 1 分钟免费中继

当你遇到 **双端都没有公网 IPv6 且路由器为严格对称 NAT（Symmetric NAT）**（常见于校园网、公司内网、部分移动 5G CGNAT）时，Strata 支持 **BYOR（Bring Your Own Relay）**，完全免费且端到端加密（中继节点仅转发密文，无法解密任何画面和按键）：

1. 登录免费 [Cloudflare 控制台](https://dash.cloudflare.com/) → 左侧 **Calls / Realtime** → **TURN App** → **Create**。
2. 复制生成页面上的 **`TURN Key ID`** 与 **`API Token`**（免费额度高达 **1 TB/月** 全球任播流量，无需绑卡收费）。
3. 打开 Windows 端 `Strata.exe` → **设置 → 网络** → 中继模式选择 **「Cloudflare Realtime (1TB/月免费)」**，填入后点击 **「一键测试连通性」** 并保存即可（所有密钥均通过 Windows DPAPI 加密存于本机）。
4. 同理也支持自建开源 `coturn` 服务端；详情见 [使用指南.md](使用指南.md)。

---

## 仓库结构与源码编译

| 目录 | 说明 |
| :--- | :--- |
| `host-windows/` | Windows Rust 工作空间（`lumadesk-proto` / `lumadesk-capture` / `lumadesk-encode` / `lumadesk-audio` / `lumadesk-input` / `lumadesk-net` / `lumadesk-host` / `lumadesk-svc`） |
| `client-ipad/` | iOS / iPadOS 通用原生客户端（SwiftUI + Metal + VideoToolbox + UIKit，Single App Target，零第三方 Swift 依赖） |
| `protocol/` | Rust ↔ Swift 跨端协议黄金测试向量（`golden_vectors.json`），两端 CI 自动逐字节比对 |
| `workers/signal-worker/` | 可选免费自部署 Cloudflare Workers + Durable Objects 零知识信令中继 |
| `installer/` | Inno Setup Windows 安装包脚本（`LumaDeskSetup.iss`） |
| `.github/workflows/` | GitHub Actions macOS 自动化流水线（Gate 1 跨端测试 + XcodeGen 编译 + `Strata.ipa` & SideStore `source.json` 打包） |

### 从源码构建

- **Windows 端（需要 Rust stable MSVC 工具链，WebView2 Runtime 已内置于 Windows 10/11）**
  ```powershell
  cd host-windows
  cargo test --workspace -- --test-threads=1
  cargo build --release -p lumadesk-host
  ```
- **iOS / iPadOS 端（需要 macOS + Xcode 16 + XcodeGen）**
  ```bash
  cd client-ipad
  swift test
  xcodegen generate
  xcodebuild -project Strata.xcodeproj -scheme Strata -configuration Release -sdk iphoneos CODE_SIGNING_ALLOWED=NO build
  ```

---

## 客观工程边界说明

- **Windows 锁屏与 UAC 弹窗控制（可选 SYSTEM 服务）**：单文件绿色双击运行处于当前登录用户权限下，满足 99% 日常办公与游戏串流；如需远程输入 Windows 锁屏密码、操作 UAC 管理员弹窗或发送 `Ctrl + Alt + Del`，可通过工作空间编译 `lumadesk-svc.exe` 并以管理员执行 `lumadesk-svc.exe --install` 安装可选后台服务。
- **游戏手柄与内核反作弊兼容**：默认使用零风险用户态键鼠输入；如需 Windows 端识别为原生 Xbox 360 手柄并触发震动，可按需安装开源 `ViGEmBus` 驱动。游玩强内核反作弊网游（如 Vanguard / ACE）前请按游戏官方规范关闭第三方虚拟手柄驱动。
- **AirPods 与被控端静音**：默认采用 `.playback` + `.default` 锁定蓝牙 48kHz A2DP 立体声不降频；电脑端“被控端静音不外放”通过系统音频策略自动路由至本机 `Steam Streaming Speakers` 或 `VB-Cable` 虚拟声卡，断开或异常退出后自动还原原默认扬声器。
