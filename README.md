# DeepSeek Harness Rust

[简体中文](README.md) | [English](README.en.md)

DeepSeek Harness Rust 是 DeepSeek Harness Host 的 Rust 迁移实现。它使用正式 `dsh web` 入口托管浏览器应用，并保留会话、工具、插件、存储和 RPC 兼容边界。

> 当前版本仍是预发布版本。功能状态以本文的能力状态表和 GitHub Release 说明为准。

当前发布线：[`0.1.3-alpha.38-r14`](https://github.com/qiu7824/deepseek-harness-rs/releases/tag/v0.1.3-alpha.38-r14)；已公开发布，并完成实际下载核验及独立复核。本修订包含 Windows 安装版启动修复，并保留期限分类、预设释放归属及受控时钟回归。完整变更见 [alpha.38 发布说明](release/notes/v0.1.3-alpha.38.md)；r14 来源提交为 `64a13e25`，可通过 `--build-info` 和包内构建清单核对。

跨版本适配与未完成项见 [v0.1.7-rc.2 评估](docs/upstream-v0.1.7-rc.2-evaluation.zh.md)及[更新计划](docs/plans/更新计划.md)；官方 [dsh-v0.2.1-alpha.1 源码评估](docs/upstream-dsh-v0.2.1-alpha.1-evaluation.zh.md)记录能力覆盖、协议差异及后续适配计划。文件隔离、执行回执、手动技能版本与消息恢复的验证范围见[可靠性对照记录](docs/hermes-agent-reliability-review-20260928.zh.md)；桌面实际验证范围见[平台矩阵](docs/desktop-platforms.zh.md)与[体验升级记录](docs/desktop-fidelity/flutter-upgrade-2026-09-29.md)。

## 文档导航

| 文档 | 内容 |
|---|---|
| [安装指南](docs/installation.md) | 各平台安装包/便携包、启动方式、数据目录、JS 资产获取、源码构建、第三方插件安装、常见问题 |
| [配置说明](docs/configuration.md) | `DSH_HOME` 数据目录、配置来源与优先级、`settings.json` 各配置段与支持的参数、环境变量、Profile patch 层 |
| [命令行说明](docs/cli.md) | `dsh` 全局选项、`web` / `headless` / `plugin` / `history` / `sandbox` 子命令、`dsh-launcher` 参数、内部入口、退出码 |
| [JS 资产仓库 deepseek-harness-rs-js](https://github.com/aogg/deepseek-harness-rs-js) | Web 前端、内置/运行时插件、`runtime-js/`、bundle 打包与 [JS 来源参数](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md) |
| [存储兼容与恢复](docs/storage-compatibility.md) | 投影缓存 v3/v4/v5 兼容、坏缓存备份重建 |
| [协议矩阵](docs/protocol-matrix.md) | 各 Provider/API 的实现状态与证据 |
| [更新计划](docs/plans/更新计划.md) | 跨版本适配与未完成项 |

## 前后端仓库分工

自 `0.1.3-alpha.38` 起前后端分离为两个仓库：

- **deepseek-harness-rs（本仓库）**：Rust Host、`dsh` 命令行、`dsh-launcher` 启动器、Flutter 桌面客户端与原生沙箱。安装、配置与命令行的主文档都在本仓库的 `docs/` 下。
- **[deepseek-harness-rs-js](https://github.com/aogg/deepseek-harness-rs-js)**：独立维护 Web 前端（`web/`）、运行时与内置插件（`plugins/`）、JS 运行时内核（`runtime-js/`）和安装期迁移脚本（`installer/`）。该仓库的安装、配置、命令行文档以引用本仓库说明为主，并补充自身构建/打包内容。

Rust Host 只按 `JS_ROOT` 目录约定读取 `dist/web/index.html`、`dist/web/plugins/manifest.json`（旧布局 `web/dist/...` 仍兼容）、`plugins/<pkg>/` 与 `runtime-js/`，不改 `@deepseek-ai/*` 包名与插件 id，官方插件零改迁移。JS 来源支持命令行（`--js-dir` / `--js-url` / `--js-sha256`）、环境变量（`DSH_JS_DIR` / `DSH_JS_URL` / `DSH_JS_SHA256`）、`$DSH_HOME/settings.json` 的 `jsBundle` 以及可执行文件邻接目录，完整优先级与校验规则见[安装指南](docs/installation.md#4-js-资产独立仓库-deepseek-harness-rs-js)与[配置说明](docs/configuration.md#32-宿主启动配置手动编辑时最常用)。

## 安装与启动

官方发行包含 **Web 核心版（core）** 与 **Flutter 桌面客户端**，共用 Rust Host 及 HTTP/WebSocket 协议；每个平台提供安装包与便携包，Flutter 源码位于 [`apps/desktop_flutter`](apps/desktop_flutter)。发行包已内置 Rust Host、`config/agent-presets`、Node 与 ripgrep 运行时以及来自 `deepseek-harness-rs-js` 的 Web 前端与内置插件，使用官方包无需单独安装 JS 仓库。

- 下载：到 [Releases](https://github.com/qiu7824/deepseek-harness-rs/releases)（当前 [v0.1.3-alpha.38-r14](https://github.com/qiu7824/deepseek-harness-rs/releases/tag/v0.1.3-alpha.38-r14)）的 **Assets** 获取各平台安装包、便携包与 `SHA256SUMS-*.txt`。
- Windows 全新安装默认位于 `D:\Program Files (x86)\DeepSeek Harness-rs\<variant>`，升级沿用原位置。Web 核心版运行 `dsh-launcher.exe`；Flutter 桌面版运行 `dsh_desktop.exe`，关闭窗口后后台服务与任务继续运行。
- Linux 受限 Shell 与原生终端依赖 `bubblewrap`（DEB 已声明依赖）；Ubuntu 启用用户命名空间限制时的 AppArmor 说明、macOS 安装位置、源码构建、完整门禁与常见问题统一见[安装指南](docs/installation.md)。

## 数据目录与配置

默认数据根：Windows 为 `%LOCALAPPDATA%\DeepSeek Harness`，Linux/macOS 为 `~/.dsh`；可用环境变量 `DSH_HOME` 或在“设置 → 目录与运行环境”中迁移（先复制并逐文件校验，成功后写入重定向标记，保留原数据）。主配置文件为 `$DSH_HOME/settings.json`，支持 `jsBundle`、`storage-paths`、`agent-default-model`、`permission`、`security`、`memory`、`subagent`、`llm-deepseek`、`llm-pi-ai` 等配置段；完整字段、默认值、校验规则与环境变量表见[配置说明](docs/configuration.md)。

## 命令行

```bash
./deepseek-harness-rs web
./deepseek-harness-rs web --port 58080
./deepseek-harness-rs --profile headless "run the tests"
./deepseek-harness-rs plugin --profile web list
```

`dsh` / `deepseek-harness-rs` 全部子命令与参数、`dsh-launcher` 参数、退出码及内部入口见[命令行说明](docs/cli.md)。

## 近期变化（0.1.3-alpha.38）

- **Flutter 桌面体验**：统一深浅主题、文字缩放与语义图标，增加命令搜索、焦点和快捷键配置；保留工作区草稿、历史阅读位置，隐藏预览按需回收。模型与思考等级共用紧凑入口，分层菜单即时显示缓存并保留最后一次切换意图。
- **桌面交互修复**：修复关闭窗口崩溃，关闭前保存草稿，后台 Host 与任务继续运行；账号入口、插件主页面和侧栏菜单重新整理。回合结束后在回复下方显示产物卡，可直接预览和操作文件。
- **自管 Host 启动**：系统分配本机端口，客户端核对实际就绪地址和进程身份；数据目录迁移后更新复用记录，后台日志持续保存。首次设置或启动 Host 保留尚未归属 Host 的草稿，目标已有草稿优先；手动切换连接不会被较慢的旧启动操作覆盖。
- **模型协议兼容**：Devin / Claude 请求使用兼容的工具输入结构，修复根级组合结构被拒绝的问题；本地继续按原始工具规则校验参数，Devin 错误保留实际协议错误码。
- **Office 与文件整理**：`office_read` 原生读取 DOCX 段落、表格和 XLSX 单元格，`office_write` 直接生成真实 DOCX/XLSX；覆盖与文件整理需人工批准。
- **图片生成与编辑**：生成与编辑结果以当前会话正式图片附件返回，可继续编辑或识图；明确仅支持文本的主模型接收图片引用和文字说明。
- **文件隔离与执行**：按会话隔离私有目录、附件和受管临时文件；原生沙箱支持精确读取根与 Windows 长路径；PowerShell 在受管执行副本中正确初始化当前目录。
- **执行流程简化**：退役项目任务板、任务契约、任务验收接口、完成门禁和自动验收续接；目标、计划、后台作业及定时任务继续独立运行，技能版本由用户手动管理。
- **提醒权限**：Minimal、blank 和子代理限制可选 `schedule_*` 提醒工具的发现及直接调用；自定义模式按组合继承能力，内置 `scheduled_task_*` 持久任务保持原合同。
- **UU 网页画面与接管**：在“设置 → 插件 → Computer Use 与远程设备”绑定 UU 设备后，可在会话工作台打开 `Computer Use` 面板查看与人工接管画面（`uu_terminal` 提供远程命令行）。

旧版变更保留在 [alpha.36](release/notes/v0.1.3-alpha.36.md)、[alpha.31](release/notes/v0.1.3-alpha.31.md)及 [alpha.22](release/notes/v0.1.3-alpha.22.md) 发布说明中。Rust 版本独立维护分页、超长对话窗口、上下文跳转、原生启动器和主题效果；版本号标识 Rust 发布线，不表示与 Node 版本逐项或磁盘格式完全相同，双向分页设计见 [Rust 对话滚动与分页](docs/rust-conversation-scrolling.zh.md)。

## Provider 与协议

在“设置 → 模型”中配置 API Key 或完成账号登录；凭据保存在本机，账号令牌支持续期和退出登录。模型条目提供显示开关，推理等级优先读取提供商元数据。

| 协议/API | 状态 |
|---|---|
| DeepSeek/OpenAI-compatible Chat Completions | 已接入正式 Rust 适配器 |
| OpenAI Responses | 已提供显式 `api: openai-responses` 入口；工具、推理、图片、usage 和 SSE 已覆盖 fixture，真实 Provider 仍需使用者配置后验收 |
| Azure OpenAI Responses | 未完成正式 Provider 闭环 |
| OpenAI Codex Responses | 账号设备码登录、令牌续期与 Responses 路由；使用者在设置中完成账号授权 |
| Anthropic Messages | 原生请求与流式文本、工具、图片、thinking、usage 转换，使用 API Key；Claude 订阅由官方 Claude Code 子智能体使用 |
| Bedrock Converse Stream | 未完成 |

账号额度与单次请求的缓存 token 属于不同统计。缓存命中率仅使用响应明确披露的缓存读数；没有数据时显示“缓存数据未提供”，明确返回 0 时保留 0。完整证据见 [`docs/protocol-matrix.md`](docs/protocol-matrix.md)；存在文件名或 crate 不代表生产能力已完成。

## 技能、MCP 与记忆

“设置 → 技能与 MCP”管理技能文件和 MCP 服务器，支持启停、编辑和连接测试；“记忆与上下文”支持检索、启停和维护已知错误经验。详见[技能、工具与经验记忆](docs/learning-and-capabilities.zh.md)。

## Web 插件

纯 Web 插件无需 Node、npm 或 pnpm：Rust Host 负责校验、发现、登记和静态服务预构建的 `client.js`。`package.json` 必须声明 `dsh.client.platform = "web"` 与 `exports["./client"]`，GitHub 安装来源必须固定到完整 40 位 commit SHA；只安装来源可信、完成审计的插件（与主应用同源运行，拥有页面级 JavaScript 能力）。Web + Node Host 插件只加载其 Web 部分，纯 Node Host/native 插件不执行。安装、升级、兼容范围与安全边界见[安装指南 · 安装第三方插件](docs/installation.md#6-安装第三方插件)和[命令行说明 · 插件管理](docs/cli.md#5-插件管理-dsh-plugin)。

随附插件：

- `dsh-voice-input`：浏览器语音输入；
- `dsh-context-jump`：按完整用户消息索引定位，按需加载目标附近的有界历史，支持悬停预览和键盘导航；
- `dsh-better-sidebar`：可调宽度的工作台、工作区文件、终端与网页预览，融入原生对话界面；
- `dsh-sidebar-workbench-suite`：Markdown、源码、结构化数据查看器、后台任务及共用的浏览器／桌面控制面板。

## 能力状态

| 能力 | 状态 |
|---|---|
| 会话、持久化、历史分页 | 已实现强类型 `SessionSeq` / `SessionLogOffset`、显式有界读取，并保持 v0 JSONL/Zstd `seedLength` 兼容 |
| DeepSeek 长流、reasoning、tool、图片、usage | 已实现，发布后仍需按真实 Provider 复验 |
| 子智能体 | continuable 直接父子可双向使用 `send_message({ agent_id, message })`；外部 Codex/Claude Code 提供方未默认安装 |
| 网页抓取 | 已实现 Rust 原生 `web_fetch`，只允许公开 HTTP(S)，并限制重定向、DNS/IP、超时、体积和取消 |
| 模型发现 | 服务端可安全复用 Profile headers 而不向浏览器返回凭据；模型候选支持搜索和仅对可见结果全选 |
| 工作流 | 引擎继续保留；PTC/code 预设刻意不提供通用 `workflow` 工具，但保留 `run_code` 和 Ralph |
| 终端 | 已实现持久终端、输入、关闭和回收；UU 远程终端另受被控端登录、解锁及终端能力约束 |
| UU 桌面控制 | 已实现独立控制进程、动态客户端识别、实时画面与输入通道；实机已验证连接和锁屏画面，应用输入仍需解锁后验收 |
| 画面批注 | 当前截图、文字及归一化坐标进入持久用户消息，草稿按会话隔离 |
| MCP | 已接入正式设置页，支持 stdio/HTTP、工具注册、启停与连接测试 |
| LSP | 底层 registry/tool 实现；正式 Host 尚未组合 |
| ACP | 协议入口存在；真实 prompt/cancel 回归尚未封板 |

侧栏与上游插件的兼容范围见[侧栏能力清单](docs/sidebar-capabilities.md)；浏览器执行器、模型工具及 UU 远程接入方式见[浏览器控制说明](docs/browser-control-and-model-tools.zh.md)。

## 构建

工具链固定为 Rust 1.97.1；源码构建还需准备 `rg`（ripgrep）、Node/npm 与独立的 `deepseek-harness-rs-js` 仓库，完整步骤见[安装指南 · 源码构建](docs/installation.md#5-源码构建与自定义安装)。

```bash
cargo build --release -p dsh-host-cli --bin dsh -p dsh-launcher --bin dsh-launcher
```

基础门禁：

```bash
cargo fmt --all -- --check
python tools/verify_product_surface.py
python -m unittest discover -s tools/tests -p "test_memory_*.py" -v
python tools/validate_memory_baseline.py --report docs/memory/production-baseline.jsonl --markdown docs/memory/production-baseline.md
cargo test -p dsh-llm-deepseek --all-targets
cargo test -p dsh-host --lib -- --test-threads=1
cargo test -p dsh-host-cli --lib -- --test-threads=1
```

## 安全边界

- Web 入口 URL 默认带一次性 `?token=` 登录参数；`--host` 接受 `127.0.0.1`、`0.0.0.0`（容器场景）或具体本地 IPv4/IPv6 地址（拒绝 `::`/`[::]` 通配），非回环明文 HTTP 会提示限制可信网络，或使用 `--tls-cert/--tls-key` 启用 HTTPS；
- 凭据只通过 credential service 按需解析，不写入源码、测试录制或 Release；
- 插件入口、包名、符号链接、大小和路径越界均 fail-closed；
- Windows 工具通过原生沙箱后端和批准策略运行；
- Release 只包含运行资源，不包含源码测试、会话、缓存或凭据。

更多插件边界见 `PLUGIN_SECURITY.md`。

## 已知限制

- 上游 v0.2.0-rc.1 Web 客户端已完成构建与 Remote 契约清单，整体换装仍在后续适配阶段，当前发行使用现有 Web 界面；进度见[Web 换装计划](docs/plans/web-upstream-v0.2.0-rebase.zh.md)；
- 一键自动更新、完整首次引导，以及原生输入法、读屏和跨平台桌面实机验收仍有未完成项；平台状态见[桌面平台矩阵](docs/desktop-platforms.zh.md)；
- 通用 pi-ai provider catalog 尚未完整移植；
- UU 实机验证覆盖连接与 Windows 锁屏画面，应用内输入和远程终端命令仍需被控端解锁后验收；
- 多账号授权、切换与恢复已通过模拟账号回归，两个真实账号之间的完整授权切换尚未验收；账号服务的高缓存命中率也未得到实测证实；
- LSP 仍为库级能力，尚未接入正式 Host 配置；
- ACP 真实 prompt/cancel 与 Python SDK 真实 turn 仍有回归；
- 对话导航使用用户消息索引和定点历史页，完整会话数据保留在 Host；
- Linux 和 macOS 资产只有在 GitHub Actions 矩阵全部成功后才视为发布完成。

## 许可证

MIT，见 [`LICENSE`](LICENSE)。第三方声明见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。