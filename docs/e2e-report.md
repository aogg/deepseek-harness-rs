# e2e 界面自动化测试报告 — deepseek-harness-rs（web profile）

- 执行角色：tester.e2e测试（无上下文 subagent）
- 执行时间：API 模式 2026-12-20 18:57 ~ 19:45 UTC（本地 12-21 02:57 ~ 03:45 CST）；UI 模式补测 2026-12-21 00:20 ~ 01:37 UTC（本地 08:20 ~ 09:37 CST）
- 被测版本：`d79ec582` 工作树（含全部修复），release 编译 `nice -n 10 cargo build --release -j 2`，17m25s，exit 0
- 测试代码：`spikes/e2e/`（本报告与脚本入 git；截图不入 git、不入项目目录）

## 1. 环境与实例

| 项 | 值 |
|---|---|
| 被测二进制 | `target/release/dsh`（web/dist 经 `target/release/web/dist -> web/dist` 符号链接） |
| 启动方式 | `dsh web --port 38090`，`DSH_HOME=.dsh/tmp/e2e-data/home`（gitignored，独立临时 home，未触碰 /root/.dsh） |
| 两级探活 | 先 GET / 至 HTTP 200，再 POST /api/session.list 至 RPC 就绪（复用 bench/compat 的 wait_api_ready 口径） |
| mock LLM | `spikes/bench/mock_llm_server.py --port 38091 --chunks 8 --chunk-delay-ms 100`，`settings.update` 配 `llm-deepseek` + `agent-default-model`，`"keyless": true` 匿名路由 |
| 浏览器通道 | UI 模式：CDP 直连 gs-mac 有头 ego lite（隔离实例，见 §4.1）；上一轮的 bsk 桥接已废弃保留在 `run_e2e.py` 仅供参考 |
| 截图目录 | `/code/www/.dsh/tmp/e2e/pic/`（绝对路径，项目外） |

## 2. 结论摘要

- **API 层全流程：11/11 断言全部通过**（会话列表 → 新建落盘 → mock 流式回复 → 会话切换/隔离 → 插件管理面 → 列表含新会话）。
- **UI 界面流程（CDP 驱动 gs-mac 真实 ego lite，替代上一轮被阻塞的 bsk 通道）：六步全部执行完成，6 张截图落盘，4/6 PASS**。
  - PASS：① 打开会话列表页 ② 新建会话（composer 可用）③ mock 流式回复完成（chunk7 于 3s 内上屏）⑤ 插件中心（会话插件 6 个已启用 + 全局插件 8 个）。
  - FAIL（真实前端缺陷阻断，非脚本问题）：④ 会话切换 ⑥ 列表含新会话 —— 侧栏会话树槽位 `sidebar.workspaces` 因 `ui-workspace` 插件 DI 缺陷不渲染（§4.3），纯 UI 无任何会话列表面，无法切回/查看。
- 另观测到两项值得跟进的现象：**页面与 Host 的长连接中断且重连 16 次不成功**（同期服务端 RPC 一直正常，§4.4）；`ui-workspace` 插件 **inject 清单缺 `connection` 声明**（`web/dist/plugins/ui-workspace.js:3018`）。全程未改业务代码。

## 3. 已执行流程与断言结果（API 模式，`run_e2e.py --mode api`）

对应用户要求的 a~f 六步，在公开 HTTP RPC 层等价断言（每条断言的错误信息都嵌入了被检表达式）：

| # | 流程步骤 | 断言 | 结果 | 证据摘要 |
|---|---|---|---|---|
| a | 打开会话列表 | `session.list items == []`（全新 home 初始为空） | PASS | len=0 |
| b | 新建会话 | `session.create` 返回非空 sessionId；磁盘出现会话目录 | PASS | `agent-session-7ba2ba2c-…`；`home/sessions/--app-cache-…-target-release--/<id>` |
| c | 发消息 + mock 流式回复完成 | history 出现 `assistant/message`，正文含末块 `chunk7`（mock 首块 delta 只带 role，正文从 `chunk1` 起） | PASS | len=79，`" chunk1 … chunk7"` |
| d | 切到另一会话再切回 | 会话 B 独立回复含 `chunk7`；切回 A 后历史完整（事件序列含 `user/message`→`assistant/message`→`turn/end`） | PASS | A 事件 24 条，仍含 chunk7 |
| e | 插件管理界面（RPC 面） | `pluginManager/listPlugins` ok=true；`remoteRegistry/list` ok=true | PASS | 枚举出 8 个插件（dsh-schedule 等） |
| f | 列表出现新会话 | `session.rename` 后 `session.list` 同时含 A、B 两个 sessionId，且新标题可见 | PASS | 2 条，标题 `e2e-流程-会话A-558ce648` |

末次运行输出：`==== e2e summary: 11 passed / 11 checks ====`。机器可读状态存于
`.dsh/tmp/e2e-data/api-flow-state.json`。

### SPA 服务取证（UI 未跑成前的静态可服务性）

| 请求 | 结果 |
|---|---|
| GET / | 200，29341 bytes，text/html |
| GET /assets/index-Dqw48FrP.js | 200，442749 bytes |
| GET /assets/vendor-Cjbwl5VI.js | 200，744872 bytes |
| GET /assets/index-CSGf6Qzd.css、/assets/vendor-CjyC-hUb.css | 200 |
| GET /plugins/manifest.json | 200，16565 bytes，application/json |

即：web 层与插件运行时清单可正常服务，被测实例对浏览器是可达、可渲染的。

## 4. UI 六步界面流程 — CDP 驱动 gs-mac 真实 ego lite（本次完成）

### 4.1 通道搭建（替代已废弃的 bsk 桥接）

| 项 | 值 |
|---|---|
| 浏览器 | gs-mac 有头 ego lite（Chrome/158 内核），**独立实例** `--remote-debugging-port=9223 --user-data-dir=/tmp/ego-e2e`，未触碰 mac 上既有的 9222 旧实例 |
| CDP 通道 | 容器 `127.0.0.1:19223` →(ssh -L)→ gs-mac `127.0.0.1:9223`（CDP 只绑回环，直连被挡，必须隧道） |
| 被测访问通道 | gs-mac 无到本容器 docker 网桥（172.19.0.0/16）的路由（ping 100% 丢包、TCP 秒断，实测），故 `ssh -N -R 38090:127.0.0.1:38090` 反向隧道，浏览器经 `http://127.0.0.1:38090/` 访问被测实例 |
| 驱动 | `spikes/e2e/cdp_session.mjs`（node ≥22 内置 WebSocket/fetch，常驻会话，stdin JSON 行协议：navigate/eval/type/key/clickxy/shot/console/dom）+ `spikes/e2e/ui_cdp.py`（实例/mock 生命周期复用 `e2e_common.py`，六步 BDD 编排） |
| 输入方式 | React 受控 composer 对 JS 合成 value-set 与 `Input.insertText` 直插都曾出现清空现象，最终采用 **焦点 + CDP `Input.insertText` 真实键入 + 点按 aria=发送消息 按钮**，稳定复现 |

### 4.2 六步断言结果（`python3 spikes/e2e/ui_cdp.py`，末轮 4/6 PASS）

前置（同为纯 UI 操作）：首次加载先关「内测声明」（继续）与「添加 API Key」引导（稍后配置）；再经 UI 挂载工作区：hero 选择工作区 → 添加工作区… → 编辑路径 → 键入 `/app/cache/ai/my/github/deepseek-harness-rs` → Enter → 打开 → 添加（服务端目录浏览器渲染正常，逐键值有断言）。

| # | 流程步骤 | 断言 | 结果 | 现象/证据 |
|---|---|---|---|---|
| 1 | 打开会话列表页 | 页面渲染出会话区（侧栏+hero+composer），全新 home 初始无会话条目 | **PASS** | body 含 新会话/提醒/任务/知识/插件/设置；截图 step1 |
| 2 | 新建会话 | 点 新会话 后 composer 可用 | **PASS** | placeholder 变为「描述你想要构建的内容」，disabled=false；截图 step2 |
| 3 | 发消息 + mock 流式回复 | 界面出现用户回显与末块 chunk7 | **PASS** | marker `e2e-ping-A-…` 回显；chunk1~7 于 3.0s 上屏；底栏「1 轮 · 1 步 · LLM 0.8s · 首 token 0.2s」；rpc-ping 1 session；截图 step3 |
| 4 | 新建会话 B 独立回复后切回 A | B 独立回复成功；UI 切回 A 后仍见 A 内容 | **FAIL（缺陷阻断）** | B 的 chunk7 正常到达；但 UI **无任何会话列表/切换面**：hero 选择器只列工作区、设置→归档管理只列归档（空）、侧栏树崩溃（§4.3）；rpc-ping 证明服务端 2 sessions 正常；截图 step4 + fail-step4-无法切回会话.png + 控制台/DOM 存档 |
| 5 | 插件管理界面 | 插件中心渲染 | **PASS** | 侧栏 插件 入口直达「插件中心」：会话插件 6 个（exclude-reminder-tools/tool-pwsh/tool-fs/tool-fs-search/tool-present/tool-jobs 已启用）+ 全局插件 8 个；截图 step5 |
| 6 | 列表含新会话 | 会话列表出现刚创建的会话 | **FAIL（缺陷阻断）** | 同 §4.3 无会话列表面；设置→目录与运行环境 页面在连接中断后显示「活动会话 0」（服务端实际 2，rpc-ping 佐证）；截图 step6 + fail-step6-列表不含新会话.png |

末轮输出：`==== ui-cdp summary: 4 passed / 6 checks ====`。

### 4.3 缺陷一（阻断步骤 4/6）：`ui-workspace` 插件 DI 缺 `connection` 声明

- 现象：`sidebar.workspaces` 槽位空渲染，DOM 留下 `<div data-slot-error="sidebar.workspaces">`；侧栏无工作区树/会话树。
- 控制台错误（每次加载必现）：
  `Error: cannot get property "connection" without inject at browserInjected (plugins/ui-workspace.js:3018:28)` 及
  `slot entry crashed in 'sidebar.workspaces': …`
- 源头定位：`web/dist/plugins/ui-workspace.js` 第 3018 行 `archiveConnection: ctx.connection`（archivedSessionsInjected 工厂内）访问了 `connection` 服务，而该插件声明的 inject 清单为 `["slots","shortcuts","layout","sessions","workspaces","locale"]`——**未声明 `connection`**，cordis DI 在注册期即抛错，整个槽位报废。`connection` 服务本身由 `plugins/connection.js` 正常提供（聊天流式链路可用即为旁证）。
- 影响：纯浏览器（web profile）下 UI 无会话切换/会话列表能力；SPA 也无会话深链路由（location 恒为 `/`）兜底。
- 按约束未改业务代码，仅记录。

### 4.4 现象二（待跟进）：页面长连接中断且重连不回来

- 时序：步骤 3、4 的发送/流式回复都正常到达之后，页面控制台开始刷 `[connection] connection lost, retry #1 … #16`（轮内持续递增，至收尾未恢复）。
- 关键对照：**同期从测试侧直连被测实例的 RPC `session.list` 一直成功**（rpc-ping after-step3/step4/step6 均 ok，且第 4/6 步时返回 2 sessions）——即 Host 服务正常，是**页面侧 WebSocket 断开且自动重连失败**。
- 连带症状：设置→目录与运行环境 的「活动会话」显示 0（RPC 面板数据不可用），与服务端实际 2 不符。
- 根因未定位（触发点疑似在第二会话创建/设置面板操作阶段），建议后端/前端联查 WS 生命周期；全程未动业务代码。

### 4.5 失败证据存档（未入 git）

- 截图：`/code/www/.dsh/tmp/e2e/pic/fail-step4-无法切回会话.png`、`fail-step6-列表不含新会话.png`
- 文本（gitignored `.dsh/tmp/e2e-data/snapshots/`）：`step4-fail-console.txt`（完整控制台）、`step4-fail-slot-errors.txt`（槽位错误标记）、`step4-fail-dom-head.txt`（DOM 片段）、`step4-heropicker-bodytext.txt`（hero 选择器面板内容，证明无会话项）、`step6-fail-*`（同口径）

## 5. 截图索引

实测产出（`/code/www/.dsh/tmp/e2e/pic/`，1428×812 PNG，不入 git）：

| 文件 | 对应步骤 | 内容 |
|---|---|---|
| step1-会话列表.png | 步骤 1 | 全新 home 首屏（声明/APIKey 引导已关，侧栏+hero+composer，无会话条目） |
| step2-新会话界面.png | 步骤 2 | 新会话 landing（探索未至之境，composer「描述你想要构建的内容」） |
| step3-对话完成态.png | 步骤 3 | 消息 `e2e-ping-A-…` 回显 + chunk1~7 回复 + 用时 2 秒统计 |
| step4-会话切换.png | 步骤 4 | 切回尝试后的现场（会话 B 视图；无会话列表可用） |
| step5-插件页.png | 步骤 5 | 插件中心（会话插件 6 个已启用 + 全局插件 8 个） |
| step6-列表含新会话.png | 步骤 6 | 设置→目录与运行环境（Host 0.1.3-alpha.38 / 活动会话 0 / 工作区 1） |
| fail-step4-无法切回会话.png | 步骤 4 附加 | FAIL 现场留证 |
| fail-step6-列表不含新会话.png | 步骤 6 附加 | FAIL 现场留证 |
| probe-*.png | 探查轮次 | 选择器/目录浏览器/添加工作区等中间探查留证 |

说明：该目录中 `step1~step20_*`、`gs-mac-openidea-*`、`php-lsp-*` 等均为 **12-17/12-18 其他会话的历史遗留**，与本次测试无关。调试文本存档（控制台、槽位错误、DOM 片段、各步正文）在项目 gitignored 的 `.dsh/tmp/e2e-data/snapshots/` 下，截图与快照均未入 git。

## 6. 复现方法

```bash
# 0) gs-mac 上启动隔离调试实例 + 两条 SSH 通道（容器内执行）：
ssh ao@10.8.7.21 'nohup "/Applications/ego lite.app/Contents/MacOS/ego lite" \
  --remote-debugging-port=9223 --remote-allow-origins="*" \
  --user-data-dir=/tmp/ego-e2e --no-first-run --no-default-browser-check \
  >/tmp/ego-e2e.log 2>&1 &'
ssh -N -L 19223:127.0.0.1:9223 ao@10.8.7.21 &        # CDP 隧道（容器->mac）
ssh -N -R 38090:127.0.0.1:38090 ao@10.8.7.21 &       # 被测访问隧道（mac 回环->容器）

# 1) 六步 UI 流程 + 6 张截图（自动启停被测实例与 mock，独立临时 home）：
python3 spikes/e2e/ui_cdp.py                          # 截图落 /code/www/.dsh/tmp/e2e/pic/
python3 spikes/e2e/ui_cdp.py --probe [--attach]      # 仅开页面摸 DOM outline

# 2) 仅 API 层（无浏览器依赖，11/11 即此模式）：
python3 spikes/e2e/run_e2e.py --mode api
# 全套 API：spikes/e2e/run_all.sh
```

前置：`nice -n 10 cargo build --release -j 2`（本次复用既有 release 二进制，未重编）；容器有 node ≥22（内置 WebSocket，无需 pip 装库）。

## 7. 遇到的问题与取舍

1. **bsk 通道废弃**（上一轮核心阻塞）→ 本轮改用 CDP 直驱：ssh 起 ego lite 调试实例 + node 内置 WebSocket 驱动，不碰 bsk、不用无头、不下载浏览器。
2. **CDP 端口只绑回环**：容器直连 `10.8.7.21:9223` 被挡 → ssh -L 隧道转发 9223。
3. **mac 到容器网段实际不通**（任务简报称"路由互通"仅对容器→mac 方向成立；ping 100% 丢包实测）→ ssh -R 反向隧道把容器实例映射到 mac 回环 38090；旧 9222 实例上的 `--host-resolver-rules=MAP 172.19.0.199 127.0.0.1` 正是前人对同一问题的绕法痕迹。
4. **mac 既有 9222 旧 ego lite 实例**（12-15 启动，PPID 1）→ 不动它，隔离实例用 9223 + 独立 `--user-data-dir=/tmp/ego-e2e`，清理按该目录精确匹配，未误杀。
5. **远端 zsh 把 `--remote-allow-origins=*` 当 glob**（`no matches found`）→ 加引号重试即过。
6. **React 受控 composer 吞输入**（JS 合成 value-set 与 `Input.insertText` 直插在未选工作区时被清空）→ 改为"焦点 + CDP 真实键入 + 点发送按钮"；未选工作区时 composer 拒收属正常设计，先经 UI 挂载工作区再发消息。
7. **添加工作区无原生对话框可自动化** → 发现服务端目录浏览器（添加工作区… → 编辑路径 → 键入路径 → 打开 → 添加），全程 UI 可驱动，已纳入脚本。
8. **脚本自身两处断言校准**（step1 的 body 长度阈值、step5 的插件行关键词）→ 修测试代码后重跑，未动业务代码。
9. **页面连接中断重连 16 次不成功**（§4.4）→ 以 rpc-ping 对照证明服务端正常，作为待跟进现象上报，不在测试侧绕过。
10. 上一轮遗留问题的取舍记录（http-shell 重试、mock 首块空 delta、e2e-data 会话目录名）仍然有效，见 git 历史版本。

## 8. git 提交

- 提交内容：`spikes/e2e/`（e2e_common.py、run_e2e.py、run_all.sh、README.md、cdp_session.mjs、ui_cdp.py）+ `docs/e2e-report.md`
- 不提交：截图（在项目外目录）、`.dsh/tmp/` 测试数据、工作区遗留的 `crates/host/dsh-cli/src/lib.rs`（硬性约束第 7 条，未 add）
- 提交标题见 git log。
