# spikes/e2e — e2e 界面自动化（deepseek-harness-rs web profile）

被测对象：`target/release/dsh web --port <p>`（Rust 版 DSH，web/dist 走
`target/release/web/dist -> web/dist` 符号链接）。测试数据只落在
gitignored 的 `.dsh/tmp/e2e-data/`；截图只落在
`/code/www/.dsh/tmp/e2e/pic/`（绝不进项目目录、不进 git）。

## 运行

```bash
# 0) 编译（限资源）
export PATH=$PATH:/root/.cargo/bin
nice -n 10 cargo build --release -j 2

# 1) 全流程（API 断言 + 有头浏览器 UI 流程）
spikes/e2e/run_all.sh

# 只要 API 层（无浏览器依赖）
spikes/e2e/run_e2e.py --mode api

# 只要浏览器 UI 流程；浏览器未连接时最多等 5 分钟再判阻塞
spikes/e2e/run_e2e.py --mode ui --browser-wait-min 5

# CDP 通道（现行有效，2026-12-21 起）：六步 UI 流程 + 6 张截图
# 前置两条 SSH 隧道与 gs-mac 隔离调试实例，见 docs/e2e-report.md §6
spikes/e2e/ui_cdp.py
```

## 通道

- **api**：直接打公开 HTTP RPC（`POST /api/<method>` 旧信封 +
  `POST /api/<ns>/<method>` Typert Remote 信封），覆盖会话列表 → 新建 →
  mock 流式回复 → 会话切换/隔离 → pluginManager/remoteRegistry →
  列表含新会话，全部带断言。
- **ui（CDP，现行）**：`ui_cdp.py` + `cdp_session.mjs`（node ≥22 内置
  WebSocket）经 CDP 直驱 gs-mac 有头 ego lite **隔离实例**
  （`--remote-debugging-port=9223 --user-data-dir=/tmp/ego-e2e`，不碰
  mac 上既有实例）。CDP 只绑回环 → 走 `ssh -L 19223:127.0.0.1:9223`；
  gs-mac 无到容器 docker 网段的路由 → 被测页面走
  `ssh -R 38090:127.0.0.1:38090` 反向隧道。六步语义与 api 模式对齐，
  截图经 `Page.captureScreenshot` 直接落 `/code/www/.dsh/tmp/e2e/pic/`，
  输入用 CDP `Input.insertText` 真实键入（React 受控 composer 不吃合成
  value-set）。约束遵循：无头禁用、不下载浏览器、不动 bsk。
- **ui（bsk，已废弃留档）**：`run_e2e.py --mode ui` 保留旧 bsk 桥接实现
  （aria snapshot `@eN` ref 驱动 + base64 文本通道回传截图）。自
  2026-12-20 起该通道不可用（bsk daemon 无浏览器连接且无远程拉起通道），
  仅作历史参考，勿再投入。

## 浏览器在线前提

ego lite 浏览器开着且 browser-skill 扩展指向本 daemon（容器 52800，经
tcp-52801-container-proxy 对外 52801）。浏览器离线时 `--mode ui` 以
退出码 3 失败并打印 `bsk status` 证据，**不伪造截图**。

## 产物

- 断言结果：stdout（`[PASS]/[FAIL]` 行）+ 结尾 summary
- 截图：`/code/www/.dsh/tmp/e2e/pic/step*.png`、`fail-*.png`
- 调试存档（aria snapshot 等）：`.dsh/tmp/e2e-data/snapshots/`
- API 流程状态：`.dsh/tmp/e2e-data/api-flow-state.json`
- 报告：`docs/e2e-report.md`

stdlib only，无第三方依赖（与 spikes/bench、spikes/compat-tests 同约定）。
