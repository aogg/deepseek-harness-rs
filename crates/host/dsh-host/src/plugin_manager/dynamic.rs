//! Dynamic plugin runtime interface layer (5.4). The official
//! `ctx.dynamicCordisRunner` (`packages/extensions/cordis-host-runner`) runs
//! user JS in-process through `node:vm`; the Rust host embeds no JS engine
//! this round — the evaluation (`docs/dynamic-plugin-runtime-evaluation.zh.md`)
//! rejected deno_core (compile/memory red line) and quickjs/rquickjs
//! (semantic divergence), so this module pins the contract and returns
//! explicit, wire-stable "not implemented" failures instead of ambiguous
//! ones.

use std::sync::Arc;

use dsh_typert_gateway::{RemoteCallSignal, RemoteHandler, RemoteServiceRegistry};
use dsh_typert_protocol::remote::{RemoteMethodDescriptor, RemoteServiceDescriptor};
use futures::future::BoxFuture;
use serde_json::json;

/// The gateway namespace of the dynamic runner service (official service
/// key `dynamicCordisRunner`).
pub const SERVICE_NAME: &str = "dynamicCordisRunner";

/// One dynamic plugin definition supplied by a caller.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicPluginDefinition {
    /// Caller-chosen stable id.
    pub id: String,
    /// Host-half script source (official: evaluated through `node:vm`).
    pub source: String,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Approval facts the host must honor before any evaluation.
    #[serde(default)]
    pub approval: serde_json::Value,
}

/// One inspect record: definition facts plus the runner's live state.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DynamicPluginInspection {
    pub id: String,
    /// `unimplemented` on this round's default runtime.
    pub state: String,
    pub detail: String,
}

/// The error contract of the dynamic runner layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicPluginError {
    /// No runtime is mounted this round; carries the route that was tried.
    Unimplemented(&'static str),
    /// A mounted runtime refused the request.
    Rejected(String),
}

impl DynamicPluginError {
    /// The stable wire code (shared Remote vocabulary extension owned by
    /// this layer).
    pub fn wire_code(&self) -> &'static str {
        match self {
            Self::Unimplemented(_) => "dynamic-runner/unimplemented",
            Self::Rejected(_) => "dynamic-runner/rejected",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::Unimplemented(route) => format!(
                "动态插件运行时本轮未启用（{route}）；评估结论见 docs/dynamic-plugin-runtime-evaluation.zh.md"
            ),
            Self::Rejected(reason) => reason.clone(),
        }
    }
}

/// The dynamic plugin runner contract, modeled on the official
/// `dynamicCordisRunner` method face. Implementations own their lifecycle
/// state; every write is expected to run under the plugin manager's HMR
/// write gate (official `runExclusive`).
pub trait DynamicPluginRuntime: Send + Sync {
    /// Register one definition without running it.
    fn define(
        &self,
        definition: DynamicPluginDefinition,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>>;

    /// Withdraw one definition, stopping a live instance first.
    fn undefine(
        &self,
        id: String,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>>;

    /// Start (or resume) one definition's host half.
    fn run(
        &self,
        id: String,
        args: serde_json::Value,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<serde_json::Value, DynamicPluginError>>;

    /// Stop one live instance.
    fn stop(
        &self,
        id: String,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>>;

    /// Report definitions and their live states.
    fn inspect(
        &self,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<Vec<DynamicPluginInspection>, DynamicPluginError>>;
}

/// The default runtime: every method refuses with
/// [`DynamicPluginError::Unimplemented`], so callers get one stable,
/// documented answer instead of a模糊 failure.
pub struct NoDynamicPluginRuntime;

macro_rules! unimplemented_call {
    ($route:expr) => {
        Err(DynamicPluginError::Unimplemented($route))
    };
}

impl DynamicPluginRuntime for NoDynamicPluginRuntime {
    fn define(
        &self,
        _definition: DynamicPluginDefinition,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { unimplemented_call!("define") })
    }

    fn undefine(
        &self,
        _id: String,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { unimplemented_call!("undefine") })
    }

    fn run(
        &self,
        _id: String,
        _args: serde_json::Value,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<serde_json::Value, DynamicPluginError>> {
        Box::pin(async { unimplemented_call!("run") })
    }

    fn stop(
        &self,
        _id: String,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { unimplemented_call!("stop") })
    }

    fn inspect(
        &self,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<Vec<DynamicPluginInspection>, DynamicPluginError>> {
        Box::pin(async { unimplemented_call!("inspect") })
    }
}

/// Mount the dynamic runner on the Typert gateway. `runtime` is injected:
/// pass [`NoDynamicPluginRuntime`] until a real engine lands.
pub fn install_dynamic_plugin_runtime(
    registry: &Arc<RemoteServiceRegistry>,
    runtime: Arc<dyn DynamicPluginRuntime>,
) {
    let service = RemoteServiceDescriptor {
        key: SERVICE_NAME.to_string(),
        namespace: SERVICE_NAME.to_string(),
        methods: vec![
            RemoteMethodDescriptor::direct(SERVICE_NAME, "define")
                .with_parameter("definition", None)
                .with_description("Register one dynamic plugin definition"),
            RemoteMethodDescriptor::direct(SERVICE_NAME, "undefine")
                .with_parameter("id", None)
                .with_description("Withdraw one dynamic plugin definition"),
            RemoteMethodDescriptor::direct(SERVICE_NAME, "run")
                .with_parameter("id", None)
                .with_parameter("args", None)
                .with_description("Start one dynamic plugin's host half"),
            RemoteMethodDescriptor::direct(SERVICE_NAME, "stop")
                .with_parameter("id", None)
                .with_description("Stop one live dynamic plugin"),
            RemoteMethodDescriptor::direct(SERVICE_NAME, "inspect")
                .with_description("Report dynamic plugin definitions and states"),
        ],
    };
    registry.register_service(service, move |method: &RemoteMethodDescriptor| -> RemoteHandler {
        let runtime = runtime.clone();
        let method = method.method.clone();
        Arc::new(move |args, signal| {
            let runtime = runtime.clone();
            let method = method.clone();
            Box::pin(async move {
                dispatch_dynamic(&*runtime, &method, args, signal)
                    .await
                    .map_err(|error| {
                        dsh_typert_protocol::RemoteError::new(
                            error.wire_code(),
                            error.message(),
                            json!({ "route": method }),
                        )
                    })
            }) as BoxFuture<'static, _>
        })
    });
}

/// Route one gateway call onto the runtime contract.
async fn dispatch_dynamic(
    runtime: &dyn DynamicPluginRuntime,
    method: &str,
    args: serde_json::Value,
    signal: RemoteCallSignal,
) -> Result<serde_json::Value, DynamicPluginError> {
    match method {
        "define" => {
            // Wire form: the descriptor declares the `definition` parameter,
            // so args carry `{ definition: {...} }`; a bare definition body
            // is accepted for direct in-process calls.
            let payload = args.get("definition").cloned().unwrap_or_else(|| args.clone());
            let definition: DynamicPluginDefinition = serde_json::from_value(payload)
                .map_err(|error| DynamicPluginError::Rejected(error.to_string()))?;
            runtime.define(definition, signal).await?;
            Ok(json!({ "defined": true }))
        }
        "undefine" => {
            let id = require_id(&args)?;
            runtime.undefine(id, signal).await?;
            Ok(json!({ "undefined": true }))
        }
        "run" => {
            let id = require_id(&args)?;
            let inner = args.get("args").cloned().unwrap_or_else(|| json!({}));
            let value = runtime.run(id, inner, signal).await?;
            Ok(json!({ "value": value }))
        }
        "stop" => {
            let id = require_id(&args)?;
            runtime.stop(id, signal).await?;
            Ok(json!({ "stopped": true }))
        }
        "inspect" => {
            let inspections = runtime.inspect(signal).await?;
            Ok(json!({ "plugins": inspections }))
        }
        other => Err(DynamicPluginError::Rejected(format!(
            "unknown dynamicCordisRunner method: {other}"
        ))),
    }
}

fn require_id(args: &serde_json::Value) -> Result<String, DynamicPluginError> {
    args.get("id")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| DynamicPluginError::Rejected("id is required".to_string()))
}

#[cfg(test)]
#[path = "dynamic_tests.rs"]
mod tests;
