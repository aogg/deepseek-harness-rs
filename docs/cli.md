# 命令行说明

本文说明 `dsh`（发行包中文件名为 `deepseek-harness-rs` / `deepseek-harness-rs.exe`）的命令行入口、Profile、子命令、参数与退出行为。命令行参数按官方 `dsh` 0.4.0-alpha.1 对齐，并纳入官方 0.3.0-rc.5 的 Profile 模板（`acp`、`web`、`headless`、`sdk`、`sdk-preset`、`sdk-minimal`、`cua-mcp`）。配置文件参数见[配置说明](configuration.md)，安装见[安装指南](installation.md)。

## 1. 二进制与调用方式

| 二进制 | 来源 | 说明 |
|---|---|---|
| `dsh`（发行包改名 `deepseek-harness-rs`） | `cargo build -p dsh-host-cli --bin dsh` | Host 与命令行主入口：`web` 启动 Web Host，`headless` 单任务问答，`acp` / `sdk*` 提供 stdio 自动化，`plugin` 管理插件，`history` 处理旧历史（Rust 扩展） |
| `dsh-launcher` | `cargo build -p dsh-launcher --bin dsh-launcher` | 原生启动器（ZSUI 构建），管理本机 Host 进程、打开网页与日志目录 |
| `dsh-remote-helper` | 发布流水线构建 | 工作区远程执行辅助进程，由 Host 按协议自动拉起，不作为日常命令使用 |
| `dsh_desktop.exe` | Flutter 桌面客户端 | 自管随附 Host 或连接已运行的 Host，见[安装指南](installation.md#2-安装官方发行包) |

开发构建产物在 `target/release/`，下文统一写作 `dsh`，发行包中请替换为 `deepseek-harness-rs`（Windows 加 `.exe`）。

## 2. 总体用法

```text
dsh [--profile] <name> [options] [app-args...]
dsh web [web-options...]
dsh headless [headless-options...] [task...]
dsh acp
dsh sdk | dsh sdk-preset | dsh sdk-minimal
dsh cua-mcp
dsh plugin --profile <name> <pnpm-args...>
dsh --version | -V | --help | -h | --build-info
```

首个位置参数（不以 `-` 开头，且不是 `plugin`）是 Profile 名的简写：`dsh web` 等价于 `dsh --profile web`。启动器自己只解析 `--profile`、`--from-default-profile`、`--patch`、`--dump-config`、`--dump-default-config`、`--dump-config-schema`，遇到第一个不认识的参数就停止解析，把剩余参数原样交给 Profile 应用。

### 2.1 全局选项

| 参数 | 说明 |
|---|---|
| `-V`, `--version` | 打印版本号后退出（仅当作为唯一参数时生效） |
| `-h`, `--help` | 打印官方 `dsh --help` 原文后退出；`dsh web --help` / `dsh headless --help` / `dsh acp --help` / `dsh sdk* --help` 打印对应 Profile 自己的帮助 |
| `--build-info` | Rust 扩展：输出 JSON：`version`、`revision`（构建源码修订）、`dirty`（工作区是否有改动）、`allocationDiagnostics`（是否启用分配器诊断），用于核对构建身份 |
| `--profile <name>` | 要启动的 Profile；支持 `--profile=<name>`。只能选择一次，重复报 `select a profile only once`。`desktop`（大小写不敏感）被拒绝：`profile "desktop" is managed exclusively by the Electron application` |
| `--from-default-profile <name>` | 用一个官方 Profile 模板的空白副本替换/创建自定义 Profile 后启动。目标名不能是内置 Profile 名（如 `--profile web --from-default-profile ...` 会报错，直接省略该选项即可）；未知模板报 `unknown default profile ... expected one of ...` |
| `--patch <path>` | 在 Profile 自身层与用户层之后追加 patch 覆盖层，可重复；传给 `--dump-default-config` 会被拒绝 |
| `--dump-config` | 不启动 Host，打印包含 bundle 层、Profile 用户层、`$DSH_HOME/cordis.patch.yml` 与 `--patch` 的合成配置树；不能带应用参数 |
| `--dump-default-config` | 只打印 bundle 默认层（忽略用户层与 `--patch`）；与 `--dump-config` / `--dump-config-schema` 互斥，不接受 `--patch`；与 `--from-default-profile` 组合时仅初始化模板后打印默认层 |
| `--dump-config-schema` | 不启动 Host，打印 Profile 条目与 patch 的 JSON Schema（`x-cordis.complete: false`）。Rust 静态运行时输出结构级 Schema，插件私有 config 走开放的 `unknownConfig` 分支 |
| `--` | 结束启动器选项解析，之后全部原样传给 Profile 应用 |
| `--profile` 缺失 | 未提供 Profile 且无帮助/版本请求时以退出码 1 报错 `--profile <name> is required` |

`--dump-config` 与 `--patch` 作用于 `dsh` 本身；`dsh web --dump-config` 同样可用。Profile 配置层的含义见[配置说明 · Profile 配置层](configuration.md#5-profile-配置层)。

### 2.2 Profile 模板

`--from-default-profile <template>` 与 `plugin` 首次创建 Profile 时使用以下模板（与官方 0.3.0-rc.5 一致）：

| 模板 | Bundle 组合 | Rust 启动面 |
|---|---|---|
| `web` | `@deepseek-ai/dsh-base`、`@deepseek-ai/dsh-web-app` | Rust Web Host |
| `headless` | `@deepseek-ai/dsh-base`、`@deepseek-ai/dsh-headless` | Rust 单任务问答 |
| `acp` | `@deepseek-ai/dsh-base`、`@deepseek-ai/dsh-acp-app` | Rust ACP stdio |
| `sdk` | `@deepseek-ai/dsh-base`、`@deepseek-ai/dsh-sdk-app` | Rust SDK NDJSON JSON-RPC stdio |
| `sdk-preset` | `@deepseek-ai/dsh-base`、`@deepseek-ai/dsh-sdk-app`、`@deepseek-ai/dsh-sdk-preset` | 同上（带 preset 模板） |
| `sdk-minimal` | `@deepseek-ai/dsh-sdk-minimal` | 同上（最小模板） |
| `cua-mcp` | `@deepseek-ai/dsh-cua-mcp` | 仅解析并打印官方帮助；Rust 构建暂未实现 CUA MCP Server，启动会以退出码 1 报 `profile "cua-mcp" is not supported by this Rust build` |

未初始化的 Profile 直接启动会失败，提示与官方一致：

```text
dsh: profile "web-23081" does not exist; create it with 'dsh plugin --profile web-23081 add <package>'
```

创建自定义 Profile 的两种入口：

```bash
dsh rescue --from-default-profile web      # 从 web 模板创建并启动 rescue
dsh rescue --from-default-profile web --help  # 仅创建并显示该 Profile 帮助后退出
dsh plugin --profile rescue add ./plugin   # 首次使用 plugin 时自动创建 Profile
```

## 3. `dsh web`（`--profile web`）

启动 Rust Host：提供 HTTP API、WebSocket 与 Web 前端静态资源。

```bash
dsh web
dsh web --port 58080
dsh web --host 192.168.1.10 --port 3080 --trusted-host 192.168.1.10:3080
dsh web --host 0.0.0.0 --port 3080        # 监听所有 IPv4 网卡（容器场景）
dsh web --port 3080 --trusted-host "*.example.com" "**.internal.example:3080"
dsh web --port 3080 --tls-cert cert.pem --tls-key key.pem --no-open
dsh web --port 58080 --js-dir /absolute/path/to/deepseek-harness-rs-js
dsh web --port 58080 --js-url https://example.com/dsh-js-bundle-v0.1.3-alpha.38.tar.gz --js-sha256 <hex>
```

### 3.1 参数

| 参数 | 取值 | 默认 | 说明 |
|---|---|---|---|
| `--host <addr>` | `127.0.0.1`、`0.0.0.0`，或具体 IPv4/IPv6 字面量，如 `::1`、`192.168.1.10` | `127.0.0.1` | 监听地址；只能指定一次。`0.0.0.0` 表示监听所有 IPv4 网卡（容器镜像入口使用，会打印非回环明文 HTTP 警告）；`::` / `[::]` 报 unspecified (wildcard) address 错误；非 IP 文本报 `--host must be 0.0.0.0 or one concrete IPv4 or IPv6 literal of a local interface, got ...` 错误 |
| `--port <port>` | `0`–`65535` | `3080` | 监听端口；只能指定一次。`0` 表示由系统分配可用端口，就绪后打印实际地址；非数字报 `--port must be a number, got "<x>"` |
| `--public-url <url>` | 绝对 `http(s)` URL | — | 对远程连接/登录链接与二维码宣告的公开地址；不改变实际监听地址 |
| `--trusted-host <host[:port]>` | 可信主机；可重复，也可在一个 `--trusted-host` 后连续写多个值（直到下一个 `--` 开头参数） | 无 | 为 `/api` 的 Host/Origin 栅栏追加可信 authority。host 支持通配：`*` 匹配单个 label 内任意字符（不跨 `.`），`**` 作为完整 label 匹配 0 个或多个 label（如 `*.example.com`、`**.example.com`、`*.example.com:3080`）；`host:port` 精确匹配端口，不带端口匹配任意端口；端口不支持通配；回环地址始终可信。带路径、用户信息、前导零端口、纯通配（`*`/`**`）等非法 authority 在启动时直接报错 |
| `--tls-cert <pem>` | PEM 证书链文件 | — | 与 `--tls-key` 必须成对提供，否则报 `--tls-cert and --tls-key must be supplied together`。提供后 Rust webserver 使用 rustls 直接提供 HTTPS（ALPN `http/1.1`），启动 URL 与就绪文件中的 URL 使用 `https://`；非回环纯 HTTP 警告不再打印 |
| `--tls-key <pem>` | PEM 私钥文件（PKCS#8 / RSA / SEC1） | — | 与 `--tls-cert` 成对；证书/私钥无法读取或不匹配时启动失败并报 `webServer: ... TLS ...` |
| `--no-open` | 开关 | 未设置时自动打开默认浏览器 | 启动并打印入口 URL 后不调用系统浏览器 |
| `--js-dir <dir>` | 本地目录 | — | Rust 扩展：指定 JS 资产根目录（`deepseek-harness-rs-js` 根目录或 bundle 解压目录）；与 `--js-url` 互斥，只能指定一次 |
| `--js-url <url>` | `https://…`（本机回环 `http://` 允许） | — | Rust 扩展：指定 JS 资产网络地址（当前支持 `dsh-js-bundle-v<version>.tar.gz` 归档包）；与 `--js-dir` 互斥，只能指定一次 |
| `--js-sha256 <hex>` | 64 位十六进制 | — | Rust 扩展：对下载到的原始响应体做 sha256 校验；只能指定一次 |

未知参数或缺少取值会直接报 `error: unknown option ...` 退出，错误信息会列出接受的全部参数。

运行时行为：

- 启动就绪后打印带一次性登录 token 的入口 URL（官方 `authenticatedUrl` 格式）：

  ```text
  dsh web: http://127.0.0.1:3080/?token=<launchToken>
  ```

  使用 `--ready-file`（桌面端托管）时该行不打印到 stdout；就绪文件中的 `url` 仍为不带 token 的基础地址（与官方 ready-file 契约一致）。
- 未设置 `--no-open`、非桌面托管且非 SSH 会话（检测 `SSH_CONNECTION` / `SSH_TTY`）时，在打印 URL 后向 stderr 输出 `dsh web: opening the default browser; pass --no-open to disable` 并尝试打开系统默认浏览器（macOS `open`、Windows `cmd /C start`、其他 Unix `xdg-open`）。打开失败仅向 stderr 报脱敏信息（登录 URL 替换为 `[login URL]`），不影响服务。
- 当配置 `--tls-cert/--tls-key` 时入口 URL 为 `https://...?token=...`。
- 监听非回环地址且未使用 TLS 时，向 stderr 打印官方警告：`dsh web: listening on <host> over plain HTTP; restrict this port to a trusted proxy or network`（不再打印旧版“without transport authentication”警告）。
- 如果 Profile 触发 Host 重启，进程会按新的运行参数重新启动服务，无需退出进程。
- 未配置任何 JS 来源时启动失败，并提示 `--js-dir` / `--js-url` / `DSH_JS_DIR` / `DSH_JS_URL` / `settings.json jsBundle` / 可执行文件邻接目录等可用方式。
- JS 来源优先级：命令行 > 环境变量 > `settings.json` > 可执行文件邻接目录，详见[配置说明](configuration.md#32-宿主启动配置手动编辑时最常用)。
- 首次访问 `/?token=<launchToken>` 会设置会话 cookie 并重定向到 `./`；不带有效 token/cookie 的请求被认证门拒绝。

### 3.2 桌面端托管参数（一般无需手动使用）

| 参数 | 说明 |
|---|---|
| `--ready-file <绝对路径>` | 仅 `web` Profile 可用且只能一次。文件必须尚不存在、父目录必须存在；Host 就绪后以原子方式写入 JSON：`{ "version": 1, "pid", "instanceId", "url", "executable", "home" }`（不覆盖已有文件，权限 0600）。`url` 为不带 token 的基础地址，桌面客户端用它核对实际就绪地址与进程身份 |
| `--stdio-log <绝对路径>` | 必须同时提供 `--ready-file`，只能一次；以追加方式把 Host 的 stdout/stderr 重定向到该文件（权限 0600），供桌面客户端保留后台日志 |

## 4. `dsh headless`（`--profile headless`）

不启动 Web 服务，回答一个任务后打印结果并退出。

```text
dsh headless [options] [task...]
dsh --profile headless [options] [task...]
```

| 参数 | 说明 |
|---|---|
| `task...` | 任务文本，多个参数以空格连接；也可用 `-` 或通过管道从 stdin 读取（无 TTY 且无参数时读取 stdin 直到 EOF；交互终端下必须提供任务）；`-` 必须是唯一的任务参数。缺少任务报官方错误 `error: a task is required, for example: dsh --profile headless "run the tests"` |
| `--json` | 输出 NDJSON 事件流（含 `session`、投影事件与最终的 `final`），而不是只打印最终文本 |
| `--session-id <id>` | 恢复已有会话继续执行；`--session-id=<id>` 等价写法可用。要求该会话未被占用、当前工作目录与会话保存目录一致、不能是子智能体/子会话，且没有待处理的排队输入 |
| `--permission-mode <preset>` | 启动时设置本会话的权限预设（写入 `permissionPresets` 服务）；值不能为空 |
| `--approval-policy <ask\|never>` | 设置用户审批策略：`ask`（默认逐次询问）或 `never`（从不询问）；其他值报错 |
| `--add-dir <path>` | 追加一个本会话可访问的额外目录，可重复；必须是绝对路径（相对路径报错）；重复路径自动去重 |
| `--help`, `-h` | 打印官方 headless 帮助后退出 |
| `--` | 结束选项解析，其后全部视为任务文本 |

模型选择：优先使用环境变量 `DSH_DEEPSEEK_MODEL`；否则读取 `agent-default-model` 设置的 `provider` / `model`（要求非空）。`headless` 不强制要求 JS 资产，纯后端即可运行。出错时退出码为 1，`--json` 模式下错误会以 `{"type":"error","message":...}` 事件写出。

## 5. ACP / SDK stdio Profile

```text
dsh acp                    → Rust ACP stdio（等价 dsh --profile acp）
dsh sdk                    → Rust SDK JSON-RPC stdio（等价 dsh --profile sdk）
dsh sdk-preset
dsh sdk-minimal
```

- 对应 Profile 在首次启动前若尚未初始化，会按官方模板自动创建 `$DSH_HOME/profiles/<name>/package.json`。
- 这些 Profile 不接受应用参数；带多余参数会报错退出。`--help` / `-h` 打印官方对应帮助后以 0 退出。
- `dsh cua-mcp`（`--profile cua-mcp`）目前仅支持打印官方帮助；带启动请求会明确报错 `profile "cua-mcp" is not supported by this Rust build`（Rust 构建尚未包含 CUA MCP Server）。

## 6. 插件管理 `dsh plugin`

```bash
dsh plugin --profile <name> <command> [...]
```

`--profile` 必填；Profile 未初始化时**自动按模板（未知名字走默认 `@deepseek-ai/dsh-base`）创建并在 stderr 打印** `dsh: initialized profile <name> at <dir>`，与官方首次使用行为一致。转发边界与官方一致：`--profile` 之后遇到第一个非转发器自有选项就停止解析，剩余参数原样转发（未知选项之后的 `--profile` 不会再被当作启动器选项）；转发参数中随后出现 `--help` 仍按官方 forwarder 行为处理。`plugin` 子命令必须带至少一个转发参数，否则报错 `plugin needs pnpm arguments to forward (e.g. add <package>)`。官方转发给 pnpm 的 `add --help` / `list --help` 在 Rust 原生实现中返回对应 pnpm 用法并以 0 退出。

Rust 版本只直接安装纯 Web 插件：`package.json` 需声明 `dsh.client.platform = "web"` 与 `exports["./client"]`，客户端入口为包内不超过 2 MiB 的 `.js` 文件，包名、导出路径、符号链接与目录越界均做校验。安装来源支持本地目录（须为绝对路径，可带 `file:` / `link:` 前缀；不能位于 Profile 目录内）与固定到完整 40 位 commit SHA 的 GitHub 来源；npm 包名、tarball 与未固定 commit 的 Git 来源暂不支持。

| 子命令 | 说明 |
|---|---|
| `add <本地目录绝对路径>` | 从本机目录安装纯 Web 插件，可写 `/abs/path`、`file:/abs/path` 或 `link:/abs/path`；相对路径会被拒绝，符号链接与位于 Profile 目录内的来源也会被拒绝。安装时把目录快照复制到 `node_modules/<name>`（跳过 `.git`），之后修改源码需重新 `add` 同一路径升级，已停用状态和配置会保留 |
| `add github:owner/repo#<40位commit>` | 从 GitHub 安装纯 Web 插件。引用必须是完整 40 位 commit SHA，不接受分支、tag 或短 SHA；需要系统 `git`（禁用交互提示）。安装成功输出 `installed <name> (pure Web client)`；若包同时声明了 Node Host bundle，会在 stderr 提示只安装了 Web 部分。升级请用新 commit 重新 `add` |
| `remove <package>` | 从 Profile 清单与目录移除插件，输出 `removed <name>`。目标不在 Profile `dependencies` 中时对齐官方 pnpm，退出 1 并报 `[ERR_PNPM_CANNOT_REMOVE_MISSING_DEPS]`：依赖为空时报 `project has no dependencies of any kind`，有其他依赖时报 `no such dependency found` 并列出可用依赖 |
| `list` | 按 `name<TAB>spec` 列出 Profile `dependencies` 中的插件 |
| `recover` | 丢弃被拒绝的插件文档，恢复上一次通过校验的插件配置，输出 `restored last validated plugin configuration; rejected documents retained` |

安装后需重启 `dsh web`，再在“设置 → 插件”确认启用。

## 7. 旧历史 `dsh history`（Rust 扩展）

官方 dsh 没有该子命令；Rust 仓库保留它用于旧数据迁移。

| 命令 | 说明 |
|---|---|
| `dsh history inspect <directory>` | 只读扫描目录，统计 `jsonl_files` 与 `other_files`，不写入源目录或 `DSH_HOME` |
| `dsh history import <directory> --to <DSH_HOME>` | 把兼容的旧版 JSONL 历史导入指定数据根（不覆盖已有数据），成功后输出 `imported_sessions=<数量>` |

## 8. Windows 原生沙箱 `dsh sandbox`

仅 Windows 构建提供：

```text
dsh sandbox [status|setup|configure] [--workspace PATH] [--implementation elevated|unelevated] [--network enabled|restricted]
```

- 默认动作 `status`，输出当前 Windows 原生沙箱后端配置 JSON。
- `setup` / `configure` 应用配置；`--workspace`、`--implementation`、`--network` 各只能出现一次，重复或未知选项报错。
- 旧 AppContainer 入口 `__dsh-sandbox-windows` 已退役，调用会以退出码 125 退出并提示改用 elevated/unelevated 原生后端。

## 9. 内部入口

以下入口供桌面客户端、SDK 或自动化使用，名称以双下划线开头，不属于普通用户日常命令：

| 入口 | 说明 |
|---|---|
| `dsh __dsh-acp` | 自动化用 ACP 桥接，NDJSON stdio；提供方取 `DSH_ACP_PROVIDER`（默认 `deepseek-official`），模型取 `DSH_ACP_MODEL`，缺省回退 `DSH_DEEPSEEK_MODEL`，再回退 `deepseek-chat` |
| `dsh __dsh-sdk-jsonrpc` | Python/TypeScript SDK 兼容的 NDJSON JSON-RPC 运行时，stdio 通信 |
| `dsh __dsh-image-codec` | 图片编解码工作进程，由附件子系统拉起 |
| `dsh __dsh-directory-picker` | Windows 原生目录选择器辅助进程，由 Host 注册并调用 |

## 10. `dsh-launcher`

原生 GUI 启动器，负责启动、停止、重启 `deepseek-harness-rs web` 进程，打开网页、日志目录，提供托盘与开机自启（Windows 注册表 `Run` 项）以及版本检查。启动器单实例运行（互斥锁 / 文件锁），重复启动会转交给已运行实例处理。

| 参数 | 说明 |
|---|---|
| （无） | 正常打开启动器面板（Linux 下始终显示窗口；其他平台窗口默认隐藏，托盘/控制面板唤起） |
| `--control` | 以控制面板方式唤起/聚焦已有启动器实例 |
| `--background` | 已有实例运行时，不再打开网页，只执行启动后台服务 |
| `--apply-update <plan>` | 内部参数：按更新计划文件应用更新并退出 |

启动器自管 Host 时使用 `web --host 127.0.0.1 --port 0 --ready-file <私有文件>` 方式拉起，并通过就绪文件获知实际端口；它不会把端口、就绪文件等细节暴露给用户。命令行仍可显式使用 `dsh web --port 58080` 固定端口。

## 11. 退出码与信号

| 情况 | 退出码 |
|---|---|
| 正常结束、`--help`、`--version` | 0 |
| 参数错误、启动失败、运行期错误、关闭失败 | 1 |
| 调用已退役的 `__dsh-sandbox-windows` | 125 |

- `dsh web` 与 `headless` 监听 Ctrl+C：`web` 走优雅关闭（等待 Host 收尾），`headless` 取消当前任务并以错误 `dsh: headless interrupted` 退出。
- 启动期错误统一输出到 stderr（`error: ...` 或 `dsh: ...` 前缀），标准输出仅用于帮助文本、版本号、`dsh web: <url>` 与业务输出。

## 12. 相关文档

- [配置说明](configuration.md)（`settings.json`、环境变量、Profile 配置层）
- [安装指南](installation.md)（发行包、启动方式、JS 资产、源码构建）
- [JS 资产来源参数（rs-js 仓库）](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md)