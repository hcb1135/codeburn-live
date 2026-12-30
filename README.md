<div align="center">

<img src="assets/logo.png" alt="CodeBurn Live Logo" width="76" />

# CodeBurn Live

**看得见的 AI 算力流光 —— 面向 Windows 的纯原生 Rust + Direct2D AI Coding 实时监控悬浮窗与本地分析看板**

[![Release](https://img.shields.io/github/v/release/hcb1135/codeburn-live?style=flat-square&color=38BDF8&label=Release)](https://github.com/hcb1135/codeburn-live/releases/latest)
[![Platform](https://img.shields.io/badge/Platform-Windows%2010%2F11-0EA5E9?style=flat-square)](https://github.com/hcb1135/codeburn-live/releases/latest)
[![Tech](https://img.shields.io/badge/Native-Rust%20%2B%20Win32%20%2B%20Direct2D-F59E0B?style=flat-square)](#极致性能基准与纯本地只读架构)
[![Memory](https://img.shields.io/badge/Memory-16--35%20MB-10B981?style=flat-square)](#极致性能基准与纯本地只读架构)
[![License](https://img.shields.io/badge/License-MIT-A855F7?style=flat-square)](LICENSE)

[⬇️ 下载 Windows 安装包](https://github.com/hcb1135/codeburn-live/releases/latest) · [🎬 观看 1080p60 高清宣传片（含音效）](assets/promo/codeburn-live-promo.mp4) · [✨ 核心特性](#视觉特性全景) · [🛠 从源码构建](#从源码构建)

<br />

<img src="assets/promo/hero-banner.png" alt="CodeBurn Live 旗舰主视觉" width="100%" />

</div>

---

> **开源致谢与非官方声明 / Upstream Attribution & Disclaimer**
>
> 本项目是基于开源项目 **[getagentseal/codeburn](https://github.com/getagentseal/codeburn)**（MIT License，`Copyright (c) 2026 AgentSeal`）进行深度二次开发的**非官方社区定制版（Derivative Fork）**。
>
> 本仓库与原作者 **AgentSeal** 无任何隶属、赞助或官方背书关系。原项目全部版权声明、MIT 许可与第三方代码声明均完整保留在 [LICENSE](LICENSE) 与 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 中。原项目官方版本请访问 [https://github.com/getagentseal/codeburn](https://github.com/getagentseal/codeburn)。

---

## 🎬 实机效果演示

> 下方动图由原生 Direct2D 渲染管线与本地 Web 看板实机离屏采集；点击 **[这里观看 1080p 60fps 完整高清宣传片（MP4 · 含定制音效）](assets/promo/codeburn-live-promo.mp4)**。

<div align="center">
  <a href="assets/promo/codeburn-live-promo.mp4" title="点击观看 1080p60 高清宣传片">
    <img src="assets/promo/codeburn-live-demo.webp" alt="CodeBurn Live 实时演示：3D 胶囊轮播、流光闪电、展开面板与本地 Web 看板" width="100%" />
  </a>
</div>

---

## ✨ 视觉特性全景

**CodeBurn Live** 实时聚合 **Antigravity、Claude Code、Codex、Cursor、DeepSeek Harness、Gemini CLI** 等多款本地 AI 编程工具的会话日志，让你随时掌握实时生成速率（`tok/s`）、上下文窗口水位（`Ctx`）、模型调用分布与精准费用，**全程纯本地只读解析，数据绝不离开本机**。

### ⚡ 实时 Token 速率轮廓流光与裂纹闪电

<img src="assets/promo/aura-speed-showcase.png" alt="实时 Token 速率轮廓流光与裂纹闪电" width="100%" />

- **曲率视觉等速相位映射**：针对胶囊半圆端头与面板圆角引入弧长自适应速度补偿，消除传统轮廓动画在弯道处的视觉加速感。
- **双对称防粘连轨道**：高并发高转速下自动维持双轨道黄金间距，杜绝首尾粘连与视觉闪烁。
- **> 500 tok/s 瞬态裂纹闪电**：多 Agent 并发生成速率突破 `500 tok/s` 时，沿轮廓边界击穿生成高频分叉超细电弧，直观反馈满载算力爆发。
- **迷你胶囊 3D 景深轮播**：基于临界微弹性阻尼弹簧物理（`ω=9.5, ζ=0.88`），自动轮播当前活跃 AI 引擎图标，待机自动停帧实现 **0.0% CPU 占用**。

### 🪟 纯原生 Rust + Win32 + Direct2D 交互体验

<img src="assets/promo/widget-features-bento.png" alt="纯原生悬浮窗 4 大核心交互场景" width="100%" />

| 核心模块 | 原生实现与体验亮点 |
| :--- | :--- |
| **实时会话与模型榜** | 实时解析各 Harness 当前工作区项目与 Git 分支、真实上下文窗口占比（`200K / 256K / 512K / 1M Ctx`）、Subagent 并发计数及模型排名跃升 `▲` 高亮 |
| **自绘暗色毛玻璃菜单** | 彻底告别 Win32 原生白底弹窗，Direct2D 自绘暗色毛玻璃下拉列表，支持统计周期（今日/近7天/本月/全部）与采样频率（最低 `0.5秒 极速实时`）秒切 |
| **多源免 Key 在线定价** | 顶部 `$` 按钮支持一键并发从 **LiteLLM / models.dev / Pydantic genai-prices / OpenRouter** 同步最新单价，更新后热生效重算，无需重启与 API Key |
| **原生自动更新闭环** | 内置 WinHTTP 自动检测 GitHub Releases 新版本，支持 CDN `302` 跳转、流式 `SHA-256` 完整性校验及 `/AUTOUPDATE` 静默覆盖升级自动重启 |

### 📊 一键直达本地完整分析看板（`codeburn web`）

<img src="assets/promo/web-dashboard-showcase.png" alt="本地完整数据分析看板" width="100%" />

点击悬浮窗右下角 **「查看完整数据 ↗」** 或托盘菜单即可在浏览器拉起本地 Web 看板（默认 `127.0.0.1:3847`，采用 Web Worker 心跳检测，关闭所有标签页后自动休眠释放资源）：

- **多维趋势与 7×24 活跃热力图（Punchcard）**：按小时 / 按天聚合多模型与多项目花费/Token 曲线，直观回溯全周编码节奏。
- **会话级精确速度榜（Exact `tok/s`）与成本洞察**：按花费、净/含缓存 Token、生成速度与缓存节省金额自由检索排序。
- **Context Explorer 上下文逐层透视**：精确拆解工具返回结果、思考推理（Reasoning）、工具调用与对话正文的 Token 占比及上下文压缩次数。
- **明暗双主题与局域网多设备汇总**：支持深浅色无缝切换与受信任局域网内多台开发机用量聚合。

### 🚀 极致性能基准与纯本地只读架构

<img src="assets/promo/performance-architecture.png" alt="性能基准对比与纯本地只读隐私架构" width="100%" />

| 关键指标 | CodeBurn Live (`native-widget/`) | 传统 Electron 桌面端 | 提升幅度 |
| :--- | :--- | :--- | :--- |
| **常驻内存占用** | **16 – 35 MB**（单进程原生） | 250+ MB | **↓ ~88%** |
| **Windows 安装包体积** | **~27.3 MB**（含内置 Node.js 运行时；原生主程序仅 **2.55 MB**） | 95+ MB | **↓ ~71%** |
| **增量文件监听延迟** | **< 20 ms**（`notify` 事件驱动） | 100 – 500 ms | **5× – 25× 更快** |
| **待机 CPU 占用** | **0.0%**（无动效自动停帧休眠） | 1 – 3% | **零后台扰动** |
| **隐私与安全边界** | **100% 本地只读解析**（零进程探测 / 零 RPC 探针 / 零遥测） | — | 断网离线可用 |

---

## 🧩 支持的本地 AI 编程引擎

自动发现并统一归一化以下本地工具日志（持续扩充中）：

- **Antigravity**（纯本地只读 SQLite & 磁盘缓存解析工作区、分支与真实上下文上限）
- **Claude Code** · **OpenAI Codex** · **Cursor / Cursor Agent** · **DeepSeek Harness**
- **Gemini CLI** · **GitHub Copilot** · **Kimi CLI / Kimi Code** · **OpenCode** · **Cline** · **Devin** · **Warp** · **Zed** 等 20+ 生态工具

---

## 📦 下载与安装（Windows）

1. 前往本仓库 **[Releases 页面](https://github.com/hcb1135/codeburn-live/releases/latest)** 下载最新的 `CodeBurn-Setup-<version>.exe`（约 `27.3 MB`，静态链接 CRT 并随包内置 Node.js 运行时实现零前置依赖；纯原生主程序 `CodeBurn.exe` 仅 `2.55 MB`）。
2. 双击安装即可自动启动桌面实时悬浮胶囊与系统托盘图标。
3. 后续版本可在面板提示栏或系统托盘右键菜单 **「检查软件更新」** 一键无感升级。

> 常用 CLI 命令同样开箱即用：
> - `codeburn web` — 启动本地完整数据 Web 看板
> - `codeburn pricing-status` — 查看当前本地模型价格库状态与数据来源
> - `codeburn pricing-refresh` — 立即从多源公开 API 并发刷新最新模型单价

---

## 🛠 从源码构建

### 环境要求
- Node.js `>= 22.15`
- Rust 工具链（`stable-x86_64-pc-windows-msvc`）
- NSIS（可选，仅打包 Windows 安装程序时需要）

### 构建步骤

```powershell
# 1. 安装依赖并构建 CLI 与 Web 面板
npm ci
cd dash; npm ci; cd ..
npm run build

# 2. 注入自包含 CLI 运行资源（供原生客户端调用 Web 面板与完整统计）
cd app
npm ci
npm run stage-cli
cd ..

# 3. 编译纯原生 Rust 悬浮窗（单测 + Release 构建）
cd native-widget
cargo test
cargo build --release

# 4. （可选）打包 Windows NSIS 安装包
node scripts/build-installer.mjs
```

安装包产物位于 `native-widget/release/CodeBurn-Setup-<version>.exe`。

---

## 📄 开源许可与商标说明

- 本仓库代码遵循 **MIT License**，详见 [LICENSE](LICENSE)。
- 第三方组件、图标与衍生代码归属声明详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- 界面及宣传素材中展示的各 AI 工具与模型厂商名称、图标均归各自权利人所有，仅用于标识本工具支持解析的本地日志来源，不代表任何官方关联或背书。
