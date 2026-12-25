//! `switch_model` tool: let the model switch the current Agent's route and/or
//! reasoning effort for subsequent requests.
//!
//! The tool is a thin adapter over the shared `agentModelSwitch` service, so
//! every caller (tool, RPC, UI, automation) goes through the same validation,
//! durable `model/selection` event, live projection update, and
//! `agent/model-switch` notification.

use std::sync::Arc;

use cordis::{ArcValue, Context, InjectSpec, Plugin, PluginError};
use dsh_agent::{AgentModelSwitch, ModelSwitchTarget};
use dsh_llm::ReasoningEffortId;
use dsh_tools::{
    ToolBodyError, ToolCallKind, ToolCallView, ToolDefinition, ToolOutputDefinition, ToolRunContext,
    ToolRuntime,
};

/// Cordis plugin name used by loader diagnostics.
pub const NAME: &str = "tool-switch-model";

/// Services required by the tool.
pub const INJECT: [&str; 1] = ["tools"];

/// Tool name exposed to the model.
pub const TOOL_NAME: &str = "switch_model";

const DESCRIPTION: &str = "Switch the model for subsequent requests in this conversation. Supply `provider` and `model` together to change the route; `reasoning_effort` alone changes the reasoning effort on the current model. An empty `reasoning_effort` resets to the model's default effort. Takes effect on the next model request.";

fn parameters_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "provider": {
                "type": "string",
                "description": "LLM provider id; requires `model`."
            },
            "model": {
                "type": "string",
                "description": "Model id within `provider`; requires `provider`."
            },
            "reasoning_effort": {
                "type": "string",
                "description": "Reasoning effort id for the selected or current model. Omit to use the model's default; empty string resets to the default."
            }
        }
    })
}

fn output_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "provider": { "type": "string" },
            "model": { "type": "string" },
            "reasoningEffort": { "type": "string" },
            "executionMode": { "type": "string" }
        },
        "required": ["provider", "model"]
    })
}

fn invalid_args(message: impl Into<String>) -> ToolBodyError {
    ToolBodyError::coded(
        format!("invalid arguments: {}", message.into()),
        "ToolArgsError",
        "INVALID_ARGS",
    )
}

fn non_empty(value: Option<&serde_json::Value>) -> Option<String> {
    value
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn parse_target(args: &serde_json::Value) -> Result<ModelSwitchTarget, ToolBodyError> {
    let provider = non_empty(args.get("provider"));
    let model = non_empty(args.get("model"));
    let effort_field = args.get("reasoning_effort");
    let has_effort = effort_field.is_some_and(|value| !value.is_null());
    match (provider, model) {
        (Some(provider), Some(model)) => {
            let effort = non_empty(effort_field).map(ReasoningEffortId::new);
            Ok(ModelSwitchTarget::route(provider, model, effort))
        }
        (None, None) if has_effort => {
            // Empty string explicitly resets to the model default; a non-string
            // value is an argument error rather than a silent reset.
            let effort = match effort_field.and_then(serde_json::Value::as_str) {
                Some(text) => Some(text.trim())
                    .filter(|text| !text.is_empty())
                    .map(ReasoningEffortId::new),
                None => {
                    return Err(invalid_args(
                        "`reasoning_effort` must be a string when provided",
                    ));
                }
            };
            Ok(ModelSwitchTarget::effort(effort))
        }
        (Some(_), None) | (None, Some(_)) => Err(invalid_args(
            "`provider` and `model` must be supplied together",
        )),
        (None, None) => Err(invalid_args(
            "supply `provider` and `model` together, or `reasoning_effort` to change effort on the current model",
        )),
    }
}

/// Register the `switch_model` tool on `ctx.tools`.
pub fn apply(ctx: &Context) -> Result<cordis::Disposer, String> {
    let tools = ctx
        .get_typed::<Arc<ToolRuntime>>("tools", false)
        .map(|slot| slot.as_ref().clone())
        .ok_or_else(|| "tool-switch-model requires the tools service".to_string())?;
    let ctx_for_tool = ctx.clone();
    let definition = ToolDefinition {
        name: TOOL_NAME.to_string(),
        description: DESCRIPTION.to_string(),
        parameters: parameters_schema(),
        output: ToolOutputDefinition {
            schema: output_schema(),
            render: Arc::new(|_args, value| {
                let provider = value["provider"].as_str().unwrap_or("");
                let model = value["model"].as_str().unwrap_or("");
                let mut text = format!("Model switched to {provider}/{model}");
                if let Some(effort) = value.get("reasoningEffort").and_then(serde_json::Value::as_str)
                {
                    text.push_str(&format!(" (reasoning effort: {effort})"));
                } else {
                    text.push_str(" (reasoning effort: model default)");
                }
                text.push_str(". Takes effect on the next request.");
                Ok(vec![dsh_llm::ContentBlock::Text { text }])
            }),
            presentation_meta: None,
        },
        timeout_ms: None,
        // Switching mutates conversation selection and is not safe to overlap.
        is_concurrency_safe: Some(Arc::new(|_args| false)),
        execute: Arc::new(move |args: &serde_json::Value, exec: &ToolRunContext| {
            let ctx = ctx_for_tool.clone();
            let args = args.clone();
            let agent = exec.agent.clone();
            Box::pin(async move {
                let Some(agent) = agent else {
                    return Err(ToolBodyError::plain(
                        "switch_model requires a calling agent (exec.agent was undefined)",
                    ));
                };
                let target = parse_target(&args)?;
                let switch = AgentModelSwitch::from_context(agent.ctx())
                    .or_else(|| AgentModelSwitch::from_context(&ctx))
                    .ok_or_else(|| {
                        ToolBodyError::coded(
                            "the agentModelSwitch service is not composed",
                            "ModelSwitchError",
                            "MODEL_SWITCH_UNAVAILABLE",
                        )
                    })?;
                let selected = switch
                    .switch(&agent, target, "tool:switch_model")
                    .await
                    .map_err(|error| {
                        ToolBodyError::coded(error.message, "ModelSwitchError", &error.code)
                    })?;
                Ok(serde_json::to_value(&selected).unwrap_or_else(|_| {
                    serde_json::json!({
                        "provider": selected.provider,
                        "model": selected.model,
                    })
                }))
            })
        }),
        finalize_content: None,
        present_call: Some(Arc::new(|args: &serde_json::Value| {
            let provider = args.get("provider").and_then(serde_json::Value::as_str);
            let model = args.get("model").and_then(serde_json::Value::as_str);
            let title = match (provider, model) {
                (Some(provider), Some(model)) => format!("Switch model: {provider}/{model}"),
                _ => "Switch model effort".to_string(),
            };
            Some(ToolCallView::Generic {
                title,
                kind: Some(ToolCallKind::Other),
                raw_input: None,
                content: None,
                locations: None,
            })
        })),
        present_result: None,
    };
    tools.register(ctx, definition)
}

/// The Cordis plugin form.
pub struct ToolSwitchModelPlugin;

#[async_trait::async_trait]
impl Plugin for ToolSwitchModelPlugin {
    fn name(&self) -> Option<&'static str> {
        Some(NAME)
    }

    fn inject(&self) -> InjectSpec {
        InjectSpec::new(INJECT)
    }

    async fn apply(&self, ctx: &Context, _config: ArcValue) -> Result<(), PluginError> {
        let disposer = apply(ctx).map_err(|message| PluginError::from(anyhow::anyhow!(message)))?;
        let _ = ctx.effect("tool-switch-model", Box::pin(async move { Some(disposer) }));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::parse_target;
    use dsh_llm::ReasoningEffortId;

    #[test]
    fn parses_route_and_default_effort() {
        let target = parse_target(&serde_json::json!({
            "provider": "p", "model": "m"
        }))
        .unwrap();
        assert_eq!(target.provider.as_deref(), Some("p"));
        assert_eq!(target.model.as_deref(), Some("m"));
        assert_eq!(target.reasoning_effort, Some(None));
    }

    #[test]
    fn parses_route_with_effort() {
        let target = parse_target(&serde_json::json!({
            "provider": "p", "model": "m", "reasoning_effort": "high"
        }))
        .unwrap();
        assert_eq!(
            target.reasoning_effort,
            Some(Some(ReasoningEffortId::new("high")))
        );
    }

    #[test]
    fn effort_only_and_clear() {
        let target = parse_target(&serde_json::json!({"reasoning_effort": "low"})).unwrap();
        assert!(target.provider.is_none());
        assert_eq!(target.reasoning_effort, Some(Some(ReasoningEffortId::new("low"))));
        let cleared = parse_target(&serde_json::json!({"reasoning_effort": ""})).unwrap();
        assert_eq!(cleared.reasoning_effort, Some(None));
    }

    #[test]
    fn rejects_incomplete_or_empty_arguments() {
        for args in [
            serde_json::json!({}),
            serde_json::json!({"provider": "p"}),
            serde_json::json!({"model": "m"}),
            serde_json::json!({"provider": "p", "reasoning_effort": "high"}),
            serde_json::json!({"reasoning_effort": 3}),
        ] {
            assert!(parse_target(&args).is_err(), "expected rejection for {args}");
        }
    }
}