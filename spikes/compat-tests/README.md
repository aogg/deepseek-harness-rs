# 第六步兼容性测试（spikes/compat-tests）

验证"官方插件生态"在 Rust 版 DSH 上的兼容矩阵：发现 / 配置 / 预检 / 管理面 / 网关路由逐层实测，执行层边界如实记录。完整结论见 `docs/plugin-compatibility-report.zh.md`。

## Fixture 出处

`fetch_fixtures.py` 把官方插件包复制进 `fixtures/` 并写 `fixtures/provenance.json`（逐文件来源）：

- 官方 tag worktree `dsh-v0.2.3-alpha.4`（移植目标）：base/web-app/headless bundle 的 cordis.patch.yml、插件 package.json
- 官方主线克隆 `deepseek-harness`（0.3.0-rc.4）：插件 package.json（源码树形态）
- 官方 npm 安装树（0.2.0-rc.2，**已构建**）：带 lib/client.js 的完整插件树（发现层真实可装载的形态）+ 发行 bundle patch
- 合成变体（`@compat/*`，明确标注）：2MiB/资源上限等发现契约边界

官方来源目录都是只读参照，本目录内 fixture 是副本；测试数据与临时实例 home 一律放 `.dsh/tmp/compat-data/`（gitignored）。

## 用法

```bash
# 0) fixture（可重复执行，覆盖重建）
python3 spikes/compat-tests/fetch_fixtures.py

# 1) 6.2/6.3 单测矩阵（独立 crate，不进主 workspace；-j 2 编译纪律同主仓）
cargo test --manifest-path spikes/compat-tests/Cargo.toml

# 2) 交叉验证驱动（先建 bin）
cargo build --manifest-path spikes/compat-tests/Cargo.toml \
  --bin patch_compose --bin precheck_dump
python3 run_patch_crosscheck.py    # Rust compose_entries vs 官方 TS applyEntryPatches（6/6 逐字节一致）
python3 run_precheck_crosscheck.py # Rust 预检 vs 官方 semver 7.8.5（84/84 对一致）

# 3) 端到端（需要 target/release/dsh 已按 nice -n 10 -j 2 构建好；
#    web/dist、config、release/plugins 会符号链接进 target/release，做法同 spikes/bench/run_all.sh）
python3 run_discovery_e2e.py       # 6.1 发现矩阵（18 行）
python3 run_gateway_e2e.py         # 6.4 pluginManager 12 方法 + 网关（48 检查）
```

实例全部用独立临时 home（`.dsh/tmp/compat-data/*-home`），两级探活（GET / 200 → POST /api/session.list），结束时 SIGINT 清理；绝不触碰 `/root/.dsh` 真实数据。

## 断言纪律

- 断言失败信息必须包含被断言表达式的变量（角色规范）。
- 与官方对照的一律以官方实物求真：patch 合并用官方 npm 包内嵌的 `@deepseek-ai/cordis-plugin-include` 的 `applyEntryPatches`；范围判定用官方 checker 实际依赖的 `semver` 7.8.5（含官方 checker 的空串包装语义）。
