# e2e 界面自动化测试报告 — deepseek-harness-rs（web profile）

- 执行角色：tester.e2e测试（无上下文 subagent）
- 执行时间：2026-12-20 18:57 ~ 19:45 UTC（本地 12-21 02:57 ~ 03:45 CST）
- 被测版本：`d79ec582` 工作树（含全部修复），release 编译 `nice -n 10 cargo build --release -j 2`，17m25s，exit 0
- 测试代码：`spikes/e2e/`（本报告与脚本入 git；截图不入 git、不入项目目录）

## 1. 环境与实例

| 项 | 值 |
|---|---|
| 被测二进制 | `target/release/dsh`（web/dist 经 `target/release/web/dist -> web/dist` 符号链接） |
| 启动方式 | `dsh web --port 38090`，`DSH_HOME=.dsh/tmp/e2e-data/home`（gitignored，独立临时 home，未触碰 /root/.dsh） |
| 两级探活 | 先 GET / 至 HTTP 200，再 POST /api/session.list 至 RPC 就绪（复用 bench/compat 的 wait_api_ready 口径） |
| mock LLM | `spikes/bench/mock_llm_server.py --port 38091 --chunks 8 --chunk-delay-ms 100`，`settings.update` 配 `llm-deepseek` + `agent-default-model`，`"keyless": true` 匿名路由 |
| 浏览器通道 | browser-skill（bsk）CLI，位于 `browser-skill-server` 容器，经 http-shell 服务中继执行 |
| 截图目录 | `/code/www/.dsh/tmp/e2e/pic/`（绝对路径，项目外） |

## 2. 结论摘要

- **API 层全流程：11/11 断言全部通过**（会话列表 → 新建落盘 → mock 流式回复 → 会话切换/隔离 → 插件管理面 → 列表含新会话）。
- **UI 界面流程（6 步 + 6 张截图）：被浏览器通道阻塞，本次 0 张截图**。gs-mac 的 ego lite 有头浏览器未连接 bsk 守护进程，且无任何远程拉起通道（详见 §4）。按硬性约束第 8 条如实报告阻塞点，未伪造任何截图。
- 期间未发现业务代码缺陷；因浏览器不可达，界面层现象与控制台错误本次无法采集（非"无 bug"，是"不可目击"）。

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

## 4. UI 六步界面流程 — 浏览器阻塞详情（硬性约束第 8 条）

脚本已按 bsk 官方生命周期写好（session start → 每步 `--session <id>` → session stop），
采用 aria snapshot 的 `@eN` ref 驱动（不写死 CSS 选择器），每步：动作 → snapshot 存档 →
`bsk screenshot` → base64 经 http-shell 文本通道回传本地解码 → 存
`/code/www/.dsh/tmp/e2e/pic/`。失败路径会输出 `fail-*.png` 与明确错误。

**阻塞证据链（40 分钟内多次复查）：**

1. `bsk status`（容器内）：`daemon version 0.6.0` 正常运行，但 `browsers connected 0`、`active sessions 0`。
2. `bsk doctor`：`FAIL extension connected — 0 browsers connected`。
3. 守护进程日志（`/root/.bsk/daemon.log.*`）：仅有每 10 分钟 idle 退出+重启循环，**无任何扩展连接尝试**；历史上最后一次浏览器连接是 2026-12-18T05:55Z 的 Windows `edge`（id `ab869cf6`），ego lite 从未在日志中出现。
4. 远程拉起通道全部不可达：
   - 本容器 `ssh mac@192.168.137.2`（含 root/ao/admin/user）全部 `Permission denied (publickey)`（密钥未授权）；
   - http-shell 宿主机无 ssh 客户端（`can't execute 'ssh'`）；
   - 即无法在 gs-mac 上打开 ego lite 使扩展上线。
5. 代理容器 `tcp-52801-container-proxy-browser-skill-server` 存活（通道设施本身正常），阻塞在"浏览器端无人打开"。

**约束遵循**：未使用无头浏览器、未下载任何浏览器、未伪造截图。
`--mode ui` 按设计以 **退出码 3** 失败并内嵌 `bsk status` 证据文本。

## 5. 截图索引

计划截图（`/code/www/.dsh/tmp/e2e/pic/`，命名按中文语义要求）：

| 文件 | 状态 |
|---|---|
| step1-会话列表.png | 未产生 — 浏览器阻塞（§4） |
| step2-新会话界面.png | 未产生 — 同上 |
| step3-对话完成态.png | 未产生 — 同上 |
| step4-会话切换.png | 未产生 — 同上 |
| step5-插件页.png | 未产生 — 同上 |
| step6-列表含新会话.png | 未产生 — 同上 |

说明：该目录中现存文件均为 **12-17/12-18 其他会话的历史遗留**（gs-mac-openidea-*、php-lsp-*、step1~20 等），与本次测试无关，请勿当作本次产出。
调试文本存档（aria snapshot、API 状态）在项目 gitignored 的 `.dsh/tmp/e2e-data/` 下，截图与快照均未入 git。

## 6. 复现方法

```bash
# 浏览器上线后一条命令补齐全部 6 张截图：
python3 spikes/e2e/run_e2e.py --mode ui            # 截图落 /code/www/.dsh/tmp/e2e/pic/
# 仅 API 层（无浏览器依赖，本次 11/11 即此模式）：
python3 spikes/e2e/run_e2e.py --mode api
# 全套：spikes/e2e/run_all.sh
```

前置：`nice -n 10 cargo build --release -j 2`；ego lite 浏览器打开且 browser-skill 扩展指向本 daemon（容器 52800 / 对外 52801）。

## 7. 遇到的问题与取舍

1. **ego lite 不可达**（核心阻塞，§4）→ 取舍：API 层完整验证 + UI 脚本就绪待浏览器，不伪造截图。
2. **bsk 截图回传**：容器内 PNG 无法经 http-shell 直接传二进制 → 用 base64 文本段回传本地解码（脚本已实现）。
3. **http-shell 偶发空响应**（技能"执行案例-错误案例"已记录同类问题）→ `http_shell_run` 加 3 次退避重试。
4. **测试脚本自身两处断言写错**（mock 首块 delta 内容为空导致 `chunk0` 不在正文；listPlugins 的 value 是数组不是对象）→ 已修测试代码，未动业务代码（符合"e2e 全程禁止动代码"约束）。
5. **e2e-data 下的会话目录名**：`home/sessions/--app-cache-…-target-release--/<id>` 表明会话按工作目录哈希分组，属正常实现细节，记录备查。

## 8. git 提交

- 提交内容：`spikes/e2e/`（e2e_common.py、run_e2e.py、run_all.sh、README.md）+ `docs/e2e-report.md`
- 不提交：截图（在项目外目录）、`.dsh/tmp/` 测试数据、工作区遗留的 `crates/host/dsh-cli/src/lib.rs`（硬性约束第 7 条，未 add）
- 提交标题见 git log。
