# Node 插件宿主（bundle 插件宿主半部）

dsh-rs 支持浏览器侧纯 Web 插件与带 Node 宿主半部的 bundle 插件。宿主半部由 `deepseek-harness-rs-js`
内嵌的 `runtime-js/plugin-host/index.cjs` 在独立 Node 进程中运行，**不再依赖官方 `@deepseek-ai/dsh`
安装目录或 `DSH_NODE_HOST_DIR`**。

## 启动与依赖

- 入口：`<JS_ROOT>/runtime-js/plugin-host/index.cjs`；`JS_ROOT` 来自 `--js-dir` / `DSH_JS_DIR` / `jsBundle` / 可执行文件邻接目录。
- Node.js 22+；可用 `DSH_NODE_BIN` 指定可执行文件。安装 bundle 插件时 `dsh plugin add` 也会校验 Node 版本。
- 运行时依赖内嵌在 rs-js `runtime-js/plugin-host/vendor/node_modules`（Cordis、cosmokit、schemastery、js-yaml 与 `@deepseek-ai/dsh-session` 兼容 shim），构建打包时随 `runtime-js/**` 一起进入 bundle。
- 诊断日志：`$DSH_HOME/cache/node-plugin-host.log`；插件存储：`$DSH_HOME/cache/plugin-host-storage.json`。
- 开发模式：`DSH_PLUGIN_DEV_PATHS`（平台路径分隔符分隔的源码目录列表）可让未安装到 profile 的 bundle 插件源码目录直接被宿主发现并参与 `/api/<plugin>/*` 路由。

## 插件范围与安装校验

| 类型 | 清单要求 | 行为 |
| --- | --- | --- |
| 纯 Web | `dsh.client.platform=web` + `exports["./client"]`（≤ 8 MiB） | 浏览器加载，Rust Host 提供客户端入口 |
| Node Host bundle | `dsh.bundle.patch`（字符串或数组，可无 Web 客户端） | Node 插件宿主加载，路由透传，工具并入 Rust 工具运行时 |
| Web + Node bundle | 同时具备以上两项（如 `dsh-context`） | 客户端与宿主半部同时可用 |

安装期预检：bundle patch 每个路径必须位于包内且为普通文件、可被 YAML 解析、`insert` 行必须带 `name` 且至少一行；客户端入口须在包内且为 `.js`。预检失败或 Node 版本不满足时回滚 profile 清单与本次新增的 `node_modules` 包。

`plugins.json` 采用包级安装记录 + 行级启停条目：包条目 `id/name/package = 包名`；多行 bundle 的每个插件行另有 `{id, name, package}` 条目，可单独停用。停用某行或包后，Node 宿主跳过该行，Rust Host 也不会把该插件的 `/api/<plugin>/*` 路由转发出去。

## 进程与协议

- Rust Host 通过 stdio NDJSON（协议 v0）与宿主通信，详见 rs-js `docs/plugin-host-protocol.md`；`ready` 握手包含 `protocolVersion`、回环端口与随机 token，版本不兼容时直接报错。
- 插件通过 `ctx.dsh.tools.register` 注册工具、`ctx.connection.fetch.register` 注册 `/api/<plugin>/*` 路由、`ctx.dsh.events` 订阅/发布事件、`ctx.dsh.storage`/`session`/`settings`/`workspace` 访问核心服务。
- 路由代理：Rust Host 只转发归属已安装且启用的 bundle 插件的 `/api/<plugin>/*`，带 token 访问宿主 `127.0.0.1` 回环端口，支持任意 HTTP 方法、业务请求头与流式响应；宿主的 stdio 明文请求不会暴露到网络。
- HMR/崩溃恢复：profile 变更（`package.json`、`plugins.json`、`cordis*`）会失效并杀掉旧宿主，撤销其注册工具与 disposer；下一次启动或请求重新拉起宿主。插件加载或路由/工具执行异常只影响出错的插件或请求，记录到宿主日志并返回 `plugin_error`，不阻塞 Web 前端。

## 核心服务桥（协议 v0）

| 插件 API | 宿主 → Rust IPC | 说明 |
| --- | --- | --- |
| `ctx.dsh.storage.get/set/delete` | `storage.get/set/delete` | 落在 `$DSH_HOME/cache/plugin-host-storage.json` |
| `ctx.dsh.session.list/read` | `session.list` / `session.read` | 读取 Rust `SessionStore` 摘要 |
| `ctx.dsh.session.append` | `session.append` | v0 未支持，返回 `plugin_error` |
| `ctx.dsh.settings.read` | `settings.read` | 读 `$DSH_HOME/settings.json`，支持点分路径 |
| `ctx.dsh.workspace.read` | `workspace.read` | 限制在 `DSH_HOME` 内 |
| `ctx.dsh.events.on/publish` | `events.publish` + Rust `plugin/event` | 双向事件；工具调用发出 `tool/before`/`tool/after` |

测试：`tests/harness/plugin_host_harness.cjs`（rs-js）覆盖帧编解码、IPC 超时/错误、bundle 行发现、握手、工具调用、存储与回环 HTTP 路由；Rust 侧 `dsh-host` 单测覆盖路由归属、头过滤、设置路径与 JS 宿主联调。
