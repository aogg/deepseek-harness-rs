# 官方 DSH v0.2.2 / v0.2.3 优化清单源码级核实

- 核实日期：2026-12-20
- 核实方法：GitHub Releases API（50 个 release 全量拉取）+ 官方仓库完整克隆（`/code/www/tmp/dsh-verify/deepseek-harness`，736MB 含全部提交历史），按 tag 建 worktree 逐条读源码；用 `git log dsh-v0.2.1-rc.5..dsh-v0.2.2-rc.5`、`git log dsh-v0.2.2-rc.5..dsh-v0.2.3-alpha.4` 双向核对 commit 与 release notes。
- 克隆保留（后续开发阶段复用）：`/code/www/tmp/dsh-verify/{deepseek-harness, dsh-v0.2.1-rc.5, dsh-v0.2.2-rc.1, dsh-v0.2.2-rc.5, dsh-v0.2.3-alpha.1, dsh-v0.2.3-alpha.3, dsh-v0.2.3-alpha.4}`
- 本地对照：`/usr/local/lib/node_modules/@deepseek-ai/dsh`（0.2.0-rc.2 built 包，lib/*.js）中 grep 不到 `websocketCompression` / `if-none-match` / `inlineOutputBytes` / `recordFormat`，确认下列条目均为 0.2.0 之后新增。
- 结论标记：✅真实（notes 与代码一致）｜⚠️部分（机制真实但描述需修正）｜❌未找到。
- 行号说明：文件:行 均为对应 tag worktree 中的行号。

## 0. 版本口径修正（先读）

上游**不存在 v0.2.2 / v0.2.3 正式版 release**。两版本都是预发布系列：

| 线 | 存在的 tag | 最新 |
| --- | --- | --- |
| 0.2.2 | v0.2.2-alpha.1（有 tag 无 release 页）、alpha.2、alpha.3、rc.1～rc.5 | dsh-v0.2.2-rc.5（2026-11-18） |
| 0.2.3 | v0.2.3-alpha.1～alpha.4 | dsh-v0.2.3-alpha.4（2026-12-05） |

清单第 1～8 条全部出自 `dsh-v0.2.2-rc.1` 的汇总 notes（rc.1 自述"汇总了自 v0.2.1-rc.5 以来的主要变更"），第 9～10 条出自 `dsh-v0.2.3-alpha.4`。当前官方主线已到 v0.3.0-rc.4（2026-12-17）。

---

## 1. 系统提示词未变化时复用上下文前缀缓存

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1（notes 归类为"问题修复"）；commit `2676c67f32`（mektpoy，2026-10-22，fix(agent-loop)，关联 #6973）
- **真实实现机制**：不是新增缓存机制，而是修复"缓存被无谓打穿"的回归。此前在请求序列（series）开始时，system prompt 投影会把与最新存活 system 节点**文本完全相同**的渲染结果重写进 node 0：请求首条消息因此发生变化，供应商前缀缓存从第一个 token 就 miss。修复后 `project()` 在"能力路由 + 序列开始 + 最新存活节点文本 == 渲染文本"时**不发任何 system 事件**（返回空列表），请求前缀逐字节不变，缓存继续命中。
- **关键源码位置**：`packages/core/agent-loop/src/runtime-context.ts:87-106`（dsh-v0.2.2-rc.1；`:100` 重基线条件 `input.startsSeries && latest.text !== rendered`，`:106` `if (latest.text === rendered) return []`）
- **Rust 适配建议**：入口 `crates/core/agent-loop`（system prompt 投影逻辑），需与 `crates/core/system-prompt` 的渲染层对齐"文本未变则零事件"语义；Rust 侧若把投影做成事件流，注意保留"空更新"路径。
- **可信度**：高（commit/机制/行号三方吻合）

## 2. Auto 自动审核连续工具调用间复用历史上下文缓存

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commit `ce5c139b05`（Turtle=turtle2099，2026-10-14，fix(auto-review)）
- **真实实现机制**：原实现评审请求 = 1 条 system + **1 条不断增长的 user 消息**，只在消息结尾打隐式缓存断点的路由（OpenAI GPT-5.6+）或末尾 `cache_control` 回溯的路由（Anthropic）只能复用 policy，每轮评审重读全部历史。改为：固定 system prompt（REVIEW_POLICY）+ 第一条 user（ENVIRONMENT=cwd）+ **每个保留历史条目各一条 user 消息** + 最后一条 user（待审调用），每个条目跨轮文本不变；新增 `tool-schema` 条目（按存活 Session 记住每次已审调用展示的 schema，使其在后续评审中同位置复现），保证"每次评审的消息以上一次评审的全部消息开头"。重启后进程内 schema 记忆丢失，首次评审有一次缓存 miss（源码注释明示）。
- **关键源码位置**：`packages/experimental/auto-review/src/index.ts`（rc.1：`:71` 消息布局注释、`:110` `tool-schema` 条目类型、`:346` schema 条目构造；`apps/web/tests/shipped-composition.e2e.ts` 同步改为多消息断言）
- **Rust 适配建议**：入口 `crates/interaction/auto-review`；要点是把"单条增长消息"重构为"逐条目消息 + 稳定文本 + schema 记忆（Session 存活期内）"，与 provider 侧消息尾缓存断点配合。
- **可信度**：高

## 3. 子代理等待指引减少 sleep 和重复轮询

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commit `bc540720ec`（Chinesezjc，2026-10-20，fix(prompt)，恢复被 #6348 删除的句子）+ `d60699860d`（docs 记录原因）
- **真实实现机制**：纯系统提示词指引（非代码机制）：委派指引句追加 "When only waiting for their results remains, end your turn instead of sleeping or polling; the next result starts a new turn."。commit 附带对照实验：deepseek-v4-flash/pro 各 150 样本，带该句 bash sleep 0/300 vs 不带 29/300；任意等待类工具调用 7/300 vs 120/300。
- **关键源码位置**：`packages/subagent/tool-subagent/src/index.ts:373`（rc.1）
- **Rust 适配建议**：入口 `crates/subagent/tool-subagent`（系统提示词模板），一句话改动，直接照搬英文原文即可。
- **可信度**：高

## 4. 带固定目录前缀的文件查找加快

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commits `ef284800b9`（收窄字面目录前缀）→ `b1c8c9bbbc`（perf: 用 ripgrep 目录过滤剪枝遍历）→ `e8bdbbe823`（fix: 保持前缀路径语义）→ `f9ef03834a`（fix: 目录名过滤约束剪枝），均为 _Kerman=kermanx，2026-10-23
- **真实实现机制**：`glob` 工具构建 `rg --files` argv 时，若 pattern 的目录段（`/` 前缀）全部为安全字面名（`^[\w .-]+$`，排除 `.`/`..`/VCS 目录名）且未显式传 `path`，则追加两个 glob：`--glob=!**`（先排除一切）+ `--glob={dir1,dir2}/`（尾斜杠只放行目录），使 ripgrep 在**遍历阶段**剪掉无关子树，而不是枚举全库后再过滤。排序仍是 `--sort=modified`，结果集由 pattern glob 决定故不变。两处防护：新增 argv 超 8KiB 回退原遍历；目录名过滤防止语义回归。
- **关键源码位置**：`packages/fs/tool-fs-search/src/glob.ts:103-129`（rc.1；剪枝构造在 `buildGlobCommand()` 内约 `:106-113`，8KiB 预算与 VCS 双 glob 排除同函数）
- **Rust 适配建议**：入口 `crates/fs/tool-fs-search`；Rust 侧若直接调 rg 子进程可原样照搬 argv 构造；若自行遍历，等价做法是按前缀目录段在遍历时剪枝并保留 mtime 排序。
- **可信度**：高

## 5. 远程连接默认启用 WebSocket 压缩

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commits `f881f61024`（feat(api-gateway): permessage-deflate 压缩 Remote stream WebSocket）+ `bf07dbc509`（fix: 移除 maxPayload），均为 imccyu，2026-10-18
- **真实实现机制**：api-gateway 新增配置 `websocketCompression: 'none' | 'deflate'`，**默认 `'deflate'`**（schema `.default('deflate')`），解析后以 `compression: resolved.websocketCompression === 'deflate'` 传给 `RemoteStreamMuxServer`（ws permessage-deflate 扩展）；`'none'` 完全不协商扩展。即 notes 所述可通过 `websocketCompression` 关闭。
- **关键源码位置**：`packages/api/gateway/src/index.ts:164`（Config 注释 @default 'deflate'）、`:220`（schema 默认值）、`:264`（传给 mux 的压缩开关）（dsh-v0.2.2-rc.1）
- **Rust 适配建议**：上游 `packages/api/gateway` 在本 Rust 仓库暂无同名 crate（近邻 `crates/host/apiproxy`、`crates/web/web`）；移植 Remote stream WebSocket 时用 tokio-tungstenite 的 deflate 扩展或等价实现，并把开关做成同名配置默认 deflate。
- **可信度**：高

## 6. Web 静态资源 ETag 条件请求（304）

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commit `73931626be`（imccyu，2026-10-22，feat(webserver) PR #6901）
- **真实实现机制**：两层。① 静态文件：非 index 文件响应带 `cache-control: no-cache` + **弱 ETag**（`W/"sha1(body)→base64url"`，弱校验因为 gzip 传输字节不同），请求头 `If-None-Match` 相等即返回**空 304**（index/HTML 不带 ETag，因为 body 经 renderIndex 动态渲染）。② 进程内资源路由（revisioned bundle/map/chunk 一次构建缓存；package asset 每请求读盘）同样支持 `If-None-Match` == entity tag 时 304 无 body。
- **关键源码位置**：`packages/host/frontend-static/src/index.ts:90-91,114-115`（rc.1）；资源路由：`packages/client/modules/src/index.ts:738,746`、`packages/extensions/tool-cordis/src/api-catalog.ts:653`
- **Rust 适配建议**：入口 `crates/host/frontend-static`（配合 `crates/host/webserver`）；sha1 弱 ETag + If-None-Match 304 直接对应，无平台差异。
- **可信度**：高

## 7. 减少会话状态更新重复发布与目录处理开销；降低长回复流式组装成本

- **结论：✅真实**（两半各自对应多个 commit，作者与 notes 一致）
- **上游 tag**：dsh-v0.2.2-rc.1
- **真实实现机制**：
  - "重复发布/目录（catalog）处理开销"（imccyu）：
    - `92f9e79fac` perf(session-projection)：会话列表行改由**摘要 key 集合**提供——`turnOutline`/`sessionStats`/`todos` 三个 unit 打 `SessionProjectionSummaryExcluded` 标记后不再进入每行（原来每行携带整份 turn outline 与 todo/figure 载荷）；打开的 Session 仍通过 `session/follow` 等拿全量。
    - `8e2dd67de8` perf(session-controller)：`imageLimits` 是宿主级常量，不再每行重复发布（同样走 summary 标记）。
    - `945006c984` perf(session)（PR #7587）：每个提交事件只发**一帧**投影（key/val 增量条目），替代多次发布。
  - "长回复流式组装运行时成本"（liukx0205）：
    - `4955eaa680` perf(web)：流式期间缓存 Assistant block 可见性（`conversation-nodes/assistant.ts`），避免每 chunk 全量重算折叠判定。
    - `657d6a8129` perf(client-modules)：每次 flush 只索引一次 Loader entries（`packages/client/modules/src/index.ts`）。
- **关键源码位置**：`packages/session/session-projection/*`（summary key set，见 commit 92f9e79fac diff）、`packages/api/session-controller/src/{types.ts,history/listener.ts}`（945006c984）、`apps/web/src/client/conversation-nodes/assistant.ts` 与 `packages/client/modules/src/index.ts`（liukx 两笔）
- **Rust 适配建议**：投影/摘要部分入口 `crates/session/session-projection`（+`crates/session/session-projection-cache`）；流式组装两笔在前端 TS 侧（apps/web），Rust 移植不直接涉及，但 Rust 若承担会话投影服务需实现"每事件一帧 + 摘要排除标记"。
- **可信度**：高

## 8. 后台任务完成通知直接携带小体积输出

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.2-rc.1；commits `70eab5706e`（feat(jobs)）+ `ed645016cd`（fix(jobs): 只有会内联输出的通知才在结算时读输出），均 turtle1999，2026-10-12/13
- **真实实现机制**：完成通知（completion notice）在任务输出 ≤ `inlineOutputBytes`（**默认 2048 字节**，超出取尾部）时直接携带未读输出，省掉一次 `job_output` 读；`job_output` 会**撤回**仍 pending 的通知（避免同一结果通知两次）；通知标签取输出首行 ≤120 字符。子代理侧：结算通知在"子代理最后动作是给父级发消息"时省略收尾消息文本（activation 记录 omit 标记）。修复 commit 保证：内联判定先于读输出流发生，大任务输出与保留策略不受影响。tool-bash/tool-pwsh 的提升结果只保留 still-running 标记。
- **关键源码位置**：`packages/jobs/tool-jobs/src/index.ts:65,73`（inlineOutputBytes 默认 2048）、`:245,258-268`（pending 通知语义注释）（dsh-v0.2.2-rc.1）；子代理侧 `packages/subagent/subagent/src/continuation-messages.ts:132-160`、`packages/subagent/subagent/src/activation.ts:88`
- **Rust 适配建议**：入口 `crates/jobs/tool-jobs` + `crates/subagent/subagent`；"通知内联输出 + job_output 撤回 pending 通知 + 结算通知省略收尾文本"三件事要一起移植才不会重复通知。
- **可信度**：高

## 9. 会话多/重试记录多/历史图片多时加快启动与会话加载；插件页提速

- **结论：✅真实**
- **上游 tag**：dsh-v0.2.3-alpha.4（体验优化条目，@turtle2099, @imccyu）
- **真实实现机制**（5 笔 Turtle + 2 笔 imccyu，均在 alpha.4 内）：
  - 重试记录：`91efa0b919` perf(session)——V4 关系校验原来对每个 `llm/retry(-started)` 事件线性扫描全部更早 retry（O(n²)，阻塞 Host 主线程，#9433）；改为按 `[retryId, retry]` 建 `scheduledRetries` 索引、按 provider+policyKey 建 `retryChains` 保留最新尝试，接受/拒绝日志与错误信息不变；session-open benchmark 新增 retry-heavy 用例。
  - 启动 listing：`0601f94e2d` perf(session-persistence-jsonl)——首次 listing 复用根目录编码检查的遍历结果（原来单独再走一遍）。
  - 启动 cwd：`4fbbe5638d` perf(workspace)——header 索引时每个**去重后的** Session cwd 只解析一次（realpath/stat），p-limit 有界并发（默认 4）。
  - 历史图片：`bd5ce1da19` perf(session-controller)——历史会话图片原用 `atob + Uint8Array.from`（≈44ms/MB）且缓存前再拷贝一次；新增 `base64ToBytes`（优先 `Uint8Array.fromBase64`，回退预分配数组填充），图片缓存零拷贝直传 Blob（#9438）。
  - 插件页：`5be1f90061` + `6367f87b65` perf(plugins/plugin-manager)——插件展示元数据缓存移入 PluginManager，按包解析代际保留、任何管理操作结束或新解析发布时清除（#9108）。
  - imccyu 配套（refactor/feat 类型但同为加载开销）：`8551a739af` 会话状态改为投影 apply 函数的纯转移（首次读折叠全量，后续只 apply 追加事件）；`f3383cd5fb` 工具历史改为池化纯 JSON 数据（工具定义按 pool 索引引用，读回时还原）。
- **关键源码位置**：`packages/session/session-format-v3-to-v4/src/relationships.ts`（retryChains/scheduledRetries，alpha.4）；`packages/session/session-persistence-jsonl/src/index.ts`；`packages/workspace/workspace/src/index.ts:958` 起（`DEFAULT_INDEX_CONCURRENCY=4`）；`packages/util/crypto/src/index.ts:48` + `packages/api/session-controller/src/client/sessions/session.ts:361`；`packages/boot/plugin-manager/src/index.ts` + `packages/host/plugin-inventory/src/index.ts`
- **Rust 适配建议**：入口 `crates/session/session-persistence`（V4 关系校验索引化——Rust 直接用 HashMap 索引即可，注意保持"最新尝试"语义）、`crates/session/session-persistence-jsonl`、`crates/workspace`、`crates/util`（base64 解码 Rust 侧本就原生，对应点是把字节直送缓存不再复制）、`crates/boot/app-boot` + `crates/host/plugin-inventory`（元数据缓存代际失效）。
- **可信度**：高

## 10. 会话日志上报格式调整：默认每批事件合并为一条记录

- **结论：⚠️部分**（机制真实且已核；"默认"一词只在"官方发行产品"口径下成立，插件 schema 默认仍是 per-event）
- **上游 tag**：dsh-v0.2.3-alpha.4（其他变更条目，@kurisu-2002）
- **真实实现机制**：`session-telemetry-otel` 插件新增 `recordFormat: 'per-event' | 'per-batch'` 配置（PR #8907，merge `edc5a1e932`，2026-11-23，已含于 alpha.3）：`per-batch` 把**连续 Session 序列区间**且带 `delivery.*` 属性的事件合成**一条** OTLP 记录（`events` 数组体），上限 `maxBatchEvents=128`、`maxBatchBytes=1MiB`（超限单事件自成一批）、最老缓冲 `batchDelayMillis=1000`；由 `SessionLogBatcher` 在同一字节限额信道上投递。"属性"调整：`5b3d676723`（#9510）把 session header facts 上到 ledger 记录、`d2c1ec10b9` 在 deepseek 请求上报 host facts。**默认切换发生在 alpha.4**：`2d0ab92259`（kurisu，2026-11-29）修改 `packages/bundle/base/cordis.patch.yml`，给发行 bundle 打 `recordFormat: per-batch` 补丁——即发行产品默认合并为一条记录；但插件自身 schema 默认仍是 `per-event`（保持既有 collector 格式）。后续 v0.3.0-alpha.1 起 per-event 格式被整体删除（`fedf2cde04`，#10225，2026-12-10），届时"默认"才无条件成立。
- **关键源码位置**：`packages/session/session-telemetry-otel/src/record-format.ts:13`（`DEFAULT_RECORD_FORMAT: 'per-event'`）、`src/index.ts:228,250,275,289,326`（配置与 batcher 接线）、`src/batch.ts`（合批实现，PR #8907 新增）；发行默认：`packages/bundle/base/cordis.patch.yml`（`recordFormat: per-batch`，2d0ab92259）
- **Rust 适配建议**：入口 `crates/session/session-telemetry`；Rust 移植只需实现 per-batch 一种格式（上游 0.3.0 已删 per-event），合批参数照抄 128/1MiB/1000ms，注意"连续序列区间"边界与红action 后无 sourceEvent 即丢弃的守卫。
- **可信度**：高（机制）；"默认"表述需按上文精确化

---

## A. 补充发现（清单之外的其他 core/runtime 性能项）

以下均经源码核实（git log 两个区间全量 perf/fix 扫描）。**加 ★ 的是与 core/runtime 相关、Rust 移植应关注的条目**。

### v0.2.2 线（v0.2.1-rc.5 → dsh-v0.2.2-rc.5）

| commit | 作者 | 内容 | 与 notes 关系 |
| --- | --- | --- | --- |
| ★ `5a17181af2` | Dudu-0223 | perf(llm)：请求历史未变化时保留原数组与消息对象身份——`forAdapter()` 与 `withoutDeveloperMessages()` 从"无条件 map + deepFreeze 拷贝"改为惰性拷贝（`packages/llm/llm/src/{index.ts,content.ts}`） | notes 未提，纯清单外 |
| ★ `ba54e7f6ce` | Dudu-0223 | perf(team)：子代理树的当前等待通知每树只发一次，去重唤醒 | notes 未提 |
| ★ `3ccae5ad75` | Magolor | perf(values)：`packages/util/values` JSON 遍历改用活动容器游标，消除深拷贝式递归扫描（PTC values 路径） | notes 未提 |
| ★ `3c5ab55d16` | Chinesezjc | perf(storage)：任务行删除合并为单个持久批次 | notes 未提 |
| `270e7c5a56` | Turtle | feat(tools)：glob/grep/job_list/list_agents/schedule_*/team_task_*/cordis_inspect_*/MCP resource 等只读工具声明并发安全，兄弟调用可重叠执行（对应 rc.2 notes"更多只读工具可并行运行，结果仍按调用顺序返回"） | 有 notes |
| `74a8d0486e` | Turtle | fix(subprocess)：Linux 后台进程组轮询（15ms）记住存活成员后只读其 stat，不再每轮全量 /proc 枚举（对应 rc.2 notes"修复 Linux 长期后台进程拖慢会话加载/新建"） | 有 notes |
| `e7065bb5ac` | Turtle | fix(ui-sidebar-documentpreview)：PDF 文本层脱离活动页面挂载，避免每页渲染触发全文档样式重算（对应 rc.2 notes"多页 PDF 越翻越慢"） | 有 notes |
| `feeb88466c` | yudshj | perf(open-in-app)：右键菜单不等关联应用查询（对应 rc.2 notes） | 有 notes |
| `082b2b2c04` | yudshj | perf(ui-dockkit)：浮层逐帧重渲染不再包含 tab body | notes 未提 |
| `72a84b24bd` | Kexin Liu | perf(web)：Web Search 设置刷新合并重复凭据查询（#7419） | notes 未提 |
| `4f851948a5` + `3ddab34194` | liukx0205 | perf(web)：动态 client bundle minify 保留；其"压缩动态插件资源加快冷启动"提交被 revert | notes 未提 |
| `f29deda51f` | fz | perf(chat)：历史间距布局避免祖先级失效传播 | notes 未提 |
| `eaea1ec5b9` | creatixchu | perf(cua)：应用选择省略未用图标 | notes 未提 |
| winewill 系列多笔 | winewill | windows/desktop 安装包构建流水线并发化（压缩、缓存、并发打包等）——属**构建/发布性能**，非运行时 | notes 未提 |

### v0.2.3 线（dsh-v0.2.2-rc.5 → dsh-v0.2.3-alpha.4）

| commit | 作者 | 内容 | 与 notes 关系 |
| --- | --- | --- | --- |
| ★ SQLite 存储系列 | liukx0205 ×5 + Turtle2099 + Magolor | 可选 SQLite 会话存储性能链：`ddd1850920` 事件按压缩帧存储；`16180383ca` 裁剪写入校验/listing 读取/打开预检；`0d13ccf03b` 降低持久化开销；`cc93a902a0` 按配置选压缩+并发解码；`9340e56c4a` 并发批次合并提交；`07ad3a4dc5`（#8674）append 事务内合并短帧；`295666619f` 16KiB 页减少大值 padding。全部位于 alpha.1～alpha.4 | notes 只提功能本身（alpha.3"可选 SQLite 会话存储"），性能链未逐条列 |
| ★ `4fb2e4d4fd` | Turtle | perf(session-persistence-jsonl)：list() 原来每次全量重读解压全部 header 帧 + 双重 stat + 全库 fingerprint（@引用菜单每查询约 450ms/4000 会话）；改为文件代未变复用 header、单次 stat 复算 fingerprint（alpha.1） | 部分（alpha.1 notes"加快会话列表与 @ 引用候选的加载"） |
| `e77e8ba219` | turtle1999 | perf(plugins)：插件引用只读被引用的 bundle（alpha.3） | notes 未提 |
| `4944b4fa14` | Turtle | perf(cordis)：访问错误栈延迟构造 + Tool-row 宿主监听器共享（alpha.4） | notes 未提 |
| `c4a48a693f` | Turtle2099 | perf(ui-primitives)：空闲期预热语法高亮器（#9596，alpha.4） | notes 未提 |
| `7c30b2b75e`/`330a13ba82`/`0341b3b7ac`/`081855ab12` | imccyu | perf(web) 四连：长历史避免整文档样式重算、会话转录不随 resize 逐帧重刷样式、侧栏 resize 避免同步布局读、resize 信号不扩散到无关子树（alpha.1；对应 alpha.1 notes"改善长会话中流式输出……拖动右侧栏时的响应"） | 有 notes |
| `4abf91ec04`/`1d4ae6e22c`/`81e41bb4d5`/`a641a1afdb` | imccyu | perf(client/ui-dockkit) 四连：Session 挂载 quotes/View tabs 不强制 layout、会话样式更新只通知其读者（#9690）、tab chips 原生对齐 + CSS 渐隐（#9747）、StateDot 合成器 CSS（#9686）（alpha.4；对应 alpha.4 notes"改善页面交互流畅度"） | 有 notes |
| `f7c3c100e6` | yudshj | perf(desktop)：跨帧复用 shared-texture 导入（alpha.4；对应 notes"Office 原生预览纹理同步开销"） | 有 notes |
| `4b9de42d82` | zhc | perf(workspace)：批量归档并发派发归档后续事件（alpha.4；配合同版"归档所有会话"新功能） | notes 未提 |
| `65d2a1408f` | MicroBlock | perf(im)：ImSessionHost.recover() 批量保留期清理（alpha.3） | notes 未提 |
| `e255853b03`/`6a4ee478d7` | imccyu/Dudu-0223 | perf(client-ui-stats) 宽 PTC 运行线性折叠发布（#9420）/ perf(client) PTC 定义复杂度优化（#9387）（alpha.4） | notes 未提 |

---

## B. 证伪与修正（上一轮清单不准确处）

1. **❌"v0.2.2 / v0.2.3 正式版"不存在**：上游从未发布 v0.2.2、v0.2.3 正式 release，两版本是预发布系列（0.2.2 线止于 rc.5，0.2.3 线止于 alpha.4；主线已在 v0.3.0-rc.4）。引用版本时应写明具体 tag（清单 1～8 → `dsh-v0.2.2-rc.1` 起；9～10 → `dsh-v0.2.3-alpha.4`）。另有 `dsh-v0.2.2-alpha.1` tag 存在但无 GitHub release 页，rc.1 汇总 notes 已覆盖其内容。
2. **条目 1 归类修正**：该条在 rc.1 notes 中属"问题修复"（commit 类型 `fix(agent-loop)`，#6973 回归修复），机制是"文本未变时不再重写 system node 0、不发任何事件"，而非新增缓存功能。移植时的对应物是"空更新路径"，不是缓存层。
3. **条目 10"默认"表述修正**：`recordFormat` 的插件 schema 默认值是 `'per-event'`（`record-format.ts:13`）；"默认每批合并为一条"仅对官方发行 bundle 成立（`cordis.patch.yml` 打了 `recordFormat: per-batch` 补丁，改动发生在 alpha.4 而合批能力 alpha.3 已有）；v0.3.0-alpha.1 起 per-event 被删除后才无条件成立。评估/移植时不要把"默认"理解为插件库默认。
4. **条目 4 细化**："跳过无关目录、结果与排序不变"有边界条件：目录段须为安全字面名（`^[\w .-]+$`，排除 VCS 目录名与 `..`），显式传 `path` 时整体不剪枝，新增 argv 超 8KiB 回退原遍历；开发过程中出现过两次语义回归（`e8bdbbe823` 前缀路径语义、`f9ef03834a` 目录名过滤）后才收敛。Rust 实现需带同样的防护，否则容易复刻那两个 bug。
5. **条目 9 作者口径**：notes 标注 @turtle2099, @imccyu；源码侧 5 笔核心 perf 全部是 Turtle，imccyu 的贡献是两笔 refactor/feat（投影 apply 函数增量折叠、工具历史池化）——同样降低启动/加载开销，但类型不是 perf commit。移植排期时按"5 笔 perf + 2 笔配套重构"理解工作量。
