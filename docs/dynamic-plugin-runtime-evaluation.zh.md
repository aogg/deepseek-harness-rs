# 动态插件 JS 运行时评估（第五步 5.4，Rust 移植侧）

- 评估日期：2026-12-20
- 评估对象：官方 DSH v0.2.3-alpha.4 的动态 Cordis 插件能力（`ctx.dynamicCordisRunner`：`define/undefine/run/stop/inspect`，`@Remote` 暴露 `runHostHalf/getClientCode/invoke` 等；宿主半区用 `node:vm` 求值，客户端半区走 client bundle），以及它依赖的"嵌入式 JS 运行时"三条路线
- 上游参照（只读克隆）：`/code/www/tmp/dsh-verify/dsh-v0.2.3-alpha.4`（`packages/extensions/cordis-host-runner`、`packages/boot/hmr`、`packages/client/hmr`）
- 结论先行：**本轮不做**（三条路线均未通过引入门槛），只落地接口层 `trait DynamicPluginRuntime` + 注册点 + 明确的未实现错误；报告与本结论同步提交
- 本机约束口径：6 核 / 2.9G 内存 / 编译限 `-j 2` / release 全量编译预算不得翻倍

## 0. 为什么"动态插件"必须先有 JS 运行时

官方动态插件的本质是：在**运行中的宿主进程**里执行一段用户 JS（宿主半区 `node:vm` + 真实 Node 模块解析），并通过 Typert Remote 把 `invoke/runHostHalf/getClientCode` 暴露给客户端。Rust 侧没有 Node，也没有任何 JS 引擎——三条路线的差别只在"带哪种 JS 引擎进门"。

## 1. 三路线评估

### 路线 A：deno_core（V8）

| 维度 | 实测/估算 | 判定 |
| --- | --- | --- |
| 编译成本 | deno_core 依赖 rusty_v8；本环境此前全部依赖为本地/vendor 离线编译。rusty_v8 优先从 GitHub 下载预构建静态库（数百 MB），下载失败则需本机源码编译 V8——6 核机器全量源编译估算 **≥1.5-3 小时**、链接期峰值内存估算 **>2G**，在 2.9G 内存的 `-j 2` 约束下大概率 OOM；即便走预构建库，`cargo` 增量树 + V8 静态链接也估算给 release 全量增加 **6-12 分钟/次（约 +50%-100%）** | 不通过 |
| 体积 | 二进制估算 **+80~150MB**（V8 静态库 + snapshot） | 不通过 |
| 运行时内存 | 单 isolate 基线估算 30-60MB，每动态插件再 + 数 MB～数十 MB；2.9G 总内存下并发多插件不可控 | 不通过 |
| 语义差距 | V8 ≠ Node：`node:vm`、Node 模块解析、cordis loader 的 CJS/ESM 互操作都要自建；与官方"宿主半区跑真实 Node 模块"仍有本质差距 | 大 |

### 路线 B：quickjs / rquickjs

| 维度 | 实测/估算 | 判定 |
| --- | --- | --- |
| 编译成本 | rquickjs 源编译 libquickjs，估算 **+1-2 分钟**、链接内存小（<100MB）——编译维度可接受 | 通过 |
| 体积 | **+2~5MB** | 通过 |
| 运行时内存 | 单引擎 <5MB 基线，可控 | 通过 |
| 生态/语义差距 | 无 Node 兼容层：`node:vm`、npm 生态、异步事件循环（官方动态插件的宿主半区普遍依赖 cordis/futures 互操作）都要手写桥；官方语义是"运行真实 JS 插件包"，quickjs 只能跑"玩具脚本"。引入它会造成**第二种 JS 语义**与官方长期分叉，且后续官方客户端半区（client bundle 在浏览器执行）无法复用 | 大，不通过 |

### 路线 C：本轮不做（接口层先行）

| 维度 | 判定 |
| --- | --- |
| 编译/体积/内存 | 零影响 | 通过 |
| 语义差距 | 接口层按官方 `dynamicCordisRunner` 的方法面建模（`define/undefine/run/stop/inspect`），所有方法返回明确的"未实现"错误（网关 wire 上为 `dynamic-runner/unimplemented` + 原因），调用方可稳定探测而不是拿到模糊失败 | 可接受 |
| 后续路径 | 待出现明确需求（如移植 dynamicCordis 工具族）时，先做"宿主外进程执行器"（子进程 Node/deno 跑宿主半区，IPC 用 Typert Remote）——它绕开 V8 内嵌的全部编译/内存问题，语义上最接近官方的 `node:vm` 隔离模型 | — |

## 2. 结论

**本轮不做**。判定依据（与任务给定标准逐条对照）：
1. deno_core：估算使 release 全量编译时间翻倍（+50%~100% 且链接内存峰值逼近/超过 2.9G 物理内存）→ 触发"翻倍以上或内存不可控"红线。
2. quickjs/rquickjs：编译可控但语义差距过大（无 Node 兼容、与官方 client 半区无法复用、引入第二引擎分叉）→ 不满足"与官方 cordis 语义对齐"的任务目标。
3. 已落地：`crates/host/dsh-host/src/plugin_manager/dynamic.rs` 的 `trait DynamicPluginRuntime`（`define/undefine/run/stop/inspect` 五方法，对应官方 `dynamicCordisRunner` 方法面）、默认实现 `NoDynamicPluginRuntime`（每个方法返回 `DynamicPluginError::Unimplemented`，经网关映射为 wire 错误 `dynamic-runner/unimplemented`）、注册点 `install_dynamic_plugin_runtime`（挂到 Typert 网关命名空间 `dynamicCordisRunner`）。
4. 重开条件：宿主外进程执行器方案立项，或官方语义收缩到"纯脚本动态插件"。

## 3. 官方语义差距备忘（接口层已按此建模，后续实现不得偏离）

- 方法面：`define/undefine/run/stop/inspect`（另有 `@Remote` 的 `runHostHalf/getClientCode/invoke`，属客户端半区通道，接口层一并留位）。
- 写路径全部 HMR 串行化（与 5.2 的 `runExclusive` 等价锁共用）。
- 审批：官方动态执行带 approval 状态机；Rust 侧接口层的 `DynamicPluginRequest` 预留 `approval` 字段，实现时必须先过宿主审批再求值。
