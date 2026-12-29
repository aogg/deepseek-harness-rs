//! Model-facing discovery of LLM routes available to child Agents. Rust port
//! of `packages/subagent/tool-subagent/src/list-models.ts`.

use std::sync::Arc;

use cordis::Context;
use dsh_llm::{LlmModelInfo, LlmResolvedModelInfo, LlmRuntime};
use dsh_subagent::{
    AllowedModelRoute, SUBAGENT_MODEL_SELECTION_SERVICE, SubagentModelSelectionConfig,
};
use dsh_tools::{
    ToolBodyError, ToolCallKind, ToolCallView, ToolDefinition, ToolOutputDefinition, ToolRunContext,
    ToolRuntime,
};

const TOOL_NAME: &str = "list_subagent_models";

fn model_line(provider: &str, model: &LlmModelInfo) -> String {
    format!(
        "{provider}/{} — {}{}",
        model.id,
        model.name,
        model
            .description
            .as_deref()
            .map(|description| format!(": {description}"))
            .unwrap_or_default()
    )
}

fn resolved_model_line(provider: &str, model: &LlmResolvedModelInfo) -> String {
    format!(
        "{provider}/{} — {}{}",
        model.id,
        model.name,
        model
            .description
            .as_deref()
            .map(|description| format!(": {description}"))
            .unwrap_or_default()
    )
}

fn subagent_error(error: dsh_subagent::SubagentError) -> ToolBodyError {
    ToolBodyError::coded(error.message, "SubagentError", &error.code)
}

fn llm_error(error: dsh_llm::LlmError) -> ToolBodyError {
    ToolBodyError::coded(error.message, "LlmError", error.code)
}

fn registered_provider(
    llm: &LlmRuntime,
    routes: &[AllowedModelRoute],
    provider_id: &str,
) -> Result<dsh_llm::LlmProviderInfo, ToolBodyError> {
    let providers = llm.list_providers();
    if let Some(provider) = providers.iter().find(|candidate| candidate.id == provider_id) {
        return Ok(provider.clone());
    }
    let available = providers
        .iter()
        .filter(|candidate| routes.iter().any(|route| route.provider == candidate.id))
        .map(|candidate| candidate.id.as_str())
        .collect::<Vec<_>>();
    let available = if available.is_empty() {
        "(none)".to_string()
    } else {
        available.join(", ")
    };
    Err(ToolBodyError::coded(
        format!("LLM provider \"{provider_id}\" is not registered; available providers: {available}"),
        "SubagentError",
        "LLM_PROVIDER_NOT_FOUND",
    ))
}

async fn list_subagent_models(
    ctx: &Context,
    args: &serde_json::Value,
    exec: &ToolRunContext,
) -> Result<String, ToolBodyError> {
    let Some(agent) = exec.agent.as_ref() else {
        return Err(ToolBodyError::plain(
            "list_subagent_models requires a calling agent",
        ));
    };
    let request_provider = args
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let request_model = args
        .get("model")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let config = ctx
        .get_typed::<Arc<SubagentModelSelectionConfig>>(SUBAGENT_MODEL_SELECTION_SERVICE, false)
        .map(|slot| slot.as_ref().clone());
    let routes = match config.as_ref() {
        Some(config) => config.allowed_routes().map_err(subagent_error)?,
        None => None,
    };
    let selection_enabled = routes.is_some();
    let routes = match routes {
        Some(routes) => routes,
        None => {
            let Some(selection) = dsh_agent::current_agent_selection(agent.as_ref()) else {
                return Err(ToolBodyError::plain(
                    "cannot discover child LLM routes without a parent provider and model",
                ));
            };
            vec![AllowedModelRoute {
                provider: selection.provider,
                model: selection.model,
            }]
        }
    };
    let Some(llm) = ctx
        .get_typed::<Arc<LlmRuntime>>("llm", false)
        .map(|slot| slot.as_ref().clone())
    else {
        return Err(ToolBodyError::plain(
            "cannot discover child LLM routes because the `llm` service is unavailable",
        ));
    };
    let signal = exec.signal.lock().clone();
    if request_model.is_some() && request_provider.is_none() {
        return Err(ToolBodyError::coded(
            "invalid arguments: `model` requires `provider`",
            "ToolArgsError",
            "INVALID_ARGS",
        ));
    }
    let Some(provider_id) = request_provider else {
        let providers = llm
            .list_providers()
            .into_iter()
            .filter(|provider| routes.iter().any(|route| route.provider == provider.id))
            .collect::<Vec<_>>();
        return Ok(if providers.is_empty() {
            "(no LLM providers)".to_string()
        } else {
            providers
                .into_iter()
                .map(|provider| format!("{} — {}", provider.id, provider.name))
                .collect::<Vec<_>>()
                .join("\n")
        });
    };
    let allowed_routes = routes
        .iter()
        .filter(|route| route.provider == provider_id)
        .cloned()
        .collect::<Vec<_>>();
    let Some(first_route) = allowed_routes.first() else {
        return Err(ToolBodyError::coded(
            format!(
                "LLM provider \"{provider_id}\" is not allowed by the current subagent model selection setting"
            ),
            "SubagentError",
            "MODEL_ROUTE_NOT_ALLOWED",
        ));
    };
    let provider = registered_provider(&llm, &routes, provider_id)?;
    let Some(request_model) = request_model else {
        let models = if selection_enabled {
            let mut advertised = llm.list_models(&provider.id).await.map_err(llm_error)?;
            advertised.retain(|model| allowed_routes.iter().any(|route| route.model == model.id));
            advertised
                .iter()
                .map(|model| model_line(&provider.id, model))
                .collect::<Vec<_>>()
        } else {
            let model = llm
                .resolve_model_info(&provider.id, &first_route.model, Some(&signal))
                .await
                .map_err(llm_error)?;
            vec![resolved_model_line(&provider.id, &model)]
        };
        return Ok(if models.is_empty() {
            format!("(no advertised models for {})", provider.id)
        } else {
            models.join("\n")
        });
    };
    if !allowed_routes.iter().any(|route| route.model == request_model) {
        return Err(ToolBodyError::coded(
            format!(
                "child LLM route \"{}/{request_model}\" is not allowed by the current subagent model selection setting",
                provider.id
            ),
            "SubagentError",
            "MODEL_ROUTE_NOT_ALLOWED",
        ));
    }
    let model = llm
        .resolve_model_info(&provider.id, request_model, Some(&signal))
        .await
        .map_err(llm_error)?;
    let efforts = model
        .reasoning
        .as_ref()
        .map(|reasoning| {
            reasoning
                .efforts
                .iter()
                .map(|effort| {
                    let default = reasoning
                        .default_effort
                        .as_ref()
                        .is_some_and(|default| default == &effort.id);
                    format!(
                        "{}{} — {}{}",
                        effort.id.as_str(),
                        if default { " (default)" } else { "" },
                        effort.name,
                        effort
                            .description
                            .as_deref()
                            .map(|description| format!(": {description}"))
                            .unwrap_or_default()
                    )
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "(no advertised reasoning efforts)".to_string());
    Ok(format!(
        "{}\nReasoning efforts:\n{efforts}",
        resolved_model_line(&provider.id, &model)
    ))
}

/// Register the shared `list_subagent_models` discovery tool on the current
/// scope. A second discovery owner in the same scope fails registration.
pub fn register(ctx: &Context) -> Result<(), String> {
    let tools = ctx
        .get_typed::<Arc<ToolRuntime>>("tools", false)
        .map(|slot| slot.as_ref().clone())
        .ok_or_else(|| "list_subagent_models requires the tools service".to_string())?;
    let ctx_for_tool = ctx.clone();
    let definition = Arc::new(ToolDefinition {
        name: TOOL_NAME.to_string(),
        description: "Inspect the routes available for explicit subagent model selection. No arguments: authorized providers. `provider`: that provider's authorized models. `provider` + `model`: that model and its reasoning efforts.".to_string(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {
                "provider": {
                    "type": "string",
                    "description": "Provider id from the no-argument listing."
                },
                "model": {
                    "type": "string",
                    "description": "Exact model id; requires provider."
                }
            },
            "additionalProperties": false
        }),
        output: ToolOutputDefinition {
            schema: serde_json::json!({ "type": "string" }),
            render: Arc::new(|_args, value| {
                Ok(vec![dsh_llm::ContentBlock::Text {
                    text: value.as_str().unwrap_or_default().to_string(),
                }])
            }),
            presentation_meta: None,
        },
        timeout_ms: None,
        // Route and model metadata reads do not mutate parent-agent state.
        is_concurrency_safe: Some(Arc::new(|_args| true)),
        execute: Arc::new(move |args, exec| {
            let ctx = ctx_for_tool.clone();
            let args = args.clone();
            let exec = exec.clone();
            Box::pin(async move {
                let text = list_subagent_models(&ctx, &args, &exec).await?;
                Ok(serde_json::Value::String(text))
            })
        }),
        finalize_content: None,
        present_call: Some(Arc::new(|_args| {
            Some(ToolCallView::Generic {
                title: "List subagent models".to_string(),
                kind: Some(ToolCallKind::Other),
                raw_input: None,
                content: None,
                locations: None,
            })
        })),
        present_result: None,
    });
    let prepared = tools.prepare_register_arc(ctx, definition)?;
    let _ = prepared.commit(ctx);
    Ok(())
}