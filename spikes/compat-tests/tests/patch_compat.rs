//! 6.2 cordis patch/profile 组合兼容（配置层）。
//!
//! 用官方 cordis.patch.yml（dsh-v0.2.3-alpha.4 = 移植目标 tag；npm 0.2.0-rc.2
//! 发行 bundle）过 Rust 组合层：`load_patch_file` 解析、`compose_entries`
//! 合并（include 插件 applyEntryPatches 的 Rust 对应物）、`load_profile`
//! 的 bundle 层解析 + 用户层 `cordis.patch.yml` 叠加。
//!
//! 逐字节对照由 run_patch_crosscheck.py 完成（跑官方 TS applyEntryPatches）；
//! 这里钉住矩阵结论：键路径定位、行级替换语义、`!!js` 符号化、报错语义。
//!
//! 角色纪律：断言失败信息必须包含被断言表达式的变量。

use dsh_app_boot::plugin_profile;
use dsh_app_boot::{compose_entries, load_patch_file, load_profile, ProfileLayer};
use serde_json::{json, Value};

/// Official fixture inputs live in the JS asset repository
/// (`tests/compat-fixtures`). Resolve at runtime; fail loudly when absent.
fn fixtures_dir() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("DSH_COMPAT_FIXTURES_DIR") {
        return std::path::PathBuf::from(dir);
    }
    if let Some(js) = std::env::var_os("DSH_JS_DIR") {
        let candidate = std::path::PathBuf::from(js).join("tests/compat-fixtures");
        if candidate.is_dir() {
            return candidate;
        }
    }
    panic!("缺少兼容性测试 fixtures：请设置 DSH_COMPAT_FIXTURES_DIR，或把 DSH_JS_DIR 指向 deepseek-harness-rs-js（fixtures 位于 tests/compat-fixtures）");
}

fn patch_fixture(name: &str) -> Vec<dsh_app_boot::PatchOptions> {
    let path = fixtures_dir().join("official-repo/patches").join(name);
    load_patch_file(&path)
        .unwrap_or_else(|error| panic!("load_patch_file({}) failed: {error}", path.display()))
}

fn npm_patch_fixture(name: &str) -> Vec<dsh_app_boot::PatchOptions> {
    let path = fixtures_dir().join("official-npm/patches").join(name);
    load_patch_file(&path)
        .unwrap_or_else(|error| panic!("load_patch_file({}) failed: {error}", path.display()))
}

fn entry_ids(entries: &[Value]) -> Vec<String> {
    entries
        .iter()
        .filter_map(|entry| entry.get("id").and_then(Value::as_str).map(str::to_string))
        .collect()
}

fn find_entry<'a>(entries: &'a [Value], id: &str) -> &'a Value {
    entries
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(id))
        .unwrap_or_else(|| {
            panic!(
                "entry id={id:?} not present; ids={:?}",
                entry_ids(entries)
            )
        })
}

// ---------------------------------------------------------------------------
// 解析层：官方 cordis.patch.yml 全量可解析
// ---------------------------------------------------------------------------

#[test]
fn official_patch_files_parse_into_entry_patches() {
    let base = patch_fixture("alpha4-base.cordis.patch.yml");
    // The official base bundle carries ONE big insert plus later rows; the
    // matrix pins the patch count and the row count inside them.
    let total_rows: usize = base
        .iter()
        .map(|patch| {
            patch
                .get("insert")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0)
        })
        .sum();
    assert!(
        !base.is_empty(),
        "alpha4-base.cordis.patch.yml must parse into at least one patch, got {}",
        base.len()
    );
    assert!(
        total_rows >= 30,
        "official base bundle inserts the shared core ({total_rows} rows parsed; official file lists dozens of rows)"
    );

    for (name, minimum_rows) in [
        ("alpha4-feishu.cordis.patch.yml", 1),
        ("alpha4-subagent-cordis.patch.yml", 1),
        ("alpha4-auto-review.cordis.patch.yml", 1),
        ("alpha4-session-search.cordis.patch.yml", 1),
    ] {
        let real_name = if name.contains("subagent") {
            "alpha4-subagent-codex.cordis.patch.yml"
        } else {
            name
        };
        let patches = patch_fixture(real_name);
        let total_rows: usize = patches
            .iter()
            .map(|patch| {
                patch
                    .get("insert")
                    .and_then(Value::as_array)
                    .map(Vec::len)
                    .unwrap_or(0)
            })
            .sum();
        assert!(
            total_rows >= minimum_rows,
            "{real_name}: expected >= {minimum_rows} inserted rows, got {total_rows}"
        );
    }

    // npm 发行 bundle patch（0.2.0-rc.2 schedule bundle）同样可解析。
    let schedule = npm_patch_fixture("schedule-bundle.cordis.patch.yml");
    assert!(
        !schedule.is_empty(),
        "npm schedule-bundle patch must parse, got {} patches",
        schedule.len()
    );
}

#[test]
fn official_patch_error_semantics_match_official() {
    let dir = std::env::temp_dir().join(format!("dsh-compat-patch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // 顶层不是数组 -> 明确报错（官方 entryListSchema 数组约束）。
    let scalar = dir.join("scalar.yml");
    std::fs::write(&scalar, "just a string\n").unwrap();
    let outcome = load_patch_file(&scalar);
    assert!(
        outcome.is_err(),
        "scalar-topped patch must fail, got {:?}",
        outcome
    );
    assert!(
        outcome
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("top-level array"),
        "scalar-topped patch error must name the array requirement, got {:?}",
        outcome
    );

    // 数组成员不是对象 -> 报错。
    let array_member = dir.join("array-member.yml");
    std::fs::write(&array_member, "- just a string\n").unwrap();
    let outcome = load_patch_file(&array_member);
    assert!(
        outcome.is_err(),
        "non-object patch entry must fail, got {:?}",
        outcome
    );

    // YAML 语法错误 -> 报错并带文件路径。
    let broken = dir.join("broken.yml");
    std::fs::write(&broken, "- id: [unclosed\n").unwrap();
    let outcome = load_patch_file(&broken);
    assert!(
        outcome.is_err(),
        "broken YAML must fail, got {:?}",
        outcome
    );
    assert!(
        outcome
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("broken.yml"),
        "broken YAML error must name the file, got {:?}",
        outcome
    );

    // 缺失文件 = 空层（官方语义）。
    let missing = load_patch_file(&dir.join("absent.yml"));
    assert_eq!(
        missing.expect("absent patch file").len(),
        0,
        "absent patch file must load as an empty layer"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// `!!js` 符号化（Rust 无 JS 引擎的既定偏差）
// ---------------------------------------------------------------------------

#[test]
fn js_typed_scalars_stay_symbolic() {
    let base = patch_fixture("alpha4-base.cordis.patch.yml");
    let mut js_rows = 0usize;
    for patch in &base {
        if let Some(rows) = patch.get("insert").and_then(Value::as_array) {
            for row in rows {
                let text = serde_json::to_string(row).expect("row serializes");
                if text.contains("__jsExpr") {
                    js_rows += 1;
                }
            }
        }
    }
    // The official base patch carries `disabled: !!js "!ctx.get(...)"` rows
    // and `!!js dshHomePath(...)` config values.
    assert!(
        js_rows > 0,
        "official base patch contains !!js rows; parsed {js_rows} symbolic rows"
    );

    let entries = compose_entries(&[base]).expect("base composes");
    let plugin_manager = find_entry(&entries, "plugin-manager");
    let disabled = plugin_manager.get("disabled");
    assert_eq!(
        disabled,
        Some(&json!({"__jsExpr": "!ctx.get('profileContext')"})),
        "plugin-manager.disabled must keep the official !!js expression symbolically, got {disabled:?}"
    );
}

// ---------------------------------------------------------------------------
// 合并层：insert/update 语义与官方一致
// ---------------------------------------------------------------------------

#[test]
fn layer_composition_matches_official_semantics() {
    let base = patch_fixture("alpha4-base.cordis.patch.yml");
    let entries = compose_entries(&[base.clone()]).expect("base composes");
    let base_ids = entry_ids(&entries);
    assert!(
        base_ids.contains(&"plugin-manager".to_string()),
        "base composition must contain plugin-manager, ids={base_ids:?}"
    );
    assert!(
        base_ids.contains(&"recordFormatCarrier".to_string()) || {
            // The alpha.4 base carries the telemetry row with
            // `recordFormat: per-batch`; find it by that config key instead
            // of pinning its id.
            entries.iter().any(|entry| {
                serde_json::to_string(entry)
                    .map(|text| text.contains("per-batch"))
                    .unwrap_or(false)
            })
        },
        "alpha4 base bundle must carry the recordFormat: per-batch telemetry row, ids={base_ids:?}"
    );

    // 插件 insert：官方 feishu patch 叠加到 base 之上 -> 追加一行。
    let feishu = patch_fixture("alpha4-feishu.cordis.patch.yml");
    let composed = compose_entries(&[base.clone(), feishu.clone()]).expect("feishu composes");
    let ids = entry_ids(&composed);
    assert!(
        ids.contains(&"feishu".to_string()),
        "feishu insert must append the row, ids={ids:?}"
    );
    assert_eq!(
        composed.len(),
        entries.len() + 1,
        "feishu insert must add exactly one row over the base ({} rows), got {}",
        entries.len(),
        composed.len()
    );

    // 行级更新（last write wins）：用户层按 id 更新 base 行 -> 整行 config
    // 被替换而不是深合并（官方 base patch 头注释明示的语义）。
    // Official update form: a flat row naming the target id (see the
    // official web-app/headless bundle patches).
    let user_update: Vec<dsh_app_boot::PatchOptions> = vec![{
        let mut patch = indexmap::IndexMap::new();
        patch.insert("id".to_string(), json!("feishu"));
        patch.insert("enabled".to_string(), json!(false));
        patch.insert("config".to_string(), json!({ "replaced": true }));
        patch
    }];
    let composed = compose_entries(&[base.clone(), feishu, user_update]).expect("update composes");
    let feishu_row = find_entry(&composed, "feishu");
    assert_eq!(
        feishu_row.get("enabled"),
        Some(&json!(false)),
        "user-layer update must set enabled=false on feishu, row={feishu_row}"
    );
    assert_eq!(
        feishu_row.get("config"),
        Some(&json!({"replaced": true})),
        "user-layer update must REPLACE the whole config (official per-row semantics), row={feishu_row}"
    );

    // 定位不存在的 id -> compose 不炸；该行为官方同为 no-op 警告面。
    let dangling: Vec<dsh_app_boot::PatchOptions> = vec![{
        let mut patch = indexmap::IndexMap::new();
        patch.insert("id".to_string(), json!("no-such-row"));
        patch.insert("enabled".to_string(), json!(false));
        patch
    }];
    let composed = compose_entries(&[base.clone(), dangling]);
    assert!(
        composed.is_ok(),
        "dangling update must not fail composition, got {:?}",
        composed
    );
}

#[test]
fn official_mode_bundle_chain_composes_like_the_web_profile() {
    // The official web profile = base insert, then the web-app bundle's
    // id-addressed overrides (rows here override base rows by id, with the
    // profile's own cordis.patch.yml still to come — official header note).
    let base = patch_fixture("alpha4-base.cordis.patch.yml");
    let web_app = patch_fixture("alpha4-web-app.cordis.patch.yml");
    let entries = compose_entries(&[base, web_app]).expect("base+web-app composes");

    // Overridden row: the web-app config REPLACES the base config wholesale.
    let system_prompt = find_entry(&entries, "system-prompt");
    let config = system_prompt.get("config").cloned().unwrap_or(json!(null));
    assert!(
        config.get("personaPrefix").is_some(),
        "web-app system-prompt row must carry the web personaPrefix (config replaced), config={config}"
    );

    // A row the web-app bundle only overrides (session-query-sqlite) keeps
    // its base identity while taking the web config.
    let sqlite = find_entry(&entries, "session-query-sqlite");
    assert_eq!(
        sqlite.get("config").cloned().unwrap_or(json!(null)),
        json!({"path": ":memory:", "openAt": "never"}),
        "web-app session-query-sqlite override must restate the full web config, row={sqlite}"
    );

    // headless bundle over base: flat-row disable of a base row (hmr) and
    // !!js config values surviving symbolically.
    let base = patch_fixture("alpha4-base.cordis.patch.yml");
    let headless = patch_fixture("alpha4-headless.cordis.patch.yml");
    let entries = compose_entries(&[base, headless]).expect("base+headless composes");
    let hmr = find_entry(&entries, "hmr");
    assert_eq!(
        hmr.get("disabled"),
        Some(&json!(true)),
        "headless bundle must disable the base hmr row, row={hmr}"
    );
    let runner = find_entry(&entries, "headless-runner");
    let task = runner.pointer("/config/task").cloned().unwrap_or(json!(null));
    assert_eq!(
        task,
        json!({"__jsExpr": "ctx.headlessStartup.task"}),
        "headless-runner task must keep the official !!js expression symbolically, got {task}"
    );
}

// ---------------------------------------------------------------------------
// profile 层：bundle 解析 + 用户 cordis.patch.yml 叠加
// ---------------------------------------------------------------------------

#[test]
fn profile_load_resolves_official_bundle_layer_and_user_patch() {
    let home = std::env::temp_dir().join(format!("dsh-compat-home-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let profile_dir = home.join("profiles").join("default");
    std::fs::create_dir_all(&profile_dir).unwrap();

    // bundle 目录 = 官方 base bundle（package.json + cordis.patch.yml）。
    let bundle_dir = home.join("bundles").join("base");
    std::fs::create_dir_all(&bundle_dir).unwrap();
    std::fs::copy(
        fixtures_dir().join("official-repo/package-json/alpha4-base-bundle.json"),
        bundle_dir.join("package.json"),
    )
    .expect("copy official base bundle manifest");
    std::fs::copy(
        fixtures_dir().join("official-repo/patches/alpha4-base.cordis.patch.yml"),
        bundle_dir.join("cordis.patch.yml"),
    )
    .expect("copy official base patch");

    // profile manifest 引用该 bundle（官方 base-backed profile 形态）。
    std::fs::write(
        profile_dir.join("package.json"),
        json!({
            "name": "compat-default",
            "version": "0.0.0",
            "dsh": { "profile": { "bundles": [bundle_dir.to_string_lossy()] } }
        })
        .to_string(),
    )
    .expect("write profile manifest");

    // 用户层 patch：按 id 更新官方行（官方 base patch 头注释的引用方式）。
    std::fs::write(
        profile_dir.join("cordis.patch.yml"),
        "- id: plugin-manager\n  enabled: false\n",
    )
    .expect("write user patch");

    let profile = load_profile("default", &home)
        .unwrap_or_else(|error| panic!("load_profile over official base bundle failed: {error}"));
    assert_eq!(
        profile.layers.len(),
        1,
        "one official bundle layer expected, got {} layers",
        profile.layers.len()
    );
    let ProfileLayer { package_name, patches, .. } = &profile.layers[0];
    assert_eq!(
        package_name,
        &bundle_dir.to_string_lossy().to_string(),
        "bundle layer must record the resolved directory"
    );
    assert!(
        !patches.is_empty(),
        "bundle layer must carry the official patch rows"
    );
    assert_eq!(
        profile.patches.len(),
        1,
        "user cordis.patch.yml must load as its own layer, got {} patches",
        profile.patches.len()
    );

    // 组合结果 = 官方行 + 用户更新生效。
    let entries = compose_entries(&[profile.layers[0].patches.clone(), profile.patches.clone()])
        .expect("profile layers compose");
    let row = find_entry(&entries, "plugin-manager");
    assert_eq!(
        row.get("enabled"),
        Some(&json!(false)),
        "user patch must disable the official plugin-manager row, row={row}"
    );
    assert!(
        row.get("disabled").is_some(),
        "official row's !!js disabled expression must survive the user update, row={row}"
    );

    // user_layer=false（官方 userLayer 恢复路径）跳过用户层。
    let profile = dsh_app_boot::load_profile_with_user_layer("default", &home, false)
        .unwrap_or_else(|error| panic!("user_layer=false load failed: {error}"));
    assert!(
        profile.patches.is_empty(),
        "user_layer=false must skip the user patch layer, got {} patches",
        profile.patches.len()
    );
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn profile_load_rejects_broken_user_patch_but_user_layer_false_recovers() {
    let home = std::env::temp_dir().join(format!("dsh-compat-home2-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    let profile_dir = home.join("profiles").join("default");
    std::fs::create_dir_all(&profile_dir).unwrap();
    std::fs::write(
        profile_dir.join("package.json"),
        json!({"name": "compat-default", "version": "0.0.0"}).to_string(),
    )
    .expect("write minimal profile manifest");
    std::fs::write(profile_dir.join("cordis.patch.yml"), "- [broken\n").expect("write broken patch");

    let outcome = load_profile("default", &home);
    assert!(
        outcome.is_err(),
        "broken user patch must fail the load, got {:?}",
        outcome
    );
    let recovered = dsh_app_boot::load_profile_with_user_layer("default", &home, false);
    assert!(
        recovered.is_ok(),
        "user_layer=false must recover a broken user layer, got {:?}",
        recovered
    );
    let _ = std::fs::remove_dir_all(&home);
}

// profile 的 package 路径解析（plugin_profile::package_path）与官方
// node_modules 布局一致（scoped 两段）。
#[test]
fn profile_package_path_follows_npm_layout() {
    let home = std::env::temp_dir().join(format!("dsh-compat-home3-{}", std::process::id()));
    let profile_dir = home.join("profiles").join("default");
    let scoped = plugin_profile::package_path(&profile_dir, "@deepseek-ai/dsh-tool-cordis")
        .expect("scoped package path resolves");
    assert_eq!(
        scoped,
        profile_dir.join("node_modules").join("@deepseek-ai").join("dsh-tool-cordis"),
        "scoped package must resolve to the npm node_modules layout, got {}",
        scoped.display()
    );
    let _ = std::fs::remove_dir_all(&home);
}
