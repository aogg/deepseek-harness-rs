# 命令行说明

本文说明 `dsh`（发行包中文件名为 `deepseek-harness-rs` / `deepseek-harness-rs.exe`）与 `dsh-launcher` 的命令行入口、子命令、参数与退出行为。配置文件参数见[配置说明](configuration.md)，安装见[安装指南](installation.md)。

## 1. 二进制与调用方式

| 二进制 | 来源 | 说明 |
|---|---|---|
| `dsh`（发行包改名 `deepseek-harness-rs`） | `cargo build -p dsh-host-cli --bin dsh` | Host 与命令行主入口：`web` 启动 Web Host，`headless` 单任务问答，`plugin` 管理插件，`history` 处理旧历史 |
| `dsh-launcher` | `cargo build -p dsh-launcher --bin dsh-launcher` | 原生启动器（ZSUI 构建），管理本机 Host 进程、打开网页与日志目录 |
| `dsh-remote-helper` | 发布流水线构建 | 工作区远程执行辅助进程，由 Host 按协议自动拉起，不作为日常命令使用 |
| `dsh_desktop.exe` | Flutter 桌面客户端 | 自管随附 Host 或连接已运行的 Host，见[安装指南](installation.md#2-安装官方发行包) |

开发构建产物在 `target/release/`，下文统一写作 `dsh`，发行包中请替换为 `deepseek-harness-rs`（Windows 加 `.exe`）。

## 2. 总体用法

```text
dsh [--profile <name>] [--patch <path>]... <app-arguments...>
dsh web [web-options...]
dsh headless [headless-options...] [task...]
dsh plugin --profile <name> add <本地目录绝对路径 | file:<路径> | github:owner/repo#<40位commit>> | remove <package> | list | recover
dsh history inspect <directory>
dsh history import <directory> --to <DSH_HOME>
dsh --version | -V | --help | -h | --build-info
```

启动器自己只解析 `--profile`、`--patch`、`--dump-config`、`--dump-default-config`，遇到第一个不认识的参数就停止解析，把剩余参数原样交给被启动的 Profile 应用。

### 2.1 全局选项

| 参数 | 说明 |
|---|---|
| `-V`, `--version` | 打印版本号后退出（仅当作为唯一参数时生效） |
| `-h`, `--help` | 未指定 Profile 时打印启动器帮助后退出；`dsh web --help` 会把参数交给 web 应用（Rust web 面使用固定参数表，不识别 `--help`） |
| `--build-info` | 输出 JSON：`version`、`revision`（构建源码修订）、`dirty`（工作区是否有改动）、`allocationDiagnostics`（是否启用分配器诊断），用于核对构建身份 |
| `--profile <name>` | 要启动的 Profile：`web`（Web/API 界面，别名子命令 `dsh web`）、`headless`（单任务问答）或已初始化的自定义 Profile |
| `--patch <path>` | 在 Profile 自身层与用户层之后追加 patch 覆盖层，可重复；传给 `--dump-default-config` 会被拒绝 |
| `--dump-config` | 不启动 Host，打印包含 bundle 层、Profile 用户层、`$DSH_HOME/cordis.patch.yml` 与 `--patch` 的合成配置树；不能带应用参数 |
| `--dump-default-config` | 只打印 bundle 默认层（忽略用户层与 `--patch`）；与 `--dump-config` 互斥 |
| `--profile` 缺失 | 未提供 Profile 且无 `--help` 时以退出码 1 报错 `--profile <name> is required` |

`--dump-config` 与 `--patch` 作用于 `dsh` 本身；`dsh web --dump-config` 同样可用。Profile 配置层的含义见[配置说明 · Profile 配置层](configuration.md#5-profile-配置层)。

## 3. `dsh web`（`--profile web`）

启动 Rust Host：提供 HTTP API、WebSocket 与 Web 前端静态资源。

```bash
dsh web
dsh web --port 58080
dsh web --host 0.0.0.0 --port 3080 --trusted-host 192.168.1.10:3080
dsh web --port 3080 --trusted-host "*.example.com" "**.internal.example:3080"
dsh web --port 58080 --js-dir /absolute/path/to/deepseek-harness-rs-js
dsh web --port 58080 --js-url https://example.com/dsh-js-bundle-v0.1.3-alpha.38.tar.gz --js-sha256 <hex>
```

### 3.1 参数

| 参数 | 取值 | 默认 | 说明 |
|---|---|---|---|
| `--host <addr>` | `127.0.0.1` \| `0.0.0.0` | `127.0.0.1` | 监听地址；只能指定一次。`0.0.0.0` 会在启动后向 stderr 打印无传输鉴权 WARNING |
| `--port <port>` | `0`–`65535` | `3080` | 监听端口；只能指定一次。`0` 表示由系统分配可用端口，就绪后打印实际地址 |
| `--trusted-host <host[:port]>` | 可信主机；可重复，也可在一个 `--trusted-host` 后连续写多个值（直到下一个 `--` 开头参数） | 无 | 为 `/api` 的 Host/Origin 栅栏追加可信 authority。host 支持通配：`*` 匹配单个 label 内任意字符（不跨 `.`），`**` 作为完整 label 匹配 0 个或多个 label（如 `*.example.com`、`**.example.com`、`*.example.com:3080`）；`host:port` 精确匹配端口，不带端口匹配任意端口；端口不支持通配；回环地址始终可信。带路径、用户信息、前导零端口、纯通配（`*`/`**`）等非法 authority 在启动时直接报错 |
| `--js-dir <dir>` | 本地目录 | — | 指定 JS 资产根目录（`deepseek-harness-rs-js` 根目录或 bundle 解压目录）；与 `--js-url` 互斥，只能指定一次 |
| `--js-url <url>` | `https://…`（本机回环 `http://` 允许） | — | 指定 JS 资产网络地址（当前支持 `dsh-js-bundle-v<version>.tar.gz` 归档包）；与 `--js-dir` 互斥，只能指定一次 |
| `--js-sha256 <hex>` | 64 位十六进制 | — | 对下载到的原始响应体做 sha256 校验；只能指定一次 |

未知参数或缺少取值会直接报错退出，错误信息会列出 Rust web 面接受的全部参数。

运行时行为：

- 启动就绪后在标准输出打印 `dsh web: http://<host>:<port>`（使用 `--ready-file` 时不打印该行）；随后等待中断信号，Ctrl+C 触发优雅关闭。
- 如果 Profile 触发 Host 重启，进程会按新的运行参数重新启动服务，无需退出进程。
- 未配置任何 JS 来源时启动失败，并提示 `--js-dir` / `--js-url` / `DSH_JS_DIR` / `DSH_JS_URL` / `settings.json jsBundle` / 可执行文件邻接目录等可用方式。
- JS 来源优先级：命令行 > 环境变量 > `settings.json` > 可执行文件邻接目录，详见[配置说明](configuration.md#32-宿主启动配置手动编辑时最常用)。

### 3.2 桌面端托管参数（一般无需手动使用）

| 参数 | 说明 |
|---|---|
| `--ready-file <绝对路径>` | 仅 `web` Profile 可用且只能一次。文件必须尚不存在、父目录必须存在；Host 就绪后以原子方式写入 JSON：`{ "version": 1, "pid", "instanceId", "url", "executable", "home" }`（不覆盖已有文件，权限 0600）。桌面客户端用它核对实际就绪地址与进程身份 |
| `--stdio-log <绝对路径>` | 必须同时提供 `--ready-file`，只能一次；以追加方式把 Host 的 stdout/stderr 重定向到该文件（权限 0600），供桌面客户端保留后台日志 |

## 4. `dsh --profile headless`

不启动 Web 服务，回答一个任务后打印结果并退出。

```text
dsh --profile headless [--json] [--session-id <id>] [task...]
```

| 参数 | 说明 |
|---|---|
| `task...` | 任务文本，多个参数以空格连接；也可用 `-` 或通过管道从 stdin 读取（无 TTY 且无参数时读取 stdin 直到 EOF；交互终端下必须提供任务）；`-` 必须是唯一的任务参数 |
| `--json` | 输出 NDJSON 事件流（含 `session`、投影事件与最终的 `final`），而不是只打印最终文本 |
| `--session-id <id>` | 恢复已有会话继续执行；`--session-id=<id>` 等价写法可用。要求该会话未被占用、当前工作目录与会话保存目录一致、不能是子智能体/子会话，且没有待处理的排队输入 |
| `--help`, `-h` | 打印 headless 用法后退出 |
| `--` | 结束选项解析，其后全部视为任务文本 |

模型选择：优先使用环境变量 `DSH_DEEPSEEK_MODEL`；否则读取 `agent-default-model` 设置的 `provider` / `model`（要求非空）。`headless` 不强制要求 JS 资产，纯后端即可运行。出错时退出码为 1，`--json` 模式下错误会以 `{"type":"error","message":...}` 事件写出。

## 5. 插件管理 `dsh plugin`

```bash
dsh plugin --profile <name> <command> [...]
```

`--profile` 必填且该 Profile 必须已初始化（`$DSH_HOME/profiles/<name>/package.json` 存在）。Rust 版本只直接安装纯 Web 插件：`package.json` 需声明 `dsh.client.platform = "web"` 与 `exports["./client"]`，客户端入口为包内不超过 2 MiB 的 `.js` 文件，包名、导出路径、符号链接与目录越界均做校验。安装来源支持本地目录（须为绝对路径，可带 `file:` / `link:` 前缀；不能位于 Profile 目录内）与固定到完整 40 位 commit SHA 的 GitHub 来源；npm 包名、tarball 与未固定 commit 的 Git 来源暂不支持。

| 子命令 | 说明 |
|---|---|
| `add <本地目录绝对路径>` | 从本机目录安装纯 Web 插件，可写 `/abs/path`、`file:/abs/path` 或 `link:/abs/path`；相对路径会被拒绝，符号链接与位于 Profile 目录内的来源也会被拒绝。安装时把目录快照复制到 `node_modules/<name>`（跳过 `.git`），之后修改源码需重新 `add` 同一路径升级，已停用状态和配置会保留 |
| `add github:owner/repo#<40位commit>` | 从 GitHub 安装纯 Web 插件。引用必须是完整 40 位 commit SHA，不接受分支、tag 或短 SHA；需要系统 `git`（禁用交互提示）。安装成功输出 `installed <name> (pure Web client)`；若包同时声明了 Node Host bundle，会在 stderr 提示只安装了 Web 部分。升级请用新 commit 重新 `add` |
| `remove <package>` | 从 Profile 清单与目录移除插件，输出 `removed <name>` |
| `list` | 按 `name<TAB>spec` 列出 Profile `dependencies` 中的插件 |
| `recover` | 丢弃被拒绝的插件文档，恢复上一次通过校验的插件配置，输出 `restored last validated plugin configuration; rejected documents retained` |

`plugin` 子命令必须带至少一个转发参数，否则报错 `plugin needs pnpm arguments to forward (e.g. add <package>)`。安装后需重启 `dsh web`，再在“设置 → 插件”确认启用。

## 6. 旧历史 `dsh history`

| 命令 | 说明 |
|---|---|
| `dsh history inspect <directory>` | 只读扫描目录，统计 `jsonl_files` 与 `other_files`，不写入源目录或 `DSH_HOME` |
| `dsh history import <directory> --to <DSH_HOME>` | 把兼容的旧版 JSONL 历史导入指定数据根（不覆盖已有数据），成功后输出 `imported_sessions=<数量>` |

## 7. Windows 原生沙箱 `dsh sandbox`

仅 Windows 构建提供：

```text
dsh sandbox [status|setup|configure] [--workspace PATH] [--implementation elevated|unelevated] [--network enabled|restricted]
```

- 默认动作 `status`，输出当前 Windows 原生沙箱后端配置 JSON。
- `setup` / `configure` 应用配置；`--workspace`、`--implementation`、`--network` 各只能出现一次，重复或未知选项报错。
- 旧 AppContainer 入口 `__dsh-sandbox-windows` 已退役，调用会以退出码 125 退出并提示改用 elevated/unelevated 原生后端。

## 8. 内部入口

以下入口供桌面客户端、SDK 或自动化使用，名称以双下划线开头，不属于普通用户日常命令：

| 入口 | 说明 |
|---|---|
| `dsh __dsh-acp` | 自动化用 ACP 桥接，NDJSON stdio；提供方取 `DSH_ACP_PROVIDER`（默认 `deepseek-official`），模型取 `DSH_ACP_MODEL`，缺省回退 `DSH_DEEPSEEK_MODEL`，再回退 `deepseek-chat` |
| `dsh __dsh-sdk-jsonrpc` | Python/TypeScript SDK 兼容的 NDJSON JSON-RPC 运行时，stdio 通信 |
| `dsh __dsh-image-codec` | 图片编解码工作进程，由附件子系统拉起 |
| `dsh __dsh-directory-picker` | Windows 原生目录选择器辅助进程，由 Host 注册并调用 |

## 9. `dsh-launcher`

原生 GUI 启动器，负责启动、停止、重启 `deepseek-harness-rs web` 进程，打开网页、日志目录，提供托盘与开机自启（Windows 注册表 `Run` 项）以及版本检查。启动器单实例运行（互斥锁 / 文件锁），重复启动会转交给已运行实例处理。

| 参数 | 说明 |
|---|---|
| （无） | 正常打开启动器面板（Linux 下始终显示窗口；其他平台窗口默认隐藏，托盘/控制面板唤起） |
| `--control` | 以控制面板方式唤起/聚焦已有启动器实例 |
| `--background` | 已有实例运行时，不再打开网页，只执行启动后台服务 |
| `--apply-update <plan>` | 内部参数：按更新计划文件应用更新并退出 |

启动器自管 Host 时使用 `web --host 127.0.0.1 --port 0 --ready-file <私有文件>` 方式拉起，并通过就绪文件获知实际端口；它不会把端口、就绪文件等细节暴露给用户。命令行仍可显式使用 `dsh web --port 58080` 固定端口。

## 10. 退出码与信号

| 情况 | 退出码 |
|---|---|
| 正常结束、`--help`、`--version` | 0 |
| 参数错误、启动失败、运行期错误、关闭失败 | 1 |
| 调用已退役的 `__dsh-sandbox-windows` | 125 |

- `dsh web` 与 `headless` 监听 Ctrl+C：`web` 走优雅关闭（等待 Host 收尾），`headless` 取消当前任务并以错误 `dsh: headless interrupted` 退出。
- 启动期错误统一输出到 stderr（`error: ...` 或 `dsh: ...` 前缀），标准输出仅用于帮助文本、版本号、`dsh web: <url>` 与业务输出。

## 11. 相关文档

- [配置说明](configuration.md)（`settings.json`、环境变量、Profile 配置层）
- [安装指南](installation.md)（发行包、启动方式、JS 资产、源码构建）
- [JS 资产来源参数（rs-js 仓库）](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md)