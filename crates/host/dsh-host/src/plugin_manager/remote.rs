//! `pluginManager` + `pluginRegistryProbe` Typert Remote services (5.2/5.3).
//! Rust port of the remote method face of
//! `packages/boot/plugin-manager/src/index.ts` (dsh-v0.2.3-alpha.4):
//! `PluginManager extends TypertRemoteService` with the 12 management
//! methods, HMR-serialized writes, and registry probing.
//!
//! # Official-method mapping (existing behavior is reused verbatim)
//!
//! | 官方方法 | Rust 实现 |
//! | --- | --- |
//! | `listPlugins` | plugin-inventory gateway + profile patch rows (`patchId`/`readOnlyReason`) |
//! | `listBundles` | profile `package.json` dependencies + `node_modules` 版本读侧 |
//! | `registries` | 注入的 registry 配置（默认 `{registry:null, fallbacks:[], resolved:null}`） |
//! | `inspect` | [`BundleOperationExecutor`]（默认禁用 → `refused`） |
//! | `setPluginEnabled` / `setBundleEnabled` | 既有 enable/disable 操作（`Manager::execute_enablement`，自带单飞 + 失败恢复） |
//! | `installBundle` / `waitForInstall` / `cancelInstall` | [`BundleOperationExecutor`]（默认禁用；等待返回 `null`、取消返回 `not-running`） |
//! | `removeBundle` | 既有 `remove` 操作（已具备取消/恢复语义，不拉网） |
//! | `listVersionExemptions` / `setVersionExemption` | app-boot `profile_compatibility`（compatibility.json） |
//!
//! HMR 串行化写：官方 `hmr.runExclusive(apply)` 对齐为 [`PluginManagerRemote::write_gate`]
//! —— 一把跨方法的写互斥锁，包住全部 profile 变更方法；enable/disable 的单飞
//! 语义由 `Manager` 继续保证（"另一项插件操作正在执行"）。

use std::{path::PathBuf, sync::Arc, time::Duration};

use cordis::Context;
use dsh_app_boot::profile_compatibility::{
    read_profile_compatibility, set_profile_version_exemption,
};
use dsh_host_apiproxy::fetch::handler::AbortSignal;
use dsh_typert_gateway::{RemoteHandler, RemoteServiceRegistry};
use dsh_typert_protocol::remote::{RemoteMethodDescriptor, RemoteServiceDescriptor};
use dsh_typert_protocol::RemoteError;
use futures::future::BoxFuture;
use serde::Serialize;
use serde_json::{Value, json};

use super::operations::Manager;

/// The registry-probe service namespace (official `pluginRegistryProbe`).
pub const PROBE_SERVICE_NAME: &str = "pluginRegistryProbe";

/// Wire types (official `types.ts`, camelCase).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeResult {
    pub changed: bool,
    pub application: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart_reason: Option<&'static str>,
    pub stage: &'static str,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

impl ChangeResult {
    fn applied(stage: &'static str, target: String, enabled: Option<bool>) -> Self {
        Self {
            changed: true,
            application: "applied",
            restart_reason: None,
            stage,
            target,
            enabled,
            diagnostic: None,
        }
    }
}

/// Why a change waits for the next start (official `RestartReason`). The
/// Rust host applies enablement live, so rows report `no-hmr` only when the
/// composition could not apply in-process.
fn restart_required_result(stage: &'static str, target: String, enabled: bool) -> ChangeResult {
    ChangeResult {
        changed: true,
        application: "restart-required",
        restart_reason: Some("no-hmr"),
        stage,
        target,
        enabled: Some(enabled),
        diagnostic: None,
    }
}

// ---------------------------------------------------------------------------
// Install/inspect executor boundary
// ---------------------------------------------------------------------------

/// The npm-registry boundary (official `operations.ts` pnpm runs). The
/// default build installs no executor: install/inspect return explicit
/// failures and never touch the network.
pub trait BundleOperationExecutor: Send + Sync {
    /// Ask registries what `spec` names, without installing.
    fn inspect(
        &self,
        spec: &str,
        registry: Option<&str>,
    ) -> BoxFuture<'static, Result<Value, String>>;

    /// Install `spec` into the profile and return the official
    /// `ChangeResult` JSON.
    fn install(
        &self,
        spec: &str,
        options: InstallBundleOptions,
    ) -> BoxFuture<'static, Result<Value, String>>;
}

/// Options of `installBundle` (official `InstallBundleOptions` subset).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstallBundleOptions {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub save_exact: bool,
    #[serde(default)]
    pub request_id: Option<String>,
}

/// The default executor: refuses with one explicit diagnostic. No network.
pub struct DisabledBundleExecutor;

impl BundleOperationExecutor for DisabledBundleExecutor {
    fn inspect(
        &self,
        _spec: &str,
        _registry: Option<&str>,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async {
            Err("registry 执行器未启用：本构建默认禁止 npm 拉网（inspect 不可用）".to_string())
        })
    }

    fn install(
        &self,
        _spec: &str,
        _options: InstallBundleOptions,
    ) -> BoxFuture<'static, Result<Value, String>> {
        Box::pin(async {
            Err("bundle 安装执行器未启用：本构建默认禁止 npm 拉网（installBundle 不可用，请用本地目录或 github: 来源的 add 操作）".to_string())
        })
    }
}

/// The pnpm install-spec form (official `InstallSpecKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallSpecKind {
    Registry,
    Path,
    Git,
    Tarball,
}

/// Classify one spec without touching the network (official
/// `install-spec.ts` reduced to the kind grammar).
pub fn parse_install_spec_kind(spec: &str) -> InstallSpecKind {
    let spec = spec.trim();
    let git_shorthand = ["github:", "gitlab:", "bitbucket:", "gist:"]
        .iter()
        .any(|prefix| {
            spec.get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
        });
    if git_shorthand
        || spec.starts_with("git:")
        || spec.starts_with("git+")
        || spec.starts_with("git@")
    {
        return InstallSpecKind::Git;
    }
    if spec.starts_with("http://") || spec.starts_with("https://") {
        let lower = spec.to_ascii_lowercase();
        return if lower.ends_with(".tar.gz")
            || lower.ends_with(".tgz")
            || spec.contains("/tarball/")
        {
            InstallSpecKind::Tarball
        } else {
            InstallSpecKind::Registry
        };
    }
    if spec.starts_with("./")
        || spec.starts_with("../")
        || spec.starts_with('/')
        || spec.starts_with("file:")
        || spec.starts_with("link:")
        || std::path::Path::new(spec).is_absolute()
    {
        return InstallSpecKind::Path;
    }
    InstallSpecKind::Registry
}

// ---------------------------------------------------------------------------
// Registry probe (5.3)
// ---------------------------------------------------------------------------

/// One injectable registry probe: answer the usable registry or `None`.
pub trait RegistryProber: Send + Sync {
    fn fastest(
        &self,
        registries: &[String],
    ) -> BoxFuture<'static, Option<String>>;
}

/// The default probe: ask the configured registries serially and take the
/// first one that answers (official `fastest` reduced to serial-first, so
/// the skeleton needs no concurrent measurement machinery to be useful).
pub struct SerialFirstProber {
    /// Per-attempt timeout.
    pub timeout: Duration,
}

impl RegistryProber for SerialFirstProber {
    fn fastest(&self, registries: &[String]) -> BoxFuture<'static, Option<String>> {
        let candidates: Vec<String> = registries.to_vec();
        let timeout = self.timeout;
        Box::pin(async move {
            let client = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .ok()?;
            for registry in candidates {
                let Ok(url) = reqwest::Url::parse(&registry) else {
                    continue;
                };
                if matches!(client.get(url).send().await, Ok(response) if !response.status().is_server_error())
                {
                    return Some(registry);
                }
            }
            None
        })
    }
}

// ---------------------------------------------------------------------------
// The remote service
// ---------------------------------------------------------------------------

/// Injection facts of one mounted remote plugin manager.
pub struct PluginManagerRemoteConfig {
    /// The configured first registry, or `None` (pnpm's own).
    pub registry: Option<String>,
    /// Ordered fallback registries.
    pub fallback_registries: Vec<String>,
    /// The runtime version grants are validated against.
    pub runtime_version: String,
    /// The registry prober.
    pub prober: Arc<dyn RegistryProber>,
    /// The bundle operation executor.
    pub executor: Arc<dyn BundleOperationExecutor>,
}

impl Default for PluginManagerRemoteConfig {
    fn default() -> Self {
        Self {
            registry: None,
            fallback_registries: Vec::new(),
            runtime_version: env!("CARGO_PKG_VERSION").to_string(),
            prober: Arc::new(SerialFirstProber {
                timeout: Duration::from_secs(3),
            }),
            executor: Arc::new(DisabledBundleExecutor),
        }
    }
}

/// The mounted remote service state.
pub struct PluginManagerRemote {
    manager: Arc<Manager>,
    profile_dir: PathBuf,
    ctx: Context,
    config: PluginManagerRemoteConfig,
    /// The HMR write gate: one mutex held across every profile-mutating
    /// method (official `runExclusive`).
    write_gate: Arc<tokio::sync::Mutex<()>>,
}

/// The 12 official methods, in official declaration order.
pub const OFFICIAL_METHODS: &[&str] = &[
    "listPlugins",
    "listBundles",
    "registries",
    "inspect",
    "setPluginEnabled",
    "setBundleEnabled",
    "installBundle",
    "waitForInstall",
    "cancelInstall",
    "removeBundle",
    "listVersionExemptions",
    "setVersionExemption",
];

impl PluginManagerRemote {
    /// Mount `pluginManager/*` and `pluginRegistryProbe/fastest` on the
    /// gateway registry.
    pub fn install(
        ctx: &Context,
        registry: &Arc<RemoteServiceRegistry>,
        manager: Arc<Manager>,
        profile_dir: PathBuf,
        config: PluginManagerRemoteConfig,
    ) {
        let write_gate = Arc::new(tokio::sync::Mutex::new(()));
        let remote = Arc::new(Self {
            manager,
            profile_dir,
            ctx: ctx.clone(),
            config,
            write_gate,
        });
        let probe_configured = remote.config.registry.clone();
        let probe_fallbacks = remote.config.fallback_registries.clone();
        let probe_prober = remote.config.prober.clone();
        let service = RemoteServiceDescriptor {
            key: "pluginManager".to_string(),
            namespace: "pluginManager".to_string(),
            methods: OFFICIAL_METHODS
                .iter()
                .map(|method| method_descriptor(method))
                .collect(),
        };
        registry.register_service(service, move |descriptor: &dsh_typert_protocol::remote::RemoteMethodDescriptor| -> RemoteHandler {
            let remote = remote.clone();
            let method = descriptor.method.clone();
            Arc::new(move |args, _signal| {
                let remote = remote.clone();
                let method = method.clone();
                Box::pin(async move {
                    remote.dispatch(&method, args).await.map_err(management_error)
                }) as BoxFuture<'static, _>
            })
        });
        install_registry_probe(
            registry,
            probe_configured,
            probe_fallbacks,
            probe_prober,
        );
    }

    /// Route one method call (unit-testable without the carrier).
    pub async fn dispatch(&self, method: &str, args: Value) -> Result<Value, String> {
        match method {
            "listPlugins" => self.list_plugins().await,
            "listBundles" => self.list_bundles().await,
            "registries" => Ok(json!({
                "registry": self.config.registry,
                "fallbackRegistries": self.config.fallback_registries,
                "resolved": Value::Null,
            })),
            "inspect" => self.inspect(args).await,
            "setPluginEnabled" => self.set_enabled(args).await,
            "setBundleEnabled" => self.set_enabled(args).await,
            "installBundle" => self.install_bundle(args).await,
            "waitForInstall" => Ok(self.wait_for_install(&args)),
            "cancelInstall" => Ok(self.cancel_install(&args)),
            "removeBundle" => self.remove_bundle(args).await,
            "listVersionExemptions" => self.list_version_exemptions(),
            "setVersionExemption" => self.set_version_exemption(args).await,
            other => Err(format!("未知 pluginManager 方法：{other}")),
        }
    }

    async fn list_plugins(&self) -> Result<Value, String> {
        let gateway = self
            .ctx
            .get_typed::<Arc<dsh_host_plugin_inventory::PluginInventoryGateway>>(
                "pluginInventory",
                false,
            )
            .map(|slot| slot.as_ref().clone())
            .ok_or("pluginInventory 服务未挂载")?;
        let snapshot = gateway.list().await;
        // The profile patch rows decide patchId vs unaddressable.
        let patch_names: Vec<String> = read_runtime_entries(&self.profile_dir)
            .iter()
            .filter_map(|row| row.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        let mut plugins = Vec::new();
        for entry in &snapshot.entries {
            let module = &entry.module_name;
            let value = if patch_names.iter().any(|name| name == module) {
                json!({
                    "entryId": entry.entry_id,
                    "moduleName": module,
                    "enabled": entry.enabled,
                    "fiberPhase": entry.fiber_phase,
                    "patchId": module,
                })
            } else {
                json!({
                    "entryId": entry.entry_id,
                    "moduleName": module,
                    "enabled": entry.enabled,
                    "fiberPhase": entry.fiber_phase,
                    "readOnlyReason": "unaddressable",
                })
            };
            plugins.push(value);
        }
        Ok(json!(plugins))
    }

    async fn list_bundles(&self) -> Result<Value, String> {
        let documents = dsh_app_boot::plugin_profile::read_runtime(&self.profile_dir);
        let dependencies = documents
            .documents
            .manifest
            .get("dependencies")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let patch_names: Vec<String> = read_runtime_entries(&self.profile_dir)
            .iter()
            .filter_map(|row| row.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        let mut bundles = Vec::new();
        for (name, spec) in &dependencies {
            let package_dir = dsh_app_boot::plugin_profile::package_path(&self.profile_dir, name);
            let installed = package_dir.is_ok() && package_dir.as_ref().unwrap().join("package.json").exists();
            let version = installed
                .then(|| {
                    std::fs::read_to_string(package_dir.as_ref().expect("checked").join("package.json"))
                        .ok()
                        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                        .and_then(|manifest| manifest.get("version").and_then(Value::as_str).map(str::to_string))
                })
                .flatten();
            bundles.push(json!({
                "name": name,
                "official": false,
                "availability": if installed { "profile" } else { "missing" },
                "version": version,
                "enabled": patch_names.iter().any(|patch| patch == name),
                "installed": installed,
                "source": spec,
                "optional": false,
                "removable": true,
                "rows": [],
                "overrides": [],
            }));
        }
        if let Some(issue) = documents.issue {
            // The profile is in recovery: report it on the first row so the
            // client sees why the roster may be empty (official `error`).
            bundles.push(json!({
                "name": "(profile)",
                "official": false,
                "availability": "missing",
                "enabled": false,
                "installed": false,
                "optional": false,
                "removable": false,
                "rows": [],
                "overrides": [],
                "error": { "code": "operation-error", "diagnostic": issue },
            }));
        }
        Ok(json!(bundles))
    }

    async fn inspect(&self, args: Value) -> Result<Value, String> {
        let spec = required_spec(&args)?;
        let registry = args
            .get("options")
            .and_then(|options| options.get("registry"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let kind = parse_install_spec_kind(&spec);
        match self.config.executor.inspect(&spec, registry.as_deref()).await {
            Ok(value) => Ok(value),
            Err(reason) => Ok(json!({
                "status": "refused",
                "problem": if kind == InstallSpecKind::Registry { "network" } else { "unknown" },
                "reason": reason,
                "registries": registry.map(|r| json!([r])).unwrap_or(json!([])),
            })),
        }
    }

    async fn set_enabled(&self, args: Value) -> Result<Value, String> {
        let id = args
            .get("id")
            .or_else(|| args.get("name"))
            .and_then(Value::as_str)
            .ok_or("缺少插件或 bundle 标识")?
            .to_string();
        let enabled = args
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or("缺少 enabled 布尔值")?;
        let _gate = self.write_gate.lock().await;
        let result = self
            .manager
            .execute_enablement(id.clone(), enabled, AbortSignal::new())
            .await?;
        let _ = result; // the enablement result rides the inventory refresh
        Ok(serde_json::to_value(ChangeResult::applied(
            "enable",
            id,
            Some(enabled),
        ))
        .expect("ChangeResult serializes"))
    }

    async fn install_bundle(&self, args: Value) -> Result<Value, String> {
        let spec = required_spec(&args)?;
        let options: InstallBundleOptions = args
            .get("options")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
        let _gate = self.write_gate.lock().await;
        self.config.executor.install(&spec, options).await
    }

    fn wait_for_install(&self, args: &Value) -> Value {
        // The disabled executor never registers installs; a mounted
        // executor would look up its request id here and answer the
        // settled ChangeResult (official `waitForInstall`).
        let _request_id = args.get("requestId").and_then(Value::as_str);
        Value::Null
    }

    fn cancel_install(&self, args: &Value) -> Value {
        let _request_id = args.get("requestId").and_then(Value::as_str);
        json!({ "status": "not-running" })
    }

    async fn remove_bundle(&self, args: Value) -> Result<Value, String> {
        let name = required_spec(&args)?;
        let _gate = self.write_gate.lock().await;
        // Pre-validate the package name exactly like the operation would.
        dsh_app_boot::plugin_profile::package_path(&self.profile_dir, &name)?;
        // Official `removeBundle` refuses a name the profile neither
        // installs nor selects (`ManagementFailure('not-removable')`);
        // treating an absent package as a successful removal diverged.
        let documents = dsh_app_boot::plugin_profile::read_runtime(&self.profile_dir).documents;
        let listed = documents
            .manifest
            .get("dependencies")
            .and_then(Value::as_object)
            .is_some_and(|dependencies| dependencies.contains_key(&name))
            || documents.entries.iter().any(|entry| {
                entry.get("id").and_then(Value::as_str) == Some(name.as_str())
                    || entry.get("name").and_then(Value::as_str) == Some(name.as_str())
            });
        if !listed {
            return Err(format!(
                "bundle {name} is not removable: it is neither an installed dependency nor a selected bundle (not-removable)"
            ));
        }
        let started = self
            .manager
            .dispatch(json!({ "action": "remove", "spec": name.clone() }))?;
        let id = started["operation"]["operationId"]
            .as_str()
            .ok_or("插件操作缺少标识")?
            .to_string();
        let operation = self
            .manager
            .operation_by_id(&id)
            .ok_or("插件操作不存在")?;
        let status = self.manager.wait_settled(&operation).await?;
        if status.restart_required {
            return Ok(serde_json::to_value(restart_required_result(
                "remove",
                name,
                false,
            ))
            .expect("ChangeResult serializes"));
        }
        Ok(serde_json::to_value(ChangeResult::applied(
            "remove",
            name,
            None,
        ))
        .expect("ChangeResult serializes"))
    }

    fn list_version_exemptions(&self) -> Result<Value, String> {
        let read = read_profile_compatibility(&self.profile_dir);
        Ok(json!({
            "exemptions": read.exemptions,
            "warnings": read.warnings,
        }))
    }

    async fn set_version_exemption(&self, args: Value) -> Result<Value, String> {
        let package_version = args
            .get("packageVersion")
            .and_then(Value::as_str)
            .ok_or("缺少 packageVersion")?;
        let runtime_version = args
            .get("runtimeVersion")
            .and_then(Value::as_str)
            .ok_or("缺少 runtimeVersion")?;
        let enabled = args
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or("缺少 enabled 布尔值")?;
        let accept_risk = args
            .get("acceptRisk")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let _gate = self.write_gate.lock().await;
        set_profile_version_exemption(
            &self.profile_dir,
            package_version,
            runtime_version,
            &self.config.runtime_version,
            enabled,
            accept_risk,
        )
        .await?;
        Ok(serde_json::to_value(ChangeResult::applied(
            "install",
            package_version.to_string(),
            None,
        ))
        .expect("ChangeResult serializes"))
    }
}

/// The official method descriptor set (direct unary, JSON codec).
fn method_descriptor(method: &str) -> dsh_typert_protocol::remote::RemoteMethodDescriptor {
    let mut descriptor =
        dsh_typert_protocol::remote::RemoteMethodDescriptor::direct("pluginManager", method)
            .with_description("Official plugin-manager management method");
    if matches!(method, "inspect" | "removeBundle" | "installBundle") {
        descriptor = descriptor.with_parameter("spec", None);
    }
    descriptor
}

fn management_error(reason: String) -> RemoteError {
    RemoteError::new(
        "plugin-manager/operation-error",
        reason,
        json!({}),
    )
}

fn required_spec(args: &Value) -> Result<String, String> {
    let spec = args
        .get("spec")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|spec| !spec.is_empty())
        .ok_or("缺少 spec")?;
    if spec.len() > 400 || spec.chars().any(char::is_control) {
        return Err("插件来源或包名无效".into());
    }
    Ok(spec.to_string())
}

/// The profile patch entries (`plugins.json` rows), tolerating a missing
/// document.
fn read_runtime_entries(profile_dir: &std::path::Path) -> Vec<Value> {
    dsh_app_boot::plugin_profile::read_runtime(profile_dir).documents.entries
}

/// Mount `pluginRegistryProbe.fastest` (5.3).
fn install_registry_probe(
    registry: &Arc<RemoteServiceRegistry>,
    configured: Option<String>,
    fallbacks: Vec<String>,
    prober: Arc<dyn RegistryProber>,
) {
    let service = RemoteServiceDescriptor {
        key: PROBE_SERVICE_NAME.to_string(),
        namespace: PROBE_SERVICE_NAME.to_string(),
        methods: vec![RemoteMethodDescriptor::direct(PROBE_SERVICE_NAME, "fastest")
            .with_description("Answer the usable registry: configured first, then fallbacks")],
    };
    let probe_registry = Arc::new(probe::RegistryProbeService {
        configured,
        fallbacks,
        prober,
    });
    registry.register_service(service, move |_: &dsh_typert_protocol::remote::RemoteMethodDescriptor| -> RemoteHandler {
        let probe_registry = probe_registry.clone();
        Arc::new(move |_args, _signal| {
            let probe_registry = probe_registry.clone();
            Box::pin(async move {
                Ok(probe_registry.fastest().await)
            }) as BoxFuture<'static, _>
        })
    });
}

/// One probe answer shaped for the wire (`string | null`).
pub mod probe {
    use super::RegistryProber;
    use serde_json::json;

    /// The registry-probe service state (configured + fallbacks + prober).
    pub struct RegistryProbeService {
        pub configured: Option<String>,
        pub fallbacks: Vec<String>,
        pub prober: std::sync::Arc<dyn RegistryProber>,
    }

    impl RegistryProbeService {
        /// Serial-first: the configured registry, then fallbacks in order.
        pub async fn fastest(&self) -> serde_json::Value {
            let mut candidates = Vec::new();
            if let Some(configured) = &self.configured {
                candidates.push(configured.clone());
            }
            candidates.extend(self.fallbacks.iter().cloned());
            match self.prober.fastest(&candidates).await {
                Some(registry) => json!(registry),
                None => serde_json::Value::Null,
            }
        }
    }
}

#[cfg(test)]
#[path = "remote_tests.rs"]
mod tests;
