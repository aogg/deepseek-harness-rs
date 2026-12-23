//! 6.3 兼容预检矩阵（第五步 5.3 的验证）。
//!
//! 用官方插件真实 package.json（fixtures/，见 fetch_fixtures.py 的来源记录）
//! 过 Rust 预检 `evaluate_plugin_compatibility`，并按官方
//! `packages/boot/app-boot/tests/plugin-compatibility.spec.ts`
//! （dsh-v0.2.3-alpha.4）的期望逐行对照：放行 / 拒收 / 报错三态 +
//! compatibility.json 豁免往返。运行时版本逐行显式钉住，便于交叉验证
//! （run_precheck_crosscheck.py 用官方 semver 包对同一批输入求真）。
//!
//! 角色纪律：断言失败信息必须包含被断言表达式的变量。

use dsh_app_boot::plugin_compatibility::{
    evaluate_plugin_compatibility, is_exact_plugin_version, plugin_compatibility_warning,
    runtime_version_of, PluginCompatibility,
};
use dsh_app_boot::profile_compatibility::{
    read_profile_compatibility, set_profile_version_exemption, validate_plugin_version_exemption,
    PROFILE_COMPATIBILITY_FILENAME,
};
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

fn official_repo_manifest(name: &str) -> Value {
    let path = fixtures_dir().join("official-repo/package-json").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read official fixture {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

fn official_npm_manifest(name: &str) -> Value {
    let path = fixtures_dir().join("official-npm/package-json").join(name);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("read official fixture {}: {error}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("parse {}: {error}", path.display()))
}

/// Same three states the cross-check driver reports.
#[derive(Debug, PartialEq, Eq)]
enum Decision {
    Pass,
    Reject,
    Exempted,
    Error,
}

fn state_of(
    manifest: &Value,
    exemptions: &std::collections::BTreeMap<String, Vec<String>>,
    runtime: &str,
) -> Result<Decision, String> {
    let runtime = runtime_version_of(runtime).expect("pinned runtime versions parse as semver");
    match evaluate_plugin_compatibility(manifest, exemptions, &runtime) {
        Ok(None) => Ok(Decision::Pass),
        Ok(Some(issue)) => Ok(if issue.exempted {
            Decision::Exempted
        } else {
            Decision::Reject
        }),
        Err(error) => Err(error),
    }
}

fn unmet_of(
    manifest: &Value,
    runtime: &str,
) -> std::collections::BTreeMap<String, String> {
    let runtime = runtime_version_of(runtime).expect("pinned runtime versions parse as semver");
    match evaluate_plugin_compatibility(manifest, &Default::default(), &runtime) {
        Ok(None) => Default::default(),
        Ok(Some(issue)) => issue.requirements,
        Err(_) => Default::default(),
    }
}

// ---------------------------------------------------------------------------
// 真实官方 package.json 行（生态现实：全部无 engines.dsh，peers 为
// workspace:* 或 npm 精确版本）
// ---------------------------------------------------------------------------

#[test]
fn real_official_manifests_preflight_matrix() {
    let cases: Vec<(&str, Value, &str, Decision, Vec<String>)> = vec![
        // (label, manifest, runtime, expected state, expected unmet keys)
        (
            "alpha4-plugin-manager@0.2.3-alpha.4 vs runtime 0.2.3-alpha.4 (workspace peers)",
            official_repo_manifest("alpha4-plugin-manager.json"),
            "0.2.3-alpha.4",
            Decision::Pass,
            vec![],
        ),
        (
            "alpha4-plugin-manager@0.2.3-alpha.4 vs Rust runtime 0.1.3-alpha.38 (workspace peers follow the RUNNING version)",
            official_repo_manifest("alpha4-plugin-manager.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "npm plugin-manager@0.2.0-rc.2 vs its own runtime 0.2.0-rc.2 (exact peers)",
            official_npm_manifest("plugin-manager.json"),
            "0.2.0-rc.2",
            Decision::Pass,
            vec![],
        ),
        (
            "npm plugin-manager@0.2.0-rc.2 vs Rust runtime 0.1.3-alpha.38 (exact peers unmet)",
            official_npm_manifest("plugin-manager.json"),
            "0.1.3-alpha.38",
            Decision::Reject,
            vec![
                "@deepseek-ai/dsh-brand".to_string(),
                "@deepseek-ai/dsh-hmr".to_string(),
                "@deepseek-ai/dsh-host-plugin-inventory".to_string(),
                "@deepseek-ai/dsh-sandbox".to_string(),
                "@deepseek-ai/dsh-sandbox-policy".to_string(),
                "@deepseek-ai/dsh-subprocess".to_string(),
                "@deepseek-ai/dsh-tools".to_string(),
                "@deepseek-ai/dsh-typert-protocol".to_string(),
                "@deepseek-ai/dsh-user-approval".to_string(),
            ],
        ),
        (
            "npm client-ui-cordis@0.2.0-rc.2 vs Rust runtime (no dsh peers -> pass)",
            official_npm_manifest("client-ui-cordis.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "npm schedule-bundle@0.2.0-rc.2 vs Rust runtime (bundle-only manifest -> pass)",
            official_npm_manifest("schedule-bundle.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "repo subagent-codex@0.3.0-rc.4 vs Rust runtime (workspace peers -> pass)",
            official_repo_manifest("subagent-codex.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "repo feishu@0.3.0-rc.4 vs Rust runtime (only non-dsh dsh-prefixed... none are dsh peers? cli-account/skill/subprocess are dsh peers, workspace:*)",
            official_repo_manifest("feishu.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "repo session-telemetry-otel@0.3.0-rc.4 vs Rust runtime (workspace peers -> pass)",
            official_repo_manifest("session-telemetry-otel.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
        (
            "repo tool-cordis@0.3.0-rc.4 vs Rust runtime (cordis-only peers -> pass)",
            official_repo_manifest("tool-cordis.json"),
            "0.1.3-alpha.38",
            Decision::Pass,
            vec![],
        ),
    ];
    for (label, manifest, runtime, expected, expected_keys) in cases {
        let state = state_of(&manifest, &Default::default(), runtime);
        match expected {
            Decision::Pass => {
                let state = state
                    .unwrap_or_else(|error| panic!("{label}: expected Pass, got Err({error})"));
                assert_eq!(
                    state,
                    Decision::Pass,
                    "{label}: expected Pass, got {state:?}"
                );
                let unmet = unmet_of(&manifest, runtime);
                assert!(
                    unmet.is_empty(),
                    "{label}: expected no unmet requirements, got {unmet:?}"
                );
            }
            Decision::Reject => {
                let state = state
                    .unwrap_or_else(|error| panic!("{label}: expected Reject, got Err({error})"));
                assert_eq!(
                    state,
                    Decision::Reject,
                    "{label}: expected Reject, got {state:?}"
                );
                let unmet = unmet_of(&manifest, runtime);
                let keys: Vec<String> = unmet.keys().cloned().collect();
                assert_eq!(
                    keys, expected_keys,
                    "{label}: unmet requirement keys differ from the official expectation"
                );
            }
            other => panic!("{label}: matrix row expects {other:?}; this table only lists Pass/Reject"),
        }
    }
}

// ---------------------------------------------------------------------------
// engines.dsh / 范围语法行（合成变体，官方 spec 逐行对应）
// ---------------------------------------------------------------------------

fn synthesized(manifest: Value) -> Value {
    // Keep real identity fields; a manifest without name/version cannot
    // carry an unmet decision (official requires both before reporting).
    let mut base = official_npm_manifest("client-ui-cordis.json");
    let object = base.as_object_mut().expect("fixture manifest object");
    let patch = manifest.as_object().expect("synthesized patch object");
    for (key, value) in patch {
        object.insert(key.clone(), value.clone());
    }
    base
}

#[test]
fn engines_and_range_semantics_match_official_spec() {
    let runtime = "0.1.3-alpha.38";

    // 官方 spec：prereleases participate；这些范围都放行。
    for range in [
        "*",
        "^0.1.0",
        "~0.1.0",
        ">=0.1.0 <0.2.0",
        "0.1.x",
        "0.1.0 - 0.1.9",
        "^0.2.0 || ^0.1.0",
        runtime,
    ] {
        let manifest = synthesized(json!({ "engines": { "dsh": range } }));
        let state = state_of(&manifest, &Default::default(), runtime)
            .unwrap_or_else(|error| panic!("engines.dsh {range:?} vs {runtime}: expected Pass, got Err({error})"));
        assert_eq!(
            state,
            Decision::Pass,
            "engines.dsh {range:?} vs {runtime}: expected Pass, got {state:?}"
        );
    }

    // 官方 spec：fail closed —— 不满足或畸形范围一律记为 unmet（不是 Err）。
    for range in [
        "^0.2.0",
        ">=0.1.7",
        "broken",
        "",
        " ",
        "workspace:>=0.2.0",
        "file:../dsh",
        "npm:dsh@*",
        "workspace:^",
        "workspace:*",
        "workspace:~",
    ] {
        let manifest = synthesized(json!({ "engines": { "dsh": range } }));
        let outcome = state_of(&manifest, &Default::default(), runtime);
        let state = outcome.unwrap_or_else(|error| {
            panic!(
                "engines.dsh {range:?} vs {runtime}: official records it UNMET (fail closed), Rust returned Err({error})"
            )
        });
        assert_eq!(
            state,
            Decision::Reject,
            "engines.dsh {range:?} vs {runtime}: official fails closed (Reject), got {state:?}"
        );
        let unmet = unmet_of(&manifest, runtime);
        assert_eq!(
            unmet.get("engines.dsh").map(String::as_str),
            Some(range),
            "engines.dsh {range:?} vs {runtime}: unmet requirement must echo the exact range"
        );
    }

    // engines.dsh 存在时 peers 被忽略（官方：engines 单独裁决）。
    let manifest = synthesized(json!({
        "engines": { "dsh": "*" },
        "peerDependencies": { "@deepseek-ai/dsh-tools": "^99.0.0" },
    }));
    let state = state_of(&manifest, &Default::default(), runtime)
        .unwrap_or_else(|error| panic!("engines.dsh=* must ignore peers, got Err({error})"));
    assert_eq!(
        state,
        Decision::Pass,
        "engines.dsh=* with unmet peer: expected Pass (peers ignored), got {state:?}"
    );

    // engines 存在但无 dsh 键 -> 回落到 peers（官方 Object.hasOwn 语义）。
    let manifest = synthesized(json!({
        "engines": { "node": ">=20" },
        "peerDependencies": { "@deepseek-ai/dsh-tools": "^99.0.0" },
    }));
    let state = state_of(&manifest, &Default::default(), runtime)
        .unwrap_or_else(|error| panic!("engines.node only must fall through to peers, got Err({error})"));
    assert_eq!(
        state,
        Decision::Reject,
        "engines.node only with unmet dsh peer: expected Reject, got {state:?}"
    );

    // peers 只记不满足的那些（官方 intersection 语义）。
    let manifest = synthesized(json!({
        "peerDependencies": {
            "@deepseek-ai/dsh": "^0.1.0",
            "@deepseek-ai/dsh-session": ">=0.2.0",
            "@deepseek-ai/dsh-tools": "<0.1.0",
            "@deepseek-ai/cordis": "^99.0.0",
        },
    }));
    let state = state_of(&manifest, &Default::default(), runtime)
        .unwrap_or_else(|error| panic!("peer intersection row errored: {error}"));
    assert_eq!(state, Decision::Reject, "peer intersection: expected Reject, got {state:?}");
    let unmet = unmet_of(&manifest, runtime);
    let keys: Vec<&str> = unmet.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["@deepseek-ai/dsh-session", "@deepseek-ai/dsh-tools"],
        "peer intersection: only unmet dsh peers must be recorded, got {keys:?}"
    );
    assert_eq!(
        unmet.get("@deepseek-ai/dsh-session").map(String::as_str),
        Some(">=0.2.0"),
        "peer intersection: unmet record must echo the peer's range"
    );

    // workspace peers 指向运行版本（官方 uses-the-source-runtime 语义）。
    for range in ["workspace:^", "workspace:~", "workspace:*"] {
        let manifest = synthesized(json!({
            "peerDependencies": { "@deepseek-ai/dsh-session": range },
        }));
        let state = state_of(&manifest, &Default::default(), runtime)
            .unwrap_or_else(|error| panic!("peer {range:?} vs {runtime}: expected Pass, got Err({error})"));
        assert_eq!(
            state,
            Decision::Pass,
            "peer {range:?} vs {runtime}: workspace peers follow the running version, got {state:?}"
        );
    }

    // 非法 peer 形状报错（官方 throw 语义）。
    for peers in [json!(null), json!([]), json!("bad"), json!(1), json!(false)] {
        let manifest = synthesized(json!({ "peerDependencies": peers }));
        let outcome = state_of(&manifest, &Default::default(), runtime);
        assert!(
            outcome.is_err(),
            "peerDependencies {peers}: official throws; Rust must error, got {outcome:?}"
        );
    }

    // 非字符串 peer 范围报错。
    let manifest = synthesized(json!({
        "peerDependencies": { "@deepseek-ai/dsh-tools": 1 },
    }));
    let outcome = state_of(&manifest, &Default::default(), runtime);
    assert!(
        outcome.is_err(),
        "non-string peer range: official throws; Rust must error, got {outcome:?}"
    );

    // engines / engines.dsh 非对象 / 非字符串报错。
    for (label, engines) in [
        ("engines = null", json!(null)),
        ("engines = []", json!([])),
        ("engines = \"bad\"", json!("bad")),
    ] {
        let manifest = synthesized(json!({ "engines": engines }));
        let outcome = state_of(&manifest, &Default::default(), runtime);
        assert!(
            outcome.is_err(),
            "{label}: official throws; Rust must error, got {outcome:?}"
        );
    }
    let manifest = synthesized(json!({ "engines": { "dsh": 1 } }));
    let outcome = state_of(&manifest, &Default::default(), runtime);
    assert!(
        outcome.is_err(),
        "engines.dsh = 1: official throws; Rust must error, got {outcome:?}"
    );

    // 无 name/version 时 unmet 无法成行 -> 报错（官方 identity 语义）。
    let manifest = json!({
        "peerDependencies": { "@deepseek-ai/dsh-tools": "^99.0.0" },
    });
    let outcome = state_of(&manifest, &Default::default(), runtime);
    assert!(
        outcome.is_err(),
        "unmet requirements without manifest identity: official throws; Rust must error, got {outcome:?}"
    );

    // warnings 文案带上 plugin key 与豁免指引（官方 pluginCompatibilityWarning）。
    let manifest = synthesized(json!({
        "peerDependencies": { "@deepseek-ai/dsh-tools": "^99.0.0" },
    }));
    let runtime_version = runtime_version_of(runtime).expect("pinned runtime parses");
    let issue = evaluate_plugin_compatibility(&manifest, &Default::default(), &runtime_version)
        .expect("identity-complete manifest")
        .expect("unmet requirements expected");
    let warning = plugin_compatibility_warning(&issue);
    let key = format!("{}@{}", issue.name, issue.version);
    assert!(
        warning.contains(&key),
        "warning {warning:?} must contain the plugin key {key}"
    );
    assert!(
        warning.contains("allow-version"),
        "warning {warning:?} must mention the exact-version exemption remedy (allow-version)"
    );
}

// ---------------------------------------------------------------------------
// 豁免往返（compatibility.json）
// ---------------------------------------------------------------------------

fn temp_profile(label: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dsh-compat-exemption-{label}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create temp profile dir");
    dir
}

#[tokio::test]
async fn version_exemption_roundtrip_matches_official_semantics() {
    let runtime = "0.1.3-alpha.38";
    let plugin_key = "@deepseek-ai/dsh-plugin-manager@0.2.0-rc.2";
    let manifest = official_npm_manifest("plugin-manager.json");

    let profile = temp_profile("roundtrip");
    // 1) 无豁免文件 -> unmet 且未豁免。
    let state = state_of(&manifest, &Default::default(), runtime)
        .unwrap_or_else(|error| panic!("baseline preflight errored: {error}"));
    assert_eq!(state, Decision::Reject, "baseline (no exemptions): expected Reject, got {state:?}");

    // 2) 授予必须显式接受风险。
    let refused = set_profile_version_exemption(
        &profile, plugin_key, runtime, runtime, true, false,
    )
    .await;
    assert!(
        refused.is_err(),
        "grant without accept-risk must be refused, got {refused:?}"
    );

    // 3) 只能授予当前运行版本。
    let mismatch = set_profile_version_exemption(
        &profile, plugin_key, "9.9.9", runtime, true, true,
    )
    .await;
    assert!(
        mismatch.is_err(),
        "grant for a foreign runtime must be refused, got {mismatch:?}"
    );

    // 4) 正常授予 -> 评估结果 exempted=true。
    set_profile_version_exemption(&profile, plugin_key, runtime, runtime, true, true)
        .await
        .unwrap_or_else(|error| panic!("grant with accept-risk failed: {error}"));
    let exemptions: std::collections::BTreeMap<String, Vec<String>> =
        dsh_app_boot::profile_compatibility::read_profile_version_exemptions(&profile);
    let state = state_of(&manifest, &exemptions, runtime)
        .unwrap_or_else(|error| panic!("post-grant preflight errored: {error}"));
    assert_eq!(
        state,
        Decision::Exempted,
        "post-grant: expected Exempted, got {state:?}"
    );
    let compatibility = read_profile_compatibility(&profile);
    assert!(
        compatibility.warnings.is_empty(),
        "post-grant compatibility.json must carry no warnings, got {:?}",
        compatibility.warnings
    );

    // 5) 撤销 -> 回到 Reject；撤销其他运行版本不误删现有记录。
    set_profile_version_exemption(&profile, plugin_key, "0.1.3-alpha.37", runtime, false, false)
        .await
        .unwrap_or_else(|error| panic!("foreign-runtime revocation must be allowed: {error}"));
    let state_after_foreign_revoke = state_of(
        &manifest,
        &dsh_app_boot::profile_compatibility::read_profile_version_exemptions(&profile),
        runtime,
    )
    .unwrap_or_else(|error| panic!("post-foreign-revoke preflight errored: {error}"));
    assert_eq!(
        state_after_foreign_revoke,
        Decision::Exempted,
        "revoking a foreign runtime must keep the grant, got {state_after_foreign_revoke:?}"
    );
    set_profile_version_exemption(&profile, plugin_key, runtime, runtime, false, false)
        .await
        .unwrap_or_else(|error| panic!("revoke failed: {error}"));
    let exemptions_after: std::collections::BTreeMap<String, Vec<String>> =
        dsh_app_boot::profile_compatibility::read_profile_version_exemptions(&profile);
    let state = state_of(&manifest, &exemptions_after, runtime)
        .unwrap_or_else(|error| panic!("post-revoke preflight errored: {error}"));
    assert_eq!(
        state, Decision::Reject,
        "post-revoke: expected Reject, got {state:?}"
    );
    // The official checker writes "{}" instead of removing the file; the
    // Rust side must keep the same shape.
    let file_after = std::fs::read_to_string(profile.join(PROFILE_COMPATIBILITY_FILENAME))
        .unwrap_or_else(|error| panic!("compatibility.json must survive the last revoke: {error}"));
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&file_after)
            .unwrap_or_else(|error| panic!("compatibility.json after revoke must stay valid JSON: {error} ({file_after:?})")),
        serde_json::json!({}),
        "compatibility.json after the last revoke must hold an empty map, got {file_after:?}"
    );
    let _ = std::fs::remove_dir_all(&profile);
}

#[tokio::test]
async fn exemption_validation_rejects_non_exact_identities() {
    for package_version in [
        "@deepseek-ai/dsh-plugin-manager@^0.2.0",
        "@deepseek-ai/dsh-plugin-manager",
        "plugin-manager@0.2.0-rc.2+build", // build metadata keeps isExactPluginVersion true... verify via helper
        "0.2.0-rc.2",
    ] {
        // Only the clearly non-exact forms must fail validation.
        let validated = validate_plugin_version_exemption(package_version, "0.1.3-alpha.38");
        let exact = package_version.contains('@') && {
            let (_, version) =
                dsh_app_boot::profile_compatibility::split_package_version(package_version)
                    .unwrap_or_default();
            is_exact_plugin_version(&version)
        };
        assert_eq!(
            validated.is_ok(),
            exact,
            "validate_plugin_version_exemption({package_version:?}): ok={} but exactness={exact}",
            validated.is_ok()
        );
    }

    // 非 exact 运行版本同样拒绝。
    let outcome = validate_plugin_version_exemption("p@1.0.0", "^0.1.3");
    assert!(
        outcome.is_err(),
        "range runtime versions must be refused, got {outcome:?}"
    );
}

#[tokio::test]
async fn unreadable_compatibility_file_disables_rewrites() {
    let profile = temp_profile("unreadable");
    std::fs::write(profile.join(PROFILE_COMPATIBILITY_FILENAME), b"{ not json").expect("write broken file");
    let compatibility = read_profile_compatibility(&profile);
    assert!(
        !compatibility.warnings.is_empty(),
        "broken compatibility.json must report warnings, got {:?}",
        compatibility.warnings
    );
    assert!(
        !compatibility.rewritable,
        "broken compatibility.json must not be rewritable"
    );
    let refused = set_profile_version_exemption(
        &profile,
        "p@1.0.0",
        "0.1.3-alpha.38",
        "0.1.3-alpha.38",
        true,
        true,
    )
    .await;
    assert!(
        refused.is_err(),
        "grants against a broken compatibility.json must be refused, got {refused:?}"
    );
    let _ = std::fs::remove_dir_all(&profile);
}
