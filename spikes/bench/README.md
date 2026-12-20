# spikes/bench — 性能测试基线（六步计划第二步）

可重复运行的测量脚本，全部只依赖 python3 标准库 + 仓库自身的 release 二进制。

## 前置

```bash
export PATH=$PATH:/root/.cargo/bin
cd /app/cache/ai/my/github/deepseek-harness-rs
nice -n 10 cargo build --release -j 2
```

## 一键全量

```bash
PORT_BASE=38080 bash spikes/bench/run_all.sh
```

产物：`spikes/bench/results/*.json`、`summary.json`、`summary.csv`；测试会话数据在
`.dsh/tmp/bench-data/`（已 gitignore，绝不触碰 /root/.dsh 真实数据）。

## 分项

| 脚本 | 指标 | 说明 |
|---|---|---|
| `gen_sessions.py` | （数据构造） | 经真实 HTTP API `session.create`+`session.rename` 生成 N 条会话；每批 200 条后重启宿主，控制驻留内存 |
| `bench_startup.py` | 1 启动时间 | 进程启动 → `GET /` 返回 200（curl 同口径探活）；每档 5 次 |
| `bench_list.py` | 2 会话列表 | 冷读=重启后首次 `POST /api/session.list`；热读=同进程后续调用；P50/P95 |
| `bench_list.py`（附带） | 3 内存 | `/proc/<pid>/status` 的 VmRSS（启动稳定值/列表后）与 VmHWM（峰值） |
| `bench_plugin_load.py` | 4 插件加载 | 逐行时间戳捕获启动 stdout；插件组合无外部隔离钩子，如实记录口径 |
| `bench_model.py` + `mock_llm_server.py` | 5 模型请求开销 | 本地 mock LLM（最小 SSE 流式），`session.prompt` → 协议组装/流式转发/持久化 → `session.history` 出现助理消息 |
| `summarize.py` | 汇总 | 生成 `summary.json` / `summary.csv` |

## 口径要点

- 列表延迟按客户端观测的 HTTP 往返计（与网页前端同一路径）。
- 冷读按「进程重启后首次调用」取 3 个独立进程样本；热读 21 次。
- 会话数据为「头 + 标题事件」的真实 V4 日志（由宿主自身写出，非手造文件）；
  列表路径本就不读消息正文，与真实语料的差异见 docs/perf-baseline.md。
- mock LLM 不含真实网络与模型推理时延，测的是协议组装/流式转发端到端开销。
