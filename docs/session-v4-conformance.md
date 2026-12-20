# 会话 V4 存储格式一致性（对照官方 dsh-v0.2.3-alpha.4）

- 日期：2026-12-20（第四步 4.1）
- 依据：官方 worktree `/code/www/tmp/dsh-verify/dsh-v0.2.3-alpha.4` 的
  `packages/session/session-persistence-jsonl`（zstd.ts / format.ts / index.ts）、
  `packages/session/session-format*`（codec 链）、`packages/core/session`
  （known-event-types / chunk-rows 历史）；Rust 侧 `crates/core/session`（format_v4、
  chunk_rows、known_event_types）与 `crates/session/session-persistence-jsonl`。
- fixture：`crates/session/session-persistence-jsonl/tests/fixtures/official-v4/`
  （按官方编码规则构造，见下「fixture 清单」）；一致性测试
  `crates/session/session-persistence-jsonl/tests/official_v4_conformance.rs`
  （`cargo test -p dsh-session-persistence-jsonl --test official_v4_conformance`）。
- 结论标记：✅ 等价｜🟠 有差异但行为可接受｜✗ 曾不兼容 → 本步已修复。

## 0. 关键背景：官方各代的物理行形态

官方 V4 文件里**没有**物理打包行。历史脉络（官方 git 考古）：

- `4ff496c65c`（旧版）：JSONL 写侧默认打包连续 assistant 增量为
  `text-chunks` / `reasoning-chunks` / `tool-call-chunks` 物理行（v0/v1 文件形态）。
- `f99b06eaed`「embed assistant streams in format v2」：v2 起流改为**内嵌**在
  `assistant/message.data.stream`（原始 `chunk` 记录 + 紧凑
  `text-chunks`/`reasoning-chunks`/`tool-call-chunks` 记录），物理层回归每事件一行。
- 因此「连续 assistant/chunk 增量打包」在 V4 语境下出现在**两处**：
  1. 历史 v0/v1 代的物理行（读侧仍需展开）；
  2. V2+ 的 `assistant/message.data.stream` 内嵌紧凑记录（读侧按需展开）。

Rust 对应物：物理打包行 = `dsh_session::chunk_rows`（`decode_storage_record` /
`pack_chunk_runs`，MIN_RUN=3 与官方一致）；内嵌流 = 通用 JSON 透传（`data` 无损）。

## 1. 物理容器等价性（zstd 多帧拼接）

| 机制 | 官方 | Rust | fixture 验证 | 结论 |
|---|---|---|---|---|
| 容器 = 独立可解码 zstd 帧拼接 | `compressZstdFrame`（checksum 开） | `compress_zstd_frame`（checksum 开 + pledged src size） | 全部 zstd fixture | ✅ |
| 首帧 = 恰好一行 header 记录 | `assertZstdHeaderFrame` | `assert_zstd_header_frame` / `decode_zstd_header_line` | 全部 zstd fixture | ✅ |
| 事件帧 = `eventLines + "\n"` 每批一帧 | append 一次一帧 | `encode_event_batch` / `native_writer::event_batch` 每批一帧 | v4-multiframe-batched（3 帧） | ✅ |
| 结构扫描不解压块 | `scanZstdFrames`（magic/descriptor/block header/checksum 遍历） | `scan_zstd_frames` 逐行移植 | 全部 fixture + torn | ✅ |
| 撕裂尾帧定位与恢复 | `tornStart` + `ZSTD_e_flush` 前缀恢复 | `torn_start` + `decompress_zstd_prefix` | v4-torn-tail（恢复行数 = 前缀完整行数） | ✅ |
| 冷读只读首帧（有界） | `readFirstZstdLine`（8KiB 逐块） | `read_authority_header`（单帧 single_frame，256KiB 界 + window log 21） | header 冷读测试（read_snapshot 路径） | ✅ |
| 明文 `.jsonl` 变体 | compression none | `JsonlCompression::None` | v4-minimal-session-plain | ✅ |
| 代际文件名 | `session[.vN].jsonl[.zstd]` 规范名 | `filename()` 同规则（版本>4 拒绝） | 隐含于全部 fixture 布局 | ✅ |

## 2. V4 header 字段等价性

| 字段 | 官方 α.4 | Rust 修复前 | Rust 修复后（现状） |
|---|---|---|---|
| `type:"session"`,`version:4`,`id`,`createdAt`,`isSeeded`,`delegationDepth` 必需 | ✓ | ✅ | ✅ |
| `cwd`（绝对路径）可选 | ✓ | ✅ | ✅ |
| `parentSession` 可选 | ✓ | ✅ | ✅ |
| `agentPreset` 可选 | ✓ | ✅ | ✅ |
| `origin:"subagent"` 可选 | ✓ | ✅ | ✅ |
| `origin:"side"` 可选（α.4 `splitSideOrigin` 新增） | ✓ | ✗ `Session origin must be subagent`（V4 header 拒绝 → 列表整体报错） | ✅ 已修（wire.rs + types.rs 接受 side；origin 非 subagent 的会话按非子代理语义流转） |
| `seedLength` V4 禁止（精确继承数在 `session/end-seed`） | 拒绝 | ✅ 拒绝 | ✅ 拒绝（负向对照锁定） |
| 未知 header 字段 | 拒绝 | ✅ 拒绝 | ✅ 拒绝 |
| seeded 会话的继承标记校验（marker seq == cut） | ✓ | ✅ | ✅（v4-seeded fixture：cut=8） |

## 3. 事件信封等价性

| 信封 | 官方 | Rust | fixture 验证 | 结论 |
|---|---|---|---|---|
| `type`,`seq`,`time`,`data` 必需；`time` 允许负安全整数 | ✓ | `envelope()` 同规则（signed） | 常规 fixture | ✅ |
| `ignorable:true` 可选（未知类型的兼容通道） | ✓ | ✓（ignorable 未知件透传保留） | v4-multiframe-batched 的 `future/plugin-event` | ✅ |
| 未知类型且非 ignorable → 拒绝代 | ✓ | ✓ 硬拒绝（先于 recoverable 抑制，官方同序） | 负向对照 | ✅ |
| `sourceEventSeqs` 数字数组或 `[start,end]` 范围编码；严格递增、先于本行、唯一 | ✓ `encodeSeqRanges`/`decodeSeqRanges` | `decode_refs` 同规则（范围展开） | v4-source-refs-replace（`[[2,2]]` → `[2]`） | ✅ |
| `surfaceOp:"append"` | surface 事件必需 | ✓ | 全部常规 fixture | ✅ |
| `surfaceOp:{op:"replace",startSeq,endSeq}` + 引用覆盖被遮蔽节点 | ✓ | ✓（fold_surface 同规则） | v4-source-refs-replace | ✅ |
| seq 稠密（0 起连续） | ✓ | ✓（strict 模式拒绝空洞） | 负向对照 | ✅ |
| V4 关系校验（turn/step/tool/retry/compaction/… 生命周期） | `assertReleasedV4Relationships` | `V4Validator`（scheduledRetries/retryChains 索引化已对齐 91efa0b919） | fixture 全部通过 strict 扫描 + validator | ✅ |

## 4. 事件类型词汇矩阵（读侧接受度）

官方 α.4 `KNOWN_SESSION_EVENT_TYPES` 共 65 类。Rust 修复前缺 6 类官方类型
（非 ignorable 行会拒绝整份日志），修复后 **84 类 = 官方 65 类 ∪ Rust 扩展 19 类**，
官方词汇全覆盖：

| 分类 | 事件类型 | Rust 读 |
|---|---|---|
| 本就共通（59 类） | user/message、assistant/message、assistant/attempt、system/message、developer/message、tool/call、tool/result、turn/start、turn/end、step/start、step/end、request/header、request/context、session/title、session/title-llm-request、session/end-seed、model/selection、llm/retry、llm/retry-started、todo/write、compaction/*、approval/*、hook/*、team/*（部分）、subagent/*、tool-workflow/*、tool/ptc-dispatch(-start)、web/deepseek-search-llm-request、workspace/changes、schedule/change、image/offload、feedback/*、goal/change、plan/mode、permission/preset、sandbox/mode、agent-preset/selected、agent/inbox/spliced、command/run、command/done、deliverables/presented、session-log-deepseek/delivery-accepted 等 | ✅ |
| ✗→✅ 本步补入（6 类，官方 α.4 在用） | `action-cards/decision`、`job/registered`、`job/settled`、`team/mode`、`working-directory/change`、`workspace-root/change` | ✅（v4-official-vocab fixture：required + ignorable 混合全通过） |
| Rust 扩展（19 类，官方 α.4 没有） | assistant/chunk、compaction/error|recovery|retry、computer-use/activity、execution/ultra-*、permission/options、request/phase、sandbox/roots-revoked、team/config、team/message/cancelled、terminal/permissions-revoked、tool/code-dispatch(-start)、tools/discovery、web/hosted-search-request | Rust 写/读自有（官方日志不含） |

词汇按代分流：V4 读路径用 `format_v4` 的 RELEASED∪RUST_ADDITIONS，
持久化/导入门用 `KNOWN_SESSION_EVENT_TYPES`——两处已同步补齐。

## 5. 物理与内嵌打包行等价性（text-chunks / reasoning-chunks / tool-call-chunks）

| 形态 | 出现位置 | 官方读语义 | Rust 现状 | 结论 |
|---|---|---|---|---|
| 物理打包行 `{type,seq0,time0,data{turn,step,index,dt,texts\|args,id,name?}}` | v0/v1 历史 | `decodePackedRun` → `expandAssistantChunkRun`（seq=seq0+i、time=time0+Σdt、三种 delta 形状） | `decode_storage_record` → 同语义展开 | ✅（v3-packed-rows fixture：3+1+2 成员逐项断言） |
| 内嵌流原始记录 `{type:"chunk",time,chunk}` | V2+ `assistant/message.data.stream` | 原样透传 | JSON 透传（fixture 断言 2 条 chunk 记录无损） | ✅ |
| 内嵌流紧凑记录 `{type:"text-chunks",time0,index,dt,texts}`（无 seq0/turn/step） | V2+ 迁移产物 | `expandAssistantStream` 按需展开 | 透传；Rust 历史读取/折叠按记录类型处理 | 🟠（存储层等价；展开属会话历史读路径，已由 Rust stream 读取逻辑覆盖） |
| 写侧打包 | — | v2 起官方写侧**不再**物理打包 | Rust 现有写侧与官方一致：V4 走 `native_writer` 每事件一行；物理打包仅用于 Rust 旧代（v0/v3）物化路径（`event_lines(pack_chunks)`），官方在对应历史代同样打包 | ✅（本步不改写侧格式） |

## 6. 冷读语义（4.2 已实现，量化见 §10 与 perf-baseline.md 第四步节）

| 机制 | 官方 | Rust 现状 |
|---|---|---|
| 列表冷读只读首帧 | `readFirstZstdLine`（`scanZstdFrames(content,1)`） | `read_authority_header` 等价实现（fixture 验证经 `read_snapshot`/`list`） |
| 列表跳过流式 token 折叠 | 列表投影仅折叠 title/model/list-state/token-usage/subtask 时序 | `session-projection-cache::cold_list_snapshot` + `LIST_PROJECTION_KEYS` 已实现（v0.2.3 机制），`read_list_metadata` 用 `visit_zstd_frame_tail(capacity=1)` 只取每帧行尾 |
| header 复用（4fb2e4d4fd：4000 会话 @引用 450ms→近免读） | `listedHeaders` 按 stat revision 记忆 | ✅ 已补齐：`JsonlSessionPersistence.listed_headers` 按会话目录缓存 `discover_generation_once` 的结果，代际文件集合 + 逐文件 stat revision 全部未变即复用（零解压）；每轮列表产出新映射整体替换（删除的会话条目随之丢弃） |
| 首次 listing 复用根目录编码检查遍历（0601f94e2d） | `checkRootEncoding` 共享遍历 | ✅ 已补齐（实现差异如实记录）：Rust 的编码检查本就做完整代际发现，现改用 `discover_generation_once`（每文件 header 只读一次）并把按 revision 守卫的结果写入 `listed_headers`，首个列表按 revision 复用，不再重复解压——目录遍历（readdir+stat）仍重走一遍，header 解压只发生一次 |
| 列表内单文件重复读 | 无（官方本就单读） | ✅ 已消除：旧 `discover_generation` 对首个文件读两次（identity + select_generation 全量重读），新路径每文件恰好一次 |
| 列表让出（v0.2.1 每行 yield 语义） | — | ✅ 已补齐：`list_artifacts` 每处理完一个会话目录（一行）`tokio::task::yield_now().await` |
| 冷读量化接口 | — | 新增 `take_header_read_stats()`（authority-header 解压次数 + 解压字节数，读即清零）；fixture 级量化测试锁定 cold=N / warm=0 / 单文件失效=1 |

## 7. 本步发现的读侧缺陷与修复（全部带回归测试）

1. **`origin:"side"` 的 V4 header 被拒**（官方 α.4 合法值）：整份列表会因单个
   side 会话报错失败。修复：`crates/core/session/src/format_v4/wire.rs`
   （`validate_header`）与 `crates/core/session/src/types.rs`
   （`validate_session_header`）接受 `subagent|side`；非 side/subagent 仍拒绝。
   回归：`v4-origin-side` fixture 的 header 冷读 / 列表可见断言 + 负向对照
   （`origin:"bogus"` 仍拒绝）。
2. **官方词汇缺 6 类**：官方 harness 写出的含 `job/registered` 等必需事件的
   日志整份被拒。修复：`format_v4/transform.rs` 的 RELEASED 与
   `known_event_types.rs` 同步补入。回归：`v4-official-vocab` fixture
   （required+ignorable 混合）全量可读。

## 8. fixture 清单与复现

| 用例（tests/fixtures/official-v4/<case>/） | 内容 | 覆盖 |
|---|---|---|
| v4-minimal-session | 最简 V4 header 键集 + 单事件帧 8 事件（完整 turn 生命周期、内嵌 2 条 chunk 流） | 最小可读性、关系校验 |
| v4-minimal-session-plain | 同体明文（session.v4.jsonl） | compression none |
| v4-multiframe-batched | 完整 header（cwd/parent/origin/agentPreset/depth=1）+ 3 帧分批 + session/title + ignorable 未知识件 | 多帧、可选 header 全字段、兼容通道 |
| v4-origin-side | header `origin:"side"` | 修复回归 |
| v4-seeded | isSeeded=true + `session/end-seed{inherited:true}` cut=8 | 继承语义 |
| v4-source-refs-replace | `sourceEventSeqs:[[2,2]]` 范围编码 + `surfaceOp replace` | 引用解码、表面替换 |
| v4-official-vocab | 官方独有 6 类事件（3 required + 3 ignorable） | 词汇修复回归 |
| v4-torn-tail | 末帧截断（撕 3 字节） | 可恢复前缀（暴露行数 = 前缀完整行数） |
| v3-packed-rows | v3 header + text/reasoning/tool-call 三种物理打包行 | 历史代打包展开 |

- 生成器（一次性）：`cargo test -p dsh-session-persistence-jsonl
  --test official_v4_conformance -- --ignored write_official_fixtures`
  → 按官方编码规则重建 fixture 字节（提交字节与生成器逐字节一致，测试防漂移）。
  帧编码用标准 zstd（checksum 按官方默认开启）；JSON 行键序镜像官方
  `encodeHeader`/`encodeEvent` 的插入序。
- 读取验证用提交字节，不依赖生成步骤。

## 9. 等价性结论摘要

Rust 读侧对**官方合法 V4 日志**的兼容度（修复后）：

- 物理容器（多帧 zstd、首帧 header、checksum、撕裂恢复、明文变体）：**等价**。
- V4 header 全字段（含 `origin:"side"`）：**等价**（本步修复 side + 负向对照保住拒绝边界）。
- 事件信封（ignorable / sourceEventSeqs 范围编码 / surfaceOp replace / 稠密 seq）：
  **等价**。
- 事件词汇：官方 65 类**全覆盖**（6 类本步补入）；Rust 另有 19 类自有扩展。
- 关系/生命周期校验：与官方 strict 校验同规则（fixture 全过；retry 索引化已对齐）。
- 历史代（v0/v1/v3）物理打包行展开：与官方 `expandAssistantChunkRun` 语义一致。
- 写侧：保持 Rust 现有输出（与官方 α.4 写侧同构：V4 每事件一行、流内嵌；
  未发现写侧格式不一致的 bug）。

已知边界（如实记录）：

- Rust 不提供 v1/v2 独立代际的读取入口（`from_header_line` 只认 0/3/4）；
  官方 catalog 链支持 v1/v2 迁移读。当前语料库（v0.2.x 官方宿主写出的均为
  v4 或更早的 v0）不受影响；如未来出现 v1/v2 文件，读侧需补相邻迁移代。
- 内嵌紧凑流记录（text-chunks 等）在存储层透传等价；按 token 展开属
  会话历史读路径，不在本步 fixture 断言范围。

## 10. 冷读帧读取量（fixture 级量化，4.2）

`listing_header_reuse_quantified_on_official_fixtures`（官方 fixture，6 个会话）：

| 阶段 | header 解压次数 | 解压字节数 | 说明 |
|---|---|---|---|
| 冷读（首次 list） | 6（= 每代际文件 1 次） | >0 | 全部发生在编码检查遍历（`discover_generation_once`，每文件恰一次） |
| 热读（文件代未变） | **0** | **0** | 只 readdir + stat 对账 revision，官方 `listedHeaders` 复用语义 |
| 单文件追加后 | 1 | 该文件 header | 仅被改写目录失效重读，其余 5 个目录继续复用 |
| 删除一个会话后 | 行数 -1 | — | 缓存随本轮列表重建，消失的会话不残留 |

帧读取量（`v4_artifact` framing，物理字节 = 压缩帧总和，明文字节 = 解压总量）：

| fixture | 帧数 | 物理字节 | 明文字节 |
|---|---|---|---|
| v4-minimal-session | 2 | 624 | 1360 |
| v4-multiframe-batched | 3 | 921 | 1694 |
| v4-origin-side | 2 | 663 | 1431 |
| v4-seeded | 2 | 665 | 1465 |
| v4-source-refs-replace | 2 | 480 | 1012 |
| v4-official-vocab | 2 | 798 | 1891 |

冷读只读首帧时，header 明文约占每 fixture 明文总量的一成以内（首行为
一行 header 记录），其余帧字节在列表路径零解压。
端到端 500/2000 会话冷读耗时对比见 perf-baseline.md「第四步会话系统」节。
