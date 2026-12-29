# 安装指南

本文说明 `deepseek-harness-rs`（Rust Host，简称 dsh-rs）的安装、启动、升级与源码构建方式。

自 `0.1.3-alpha.38` 起，后端与前端拆分为两个仓库：

| 仓库 | 职责 |
|---|---|
| [`deepseek-harness-rs`](https://github.com/aogg/deepseek-harness-rs)（本仓库） | Rust Host、`dsh` 命令行、`dsh-launcher` 启动器、Flutter 桌面客户端、原生沙箱 |
| [`deepseek-harness-rs-js`](https://github.com/aogg/deepseek-harness-rs-js) | Web 前端（`web/`）、内置与运行时插件（`plugins/`）、JS 运行时内核（`runtime-js/`）、安装期迁移脚本（`installer/`） |

- 使用官方安装包或便携包时，**不需要**单独安装 `deepseek-harness-rs-js`：打包脚本已把 JS 资产（`dist/web`，旧版为 `web/dist`；`plugins`、`runtime-js`、`installer`）放入包根目录，Host 会按“可执行文件邻接目录”默认规则直接加载。
- 源码运行、自定义安装或需要独立升级 JS 资产时，才需要单独获取 `deepseek-harness-rs-js`，见第 4 节。

其他文档：[配置说明](configuration.md) · [命令行说明](cli.md) · [JS 资产来源参数](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md)

## 1. 系统要求

| 项目 | 要求 |
|---|---|
| 操作系统 | Windows x86_64、Linux x86_64、macOS x86_64 / aarch64 |
| 运行时 | 官方包已随附 Node 运行时与 `rg`（ripgrep）运行时、`config/agent-presets`、Web 前端与内置插件 |
| 源码构建 | Rust 1.97.1；系统 `rg`；构建 Web 前端需 Node/npm；Linux 桌面依赖见第 5 节 |
| Linux 受限执行 | 系统 `bubblewrap`（`bwrap`）；DEB 包已声明该依赖，便携包需自行安装 |

Linux 说明：

- 受限 Shell 与原生终端使用 `bubblewrap` 沙箱。缺少 `bubblewrap` 或系统不允许创建用户命名空间时，受限执行会明确失败，而不是降级为无沙箱执行。
- 启用用户命名空间限制的 Ubuntu 需要管理员按发行版指引配置 [bwrap AppArmor 规则](https://discourse.ubuntu.com/t/understanding-apparmor-user-namespace-restriction/58007)，程序不会自动修改系统防护策略。

## 2. 安装官方发行包

发行物统一在 [Releases](https://github.com/qiu7824/deepseek-harness-rs/releases) 页面发布（历史发布线 `0.1.3-alpha.38`，当前修订 `v0.1.3-alpha.38-r14`）。每个平台提供 `core`（Web 核心版）便携包与安装包，另提供 Flutter 桌面版；各包均带 `SHA256SUMS-<platform>-<arch>.txt` 校验文件。

| 平台 | 安装包 | 便携包 | Flutter 桌面版 |
|---|---|---|---|
| Windows x86_64 | `…-windows-x86_64-core-setup.exe`（Inno Setup，当前用户权限安装） | `…-windows-x86_64-core-portable.zip` | `…-windows-x86_64-flutter-setup.exe` / `…-flutter-portable.zip` |
| Linux x86_64 | `…-linux-x86_64-core.deb` | `…-linux-x86_64-core-portable.tar.gz` | `…-linux-x86_64-flutter-portable.tar.gz` |
| macOS x86_64 / aarch64 | `…-macos-<arch>-core.pkg` | `…-macos-<arch>-core-portable.tar.gz` | `…-macos-<arch>-flutter-portable.tar.gz` |

> 预览版本号与修订号说明见 [README](../README.md) 及 [release/notes](../release/notes/v0.1.3-alpha.38.md)。

### 2.1 Windows

- **安装版**：运行 `*-core-setup.exe` 或 `*-flutter-setup.exe`。默认安装到 `D:\Program Files (x86)\DeepSeek Harness-rs\<variant>`（`variant` 为 `core`），升级沿用原安装位置；默认目录不可用时会提示另选目录。安装器与启动器按系统 UI 语言自动显示简体中文或英文。
- **便携版**：解压 `*-portable.zip`，保留整个目录结构（不要只拷贝单个 exe）。
- 包内主要文件：
  - `deepseek-harness-rs.exe`：Rust Host 与 `dsh` 命令行（`dsh` 子命令在发行包中改名为 `deepseek-harness-rs`）；
  - `dsh-launcher.exe`：Web 核心版的原生启动器；
  - Flutter 桌面包：`dsh_desktop.exe`、Flutter 运行库，以及 `host/` 子目录中的完整 Host；
  - `web/`、`plugins/`、`runtime-js/`、`installer/`：JS 资产；
  - `config/agent-presets/`、`runtime/`、`native-sandbox/`、`PACKAGE.json`、`docs/`。

启动方式：

- **Flutter 桌面版**：运行 `dsh_desktop.exe`。客户端会自管随附 Host（系统分配本机端口，核对实际就绪地址与进程身份），或连接已运行的本机服务；关闭桌面窗口会保留后台 Host 及其任务。
- **Web 核心版**：运行 `dsh-launcher.exe`，由启动器启动/停止/重启 `deepseek-harness-rs web`，并打开网页、日志目录；也可以直接在当前目录执行 `deepseek-harness-rs.exe web`（见[命令行说明](cli.md)）。

### 2.2 Linux

- **DEB**：`sudo apt install ./deepseek-harness-rs-v<version>-linux-x86_64-core.deb`（或 `sudo dpkg -i` 后补依赖）。安装位置 `/opt/deepseek-harness-rs/core/`，并创建 `/usr/bin/deepseek-harness-rs-core -> /opt/deepseek-harness-rs/core/dsh-launcher`。DEB 声明依赖 `bubblewrap, ripgrep`。
- **便携包**：解压 `*-portable.tar.gz`，保留整个目录，执行 `./dsh-launcher`；或直接 `./deepseek-harness-rs web`。便携包不安装系统依赖，请先通过发行版包管理器安装 `bubblewrap` 与 `ripgrep`。

### 2.3 macOS

- **PKG**：`sudo installer -pkg deepseek-harness-rs-v<version>-macos-<arch>-core.pkg -target /`。安装位置 `/usr/local/lib/deepseek-harness-rs/core/`，并创建 `/usr/local/bin/deepseek-harness-rs-core -> ../lib/deepseek-harness-rs/core/dsh-launcher`。
- **便携包**：解压 `*-portable.tar.gz` 后执行 `./dsh-launcher` 或 `./deepseek-harness-rs web`。

### 2.4 升级与卸载

- 覆盖安装/升级不会清理用户数据：会话、附件、缓存、设置、插件库存与 `settings.json` 均应保留。
- Windows 安装器执行原生沙箱升级迁移脚本（`runtime/native-install-upgrade.cjs`，来自 `deepseek-harness-rs-js` 的 `installer/`），校验失败时保留原配置并提示查看安装日志。
- 卸载只移除安装目录/包内文件，不删除数据目录（见[配置说明 · 数据目录](configuration.md#1-数据目录dsh_home)）；如需彻底清理请手动删除该目录。
- 升级前请确保整个安装目录被替换/保留完整，不要混用新旧版本的 `web/`、`plugins/` 与二进制。

## 3. 数据目录

首次启动会创建数据根 `DSH_HOME`：

| 平台 | 默认位置 |
|---|---|
| Windows | `%LOCALAPPDATA%\DeepSeek Harness` |
| Linux / macOS | `~/.dsh` |

- 可用环境变量 `DSH_HOME` 指定其他目录。
- 在“设置 → 目录与运行环境”中迁移目录时，会先复制并逐文件校验，成功后写入重定向标记 `.dsh-home-redirect.json`，原数据保留；失败则恢复原目录设置并显示原因。
- 项目工作区文件属于用户项目目录，不会随应用数据迁移。

数据目录布局与各子目录含义见[配置说明](configuration.md#1-数据目录dsh_home)。

## 4. JS 资产（独立仓库 `deepseek-harness-rs-js`）

Host 按 `JS_ROOT` 目录约定读取 Web 前端、内置插件与运行时内核，所需布局：

```text
JS_ROOT/
  dist/web/index.html
  dist/web/plugins/manifest.json
  dist/web/plugins/*.js
  dist/web/assets/*
  plugins/<pkg>/package.json
  plugins/<pkg>/lib/client.js
  runtime-js/runner.cjs
  runtime-js/computer-js.cjs
  runtime-js/acorn.cjs
  runtime-js/browser-video.js
```

> 旧布局 `web/dist/...` 仍被 Host 兼容读取（同时存在时优先 `dist/web`）。

JS 来源按优先级解析（详细参数见[配置说明](configuration.md#32-宿主启动配置手动编辑时最常用)与 rs-js 仓库的 [docs/js-source.md](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md)）：

1. 命令行：`--js-dir <本地目录>` 或 `--js-url <https://.../dsh-js-bundle-v<version>.tar.gz> [--js-sha256 <hex>]`（两者互斥）
2. 环境变量：`DSH_JS_DIR` / `DSH_JS_URL`（可选 `DSH_JS_SHA256`）
3. `$DSH_HOME/settings.json`：`"jsBundle": { "dir": "..." }` 或 `{ "url": "...", "sha256": "..." }`
4. 默认：可执行文件邻接目录（官方安装包即此布局）

本地开发直接指向 `deepseek-harness-rs-js` 仓库根目录即可（不压缩、不复制）：

```bash
git clone https://github.com/aogg/deepseek-harness-rs-js.git
./deepseek-harness-rs web --port 58080 --js-dir /absolute/path/to/deepseek-harness-rs-js
```

网络地址仅允许 `https://`（`http://127.0.0.1` / `http://localhost` 仅用于本地测试）。归档包下载后校验 `--js-sha256`，解压到 `$DSH_HOME/cache/js-bundles/<key>/`，再按包内 `manifest.json` 的 `files{sha256}` 二次校验；缓存命中后不再联网。

rs-js 的目录布局、前端构建、插件迁移与 bundle 打包方式见其仓库 [README](https://github.com/aogg/deepseek-harness-rs-js/blob/main/README.md) 与 [安装指南](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/installation.md)。

## 5. 源码构建与自定义安装

### 5.1 工具链

- Rust 1.97.1（`rust-toolchain` 约定版本，CI 使用 `1.97.1`，带 `rustfmt` 组件）。
- 系统安装 `rg`（ripgrep）：源码构建不会自动携带搜索运行时，`rg` 必须在 `PATH` 中。
- Node 与 npm：用于构建 `deepseek-harness-rs-js` 的 Web 前端/运行时插件；JS/TS 代码模式与部分外部工具也需要可用的 Node。
- Linux 构建与桌面依赖（参考发布流水线）：`bubblewrap ripgrep pkg-config libglib2.0-dev libcairo2-dev libpango1.0-dev libfontconfig1-dev libgdk-pixbuf-2.0-dev libxkbcommon-dev libwayland-dev clang cmake ninja-build libgtk-3-dev liblzma-dev`。
- macOS：`brew install ripgrep`。

### 5.2 构建 Host 与启动器

```bash
cargo build --release -p dsh-host-cli --bin dsh -p dsh-launcher --bin dsh-launcher
```

产物：`target/release/dsh`（Windows 为 `dsh.exe`）与 `target/release/dsh-launcher`。完整发布还会构建 `dsh-remote-helper` 以及 Windows 原生沙箱/控制器二进制（见 `.github/workflows/release.yml`）。

### 5.3 准备 JS 资产并启动

```bash
git clone https://github.com/aogg/deepseek-harness-rs-js.git
cd deepseek-harness-rs-js

# 首次（或改动前端/运行时插件后）：安装依赖并构建前端 → dist/web（官方包源码已随仓库 vendor/ 携带）
npm install
npm run build

# 可选：产出可发布的 JS 归档包 dist/bundle/dsh-js-bundle-v<version>.tar.gz
npm run bundle
```

随后从本仓库运行：

```bash
./target/release/dsh web --port 58080 --js-dir /absolute/path/to/deepseek-harness-rs-js
# 或者
DSH_JS_DIR=/absolute/path/to/deepseek-harness-rs-js ./target/release/dsh web --port 58080
```

未配置任何 JS 来源时，`dsh web` 会直接报错并列出 `--js-dir` / `--js-url` / `DSH_JS_DIR` / `DSH_JS_URL` / `settings.json jsBundle` / 可执行文件邻接目录等可选方式。`headless`、ACP 与 SDK 等纯后端入口不强制要求 JS 资产。

### 5.4 组装发行包

```bash
python tools/package_release.py \
  --platform windows|linux|macos --arch x86_64|<aarch64> --variant core \
  --version <version> --js-dir /path/to/deepseek-harness-rs-js
```

- `--js-dir` 与 `--js-bundle <tar.gz>` 二选一；都不传时回退到环境变量 `DSH_JS_DIR`。
- 打包脚本会把 `config/agent-presets`、Node 与 ripgrep 运行时、前端成品（从 rs-js 的 `dist/web` 或旧 `web/dist` 平铺为包根的 `web/dist/`）、`plugins`、`runtime-js`、`installer` 以及 `docs/` 一并放入包目录，并生成 `PACKAGE.json` 构建清单。

### 5.5 基础门禁

```bash
cargo fmt --all -- --check
python tools/verify_product_surface.py
python -m unittest discover -s tools/tests -p "test_memory_*.py" -v
python tools/validate_memory_baseline.py --report docs/memory/production-baseline.jsonl --markdown docs/memory/production-baseline.md
cargo test -p dsh-llm-deepseek --all-targets
cargo test -p dsh-host --lib -- --test-threads=1
cargo test -p dsh-host-cli --lib -- --test-threads=1
```

## 6. 安装第三方插件

Rust Host 支持三类插件，并统一在安装期做预检，失败时回滚 Profile 清单与本次新增的 `node_modules` 包：

- **纯 Web 插件**：`package.json` 声明 `dsh.client.platform = "web"` 与 `exports["./client"]`，客户端入口必须是包内不超过 8 MiB 的 `.js`。
- **Node Host bundle 插件**：声明 `dsh.bundle.patch`（字符串或数组，可无 Web 客户端）。安装前校验每个 patch 文件存在、为包内普通文件、可被 YAML 解析且至少声明一个 `insert` 插件行；失败即回滚。`dsh plugin add` 需要可用的 **Node.js 22+**（`DSH_NODE_BIN` 可覆盖 `node`）。
- **Web + Node 双端 bundle 插件**（如 `dsh-context`）：同时校验客户端入口与 bundle patch；浏览器侧走客户端插件发现（含 bundle patch 引用的子包客户端），宿主半部走内嵌 Node/Cordis 插件宿主（`<JS_ROOT>/runtime-js/plugin-host/index.cjs`，无需官方 `@deepseek-ai/dsh` 安装目录）。

来源支持本地目录（绝对路径，可带 `file:` / `link:` 前缀）与固定到完整 40 位 commit SHA 的 GitHub 来源：

```bash
dsh plugin --profile web add /absolute/path/to/plugin
dsh plugin --profile web add github:owner/repository#0123456789abcdef0123456789abcdef01234567
dsh plugin --profile web list
dsh plugin --profile web remove package-name
dsh plugin --profile web recover
```

本地目录安装是安装时快照（复制到 `$DSH_HOME/profiles/web/node_modules/<name>`，不含 `.git`），修改源码后重新 `add` 同一路径即可升级，插件停用状态与配置会保留。bundle 插件在 `plugins.json` 中同时记录包级条目与 patch 行级条目（行条目带 `package` 字段），可单独停用某一行；停用后宿主不再挂载该行并拒绝其 `/api/<plugin>/*` 路由。协议见 [docs/plugin-host.md](plugin-host.md)。

完整命令说明见[命令行说明](cli.md#4-插件管理-dsh-plugin)。

## 7. 常见问题

| 现象 | 原因与处理 |
|---|---|
| `dsh web` 报“未配置 JS 资源（Web 前端与内置插件）” | 源码运行未指定 JS 来源：用 `--js-dir`、`DSH_JS_DIR` 或 `settings.json` 的 `jsBundle` 指向 `deepseek-harness-rs-js` 根目录；官方包则确认 `web/dist`（或 `dist/web`）、`plugins` 与可执行文件同目录 |
| 报缺少 `runtime-js/runner.cjs` 等 | JS 目录来自旧版本，更新到包含 `runtime-js/` 的 `deepseek-harness-rs-js` |
| bundle 插件安装报需要 Node.js 22+ / 宿主未启动 | 安装 Node.js 22+ 或设置 `DSH_NODE_BIN`；查看 `$DSH_HOME/cache/node-plugin-host.log` 与 `dsh web` 启动日志中的宿主错误 |
| Linux 受限命令直接失败 | 便携包未安装 `bubblewrap`，或 Ubuntu 用户命名空间被 AppArmor 限制，见第 1 节 |
| 文件搜索不可用 | 源码方式运行且 `PATH` 中没有 `rg`，安装 ripgrep；发布包自带搜索运行时 |
| `--js-url` 下载失败 | 只允许 `https://`（本机回环 `http://` 除外）；确认 `--js-sha256` 与响应体字节一致 |
| `dsh web --host 0.0.0.0` 报 unspecified (wildcard) address | 0.0.0.0 当前已支持（容器场景）；仍报错时确认二进制是最新构建。`::` / `[::]` 仍拒绝，请改用具体 IPv6 地址 |