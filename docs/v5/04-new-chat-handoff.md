# Strata Remote v5.0 — 新对话启动交接书

你正在一个全新的干净对话中接手 **Strata Remote（Strata 远程）v5.0** 的正式制作。所有前期实测、7 大连接模式、全端功能总表与 M0→M6 施工规范已完整归档在仓库 `docs/v5/` 中，**不要翻阅旧对话历史**，直接完整阅读以下 3 份权威文档即可零损耗开工：

1. [docs/v5/01-empirical-baseline.md](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/docs/v5/01-empirical-baseline.md) — 现场实测网络与硬件基线（校园网真 NAT3 + 移动 5G 固定单 IP 与 `+1` 顺序块 + 72ms 5G P2P 打穿 + 12Mbps 0% 丢包 + 1450B MTU 黑洞 + STUN/TURN 实测 + Windows MF/NVDEC 实测 + v4 禁区清单）
2. [docs/v5/02-architecture-and-protocol-spec.md](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/docs/v5/02-architecture-and-protocol-spec.md) — 7 大连接模式（离线 LAN / USB / 6 路 WAN P2P / 自适应 TURN+热升直连 / 远程协助含安卓被控 / 手动 IP / 无画面文件终端）、1.5-RTT 协议、全网通用穿透状态机、三路隔离、纯 Rust D3D11/MF/NVDEC 播放器规范、全端功能核对表与 FFI 契约
3. [docs/v5/03-execution-plan.md](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/docs/v5/03-execution-plan.md) — M0 → M6 规范施工计划（含独立的 M4 iOS 与 M5 Android 1:1 对齐阶段）、量化验收门禁与 10 条项目不变量
4. [docs/v5/05-redteam-audit-and-task-split.md](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/docs/v5/05-redteam-audit-and-task-split.md) — 现网 5 个非网络缺陷清单（B1–B5）、4 大 v5 新增技术防踩坑红线、以及 **Codex 桌面端 + Antigravity（视觉专属）双线分工与模型选型方案**

## 已批准的新品牌图标源文件
- [assets/brand/strata-remote-icon-source.png](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/assets/brand/strata-remote-icon-source.png)

## 立刻执行的第一步
1. 完整阅读上述 4 份文档并核对 `git status` 与当前工作区状态。
2. 遵循 [05-redteam-audit-and-task-split.md](file:///c:/Users/MOOM/Desktop/制作软件/远程工具/docs/v5/05-redteam-audit-and-task-split.md) 的分工纪律：**底层重代码阶段（M0 / M1 / M2 / M3a / M4a / M5a）先输出零歧义 Codex 任务书交由 Codex 桌面端落地，完成后由你负责 Gate 审查与实盘验收；所有视觉/UI/交互/图标/README（M3b / M4b / M5b / M6）由你亲自制作**。
3. 立刻起草并交付 **M0（清理 `str0m` 与地基重构）的精确 Codex 任务书**（或按用户要求直接执行）。
