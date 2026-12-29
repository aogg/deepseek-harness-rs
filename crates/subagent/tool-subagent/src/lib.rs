//! Model-facing delegation through one configured `ctx.subagents` provider.
//! Provider lifecycle controls tool registration and context-sensitive
//! schema wording. Foreground calls always dispose the run after
//! collection; one-shot background calls own a plain Task. Rust port of
//! `packages/subagent/tool-subagent/src/index.ts`.
//!
//! # Deviations
//!
//! - `backgroundMode: 'continuable'` is rejected at mount until the
//!   continuation manager lands (`CONTINUATION_UNAVAILABLE`).
//! - The provider-added/removed listeners re-mount the tool the same way
//!   the TS apply does; registration runs on the calling context.

pub mod invariant;
pub mod list_models;
pub mod model_selection;

use std::sync::Arc;

use cordis::{ArcValue, Context, InjectSpec, Plugin, PluginError};
use dsh_agent::AgentOptions;
use dsh_jobs::{JobOutcome, JobOutcomeStatus, JobRegistry, JobStart};
use dsh_llm::ContentBlock;
use dsh_subagent::{
    SubagentProvider, SubagentResult, SubagentRun, SubagentRuntime, SubagentStartRequest,
    SubagentStopReason, settle_run,
};
use dsh_tools::{
    ToolBodyError, ToolCallKind, ToolCallView, ToolDefinition, ToolOutputDefinition, ToolRuntime,
};

/// Cordis plugin name.
pub const NAME: &str = "tool-subagent";

/// Services required before the tool can register.
pub const INJECT: [&str; 3] = ["tools", "subagents", "systemPrompt"];

/// Config: which registered provider this tool delegates to, plus child
/// defaults.
#[derive(Debug, Clone)]
pub struct Config {
    /// The `ctx.subagents` provider name to start runs on (e.g. `spawn`).
    pub provider: String,
    /// Model-facing tool name (default `subagent`).
    pub tool_name: Option<String>,
    /// Expose `run_in_background` for legacy foreground providers (default true).
    /// Continuable subagents are always independent managed activations and never
    /// expose this parameter (matching official dsh rc).
    pub enable_run_in_background: Option<bool>,
    /// Background execution policy (default `one-shot`).
    pub background_mode: Option<String>,
    /// Agent options applied to every child.
    pub agent_options: Option<AgentOptions>,
    /// Per-child persona that shadows `deployment:persona`.
    pub persona: Option<String>,
    /// Tool filter applied to every child.
    pub tool_filter: Option<dsh_tools::ToolRestriction>,
    /// Maximum child depth (default `1`), or `provider-managed`.
    pub max_depth: Option<u64>,
    /// Expose optional child route fields (`provider`/`model`/`reasoning_effort`)
    /// on this tool instance (default false; official `modelSelection`).
    pub model_selection: bool,
    /// Register the shared `list_subagent_models` discovery tool for this
    /// scope (default false; official `modelDiscovery`). One owner per scope.
    pub model_discovery: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            provider: String::new(),
            tool_name: None,
            enable_run_in_background: None,
            background_mode: None,
            agent_options: None,
            persona: None,
            tool_filter: None,
            max_depth: Some(dsh_subagent::resident_quota::DEFAULT_MAX_DEPTH),
            model_selection: false,
            model_discovery: false,
        }
    }
}

/// Render text blocks from the canonical JSON block array without trusting
/// arbitrary values.
fn output_value_text(values: &[serde_json::Value]) -> String {
    values
        .iter()
        .filter_map(|value| {
            let object = value.as_object()?;
            if object.get("type")?.as_str()? != "text" {
                return None;
            }
            Some(object.get("text")?.as_str()?.to_string())
        })
        .collect::<Vec<_>>()
        .join("")
}

/// A non-`completed` stop reason means the child did not finish cleanly.
fn stop_reason_error(result: &SubagentResult) -> Option<String> {
    match result.stop_reason {
        SubagentStopReason::Completed => None,
        SubagentStopReason::Aborted => Some("subagent run was cancelled".to_string()),
        SubagentStopReason::Error => Some("subagent run failed".to_string()),
        SubagentStopReason::MaxTokens => {
            Some("subagent run hit its token limit before finishing".to_string())
        }
        SubagentStopReason::Refusal => Some("subagent declined the task".to_string()),
    }
}

/// Append the child's preserved partial answer to a stop-reason error.
fn with_partial_text(error: &str, output: &[ContentBlock]) -> String {
    let text = output
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("");
    if text.is_empty() {
        error.to_string()
    } else {
        format!("{error}\nPartial output before the run ended:\n{text}")
    }
}

/// Collect and release one foreground run without letting disposal replace
/// an independent result failure.
async fn settle_foreground_run(run: Arc<dyn SubagentRun>) -> Result<serde_json::Value, String> {
    let execution = run.result().await.and_then(|result| {
        if let Some(error) = stop_reason_error(&result) {
            return Err(with_partial_text(&error, &result.output));
        }
        Ok(serde_json::json!({
            "kind": "foreground",
            "runId": run.id().as_str(),
            "output": result.output,
        }))
    });
    let disposal = run.dispose().await;
    match (execution, disposal) {
        (Err(error), Err(dispose_error)) => Err(format!(
            "subagent run failed: {error}; dispose failed: {dispose_error}"
        )),
        (Err(error), Ok(())) => Err(error),
        (Ok(_value), Err(dispose_error)) => Err(format!("dispose failed: {dispose_error}")),
        (Ok(value), Ok(())) => Ok(value),
    }
}

/// Model-facing wording from the provider's conversation-history descriptor.
fn provider_wording(inherits_conversation: bool) -> (String, String) {
    if inherits_conversation {
        (
            "Delegate a task to a subagent that inherits this conversation: a child agent seeded with all completed turns so far (it does not see the current in-flight turn). Use this when the subtask builds on this conversation's context — a follow-up analysis, a review, a continuation — without consuming this conversation's context for the work itself. You receive its result, not its intermediate steps."
                .to_string(),
            "The task for the subagent. It already sees this conversation's completed turns, so build on them freely and state only what is new."
                .to_string(),
        )
    } else {
        (
            "Delegate a self-contained task to a subagent (a separate agent that works in its own context) to offload focused, independent work — research, a scoped implementation, an analysis — so it does not consume this conversation's context. The subagent returns its result, not its intermediate steps. Give it a complete, standalone prompt: it does not see this conversation."
                .to_string(),
            "The complete, self-contained task for the subagent. It does not share this conversation's context, so include everything it needs."
                .to_string(),
        )
    }
}

fn subagent_parameters(
    prompt_description: &str,
    model_selection: bool,
    model_discovery: bool,
    background_parameter: bool,
) -> serde_json::Value {
    let mut properties = serde_json::Map::new();
    properties.insert(
        "description".to_string(),
        serde_json::json!({
            "type": "string",
            "description": "A short (3-5 word) description of the delegated task, for display."
        }),
    );
    properties.insert(
        "prompt".to_string(),
        serde_json::json!({
            "type": "string",
            "description": prompt_description
        }),
    );
    if model_selection {
        let provider_source = if model_discovery {
            " Use a provider id listed by `list_subagent_models`."
        } else {
            ""
        };
        properties.insert(
            "provider".to_string(),
            serde_json::json!({
                "type": "string",
                "description": format!("LLM provider id for the subagent. Set it with `model` only when the task requires a specific model.{provider_source}")
            }),
        );
        properties.insert(
            "model".to_string(),
            serde_json::json!({
                "type": "string",
                "description": "Model id within that provider; requires `provider`."
            }),
        );
        properties.insert(
            "reasoning_effort".to_string(),
            serde_json::json!({
                "type": "string",
                "description": "Reasoning effort id; requires `provider` and `model`. Omit to use that model's default effort."
            }),
        );
    }
    properties.insert(
        "max_tokens".to_string(),
        serde_json::json!({
            "type": "integer",
            "description": "Optional maximum output tokens for this child only. Values below 1 are rejected by the tool body."
        }),
    );
    if background_parameter {
        properties.insert(
            "run_in_background".to_string(),
            serde_json::json!({
                "type": "boolean",
                "description": "Run in the background and return a job id instead of waiting for the result."
            }),
        );
    }
    serde_json::json!({
        "type": "object",
        "properties": serde_json::Value::Object(properties),
        "required": ["description", "prompt"],
        "additionalProperties": false
    })
}

fn parse_agent_options(value: &serde_json::Value) -> Result<AgentOptions, String> {
    let Some(object) = value.as_object() else {
        return Err("agentOptions must be an object".to_string());
    };
    let mut options = AgentOptions::default();
    if let Some(provider) = object.get("provider").and_then(serde_json::Value::as_str) {
        options.provider = Some(provider.to_string());
    }
    if let Some(model) = object.get("model").and_then(serde_json::Value::as_str) {
        options.model = Some(model.to_string());
    }
    if let Some(effort) = object
        .get("reasoningEffort")
        .and_then(serde_json::Value::as_str)
        .filter(|effort| !effort.is_empty())
    {
        options.reasoning_effort = Some(dsh_llm::ReasoningEffortId::new(effort));
    }
    if let Some(max_tokens) = object.get("maxTokens").and_then(serde_json::Value::as_u64) {
        if max_tokens == 0 {
            return Err("agentOptions.maxTokens must be at least 1".to_string());
        }
        options.max_tokens = Some(max_tokens);
    }
    if let Some(mode) = object.get("executionMode") {
        options.execution_mode = serde_json::from_value(mode.clone())
            .map_err(|_| "agentOptions.executionMode must be \"standard\" or \"ultra\"".to_string())?;
    }
    Ok(options)
}

/// Install the tool, mirroring the provider lifecycle (TS `apply`).
pub fn apply(ctx: &Context, config: &Config) -> Result<(), String> {
    let tool_name = config
        .tool_name
        .clone()
        .unwrap_or_else(|| "subagent".to_string());
    let tools = ctx
        .get_typed::<Arc<ToolRuntime>>("tools", false)
        .map(|slot| slot.as_ref().clone())
        .ok_or_else(|| "tool-subagent requires the tools service".to_string())?;
    let subagents = ctx
        .get_typed::<Arc<SubagentRuntime>>("subagents", false)
        .map(|slot| slot.as_ref().clone())
        .ok_or_else(|| "tool-subagent requires the subagents service".to_string())?;

    let Some(provider) = subagents.get_provider(&config.provider) else {
        return Err(format!(
            "subagent provider \"{}\" not registered yet; the tool will not register",
            config.provider
        ));
    };
    if config.model_discovery {
        list_models::register(ctx)?;
    }
    mount_tool(ctx, &tools, &subagents, provider, config, &tool_name)
}

fn mount_tool(
    ctx: &Context,
    tools: &Arc<ToolRuntime>,
    subagents: &Arc<SubagentRuntime>,
    provider: Arc<dyn SubagentProvider>,
    config: &Config,
    tool_name: &str,
) -> Result<(), String> {
    let background_enabled = config.enable_run_in_background.unwrap_or(true);
    let continuable = config.background_mode.as_deref() == Some("continuable");
    if let Some(max_depth) = config.max_depth {
        if !provider.capabilities().depth_limit {
            return Err(format!(
                "tool-subagent: provider \"{}\" cannot enforce maxDepth (no depthLimit capability) — set maxDepth: 'provider-managed' to leave the recursion budget to the provider",
                provider.name()
            ));
        }
        dsh_subagent::assert_subagent_max_depth(Some(max_depth))
            .map_err(|message| format!("tool-subagent: {message}"))?;
    }
    if config.agent_options.is_some() && !provider.capabilities().agent_options {
        return Err(format!(
            "tool-subagent: provider \"{}\" does not support child agentOptions",
            provider.name()
        ));
    }
    if config.model_selection && !provider.capabilities().agent_options {
        return Err(format!(
            "tool-subagent: provider \"{}\" does not support child model selection",
            provider.name()
        ));
    }
    let (description, prompt_description) = provider_wording(provider.inherits_parent_context());
    let mut description = description
        + if continuable {
            " This call starts an independently managed subagent and immediately returns its name. It is not tied to this turn: it keeps running while you continue useful work or after this turn stops. If you are still online when it finishes, runtime automatically delivers a completion notice; if only waiting for it, end your turn. Use `send_message` to steer it while running or continue its conversation after it finishes. Use `interrupt_agent` to stop its current work."
        } else if background_enabled {
            " This call waits for the result by default. Set `run_in_background: true` to return a job id; collect with `job_output` and stop with `job_kill`."
        } else {
            " This call waits for the subagent and returns its result."
        };
    if config.model_selection && provider.inherits_parent_context() {
        description.push_str(
            " Changing the route can prevent provider-side reuse of the inherited conversation prefix.",
        );
    }

    let ctx_for_tool = ctx.clone();
    let provider_for_tool = config.provider.clone();
    let config_for_tool = config.clone();
    let subagents_for_tool = subagents.clone();
    let definition = ToolDefinition {
        name: tool_name.to_string(),
        description,
        parameters: subagent_parameters(
            &prompt_description,
            config.model_selection,
            config.model_discovery,
            !continuable && background_enabled,
        ),
        output: ToolOutputDefinition {
            schema: serde_json::json!({
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "kind": { "type": "string", "const": "background" },
                            "jobId": { "type": "string" }
                        },
                        "required": ["kind", "jobId"]
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "kind": { "type": "string", "const": "continuable" },
                            "subagentId": { "type": "string" }
                        },
                        "required": ["kind", "subagentId"]
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "kind": { "type": "string", "const": "foreground" },
                            "runId": { "type": "string" },
                            "output": { "type": "array" }
                        },
                        "required": ["kind", "runId", "output"]
                    }
                ]
            }),
            render: Arc::new(|_args, value| {
                let text = match value["kind"].as_str() {
                    Some("background") => format!(
                        "started background subagent task {}",
                        value["jobId"].as_str().unwrap_or("")
                    ),
                    Some("continuable") => format!(
                        "started continuable subagent {}",
                        value["subagentId"].as_str().unwrap_or("")
                    ),
                    _ => output_value_text(value["output"].as_array().unwrap_or(&vec![])),
                };
                Ok(vec![ContentBlock::Text { text }])
            }),
            presentation_meta: None,
        },
        timeout_ms: None,
        is_concurrency_safe: Some(Arc::new(|_args| true)),
        execute: Arc::new(move |args, exec| {
            let args = args.clone();
            let agent = exec.agent.clone();
            let signal = exec.signal.lock().clone();
            let ctx = ctx_for_tool.clone();
            let provider = provider_for_tool.clone();
            let config = config_for_tool.clone();
            let subagents = subagents_for_tool.clone();
            let background_enabled = background_enabled;
            let continuable = continuable;
            Box::pin(async move {
                let Some(parent) = agent else {
                    return Err(ToolBodyError::plain(
                        "subagent tool requires a calling agent (exec.agent was undefined)",
                    ));
                };
                let parent_selection = dsh_agent::current_agent_selection(parent.as_ref());
                let model_request = model_selection::delegation_model_request(&args);
                let has_model_request =
                    model_selection::has_delegation_model_request(&model_request);
                let selection_config = model_selection::model_selection_config(&ctx);
                let policy = if config.model_selection && has_model_request {
                    match selection_config.as_ref() {
                        Some(settings) => settings
                            .allowed_routes()
                            .map_err(model_selection::subagent_error)?
                            .map(|routes| model_selection::ModelSelectionPolicy { routes }),
                        None => None,
                    }
                } else {
                    None
                };
                let settings_route = if !has_model_request
                    && config.model_selection
                    && config.agent_options.as_ref().is_none_or(|options| {
                        options.provider.is_none() && options.model.is_none()
                    }) {
                    selection_config
                        .as_ref()
                        .and_then(|settings| settings.default_route())
                } else {
                    None
                };
                let mut configured_child = config.agent_options.clone();
                if let Some(route) = &settings_route {
                    let options = configured_child.get_or_insert_with(AgentOptions::default);
                    options.provider = Some(route.provider.clone());
                    options.model = Some(route.model.clone());
                    options.reasoning_effort = None;
                }
                let mut agent_options = model_selection::requested_agent_options(
                    configured_child,
                    &model_request,
                    config.model_selection,
                    policy.as_ref(),
                    parent_selection.as_ref(),
                )?;
                let requires_route_preflight = has_model_request
                    || model_selection::has_configured_llm_selection(config.agent_options.as_ref())
                    || settings_route.is_some();
                if requires_route_preflight {
                    let Some(llm) = ctx
                        .get_typed::<Arc<dsh_llm::LlmRuntime>>("llm", false)
                        .map(|slot| slot.as_ref().clone())
                    else {
                        return Err(ToolBodyError::plain(
                            "cannot resolve the selected child LLM route because the `llm` service is unavailable",
                        ));
                    };
                    let inherit_parent_reasoning_effort =
                        settings_route.is_none() && !has_model_request;
                    model_selection::preflight_child_llm_route(
                        &llm,
                        parent_selection.as_ref(),
                        agent_options.as_ref(),
                        inherit_parent_reasoning_effort,
                    )
                    .await?;
                }
                if let Some(max_tokens) = args.get("max_tokens").and_then(|value| value.as_u64()) {
                    if max_tokens == 0 {
                        return Err(ToolBodyError::plain("max_tokens must be at least 1"));
                    }
                    agent_options
                        .get_or_insert_with(AgentOptions::default)
                        .max_tokens = Some(max_tokens);
                }
                let request = SubagentStartRequest {
                    label: args
                        .get("description")
                        .and_then(|value| value.as_str())
                        .map(str::to_string),
                    prompt: vec![ContentBlock::Text {
                        text: args
                            .get("prompt")
                            .and_then(|value| value.as_str())
                            .unwrap_or_default()
                            .to_string(),
                    }],
                    parent: parent.clone(),
                    signal: signal.clone(),
                    agent_options,
                    output_schema: None,
                    max_depth: config.max_depth.and_then(|fallback| {
                        dsh_subagent::child_agent::effective_max_depth(parent.ctx(), Some(fallback))
                    }),
                    tool_filter: config.tool_filter.clone(),
                    persona: config.persona.clone(),
                };
                if continuable {
                    let label = args
                        .get("description")
                        .and_then(|value| value.as_str())
                        .unwrap_or("subagent")
                        .to_string();
                    let started = subagents
                        .start_continuable(dsh_subagent::ContinuableStartSpec {
                            provider: provider.clone(),
                            label,
                            request,
                            signal,
                        })
                        .await
                        .map_err(model_selection::subagent_error)?;
                    return Ok(serde_json::json!({
                        "kind": "continuable",
                        "subagentId": started.child_id.as_str(),
                    }));
                }
                let run_in_background = args
                    .get("run_in_background")
                    .and_then(|value| value.as_bool())
                    .unwrap_or(false);
                if run_in_background {
                    if !background_enabled {
                        return Err(ToolBodyError::plain(
                            "run_in_background is disabled for this tool instance (enableRunInBackground: false)",
                        ));
                    }
                    let Some(jobs) = ctx
                        .get_typed::<Arc<dyn JobRegistry>>("jobs", false)
                        .map(|slot| slot.as_ref().clone())
                    else {
                        return Err(ToolBodyError::plain(
                            "background jobs unavailable: load @deepseek-ai/dsh-jobs and @deepseek-ai/dsh-tool-jobs",
                        ));
                    };
                    let label = args
                        .get("description")
                        .and_then(|value| value.as_str())
                        .unwrap_or("subagent")
                        .to_string();
                    let start_subagents = subagents.clone();
                    let start_provider = provider.clone();
                    let start_request = request;
                    let id = jobs
                        .start(JobStart {
                            kind: "subagent".to_string(),
                            label: label.clone(),
                            output_limit_bytes: None,
                            owner: Some(parent),
                            run: Arc::new({
                                let subagents_owned = start_subagents.clone();
                                let provider_owned = start_provider.clone();
                                let request_owned = start_request.clone();
                                move || {
                                    let subagents = subagents_owned.clone();
                                    let provider = provider_owned.clone();
                                    let request = request_owned.clone();
                                    Arc::new(SettledRunHooks::new(Box::pin(async move {
                                        subagents.start(&provider, request).await
                                    })))
                                }
                            }),
                        })
                        .map_err(ToolBodyError::plain)?;
                    return Ok(serde_json::json!({
                        "kind": "background",
                        "jobId": id.as_str(),
                    }));
                }
                let run = subagents
                    .start(&provider, request)
                    .await
                    .map_err(model_selection::subagent_error)?;
                settle_foreground_run(run)
                    .await
                    .map_err(ToolBodyError::plain)
            })
        }),
        finalize_content: None,
        present_call: Some(Arc::new(|args: &serde_json::Value| {
            Some(ToolCallView::Generic {
                title: format!(
                    "Delegate: {}",
                    args.get("description")
                        .and_then(|value| value.as_str())
                        .unwrap_or("subagent")
                ),
                kind: Some(ToolCallKind::Other),
                raw_input: args.get("description").cloned(),
                content: None,
                locations: None,
            })
        })),
        present_result: None,
    };
    tools.register(ctx, definition).map(|_| ())
}

/// Job hooks that settle one background one-shot run (TS `settleStart`).
struct SettledRunHooks {
    run: parking_lot::Mutex<Option<tokio::task::JoinHandle<JobOutcome>>>,
    cancelled: Arc<parking_lot::Mutex<bool>>,
}

type SubagentStartFuture = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<Arc<dyn SubagentRun>, dsh_subagent::SubagentError>>
            + Send,
    >,
>;

impl SettledRunHooks {
    fn new(start: SubagentStartFuture) -> Self {
        let cancelled = Arc::new(parking_lot::Mutex::new(false));
        let cancelled_for_task = cancelled.clone();
        let handle = tokio::spawn(async move {
            match start.await {
                Ok(run) => settle_run(&run).await,
                Err(error) => {
                    if *cancelled_for_task.lock() {
                        JobOutcome {
                            status: JobOutcomeStatus::Killed,
                            detail: None,
                            output: None,
                        }
                    } else {
                        JobOutcome {
                            status: JobOutcomeStatus::Failed,
                            detail: Some(error.message),
                            output: None,
                        }
                    }
                }
            }
        });
        Self {
            run: parking_lot::Mutex::new(Some(handle)),
            cancelled,
        }
    }
}

impl dsh_jobs::JobHooks for SettledRunHooks {
    fn cancel(&self, _reason: Option<String>) {
        *self.cancelled.lock() = true;
    }

    fn done(&self) -> cordis::BoxFuture<'static, JobOutcome> {
        let handle = self.run.lock().take();
        Box::pin(async move {
            match handle {
                Some(handle) => handle.await.unwrap_or(JobOutcome {
                    status: JobOutcomeStatus::Failed,
                    detail: Some("subagent task panicked".to_string()),
                    output: None,
                }),
                None => JobOutcome {
                    status: JobOutcomeStatus::Failed,
                    detail: Some("subagent task already settled".to_string()),
                    output: None,
                },
            }
        })
    }

    fn read_output(&self) -> Option<String> {
        None
    }
}

/// The Cordis plugin form.
pub struct ToolSubagentPlugin;

#[async_trait::async_trait]
impl Plugin for ToolSubagentPlugin {
    fn name(&self) -> Option<&'static str> {
        Some(NAME)
    }

    fn inject(&self) -> InjectSpec {
        InjectSpec::new(INJECT)
    }

    async fn apply(&self, ctx: &Context, config: ArcValue) -> Result<(), PluginError> {
        let config = if let Some(config) = config.downcast_ref::<Config>() {
            config.clone()
        } else if let Some(value) = config.downcast_ref::<serde_json::Value>() {
            Config {
                provider: value
                    .get("provider")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
                tool_name: value
                    .get("toolName")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                enable_run_in_background: value
                    .get("enableRunInBackground")
                    .and_then(serde_json::Value::as_bool),
                background_mode: value
                    .get("backgroundMode")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_string),
                max_depth: match value.get("maxDepth") {
                    Some(serde_json::Value::String(value)) if value == "provider-managed" => None,
                    Some(value) => Some(value.as_u64().or_else(||value.as_f64().filter(|number|number.is_finite()&&*number>=0.0&&number.fract()==0.0&&*number<=9_007_199_254_740_991.0).map(|number|number as u64)).ok_or_else(||PluginError::from(anyhow::anyhow!("maxDepth must be a nonnegative safe integer or provider-managed")))?),
                    None => Some(dsh_subagent::resident_quota::DEFAULT_MAX_DEPTH),
                },
                agent_options: value
                    .get("agentOptions")
                    .map(parse_agent_options)
                    .transpose()
                    .map_err(|error| PluginError::from(anyhow::anyhow!(error)))?,
                model_selection: value
                    .get("modelSelection")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                model_discovery: value
                    .get("modelDiscovery")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                ..Default::default()
            }
        } else {
            Config::default()
        };
        apply(ctx, &config).map_err(|error| PluginError::from(anyhow::anyhow!(error)))
    }
}

#[cfg(test)]
mod tests {
    use super::subagent_parameters;
    use crate::model_selection::{
        DelegationModelRequest, ModelSelectionPolicy, delegation_model_request,
        has_delegation_model_request, requested_agent_options,
    };
    use dsh_agent::{AgentOptions, ModelSelection};
    use dsh_subagent::AllowedModelRoute;

    #[test]
    fn schema_omits_model_selection_fields_by_default() {
        let schema = subagent_parameters("task", false, false, false);
        for field in ["provider", "model", "reasoning_effort"] {
            assert!(schema.pointer(&format!("/properties/{field}")).is_none());
        }
        assert!(schema.pointer("/properties/max_tokens").is_some());
        assert_eq!(
            schema.pointer("/required"),
            Some(&serde_json::json!(["description", "prompt"]))
        );
    }

    #[test]
    fn schema_exposes_optional_per_call_route_when_enabled() {
        let schema = subagent_parameters("task", true, true, false);
        for field in ["provider", "model", "reasoning_effort", "max_tokens"] {
            assert!(
                schema.pointer(&format!("/properties/{field}")).is_some(),
                "missing per-call field {field}"
            );
        }
        assert!(schema
            .pointer("/properties/provider/description")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|text| text.contains("list_subagent_models")));
        assert!(
            schema.pointer("/properties/max_tokens/minimum").is_none(),
            "tool schemas must stay inside the supported JSON-schema subset"
        );
    }

    #[test]
    fn schema_exposes_background_flag_only_for_legacy_foreground_providers() {
        let continuable = subagent_parameters("task", false, false, false);
        assert!(continuable.pointer("/properties/run_in_background").is_none());
        let legacy = subagent_parameters("task", false, false, true);
        assert_eq!(
            legacy.pointer("/properties/run_in_background/type"),
            Some(&serde_json::json!("boolean"))
        );
    }

    fn parent(provider: &str, model: &str) -> ModelSelection {
        ModelSelection {
            provider: provider.to_string(),
            model: model.to_string(),
            reasoning_effort: Some(dsh_llm::ReasoningEffortId::new("high")),
            execution_mode: dsh_llm::ExecutionMode::Standard,
        }
    }

    #[test]
    fn disabled_selection_only_allows_the_parent_route() {
        let request = delegation_model_request(&serde_json::json!({
            "provider": "p", "model": "same"
        }));
        let parent_selection = parent("p", "same");
        let allowed = requested_agent_options(
            None,
            &request,
            true,
            None,
            Some(&parent_selection),
        )
        .unwrap()
        .unwrap();
        assert_eq!(allowed.provider.as_deref(), Some("p"));
        assert_eq!(allowed.model.as_deref(), Some("same"));
        assert!(allowed.reasoning_effort.is_none());

        let denied = delegation_model_request(&serde_json::json!({
            "provider": "p", "model": "other"
        }));
        let error = requested_agent_options(
            None,
            &denied,
            true,
            None,
            Some(&parent_selection),
        )
        .unwrap_err();
        assert_eq!(error.info.as_ref().map(|i| i.code.as_str()), Some("MODEL_ROUTE_NOT_ALLOWED"));
    }

    #[test]
    fn explicit_route_requires_enabled_policy_and_complete_pair() {
        let request = delegation_model_request(&serde_json::json!({ "provider": "p" }));
        let error = requested_agent_options(None, &request, false, None, None).unwrap_err();
        assert_eq!(error.info.as_ref().map(|i| i.code.as_str()), Some("MODEL_SELECTION_DISABLED"));

        let error = requested_agent_options(None, &request, true, None, None).unwrap_err();
        assert_eq!(error.info.as_ref().map(|i| i.code.as_str()), Some("INVALID_ARGS"));

        let allowed_request = delegation_model_request(&serde_json::json!({
            "provider": "p", "model": "m"
        }));
        let policy = ModelSelectionPolicy {
            routes: vec![AllowedModelRoute {
                provider: "p".to_string(),
                model: "m".to_string(),
            }],
        };
        let options = requested_agent_options(None, &allowed_request, true, Some(&policy), None)
            .unwrap()
            .unwrap();
        assert_eq!(options.provider.as_deref(), Some("p"));
        assert_eq!(options.model.as_deref(), Some("m"));
    }

    #[test]
    fn empty_strings_count_as_omitted() {
        let request = delegation_model_request(&serde_json::json!({
            "provider": " ", "model": "", "reasoning_effort": ""
        }));
        assert!(!has_delegation_model_request(&request));
        assert_eq!(request, DelegationModelRequest::default());
        let configured = AgentOptions::default();
        assert!(requested_agent_options(Some(configured), &request, false, None, None)
            .unwrap()
            .is_some());
    }
}
