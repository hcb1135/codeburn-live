# CodeBurn Live

> **开源致谢与非官方声明 / Upstream Attribution & Disclaimer**
>
> 本项目是基于开源项目 **[getagentseal/codeburn](https://github.com/getagentseal/codeburn)**（MIT License，`Copyright (c) 2026 AgentSeal`）进行深度二次开发的**非官方社区定制版（Derivative Fork）**。
>
> 本仓库与原作者 **AgentSeal** 无任何隶属、赞助或官方背书关系。原项目全部版权声明、MIT 许可与第三方代码声明均完整保留在 [LICENSE](LICENSE) 与 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) 中。原项目官方版本请访问 [https://github.com/getagentseal/codeburn](https://github.com/getagentseal/codeburn)。

---

**CodeBurn Live** 是一个面向 Windows 的超轻量化 AI Coding Token / 费用实时监控悬浮窗与本地分析看板，支持同时聚合 Claude Code、Codex、Cursor、Antigravity、DeepSeek Harness、Gemini CLI 等多种本地 AI 编程工具的会话日志，**全程纯本地只读解析，数据不离开本机**。

## 相对上游 CodeBurn 的核心定制特性

- **纯原生 Rust + Win32 + Direct2D 悬浮窗（`native-widget/`）**：
  - 彻底移除 Electron / Chromium 运行时，单进程常驻内存仅约 **16–35 MB**，增量文件监控扫描延迟 **< 20 ms**，安装包体积约 **5.5 MB**。
  - 支持迷你悬浮胶囊与展开实时面板双形态，内置自绘暗色毛玻璃自定义下拉菜单。
- **实时 Token 速率轮廓流光与闪电特效**：
  - 实时汇总所有活跃 Agent 的输出与思考速度（`tok/s`），绕胶囊/面板外轮廓平滑流动。
  - 引入曲率视觉等速相位映射（消除圆角与半圆弯道加速感）与双对称轨道防首尾相连机制；速率超过 `500 tok/s` 时叠加瞬态超细裂纹闪电。
- **多源免 Key 在线模型价格引擎**：
  - 支持启动自动、每 24 小时及手动一键从 LiteLLM / `models.dev` / Pydantic `genai-prices` / OpenRouter 并发刷新最新模型单价，并支持热生效重算。
- **内置 GitHub Releases 自动更新**：
  - 原生 WinHTTP 检查更新、支持 `302` CDN 跳转与流式 `SHA-256` 校验，支持带进度条的 `/AUTOUPDATE` 静默覆盖升级与自动重启。
- **合规与隐私强化**：
  - Antigravity 数据采集改写为纯本地只读 SQLite 与磁盘缓存读取，移除进程列表探测与本地 RPC 探针。
- **完整数据 Web 面板修复与增强（`codeburn web`）**：
  - 修复多模块空白展示与聚合统计逻辑，支持从悬浮窗或托盘一键打开本地 Web 完整看板。

## 下载与安装（Windows）

前往本仓库 **[Releases 页面](https://github.com/hcb1135/codeburn-live/releases/latest)** 下载最新的 `CodeBurn-Setup-<version>.exe` 安装即可。安装后可通过系统托盘右键菜单「检查软件更新」自动获取后续版本。

## 从源码构建

### 环境要求
- Node.js `>= 22.15`
- Rust 工具链（`stable-x86_64-pc-windows-msvc`）
- NSIS（可选，用于打包 Windows 安装程序）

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

## 开源许可与商标说明

- 本仓库代码遵循 **MIT License**，详见 [LICENSE](LICENSE)。
- 第三方组件、图标与衍生代码归属声明详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。
- 界面中展示的各 AI 工具与模型厂商名称、图标均归各自权利人所有，仅用于标识本工具支持解析的本地日志来源，不代表任何官方关联或背书。
