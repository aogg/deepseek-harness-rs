//! pluginManager remote tests (5.2): the official 12-method surface routes
//! correctly, disabled install paths return explicit failures without
//! touching the network, and exemptions/registries behave on a temp
//! profile. Enablement routing is exercised against a failing runner so no
//! browser or subprocess is needed.

use super::*;
use crate::plugin_manager::operations::{Manager, Runner};
use dsh_typert_gateway::RemoteServiceRegistry;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc, time::Duration};

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "dsh-plugin-remote-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(dir.join("profiles").join("web")).expect("profile dir");
    dir
}

fn failing_runner() -> Runner {
    Arc::new(|_operation| {
        Box::pin(async { Err("测试运行器拒绝执行".to_string()) }) as BoxFuture<'static, _>
    })
}

fn remote(home: PathBuf) -> Arc<PluginManagerRemote> {
    let ctx = cordis::Context::root();
    let manager = Manager::with_runner(home.clone(), "web".to_string(), failing_runner());
    let mut config = PluginManagerRemoteConfig::default();
    // Pin the runtime identity the grants are validated against.
    config.runtime_version = "0.1.3-alpha.38".to_string();
    Arc::new(PluginManagerRemote::build(
        &ctx,
        manager,
        home.join("profiles").join("web"),
        config,
    ))
}

impl PluginManagerRemote {
    /// The test constructor (production install goes through
    /// [`PluginManagerRemote::install`]).
    fn build(
        ctx: &cordis::Context,
        manager: Arc<Manager>,
        profile_dir: PathBuf,
        config: PluginManagerRemoteConfig,
    ) -> Self {
        Self {
            manager,
            profile_dir,
            ctx: ctx.clone(),
            config,
            write_gate: Arc::new(tokio::sync::Mutex::new(())),
        }
    }
}

#[tokio::test]
async fn the_official_method_surface_is_complete_and_mounted() {
    let home = temp_home("surface");
    let registry = RemoteServiceRegistry::new(Duration::from_secs(5));
    let ctx = cordis::Context::root();
    let manager = Manager::with_runner(home.clone(), "web".into(), failing_runner());
    PluginManagerRemote::install(
        &ctx,
        &registry,
        manager,
        home.join("profiles").join("web"),
        PluginManagerRemoteConfig::default(),
    );
    for method in OFFICIAL_METHODS {
        let endpoint = format!("pluginManager/{method}");
        assert!(
            registry.has_seen(&endpoint),
            "official method {method} must be mounted"
        );
        // Unknown methods still 404 at the gateway layer:
        let gateway_answer = registry
            .try_dispatch("pluginManager/doesNotExist", json!({}), None)
            .await;
        assert!(gateway_answer.is_err());
    }
    assert_eq!(OFFICIAL_METHODS.len(), 12);
    assert!(registry.has_seen("pluginRegistryProbe/fastest"));
}

#[tokio::test]
async fn registries_reports_the_injected_configuration() {
    let remote = remote(temp_home("registries"));
    let value = remote.dispatch("registries", json!({})).await.expect("registries");
    assert_eq!(value["registry"], Value::Null);
    assert_eq!(value["fallbackRegistries"], json!([]));
    assert_eq!(value["resolved"], Value::Null);
}

#[tokio::test]
async fn install_bundle_and_inspect_refuse_without_an_executor() {
    let remote = remote(temp_home("install"));
    let failure = remote
        .dispatch("installBundle", json!({ "spec": "@acme/bundle@^1.0.0" }))
        .await
        .expect_err("no executor");
    assert!(failure.contains("执行器未启用"), "{failure}");
    assert!(failure.contains("npm"), "diagnostic names the disabled network");

    let refused = remote
        .dispatch("inspect", json!({ "spec": "@acme/bundle" }))
        .await
        .expect("inspect answers a refusal, not an error");
    assert_eq!(refused["status"], "refused");
    assert_eq!(refused["problem"], "network");
    assert!(refused["reason"].as_str().expect("reason").contains("未启用"));

    let missing = remote
        .dispatch("installBundle", json!({}))
        .await
        .expect_err("spec required");
    assert!(missing.contains("spec"));
}

#[tokio::test]
async fn install_lifecycle_with_no_executor_reports_not_running() {
    let remote = remote(temp_home("lifecycle"));
    let waited = remote
        .dispatch("waitForInstall", json!({ "requestId": "req-1" }))
        .await
        .expect("wait answers");
    assert_eq!(waited, Value::Null, "no install is running: official null");
    let cancelled = remote
        .dispatch("cancelInstall", json!({ "requestId": "req-1" }))
        .await
        .expect("cancel answers");
    assert_eq!(cancelled["status"], "not-running");
}

#[tokio::test]
async fn version_exemptions_round_trip_through_the_profile() {
    let home = temp_home("exemptions");
    let profile_dir = home.join("profiles").join("web");
    let remote = remote(home.clone());
    let empty = remote
        .dispatch("listVersionExemptions", json!({}))
        .await
        .expect("list");
    assert_eq!(empty["exemptions"], json!({}));

    let error = remote
        .dispatch(
            "setVersionExemption",
            json!({
                "packageVersion": "@acme/plugin@1.4.2",
                "runtimeVersion": "0.1.3-alpha.38",
                "enabled": true
            }),
        )
        .await
        .expect_err("risk acknowledgement required");
    assert!(error.contains("acceptRisk") || error.contains("--accept-risk"));

    remote
        .dispatch(
            "setVersionExemption",
            json!({
                "packageVersion": "@acme/plugin@1.4.2",
                "runtimeVersion": "0.1.3-alpha.38",
                "enabled": true,
                "acceptRisk": true
            }),
        )
        .await
        .expect("grant with explicit risk");
    let listed = remote
        .dispatch("listVersionExemptions", json!({}))
        .await
        .expect("list after grant");
    assert_eq!(
        listed["exemptions"]["@acme/plugin@1.4.2"],
        json!(["0.1.3-alpha.38"])
    );
    let _ = profile_dir;
}

#[tokio::test]
async fn remove_bundle_routes_to_the_operation_with_validation() {
    let home = temp_home("remove");
    let remote = remote(home);
    // An invalid package name is refused before any operation starts.
    let error = remote
        .dispatch("removeBundle", json!({ "spec": "../escape" }))
        .await
        .expect_err("invalid name");
    assert!(error.contains("invalid plugin package name") || error.contains("无效"));
}

#[tokio::test]
async fn set_enabled_routes_to_the_manager_and_surfaces_failures() {
    let remote = remote(temp_home("enable"));
    let missing = remote
        .dispatch("setPluginEnabled", json!({ "enabled": true }))
        .await;
    assert!(missing.is_err(), "missing id is refused");
    let error = remote
        .dispatch(
            "setPluginEnabled",
            json!({ "id": "@acme/plugin", "enabled": true }),
        )
        .await
        .expect_err("failing runner surfaces");
    assert!(error.contains("测试运行器拒绝执行") || error.contains("插件操作"));
}

#[tokio::test]
async fn install_spec_kind_grammar_matches_pnpm_forms() {
    assert_eq!(parse_install_spec_kind("github:owner/repo#abc"), InstallSpecKind::Git);
    assert_eq!(parse_install_spec_kind("git+ssh://x"), InstallSpecKind::Git);
    assert_eq!(parse_install_spec_kind("https://r.example/pkg.tgz"), InstallSpecKind::Tarball);
    assert_eq!(parse_install_spec_kind("./local/dir"), InstallSpecKind::Path);
    assert_eq!(parse_install_spec_kind("file:/tmp/x"), InstallSpecKind::Path);
    assert_eq!(parse_install_spec_kind("link:/tmp/x"), InstallSpecKind::Path);
    assert_eq!(parse_install_spec_kind("gitlab:owner/repo#abc"), InstallSpecKind::Git);
    assert_eq!(parse_install_spec_kind("git@github.com:owner/repo.git"), InstallSpecKind::Git);
    assert_eq!(parse_install_spec_kind("@acme/bundle@^1.0.0"), InstallSpecKind::Registry);
    assert_eq!(parse_install_spec_kind("https://registry.example/x"), InstallSpecKind::Registry);
}

#[tokio::test]
async fn registry_probe_answers_configured_first_serially() {
    struct AlwaysFirst;
    impl RegistryProber for AlwaysFirst {
        fn fastest(&self, registries: &[String]) -> BoxFuture<'static, Option<String>> {
            let first = registries.first().cloned();
            Box::pin(async move { first })
        }
    }
    let probe = probe::RegistryProbeService {
        configured: Some("https://registry.npmmirror.com/".to_string()),
        fallbacks: vec!["https://registry.npmjs.org/".to_string()],
        prober: Arc::new(AlwaysFirst),
    };
    assert_eq!(
        probe.fastest().await,
        json!("https://registry.npmmirror.com/")
    );

    struct NoneProber;
    impl RegistryProber for NoneProber {
        fn fastest(&self, _registries: &[String]) -> BoxFuture<'static, Option<String>> {
            Box::pin(async { None })
        }
    }
    let probe = probe::RegistryProbeService {
        configured: None,
        fallbacks: Vec::new(),
        prober: Arc::new(NoneProber),
    };
    assert_eq!(probe.fastest().await, Value::Null);
}

#[tokio::test]
async fn list_bundles_reports_profile_dependencies_with_availability() {
    let home = temp_home("bundles");
    let profile_dir = home.join("profiles").join("web");
    std::fs::write(
        profile_dir.join("package.json"),
        r#"{ "private": true, "dependencies": { "@acme/bundle": "^1.0.0" } }"#,
    )
    .expect("profile package.json");
    let remote = remote(home);
    let bundles = remote
        .dispatch("listBundles", json!({}))
        .await
        .expect("bundles");
    let rows = bundles.as_array().expect("bundle rows");
    let row = rows
        .iter()
        .find(|row| row["name"] == "@acme/bundle")
        .expect("dependency row");
    assert_eq!(row["availability"], "missing", "no node_modules copy exists");
    assert_eq!(row["installed"], false);
    assert_eq!(row["removable"], true);
    assert_eq!(row["source"], "^1.0.0");
}
