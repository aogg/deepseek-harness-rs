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
```

## 两个通道

- **api**：直接打公开 HTTP RPC（`POST /api/<method>` 旧信封 +
  `POST /api/<ns>/<method>` Typert Remote 信封），覆盖会话列表 → 新建 →
  mock 流式回复 → 会话切换/隔离 → pluginManager/remoteRegistry →
  列表含新会话，全部带断言。
- **ui**：gs-mac 的 **ego lite 有头浏览器**（约束：禁无头、禁下载浏览器）。
  bsk CLI 只存在于 browser-skill-server 容器内，脚本经 http-shell 服务把
  `docker exec browser-skill-server bsk ...` 命令送进去执行；aria snapshot
  驱动（`@eN` ref 定位，不写死 CSS），每步 `bsk screenshot` 后用 base64 经
  同一文本通道带回本地解码保存。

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
