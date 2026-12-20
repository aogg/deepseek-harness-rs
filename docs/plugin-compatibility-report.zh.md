# 第六步全面兼容性测试报告：官方插件生态在 Rust 版上的兼容矩阵

- 测试日期：2026-12-20 ～ 2026-12-21
- 被测：`/app/cache/ai/my/github/deepseek-harness-rs`（Rust 版 DSH，workspace 0.1.3-alpha.38）
- 官方参照（只读）：
  - 源码树 /code/www/tmp/dsh-verify/deepseek-harness（主线 0.3.0-rc.4）与 tag worktree dsh-v0.2.3-alpha.4（第五步移植目标）
  - 官方 npm 安装 /usr/local/lib/node_modules/@deepseek-ai/dsh（0.2.0-rc.2，含全部 **已构建** 的 @deepseek-ai/dsh-* 子包）
  - 官方依赖求真工具：semver 7.8.5（官方 checker 实际用的包）、@deepseek-ai/cordis-plugin-include 1.0.9（官方发行包内嵌的 `applyEntryPatches`）
- 测试代码：`spikes/compat-tests/`（fixtures 全部来自上述官方源，`fetch_fixtures.py` 记录逐文件出处；测试数据/临时 home 在 gitignored `.dsh/tmp/compat-data/`）
- 口径声明：**接口名一致 ≠ 可运行**。本报告逐层区分"清单/配置/预检/管理面/网关路由"与"执行层"。

## 结论先行

| 层 | 结论 | 依据 |
| --- | --- | --- |
| 6.1 Web 插件发现（清单层） | ✅ 兼容（18/18 行） | 官方构建包按官方语义被接受/拒收，路由字节级一致；官方源码树形态（未构建）被正确拒收并给出对应原因 |
| 6.2 cordis patch/profile 组合（配置层） | ✅ 兼容（6/6 用例与官方 TS applyEntryPatches **逐字节一致**） | 官方 base→web-app→headless 全链 221/105 行、多层+用户 patch 224 行全部一致；修复 `!!js` 解析后配置值保真 |
| 6.3 兼容预检 | ✅ 兼容（84/84 对与官方 semver 7.8.5 一致；官方 spec 行逐条对齐） | 修复 malformed fail-closed 与 includePrerelease 脱糖后；豁免往返语义与官方一致 |
| 6.4 pluginManager 12 方法 + Typert 网关（端到端） | ✅ 兼容（48/48 检查） | 真实 release 实例 + 独立临时 home；wire 形 `{ok, value|error}` + rpcId 回显 + `isDSHRemoteError` 全部符合；旧 103 方法抽样 9 个双拼写一致；未注册端点 404 |
| 6.5 执行层 | ❌ 不兼容（**接口名一致但 JS 不执行**，既有既定边界） | loader 不跑 JS；动态插件运行时本轮不做（见 dynamic-plugin-runtime-evaluation.zh.md） |

测出的产品 bug：**4 个已修 + 回归**（见下文"修复清单"），1 个未修（见"未修偏差"）。

---

## 6.1 官方插件包发现兼容矩阵（清单层）

实现：`crates/host/dsh-host/src/client_plugins.rs` `discover()`。端到端脚本 `run_discovery_e2e.py`：真实 release 实例 + 临时 profile，accepted 断言 `/plugins/external/<stem>.js` 路由可用且**字节与 lib/client.js 一致**（路由摘要按 Rust 算法在 Python 侧复算）；rejected 断言 boot 日志出现对应拒收行。结果矩阵（`.dsh/tmp/compat-data/discovery-matrix.json`，18/18）：

| Fixture（来源形态） | dsh.client | exports["./client"] | 期望 | 实测 |
| --- | --- | --- | --- | --- |
| @deepseek-ai/dsh-client-ui-cordis（npm 构建 0.2.0-rc.2） | platform=web + inject | 条件形 `{default}` | 接受 | ✅ 路由 200，字节一致 |
| @deepseek-ai/dsh-cordis-client-runner（npm 构建） | platform=web + inject | 条件形 `{default}` | 接受 | ✅ 同上 |
| @deepseek-ai/dsh-plugin-manager（npm 构建） | 无 | 无 | 静默跳过 | ✅ |
| @deepseek-ai/dsh-tool-cordis（npm 构建） | 无 | 无 | 静默跳过 | ✅ |
| @deepseek-ai/dsh-experimental-schedule-bundle（npm 发行 bundle） | 无（dsh.bundle） | 无 | 拒收 | ✅ "has no Rust-compatible web client entry; host-side Node plugins are not executed" |
| cordis-client-runner / ui-cordis / shared-texture（**官方源码树形态，未构建**） | platform=web | 指向不存在的 lib/client.js | 拒收 | ✅ "unsafe or missing client export"（发现层要求官方**构建产物**，源码树直接安装本就不可用） |
| plugin-manager / tool-cordis（源码树） | 无 | 无 | 静默跳过 | ✅ |
| feishu（源码树，dsh.bundle） | 无 | 无 | 拒收 | ✅ 同 bundle 拒收行 |
| @compat/oversized-entry（合成变体，入口 >2MiB） | web | 有 | 拒收 | ✅ "client bundle exceeds 2 MiB" |
| @compat/entry-at-limit（合成变体，入口恰 2MiB） | web | 有 | 接受 | ✅（上限为闭区间） |
| @compat/asset-escape（合成变体，assets 指向 ../escape.js） | web | 有 | 资源剔除、插件保留 | ✅ 日志拒收行 + 主入口路由仍 200 |
| @compat/too-many-assets（合成变体，17 个 assets） | web | 有 | 拒收 | ✅ "more than 16 client assets were declared" |
| @compat/assets-at-limit（合成变体，恰 16 个 assets） | web | 有 | 接受 | ✅（含 assets 的修订摘要复算一致） |
| @compat/node-platform（合成变体，platform=node + bundle） | platform=node | 有 | 拒收 | ✅ host 侧不执行行 |

与官方语义的对照点：`dsh.client.platform === "web"` 必要条件、`exports["./client"]` 的字符串/条件形两种解析（browser/default 分支）、2MiB/16 个/8MiB 单资源/32MiB 合计四条上限、assets 安全文件名与包内规范路径——全部与官方 `packages/client/modules/src/index.ts` 的发现语义一致（官方对缺失 `./client` 抛错，Rust 侧按行拒收并在日志说明，属载体差异非语义差异）。

## 6.2 cordis patch/profile 组合兼容（配置层）

实现：`crates/vendor/loader`、`crates/vendor/include`、`crates/boot/app-boot`（`load_patch_file` / `load_profile` / `compose_entries`）。单测 `tests/patch_compat.rs`（8 例）+ 逐字节交叉验证 `run_patch_crosscheck.py`：

| 用例（官方 patch 以官方顺序叠加） | 官方 TS applyEntryPatches | Rust compose_entries | 结果 |
| --- | --- | --- | --- |
| base（dsh-v0.2.3-alpha.4 base bundle，569 行 YAML） | 103 行 | 103 行 | ✅ 逐字节一致 |
| base+web-app（官方 web profile 链） | 221 行 | 221 行 | ✅ 逐字节一致 |
| base+headless（官方 headless 链） | 105 行 | 105 行 | ✅ 逐字节一致 |
| base+feishu | 104 行 | 104 行 | ✅ 逐字节一致 |
| base+web-app+feishu+auto-review+session-search+用户 patch（行级更新） | 224 行 | 224 行 | ✅ 逐字节一致 |
| npm 发行 schedule-bundle patch（0.2.0-rc.2） | 3 行 | 3 行 | ✅ 逐字节一致 |

语义矩阵（单测钉住）：
- **解析**：官方全部样例 patch（base/web-app/headless/feishu/subagent-codex/auto-review/session-search/npm schedule）可解析；顶层非数组 / 数组成员非对象 / YAML 语法错误 → 明确报错并带文件路径；缺文件 = 空层。
- **键路径与合并**：insert 追加；id 定位行级更新为"整行字段覆盖、config 整体替换不深合并"（官方 base patch 头注释语义）；先 insert 后 update 可命中同层新插入行；悬空 id 只 warn 不炸。
- **`!!js` 表达式**：符号化为 `{"__jsExpr": …}`（官方 `disabled: !!js "!ctx.get('profileContext')"`、`root: !!js dshHomePath('sessions')`、`task: !!js ctx.headlessStartup.task` 等全部保真）。**求值本身不发生**——见 6.5 执行层边界。
- **profile 层**：`load_profile` 按官方目录式 bundle 解析（bundle 的 `dsh.bundle.patch` → patch 文件），用户层 `cordis.patch.yml` 叠加为最上层；`user_layer=false`（官方 userLayer 恢复路径）跳过用户层，坏用户层可恢复。
- **包路径**：`package_path` 按 npm node_modules 布局解析 scoped 包（两段目录）。

**修复前**：`load_patch_file` 用 serde_yaml 直转，`!!js` 标签被**静默丢弃**退化为普通字符串（例如 `disabled` 变成字面字符串 `"!ctx.get('profileContext')"`，配置值语义被改变）——已修（见修复清单 #3），修复后与官方 include 读取器同源（saphyr 标签保留解析）。

## 6.3 兼容预检矩阵（第五步 5.3 的验证）

实现：`crates/boot/app-boot/src/plugin_compatibility.rs` + `profile_compatibility.rs`。单测 `tests/precheck_compat.rs`（5 组）+ 官方 semver 交叉验证 `run_precheck_crosscheck.py`（84 对（runtime, range）组合，84/84 一致）。

真实官方 package.json 行（生态现实：官方包**全部无 engines.dsh**，dsh peers 只有 `workspace:*`（仓库）与精确版本（npm 发行）两种）：

| 行 | 运行版本 | 官方预期 | Rust |
| --- | --- | --- | --- |
| alpha4-plugin-manager@0.2.3-alpha.4（workspace peers） | 0.2.3-alpha.4 / 0.1.3-alpha.38 | 放行（workspace 指向运行版本） | ✅ 放行 |
| npm plugin-manager@0.2.0-rc.2（9 个精确 dsh peers） | 0.2.0-rc.2 | 放行 | ✅ |
| 同上 | 0.1.3-alpha.38 | 拒收，requirements 精确列出 9 个 peer | ✅（键集合一致） |
| npm client-ui-cordis / schedule-bundle / repo tool-cordis（无 dsh peers） | 任意 | 放行 | ✅ |
| repo subagent-codex / feishu / session-telemetry-otel（workspace peers） | 0.1.3-alpha.38 | 放行 | ✅ |

engines.dsh / 范围语法行（官方 spec `plugin-compatibility.spec.ts` 逐条对应，合成变体标注来源）：
- 放行族：`* ^ ~ >= < x-range hyphen || 精确版本`（prerelease 运行版本参与比较）✅
- fail-closed 族（记为 unmet，不报错）：`^0.2.0 >=0.1.7 broken '' ' ' workspace:* workspace:^ workspace:~ workspace:>=0.2.0 file: npm: !=…` ✅（修复后，见修复清单 #1/#2）
- includePrerelease 脱糖（对照官方 semver 源码逐条核）：caret/tilde/x-range 上界 `<next-0`（下一版本 prerelease 被排除）、x-range 下界 `-0`、hyphen 上界 `<patch+1-0`、`!=` 非 npm 语法按 fail-closed ✅
- 报错族（官方 throw）：peerDependencies 形状非法 / peer 范围非字符串 / engines 非对象 / engines.dsh 非字符串 / unmet 时缺 name-version → Rust 同样报错 ✅

豁免往返（compatibility.json）：无风险确认拒绝 → 外语运行版本拒绝并回显当前运行版本 → 正确授予后 `evaluate_plugin_compatibility` 判 exempted=true → 撤销回到 reject → 撤空后文件保持 `{}`（官方写 `{}` 不删文件）→ 损坏文件 rewritable=false 拒绝改写 ✅（修复 #4 后锁内失败如实上抛）。

## 6.4 pluginManager 12 方法 + Typert 网关端到端

脚本 `run_gateway_e2e.py`：release 二进制（nice -n 10 -j 2 编译）+ 独立临时 home（`dsh web --port`，两级探活，测试完 SIGINT 清理），shipped plugins 符号链接进 target/release（run_all.sh 同法）。结果 48/48（`.dsh/tmp/compat-data/gateway-matrix.json`）。

12 个官方方法（声明序）wire 结论：

| 方法 | wire 结论 |
| --- | --- |
| listPlugins | `{ok:true, value:[{entryId,moduleName,enabled,fiberPhase,patchId|readOnlyReason}]}`；行状态随 enablement 实时变化 |
| listBundles | `{ok:true, value:[{name,availability,version,enabled,installed,…}]}` |
| registries | `{registry:null, fallbackRegistries:[], resolved:null}` |
| inspect | 默认禁用执行器 → `{ok:true, value:{status:"refused", problem, reason:"registry 执行器未启用…", registries:[]}}`（明确拒绝，不拉网） |
| setPluginEnabled / setBundleEnabled | ChangeResult `{changed:true, application:"applied", stage:"enable", target, enabled}`（写路径 HMR 串行化=write gate） |
| installBundle | 明确拒绝 `{ok:false, error:{code:"plugin-manager/operation-error", message:"bundle 安装执行器未启用：本构建默认禁止 npm 拉网…", isDSHRemoteError:true}}` |
| waitForInstall | value=null（无挂载安装） |
| cancelInstall | `{status:"not-running"}` |
| removeBundle | 未安装且未选中 → `plugin-manager/operation-error` + `not-removable`（修复后对齐官方 `ManagementFailure('not-removable')`，修复前误报成功——见修复清单 #5） |
| listVersionExemptions | `{exemptions:{}, warnings:[]}` |
| setVersionExemption | 无 acceptRisk 拒绝 / 外语运行版本拒绝并回显当前版本 / 正确授予落盘 compatibility.json / 撤销恢复 |

wire 形（ fifth 步 5.1）：`rpcId` 回显 ✅；成功 `{ok:true, value}` / 失败 `{ok:false, error:{isDSHRemoteError:true, code, message, details}}` ✅；判别一律按 `code` ✅。

网关面：
- `/api/remoteRegistry/list` 列出全部端点：12 个 `pluginManager/*` + `remoteRegistry/*` + `pluginRegistryProbe/fastest`（5.3 可用）+ `dynamicCordisRunner/*`（5.4 明确未实现：合法参数进到 stub 得 `dynamic-runner/unimplemented`）+ 旧方法桥 ✅
- `/api/remoteRegistry/describe` 返回 `{descriptor:{service,namespace,method,invocation:{kind:"direct"},parameters,result:"strict"}}` ✅
- 旧 103 方法抽样 9 个（session.list / workspace.list / agentPreset.list / capabilities.list / pluginInventory.list / settings.describe / llm.providers / memory.list / host.describe）：**点号与斜杠两种拼写解析到同一实现且结果一致**（carrier 先归一 `/`→`.` 查 legacy 表）✅
- 未注册端点（含已知命名空间下的未知方法，端点身份=`<namespace>/<method>`）保持 404 纯文本 ✅
- `/api/remote.mux` WS 流载体未实现（本轮范围外，见 6.5）

## 6.5 执行层兼容现实结论（如实）

**接口名一致 ≠ 可运行。** 当前可达与不可达的层：

| 层 | 状态 | 说明 |
| --- | --- | --- |
| Web 插件发现（清单层） | ✅ 可达 | 6.1；官方**构建产物**形态的纯 Web 插件可被发现、按路由分发字节 |
| cordis patch/profile 组合（配置层） | ✅ 可达 | 6.2；官方 bundle 链逐字节一致；`!!js` 符号化保真 |
| 兼容预检（engines/peers/豁免） | ✅ 可达 | 6.3；与官方 semver 逐对一致 |
| 管理面（pluginManager 12 方法） | ✅ 可达 | 6.4；管理操作全部按官方语义应答 |
| 网关路由（Typert Remote unary + 旧 103 方法） | ✅ 可达 | 6.4；双语法一致 |
| **插件 JS 执行（Host 半区）** | ❌ 不可达 | 官方 Node 插件的 host 半区跑在 Node/cordis loader 上；Rust loader 不执行 JS——发现的 bundle-only 插件被明确拒收并注明"host-side Node plugins are not executed"（6.1 行为即此边界的正确呈现） |
| **`!!js` 表达式求值** | ❌ 不可达 | 配置里的 `!!js` 符号化保留但**不求值**（loader 检测到 `__jsExpr` 插值时显式报 InterpolateError；plugin-inventory 对 `__jsExpr` disabled 谓词 fail-closed 为 enabled:false）。官方 `dshHomePath('sessions')`/`process.env.*` 等表达式在 Rust 侧不会得到求值结果——配置层"形"兼容、"值"需 JS 运行时 |
| **动态插件运行时（dynamicCordisRunner）** | ❌ 不可达（接口层先行） | 第五步结论：本轮不做，五方法全部 `dynamic-runner/unimplemented`（6.4 实测确认），重开条件见 docs/dynamic-plugin-runtime-evaluation.zh.md |
| **`/api/remote.mux` WS 流载体** | ❌ 不可达 | 需要 webserver 的 WS upgrade 支持，本轮未做；unary 载体可达，流模式描述符在 unary 载体上按官方文案拒绝（`gateway/signature-invalid`） |
| **客户端半区（浏览器内 JS）** | ➖ 载体可达、语义未知 | 发现层把 client.js 按字节分发到同源路由（6.1 验证）；其真实执行在浏览器端（与 Host 无关），执行语义等价性不在本轮 Rust 测试范围 |

与既有结论的一致性：本报告不推翻 PORTING.md 与 dynamic-plugin-runtime-evaluation.zh.md 的"动态插件本轮不做"，只在管理面/网关面确认其接口层（`DynamicPluginRuntime` + `dynamic-runner/unimplemented`）按第五步设计可达。

## 修复清单（全部含回归测试，已单独提交）

| # | 文件 | 问题（测出方式） | 修复 |
| --- | --- | --- | --- |
| 1 | crates/boot/app-boot/src/plugin_compatibility.rs | malformed 范围（`broken` / `workspace:*` / `file:` / `npm:`）使整个预检报错；官方 spec 是 fail-closed 记为 unmet（官方 semver 7.8.5 实证 satisfies 对非法范围返回 false 不抛） | 解析失败 → `Ok(false)`（unmet） |
| 2 | crates/boot/app-boot/src/plugin_compatibility.rs | `includePrerelease` 脱糖缺位：caret/tilde/x-range 上界未收紧为 `<next-0`、`!=` 被当成合法算子（官方交叉验证 13/84 不一致） | 按官方 semver 脱糖重写（含 hyphen `-0` 规则、部分版本下界 `-0`、`!=` 判为非法） |
| 3 | crates/boot/app-boot/src/lib.rs | `load_patch_file` 用 serde_yaml 直转，官方 patch 里的 `!!js` 标签被静默丢弃成普通字符串（boot 配置值语义被改变） | 改走 include crate 的标签保留读取器（`dsh_cordis_include::yaml::parse_yaml`），与基础配置同源 |
| 4 | crates/boot/app-boot/src/profile_compatibility.rs | `set_profile_version_exemption` 把锁内 rewrite 的 Result 丢掉：compatibility.json 损坏（不可改写）或写盘失败时仍报"授予成功" | 锁内结果如实上抛（官方在锁内 throw） |
| 5 | crates/host/dsh-host/src/plugin_manager/remote.rs | `removeBundle` 对未安装且未选中的包名返回 `changed:true/restart-required` 的成功；官方对未列出包抛 `ManagementFailure('not-removable')` | 按官方预检拒绝（依赖未列出且无入口行引用 → `not-removable` 错误） |

修复回归：app-boot 单测 22+新增全过；`spikes/compat-tests` 三套交叉验证/两套 e2e 全过；typert-gateway、apiproxy（跳过 schedule_api_tests 族——该族 7 例在基线同样挂起，与本轮无关）全过。

## 未修偏差（如实列出，多为架构级，不在本轮代码范围）

1. **`!!js` 求值**：符号化保真但不求值（需嵌入式 JS 运行时；三条路线第五步已评估不通过）。影响：官方 base bundle 的 `dshHomePath(...)`、`process.env.*`、`ctx.get(...)` 类配置值在 Rust 侧不是求值结果。这是"配置层形兼容、值不兼容"的根源，属执行层边界而非本轮可修缺陷。
2. **发现层的错误载体差异**：官方对缺失 `./client` 抛异常（宿主进程启动语义），Rust 逐行拒收 + 日志。行为等价（该插件不加载），载体不同。
3. **官方 0.3.0-rc.4 主线的 patch 语义演进**（如 v0.3.0 删除 per-event 记录格式）未跟踪——本仓库移植基线是 dsh-v0.2.3-alpha.4，matrix 以该 tag 为准。

## 产出与运行方式

```
spikes/compat-tests/
├── README.md                      # 用法说明
├── fetch_fixtures.py              # 官方 fixture 复制 + 出处清单（fixtures/provenance.json）
├── Cargo.toml                     # 独立测试 crate（不进主 workspace；仅依赖 dsh-app-boot）
├── tests/patch_compat.rs          # 6.2 单测矩阵（8 例）
├── tests/precheck_compat.rs       # 6.3 单测矩阵（5 组）
├── src/bin/patch_compose.rs       # Rust compose_entries 的 stdin/stdout 驱动（供交叉验证）
├── src/bin/precheck_dump.rs       # Rust 预检的 stdin/stdout 驱动（供交叉验证）
├── compat_common.py               # 实例拉起（两级探活）+ 双 wire 信封 helper
├── run_discovery_e2e.py           # 6.1 端到端矩阵
├── run_patch_crosscheck.py        # 6.2 与官方 TS applyEntryPatches 逐字节对照
├── run_precheck_crosscheck.py     # 6.3 与官方 semver 7.8.5 逐对照
├── run_gateway_e2e.py             # 6.4 端到端矩阵
└── fixtures/                      # 官方插件包 fixture（源码树 / npm 构建树 / 合成变体）
```

运行（编译纪律：`nice -n 10 cargo build --release -p dsh-host-cli -j 2`；vendored rg 加 PATH）：

```bash
python3 spikes/compat-tests/fetch_fixtures.py
cargo test --manifest-path spikes/compat-tests/Cargo.toml   # 6.2/6.3 单测
cargo build --manifest-path spikes/compat-tests/Cargo.toml --bin patch_compose --bin precheck_dump
python3 spikes/compat-tests/run_patch_crosscheck.py         # 6/6 逐字节一致
python3 spikes/compat-tests/run_precheck_crosscheck.py      # 84/84 与官方 semver 一致
python3 spikes/compat-tests/run_discovery_e2e.py            # 18/18
python3 spikes/compat-tests/run_gateway_e2e.py              # 48/48
```

结果数据（gitignored）：`.dsh/tmp/compat-data/{discovery,patch-crosscheck,precheck-crosscheck,gateway}-*.json`。
