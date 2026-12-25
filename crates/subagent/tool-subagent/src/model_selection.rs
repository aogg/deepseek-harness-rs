//! Explicit child model-selection validation, merge, and preflight. Rust port
//! of the settings-facing helpers in
//! `packages/subagent/tool-subagent/src/model-selection.ts`.

use std::sync::Arc;

use cordis::Context;
use dsh_agent::{AgentOptions, ModelSelection};
use dsh_llm::{LlmCallConfig, LlmRuntime, ReasoningEffortId};
use dsh_subagent::{
    AllowedModelRoute, SUBAGENT_MODEL_SELECTION_SERVICE, SubagentError,
    SubagentModelSelectionConfig,
};
use dsh_tools::ToolBodyError;

/// Model-facing pointer to route discovery, appended to route-selection
/// rejections.
pub const ROUTE_DISCOVERY_HINT: &str =
    " Call `list_subagent_models`, if available, to see the routes you may select.";

/// Route fields read from a `subagent` tool call.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct DelegationModelRequest {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
}

fn has_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// Read model-facing route fields; an empty string counts as omitted.
pub fn delegation_model_request(args: &serde_json::Value) -> DelegationModelRequest {
    DelegationModelRequest {
        provider: has_text(args.get("provider").and_then(serde_json::Value::as_str)),
        model: has_text(args.get("model").and_then(serde_json::Value::as_str)),
        reasoning_effort: has_text(
            args.get("reasoning_effort")
                .and_then(serde_json::Value::as_str),
        ),
    }
}

/// Whether a call explicitly selects any child LLM value.
pub fn has_delegation_model_request(request: &DelegationModelRequest) -> bool {
    request.provider.is_some() || request.model.is_some() || request.reasoning_effort.is_some()
}

/// Whether configured child defaults contain any route/effort value that must
/// be resolved before delegation.
pub fn has_configured_llm_selection(options: Option<&AgentOptions>) -> bool {
    options.is_some_and(|options| {
        options.provider.is_some()
            || options.model.is_some()
            || options.reasoning_effort.is_some()
    })
}

/// Current Host allowlist; `None` while the setting is disabled or absent.
#[derive(Debug, Clone)]
pub struct ModelSelectionPolicy {
    pub routes: Vec<AllowedModelRoute>,
}

pub fn subagent_error(error: SubagentError) -> ToolBodyError {
    ToolBodyError::coded(error.message, "SubagentError", &error.code)
}

fn args_error(message: impl Into<String>) -> ToolBodyError {
    let message = message.into();
    ToolBodyError::coded(
        format!("invalid arguments: {message}"),
        "ToolArgsError",
        "INVALID_ARGS",
    )
}

/// Read the optional Host model-selection setting service.
pub fn model_selection_config(ctx: &Context) -> Option<Arc<SubagentModelSelectionConfig>> {
    ctx.get_typed::<Arc<SubagentModelSelectionConfig>>(SUBAGENT_MODEL_SELECTION_SERVICE, false)
        .map(|slot| slot.as_ref().clone())
}

/// Enforce Host authorization for one complete explicit child route.
pub fn assert_allowed_model_selection(
    policy: Option<&ModelSelectionPolicy>,
    parent_selection: Option<&ModelSelection>,
    route: &AllowedModelRoute,
) -> Result<(), ToolBodyError> {
    let allowed = match policy {
        None => parent_selection.is_some_and(|selection| {
            selection.provider == route.provider && selection.model == route.model
        }),
        Some(policy) => policy
            .routes
            .iter()
            .any(|allowed| allowed.provider == route.provider && allowed.model == route.model),
    };
    if allowed {
        return Ok(());
    }
    Err(subagent_error(SubagentError::new(
        "MODEL_ROUTE_NOT_ALLOWED",
        format!(
            "child LLM route \"{}/{}\" is not allowed by the current subagent model selection setting{}.{}",
            route.provider,
            route.model,
            if policy.is_none() {
                "; while subagent model selection is disabled, explicit selection is limited to the parent route"
            } else {
                ""
            },
            ROUTE_DISCOVERY_HINT
        ),
    )))
}

/// Validate explicit selection against the live Host setting and merge it
/// over configured child defaults. Explicit selection requires both provider
/// and model; an omitted effort then clears configured and inherited effort so
/// the selected model's default applies.
pub fn requested_agent_options(
    configured: Option<AgentOptions>,
    request: &DelegationModelRequest,
    enabled: bool,
    policy: Option<&ModelSelectionPolicy>,
    parent_selection: Option<&ModelSelection>,
) -> Result<Option<AgentOptions>, ToolBodyError> {
    if !has_delegation_model_request(request) {
        return Ok(configured);
    }
    if !enabled {
        return Err(subagent_error(SubagentError::new(
            "MODEL_SELECTION_DISABLED",
            "child model selection is disabled for this tool instance",
        )));
    }
    let (Some(provider), Some(model)) = (request.provider.as_ref(), request.model.as_ref()) else {
        let message = if request.reasoning_effort.is_none() {
            "child LLM `provider` and `model` must be supplied together."
        } else {
            "child LLM `reasoning_effort` requires both `provider` and `model`; supply both or omit all three fields."
        };
        return Err(args_error(format!("{message}{ROUTE_DISCOVERY_HINT}")));
    };
    let route = AllowedModelRoute {
        provider: provider.clone(),
        model: model.clone(),
    };
    assert_allowed_model_selection(policy, parent_selection, &route)?;
    let mut options = configured.unwrap_or_default();
    options.provider = Some(route.provider);
    options.model = Some(route.model);
    options.reasoning_effort = request.reasoning_effort.as_ref().map(ReasoningEffortId::new);
    Ok(Some(options))
}

/// Resolve an effective child route through its live adapter before the child
/// is created. The LLM runtime owns provider lookup, exact-model metadata,
/// effort validation, and adapter defaults.
pub async fn preflight_child_llm_route(
    llm: &Arc<LlmRuntime>,
    parent_selection: Option<&ModelSelection>,
    requested: Option<&AgentOptions>,
    inherit_parent_reasoning_effort: bool,
) -> Result<(), ToolBodyError> {
    let provider = requested
        .and_then(|options| options.provider.clone())
        .or_else(|| parent_selection.map(|selection| selection.provider.clone()));
    let model = requested
        .and_then(|options| options.model.clone())
        .or_else(|| parent_selection.map(|selection| selection.model.clone()));
    let (Some(provider), Some(model)) = (provider, model) else {
        return Err(ToolBodyError::plain(
            "cannot select child LLM values without an effective provider and model",
        ));
    };
    let route_changed = parent_selection.is_none_or(|selection| {
        selection.provider != provider || selection.model != model
    });
    let reasoning_effort = requested
        .and_then(|options| options.reasoning_effort.clone())
        .or_else(|| {
            if inherit_parent_reasoning_effort && !route_changed {
                parent_selection.and_then(|selection| selection.reasoning_effort.clone())
            } else {
                None
            }
        });
    llm.resolve_call_config(
        &LlmCallConfig {
            execution_mode: requested
                .map(|options| options.execution_mode)
                .unwrap_or_default(),
            provider,
            model,
            reasoning_effort,
            ..Default::default()
        },
        None,
    )
    .await
    .map(|_| ())
    .map_err(|error| ToolBodyError::coded(error.message, "LlmError", error.code))
}