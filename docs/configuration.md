# 配置说明

本文说明 `deepseek-harness-rs` 的配置来源、配置文件（`settings.json`）支持的参数、环境变量以及 Profile 配置层。命令行参数本身见[命令行说明](cli.md)；安装布局见[安装指南](installation.md)。

## 1. 数据目录（`DSH_HOME`）

所有用户级配置、会话与缓存都位于数据根目录 `DSH_HOME`：

| 平台 | 默认位置 |
|---|---|
| Windows | `%LOCALAPPDATA%\DeepSeek Harness` |
| Linux / macOS | `~/.dsh` |

- 环境变量 `DSH_HOME` 可覆盖默认值（支持 `~` 前缀展开）。
- 可在“设置 → 目录与运行环境”迁移数据目录：先复制并逐文件校验，成功后写入同目录的 `.dsh-home-redirect.json` 重定向标记，原数据保留；失败则回滚设置并显示原因。重定向链最多 16 层，检测到循环直接报错。

`DSH_HOME` 下主要文件与目录：

| 路径 | 说明 |
|---|---|
| `settings.json` | 主配置文件，JSON 对象，顶层为各配置段（见第 3 节） |
| `cordis.patch.yml` | 用户级 Profile patch 层，对所有 Profile 生效（见第 5 节） |
| `profiles/<profile>/` | Profile 目录：`package.json`、`cordis.patch.yml`、`cordis.yml`、`node_modules/` 与插件清单 |
| `sessions/` | 会话数据（`dataDirectory` 下） |
| `storages/` | 通用 JSON 存储域 |
| `cache/` | 缓存：`js-bundles/`、`model-catalogs/`、`search.db`、`computer-use/` 等 |
| `environments/` | 运行环境目录（Node/Python 探测、代码执行环境等） |
| `test-runs/` | 测试运行目录 |
| `launcher/` | 启动器状态与更新设置（`launcher/update-settings.json` 等） |

`settings.json` 由宿主与 Web 设置页共同读写，建议修改前停止正在运行的 Host，或通过设置页修改；Host 会按 schema 校验，非法值会被拒绝而不是静默忽略。

## 2. 配置来源与优先级

| 层级 | 来源 | 适用内容 |
|---|---|---|
| 1（最高） | 命令行参数 | `dsh web` 的 `--host` / `--port` / `--trusted-host` / `--js-dir` / `--js-url` / `--js-sha256` 等 |
| 2 | 环境变量 | `DSH_HOME`、`DSH_JS_DIR`、`DSH_JS_URL`、`DSH_JS_SHA256` 等，见第 4 节 |
| 3 | `$DSH_HOME/settings.json` | 本文件描述的所有配置段 |
| 4（最低） | 内置默认值 | 各字段 schema 默认值、可执行文件邻接目录等 |

Profile 的配置不是单一文件，而是按以下顺序叠加的 patch 层（`dsh --dump-config` 可查看合成结果）：

1. Profile `package.json` 中 `dsh.profile.bundles` 列出的 bundle 层（按顺序；`web` 与 `headless` 有内建默认 bundle 列表）；
2. Profile 自己的 `$DSH_HOME/profiles/<profile>/cordis.patch.yml`；
3. 用户级 `$DSH_HOME/cordis.patch.yml`；
4. 命令行 `--patch <path>` 叠加层（可重复）；
5. 遥测开关：设置 `DSH_TELEMETRY_DISABLED` 为任意非空值会禁用 `session-telemetry-otel` 行。

## 3. 配置文件 `settings.json`

### 3.1 结构总览

```json
{
  "jsBundle": { "dir": "/absolute/path/to/deepseek-harness-rs-js" },
  "storage-paths": {
    "dataDirectory": "/data/dsh",
    "cacheDirectory": "/data/dsh/cache",
    "environmentDirectory": "/data/dsh/environments",
    "testDirectory": "/data/dsh/test-runs"
  },
  "agent-default-model": { "provider": "deepseek-official", "model": "deepseek-flash" },
  "permission": { "defaultPreset": "workspace-write" },
  "memory": { "enabled": true, "autoCompact": true },
  "ui-theme": { "preference": "dark" },
  "locale": { "preference": "zh" }
}
```

每个顶层键是一个独立的配置段；段的字段由宿主注册的 schema 校验，部分段修改后立即可用（live），部分需要重启（restart）。绝大多数段在 Web 设置的对应页面中可视化编辑，直接改文件效果相同。

### 3.2 宿主启动配置（手动编辑时最常用）

#### `jsBundle`

指定 Web 前端与内置插件的 JS 资产来源（官方安装包默认走“可执行文件邻接目录”，无需配置）。

| 字段 | 类型 | 说明 |
|---|---|---|
| `dir` | string | 本地目录：`deepseek-harness-rs-js` 仓库根目录或解压后的 bundle 目录；不复制、不解压 |
| `url` | string | 网络地址；只允许 `https://`（`http://127.0.0.1` / `localhost` 仅本地测试）。当前支持归档包形态 `dsh-js-bundle-v<version>.tar.gz` |
| `sha256` | string | 仅在配置了 `url` 时可用；64 位十六进制，对下载到的原始响应体做校验 |

校验规则：`dir` 与 `url` 互斥；`sha256` 只能与 `url` 搭配；`jsBundle` 必须是对象且字段为字符串。解析优先级：命令行 `--js-dir`/`--js-url`/`--js-sha256` > 环境变量 `DSH_JS_DIR`/`DSH_JS_URL`/`DSH_JS_SHA256` > `settings.json` 的 `jsBundle` > 可执行文件邻接目录。`dir` 必须满足 `JS_ROOT` 布局并包含 `runtime-js/` 四个内核脚本，否则启动失败并给出缺失文件提示。bundle 下载后缓存到 `$DSH_HOME/cache/js-bundles/<key>/`（有 `sha256` 时 key 为 sha256，否则为 URL 的 sha256），命中后不再联网。

#### `storage-paths`

数据目录布局；设置目录并迁移后生效（`applies: restart`）。

| 字段 | 默认值 | 说明 |
|---|---|---|
| `dataDirectory` | `$DSH_HOME` | 会话等核心数据根 |
| `cacheDirectory` | `$DSH_HOME/cache` | 缓存、模型目录、搜索索引 |
| `environmentDirectory` | `$DSH_HOME/environments` | 运行环境目录 |
| `testDirectory` | `$DSH_HOME/test-runs` | 测试运行目录 |

校验规则：四个字段必须齐全；必须是绝对路径且不含 `..`；不能指向磁盘根目录；目录之间不能互相包含；目标目录必须为空或可迁移。迁移失败时宿主恢复原 `settings.json` 中的 `storage-paths` 并把失败原因写入 `$DSH_HOME/.runtime-migration-failed.json`。

### 3.3 其余配置段

以下段均由设置页管理，这里列出可写入 `settings.json` 的字段名、取值与默认值（`*` 表示由界面生成或宽松校验，写错会被 schema 拒绝）。未列出的段名（如插件私有段）请以设置页显示为准。

#### 模型与智能体

| 配置段 | 字段 |
|---|---|
| `agent-default-model` | `provider`、`model`、`reasoningEffort`、`executionMode`（`standard` \| `ultra`）。无会话级模型选择时新 Agent 使用此默认值；`headless` 未设置 `DSH_DEEPSEEK_MODEL` 时也读取这里 |
| `agent-loop` | `maxParallelToolCalls`（正整数，工具调用全局并发上限） |
| `task-models` | 每个角色一个路由对象 `{ provider, model, reasoningEffort }`，角色名由任务模型功能定义（如 `title` 等），由“设置 → 模型”写入 |
| `llm-deepseek` | DeepSeek 官方提供方配置：`api`、`apiKeyEnv`（凭据引用名，默认 `DEEPSEEK_API_KEY`）、`baseURL`、`keyless`、`thinking`（`enabled` \| `disabled`）、`reasoningEffort`（`off` \| `low` \| `high` \| `max`）、`streamIdleTimeoutMs`、`filesApiTimeoutMs`、`maxTokens`、`defaultContextWindow`、`models[]`（内置 `deepseek-flash` / DeepSeek-V4.1-Flash 与 `deepseek-v4-pro` / DeepSeek-V4-Pro；每项含 `id` 必填，`name`、`description`、`enabled`、`contextWindow`、`maxTokens`、`inputModalities`（`text`/`image` 数组，默认 `["text"]`）、`toolUpdate`（`in-history` \| `addition-only`）、`imagePixelBudget`（正整数或 `low`）、`imageTargetBytes`、`systemPromptUpdate`、`compat`、`api`；兼容旧字段 `imageInput`）等，由账号登录与模型设置写入 |
| `llm-pi-ai` | OpenAI 兼容/Anthropic/Devin 等可配置提供方集合：`providers.<provider>` 对象，字段 `api`（必填：`openai-completions` \| `openai-responses` \| `anthropic-messages` \| `devin-agent`）、`baseURL`（必填）、`models[]`（必填，每项 `id` 必填，另支持 `name`、`enabled`、`api`、`contextWindow`、`maxTokens`、`input`（`text`/`image`）、`reasoningEfforts`、`reasoningDefault`、`supportedParameters`、`effortDescriptions`、`compat` 等）、`apiKeyEnv`、`keyless`、`authProvider`、`displayName`、`headers`（部署级请求头，按 secret 处理）、`defaultInput`、`compat`、`modelPreferences` 等。`baseURL` 与模型发现支持 HTTP/HTTPS（推荐 HTTPS；OAuth 提供方仍仅允许官方 HTTPS 地址） |
| `subagent` | `defaultProvider`、`defaultModel`、`defaultReasoningEffort`、`defaultMaxTokens`、`maxTurns`（1–10000，默认 250）、`maxParallel`（1–64，默认 10）、`maxDepth`（0–32，默认 1）、`maxActiveSubagents`（默认 8）、`timeoutSeconds`（0–86400，默认 0 表示不额外限时）、`toolCallMode`（`auto` \| `code` \| `native`，默认 `auto`）、`serviceTier`、`apiRetryCount`（0–20，默认 3） |
| `system-prompt`（restart） | `includeHarnessIdentity`、`includeRuntimeContext`、`persona`、`toolOrder`、`personaPrefix`、`personaSuffix` |
| `context-compaction` | `thresholds`：`{ "<provider>/<model>" 或 "*": 0.3–0.98 }`，按模型覆盖自动压缩阈值 |
| `memory` | `enabled`（默认 true）、`userProfileEnabled`（默认 true）、`memoryBudget`（256–20000，默认 2200）、`profileBudget`（128–20000，默认 1375）、`provider`（仅 `builtin`）、`contextEngine`（仅 `compressor`）、`autoCompact`（默认 true）、`compactThreshold`（0.1–0.95，默认 0.5）、`compactTarget`（0.05–0.9，默认 0.2）、`protectRecentMessages`（1–200 的整数，默认 20）。校验：`compactTarget` 必须小于 `compactThreshold` |

#### 安全与权限

| 配置段 | 字段 |
|---|---|
| `permission` | `defaultPreset`（必填，取值为已注册的权限预设名，例如默认 `workspace-write`；未知预设会被拒绝） |
| `security` | `approvalTimeoutSeconds`（5–300，默认 300）、`unattendedPolicy`（`deny` \| `allow-safe-only` \| `allow-all`，默认 `deny`）、`riskToolPolicy`（`follow-access` \| `ask` \| `deny`，默认 `follow-access`）、`outsideWritePolicy`（`follow-access` \| `allow` \| `ask-directory` \| `ask-every-time` \| `deny`，默认 `follow-access`）、`sensitiveReadPolicy`（`ask` \| `deny`，默认 `ask`）、`credentialShellPolicy`（`strict` \| `ask`，默认 `strict`） |
| `workspace-scratch` | 会话临时区策略：`enabled`（默认 true）、`autoClean`（默认 true）、`reduceContext`（默认 true）、`keepDays`（默认 7）、`failedDays`（默认 14）、`recoveryDays`（默认 3）、`softLimitGiB`（默认 20）、`location`（自定义存储位置，留空用默认） |
| `workspace-scratch-paths` | `locations`：`{ "<工作区路径哈希>": "<存储目录>" }`，按工作区覆盖临时区位置，由“设置”写入 |

#### 界面与交互

| 配置段 | 字段 |
|---|---|
| `ui-theme` | `preference`：`light` \| `dark` \| `blue-fantasy` \| `harbor` \| `xp` \| `minecraft` \| `trading` \| `miku` \| `deepseek-official` |
| `locale` | `preference`：`zh` \| `en` |
| `ui-conversation` | `busyEnter`：`queue` \| `steer`；`composerTips`：`on` \| `off`；`hintDisplay`：`both` \| `text` \| `icons` |
| `ui-onboarding` | `welcomeNoticeVersion` |
| `mini-menu` | 片段/小菜单顺序，如 `["trajectory", "artifacts", "code-graph", "context"]` |
| `dsh-better-sidebar` | 侧栏工作台：`width`（默认 680）、`rememberWidth`（默认 true）、`fullscreenOnOpen`（默认 false）、`httpLinks`、`showGit`、`tabsEnabled`、`viewersEnabled`、`pluginSettings`、`sessionLayouts` 及各会话布局字段；非法取值会被拒绝 |

#### 网络、工具与外部集成

| 配置段 | 字段 |
|---|---|
| `web-search-deepseek` | `mode`（`deepseek` \| `hosted`，默认 `deepseek`）、`access`（`live` \| `cached`，默认 `live`）、`apiKey`（secret）、`apiKeyEnv`（默认 `DEEPSEEK_API_KEY`）、`baseURL`（默认 `https://api.deepseek.com/anthropic/v1`）、`model`（默认 `deepseek-v4-flash`）、`apiVersion`（默认 `2023-06-01`）、`maxTokens`（默认 4096）、`maxUses`（默认 5） |
| `computer-use`（restart） | `enabled`（默认 false）、`nativeProtocol`（默认 false）、`nativeTarget`（`local` \| `browser`，默认 `local`）、`adapter`（`auto` \| `native-browser` \| `native-desktop` \| `uu-desktop` \| `command`）、`command`、`browserExecutable`、`browserHeadless`（默认 true）、`maxBrowserSessions`（1–16，默认 4）、`timeoutSeconds`（5–300，默认 60） |
| `uu-remote` | `cliPath`、`deviceId`、`account`（在“设置 → 插件 → Computer Use 与远程设备”绑定后写入） |
| `voice` | `sttCommand`、`ttsCommand`、`timeoutSeconds`（5–300，默认 60） |
| `feedback-delivery` | `enabled`（默认 false）、`endpoint`（secret，反馈上报地址） |
| `agent-teams` | 团队配置，字段由 agent-team 配置 schema 校验，由设置页写入 |

## 4. 环境变量

除 `DSH_HOME` 与 `DSH_JS_*` 外，以下变量在对应场景被读取（其余带 `DSH_TEST_` / `DSH_*_FIXTURE` 前缀的仅测试夹具使用，不在生产配置范围）：

| 变量 | 作用 |
|---|---|
| `DSH_HOME` | 覆盖数据根目录（见第 1 节） |
| `DSH_JS_DIR` | JS 资产本地目录（优先级低于 `--js-dir`，高于 `settings.json` 的 `jsBundle`） |
| `DSH_JS_URL` | JS 资产网络地址（`https://` 或本机回环 `http://`） |
| `DSH_JS_SHA256` | 与 `DSH_JS_URL` 配套的 64 位十六进制 sha256 |
| `DSH_TELEMETRY_DISABLED` | 任意非空值禁用 `session-telemetry-otel` 遥测行 |
| `DSH_DEEPSEEK_MODEL` | `headless` / ACP 入口使用的 DeepSeek 模型名，覆盖默认模型选择 |
| `DSH_ACP_PROVIDER` | ACP 桥接入口的提供方，默认 `deepseek-official` |
| `DSH_ACP_MODEL` | ACP 桥接入口的模型，缺省回退 `DSH_DEEPSEEK_MODEL`，再回退 `deepseek-chat` |
| `DSH_NODE_COMMAND` | 指定 Node 可执行文件路径（非空时覆盖环境默认探测结果） |
| `DSH_PYTHON_COMMAND` | 指定 Python 可执行文件路径 |
| `DSH_WPS_COMMAND` | 指定 WPS 可执行文件路径（Office 自动化） |
| `DSH_BROWSER_EXECUTABLE` | 指定 Computer Use 使用的浏览器可执行文件 |
| `DSH_UU_INSTALL_DIR` | UU 远程桌面安装目录 |
| `DSH_BUNDLED_SKILL_DIR` | 内置技能根目录（默认随应用附带） |
| `DSH_ULTRA_TOKEN_BUDGET` | Ultra 模式子智能体 token 预算上限 |
| `DSH_INSTALL_ANCHOR` | 覆盖“安装锚点” `package.json` 路径（默认取可执行文件向上查找的 `package.json`），用于完整 Node 模块兼容解析 |
| `DSH_SOURCE_ROOT` | 指定源码根目录（用于在系统提示中附带源码位置） |
| `DSH_TRACE_STARTUP` | 设为 `1` 时向 stderr 输出 `cordis=debug` 启动跟踪日志 |
| `DSH_PLUGIN_OPERATION_ID` | 插件安装/卸载事务的操作标识，用于中断后 `dsh plugin recover` 恢复；一般无需手动设置 |
| `DEEPSEEK_SEARCH_BASE_URL` | 覆盖 `web-search-deepseek` 未显式配置 `baseURL` 时的默认值 |
| `DEEPSEEK_API_KEY` | `llm-deepseek` / `web-search-deepseek` 默认引用的凭据名（通过凭据服务解析，不一定直接读进程环境） |

启动器 `dsh-launcher` 为自管 Host 设置 `DSH_HOME`；桌面客户端还会传递自己的就绪与日志参数，使用官方安装包时无需手动设置。

## 5. Profile 配置层

- Profile 目录：`$DSH_HOME/profiles/<profile>/`，`web` 与 `headless` 有内建模板；首次启动 `dsh web` 或 `dsh --profile headless` 时会自动初始化 `package.json`、`cordis.patch.yml` 与 `pnpm-workspace.yaml`。
- `package.json` 的 `dsh.profile.bundles` 决定该 Profile 叠加的 bundle 层顺序；`dependencies` 记录 `dsh plugin` 安装的纯 Web 插件与 bundle 插件包。
- bundle 插件（`dsh.bundle.patch`）的宿主半部由 `<JS_ROOT>/runtime-js/plugin-host/index.cjs` 在独立 Node 进程中运行：启动时扫描 `cordis.patch.yml` 的 `insert` 行，跳过 `disabled: true` 的行和 `plugins.json` 中停用的行（行条目带 `package` 字段）；其 `/api/<plugin>/*` 路由由 Rust Host 透传到宿主回环端口，注册的工具并入 Rust 工具运行时。Node 需 22+（`DSH_NODE_BIN` 可覆盖）；开发时可用 `DSH_PLUGIN_DEV_PATHS` 附加源码目录形式的 bundle 插件。
- `cordis.patch.yml` 是顶层 YAML 数组，每个条目可按 `id` 覆盖 `config`、设置 `disabled: true` 或追加条目；`cordis.yml` 只是空的根入口列表，**不要直接编辑**，所有合成内容都来自 patch 层。
- 调试时用 `dsh web --dump-config` 查看包含用户层与 `--patch` 的合成树，`--dump-default-config` 只看 bundle 默认层（不可与 `--patch` 同用）。
- 修改 Profile 后若插件清单异常，可用 `dsh plugin --profile <name> recover` 恢复上一次通过校验的配置。

## 6. 配置示例

开发环境（使用本地 rs-js 仓库 + 自定义数据目录 + 固定端口）：

```json
{
  "jsBundle": { "dir": "/home/dev/deepseek-harness-rs-js" },
  "storage-paths": {
    "dataDirectory": "/home/dev/dsh-data",
    "cacheDirectory": "/home/dev/dsh-data/cache",
    "environmentDirectory": "/home/dev/dsh-data/environments",
    "testDirectory": "/home/dev/dsh-data/test-runs"
  },
  "ui-theme": { "preference": "dark" },
  "locale": { "preference": "zh" },
  "permission": { "defaultPreset": "workspace-write" }
}
```

使用远端 bundle：

```json
{
  "jsBundle": {
    "url": "https://example.com/dsh-js-bundle-v0.1.3-alpha.38.tar.gz",
    "sha256": "<64 位十六进制 sha256>"
  }
}
```

常见校验错误：

| 报文 | 原因 |
|---|---|
| `jsBundle: js dir 与 url 只能指定一个` | 同时写了 `dir` 和 `url` |
| `jsBundle: js sha256 只能与 js url 一起使用` | 只写了 `sha256` 或与 `dir` 搭配 |
| `JS bundle sha256 校验失败` | `sha256` 与响应体实际摘要不一致 |
| `storage-paths` 缺少字段 / 目录互相包含 | 四个目录必须齐全、绝对路径、互不包含 |
| `permission: unknown preset` | `defaultPreset` 不是已注册的预设名 |

## 7. 相关文档

- [安装指南](installation.md)（安装布局、JS 资产、源码构建）
- [命令行说明](cli.md)（`dsh` / `dsh-launcher` 参数与子命令）
- [存储兼容与恢复](storage-compatibility.md)
- [JS 资产来源参数（rs-js 仓库）](https://github.com/aogg/deepseek-harness-rs-js/blob/main/docs/js-source.md)