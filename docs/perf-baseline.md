# 性能基线报告（六步计划第二步）

> 目标：为当前 Rust 项目建立可复现的性能基线，供第三步低风险优化与第四步冷读优化对照。
> 基准提交：`233ba78a`（bin 版本 0.1.3-alpha.38）；基准日期 2026-12-20。
> 全部脚本位于 [spikes/bench/](../spikes/bench/)，一键运行：`PORT_BASE=38080 bash spikes/bench/run_all.sh`。

## 1. 环境与口径

| 项 | 值 |
|---|---|
| 机器 | Docker Desktop VM（kernel 7.0.12-linuxkit） |
| CPU | nproc=11，cgroup 配额 `600000/100000` = **6 核** |
| 内存 | 总 8 GiB，基准时段可用约 2.9–3.3 GiB |
| 工具链 | rustc 1.97.1，release（`cargo build --release -j 2` 增量） |
| 数据目录 | `.dsh/tmp/bench-data/`（gitignore 内，未触碰 `/root/.dsh`） |
| 会话语料 | 经真实 HTTP API `session.create`+`session.rename` 生成，宿主自身写出的 V4 zstd 日志（头 + 标题事件，无消息正文；列表路径本就不读正文，见 §7 口径） |
| 探活判定 | `GET /` 返回 HTTP 200（curl 同口径）；RPC 类脚本另等 `POST /api/session.list` 可用（SPA fallback 会先于 API 路由表应答 200，见 §7） |
| 负载状态 | 500 档测量时系统 load 1 分钟均值 0.61（前序编译刚结束），2000 档与启动档为静默负载 |

## 2. 指标一：启动时间（进程启动 → HTTP 200）

每档 5 次独立进程，取 P50（`spikes/bench/results/startup-*.json`）：

| 数据档 | min | P50 | max | 就绪后 RSS |
|---|---|---|---|---|
| 空 home | 22.0 ms | **22.7 ms** | 65.4 ms | ~39.8 MB |
| 500 会话 | 53.7 ms | **64.4 ms** | 84.8 ms | ~47.5 MB |
| 2000 会话 | 146.7 ms | **158.1 ms** | 251.3 ms | ~70.6 MB |

启动时间随会话量近似线性增长（启动期扫描持久化目录发现会话）。

## 3. 指标二：会话列表速度（POST /api/session.list 客户端往返）

冷读 = 重启后首次调用（每档 3 个独立进程）；热读 = 同进程后续调用（21 次）。P50/P95：

| 数据档 | 冷 P50 | 冷 P95 | 热 P50 | 热 P95 | items 校验 |
|---|---|---|---|---|---|
| 500 | 58.7 ms | 464.8 ms* | 59.6 ms | 78.0 ms | 500 ✓ |
| 2000 | 301.3 ms | 1230.5 ms* | 275.2 ms | 351.1 ms | 2000 ✓ |

\* 冷 P95 被每组第一次冷样本主导（500 档 464.8 ms / 2000 档 1230.5 ms），即「本进程首次列表」含投影缓存冷启动一次性成本；第二、三次冷读已接近热读（500 档 58.2/58.7 ms，2000 档 259.7/301.3 ms）。

规模效应：2000 vs 500 ≈ 4.6–5.1 倍，近似线性；热读 P95 从 78 ms 涨到 351 ms，列表序列化/传输是主要增长项。

## 4. 指标三：内存使用（/proc VmRSS / VmHWM）

| 阶段 | 500 档 | 2000 档 |
|---|---|---|
| 启动后 RSS（启动基准 5 次最大值） | 47.5 MB | 70.6 MB |
| 列表基准：启动后稳定 RSS | 44.1 MB | 65.6 MB |
| 首次列表后 RSS | 53.5 MB | 79.6 MB |
| 进程峰值 RSS（VmHWM） | 61.3 MB | 104.3 MB |

宿主整体内存占用很小；2000 会话冷列表的投影缓存构建带来约 +14 MB 与 ~35 MB 峰值增量。

## 5. 指标四：插件加载时间（口径：不可外部分离）

`bench_plugin_load.py` 逐行时间戳捕获启动 stdout：**全部输出只有一行** `dsh web: <url>`（`results/plugin-load.json`）。Rust 移植版把 profile 插件栈的注册/组合放在单条启动路径内，无外部时序钩子、无逐插件日志，因此**插件组合时间无法在不改核心代码的前提下分离测量**，如实记录：

- 上界口径 = 启动包络：空 home P50 22.7 ms（含 CLI 解析、profile 组合、插件安装、web server 绑定、前端挂载）；
- 对照：`dsh-host` M6 组合（10 服务 + 4 组 invariant 伴生）在 PORTING.md 第 72 轮已有实测记录（exit 0 探针报告），本基线不重复内部分解。

## 6. 指标五：模型请求开销（本地 mock LLM，最小 SSE）

链路：`POST /api/session.prompt` → agent loop → openai-completions 适配器 → mock SSE（8 个 text-delta，服务端流耗时均值 0.2 ms）→ 持久化 → 轮询 `session.history` 见到 `assistant/message`。5 次：

| 项 | min | P50 | max |
|---|---|---|---|
| 端到端（prompt 发出 → 助理消息落库可见） | 38.0 ms | **47.1 ms** | 105.2 ms |
| mock 侧流式发送耗时（均值） | — | 0.2 ms | — |
| harness 侧开销（端到端均值 − mock 均值） | — | **≈58.9 ms** | — |

口径与局限（如实）：
- mock 无真实网络与推理时延，测得的是**协议组装 + 流式转发 + 事件持久化 + 轮询粒度**（10 ms）的合计，非真实模型时延；
- 每轮 prompt 还触发一次「首条消息起标题」的标题 LLM 请求（`session-title-first-prompt-llm`），也走同一条 mock 流水线，开销合计计入（mock 日志见 `results/model-overhead.json` 的 `mockRequests`）；
- 未测长上下文/大 token 量的转发吞吐（超出本步范围，建议第四步 fixture 化后补测）。

## 7. 测量中发现的两个真实行为（与官方实现对照时的注意点）

1. **两级就绪**：SPA fallback 先于 `/api` POST 路由表就绪，`GET /` 200 之后极短窗口内 POST 可能得到 405。基准脚本用 `wait_api_ready()` 显式等待 RPC 可用；launcher 若只用 HTTP 200 判就绪需注意。
2. **`llm-deepseek` 的 `keyless` 设置未生效**：`deepseek_settings::config()`（`crates/host/dsh-host/src/deepseek_settings.rs:92`）构建 `DeepSeekConfig` 时未映射 settings 中已存储的 `keyless` 字段（走 `..Default::default()`），导致匿名路由实际仍走 `DEEPSEEK_API_KEY` 凭据解析并报 `MISSING_CREDENTIAL`。基准用 `credentials.set` 写入假 key 绕过（mock 不校验 Authorization）。这是潜在修复项，但按约束本步不改核心代码。

## 8. 复现命令

```bash
export PATH=$PATH:/root/.cargo/bin
cd /app/cache/ai/my/github/deepseek-harness-rs
nice -n 10 cargo build --release -j 2

# 一键全量（约 10 分钟，含生成 500/2000 两档语料）
PORT_BASE=38080 bash spikes/bench/run_all.sh

# 分项示例
python3 spikes/bench/gen_sessions.py  --binary target/release/dsh \
  --home .dsh/tmp/bench-data/home-2000 --count 2000 --port 38083
python3 spikes/bench/bench_list.py    --binary target/release/dsh \
  --home .dsh/tmp/bench-data/home-2000 --label 2000 --port 38084 \
  --cold-runs 3 --warm-runs 21 --out spikes/bench/results/list-2000.json
python3 spikes/bench/bench_startup.py --binary target/release/dsh \
  --home .dsh/tmp/bench-data/home-empty --label empty --runs 5 \
  --port 38085 --out spikes/bench/results/startup-empty.json
python3 spikes/bench/bench_model.py   --binary target/release/dsh \
  --home .dsh/tmp/bench-data/home-model --port 38089 --mock-port 38090 \
  --runs 5 --out spikes/bench/results/model-overhead.json
python3 spikes/bench/summarize.py --results spikes/bench/results \
  --out spikes/bench/results/summary.json --csv spikes/bench/results/summary.csv
```

原始数据：`spikes/bench/results/*.json`（含逐次样本）、`summary.json`、`summary.csv`。

## 9. 给第三/四步的对照基点

- 列表冷读首样本的一次性成本（465 ms @500 / 1231 ms @2000）与热读 P95 随规模的增长（78→351 ms）是投影缓存命中路径的直接优化目标；
- 启动期 2000 会话 +135 ms 的目录扫描是「冷读只读头帧/跳过流式 token」类优化的目标（计划第四步）；
- mock 流式转发端到端 ≈59 ms 的 harness 侧开销可作为 WS 传输与事件管线优化的基点（计划第三步）。

---

# 第四步会话系统：列表冷读优化前后对比（2026-12-20）

改动（`43f42ac3`）：JSONL 持久层列表 header 复用（官方 dsh-v0.2.3-alpha.1
`4fb2e4d4fd` listedHeaders 对齐）+ 编码检查遍历结果复用（`0601f94e2d` 等价）+
列表内每文件单次读 + 每行 `yield_now`（上游 v0.2.1 语义）。机制级量化见
[session-v4-conformance.md](session-v4-conformance.md) §6/§10（冷读 header 解压
次数：冷 = 每文件 1 次、热 = 0、单文件失效 = 1）。

## 1. 测量口径（同窗交替 A/B）

- 两个二进制仅相差第四步两个提交（`37b9b636`+`43f42ac3` vs 基点 `16ace847`），
  同一静载窗口（load ≈ 0.7–1.0）**交替**运行，排除时段性负载漂移；
  500 档 3 轮/侧、2000 档 2 轮/侧，每轮 5 次冷读 + 10 次热读，合并取中位数。
- 语料与探测与第二步基线同口径：`PORT_BASE=38084/38085`、`nice -n 10`、
  `wait_api_ready`（RPC 就绪而非 SPA 200）、语料 `.dsh/tmp/bench-data/home-{500,2000}`。
- 实测注意：bench 的 boot 以**二进制所在目录**为 cwd 解析 SPA 静态资源
  （`web/dist`），把二进制拷到 `/tmp` 直跑会让所有静态请求 400（`GET /` 非 200
  → 探活超时）；本轮用 `/tmp/bench-release/{dsh-baseline,dsh-after}` +
  `web/dist` 同构符号链接解决。此外 boot 失败留下的残留进程会占住 home 的
  `.runtime.lock` 与全部会话写锁，复测前必须清理。

## 2. 结果（客户端观测 POST /api/session.list 往返）

| 档 | 指标 | 基线（16ace847） | 第四步（43f42ac3） | Δ |
|---|---|---|---|---|
| 500（n=15） | 冷读 P50 | 61.8 ms | **56.6 ms** | −8.4% |
| 500 | 冷读 min | 56.0 ms | 51.3 ms | −8.4% |
| 500 | 热读 P50 | 60.0 ms | 56.0 ms | −6.7% |
| 2000（n=10） | 冷读 P50 | 240.2 ms | **233.5 ms** | −2.8% |
| 2000 | 冷读 min | 217.8 ms | 210.1 ms | −3.5% |
| 2000 | 热读 P50 | 244.5 ms | 234.1 ms | −4.3% |

原始样本：`spikes/bench/results/step4/*.json`（`x-<variant>-<档>-r<N>.json` 为
同窗交替轮；`*-quiet.json` 为静载单轮）。

## 3. 归因与如实说明

- 本仓库语料为「header + 标题事件」的小会话（2 帧/文件）。`session.list` 的
  冷读成本主要在**每会话投影读取**（`read_list_metadata` 全量解压 +
  `visit_nonpacked_events` 再解压 + `cold_list_snapshot` 折叠），列表 header 复用
  只削减 listing 自身的每文件开销（冷读省 1 次/文件的 header 打开+解压，
  热读省全部），故端到端收益为个位数百分比，而非上游 `4fb2e4d4fd` 的
  450ms→≈0——该上游场景是 @ 引用菜单的**纯重复列表查询**，本实现的同链路
  已由投影缓存（`cached_list_snapshot`）把重复列表变成缓存命中，两者叠加后
  重复列表近似免读的目标一致。
- 结构性收益由 fixture 级测试锁定（`listing_header_reuse_quantified…`）：
  冷读 header 解压次数 = 文件数、热读 = 0、单文件失效 = 1，不随时段噪声漂移。
- 每行 `yield_now` 为公平调度语义对齐（上游 v0.2.1），单请求串行的 bench
  无法体现，不计量。
- 时段噪声教训（如实记录）：构建刚结束的窗口（load ≥ 1.9）测得的冷读
  P50 可比静载窗口差 15–30%（首轮 after 就被误判为回退），A/B 必须同窗交替。
