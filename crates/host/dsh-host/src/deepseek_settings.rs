//! Native DeepSeek settings share one validated catalog with the runtime.
use dsh_llm_deepseek::{DeepSeekCatalogModel, DeepSeekConfig, resolve_adapter_options};
use dsh_schemastery::{Data, Schema};
use serde_json::Value;

fn protocol_schema() -> Schema {
    Schema::union(
        [
            "deepseek-messages",
            "openai-completions",
            "openai-responses",
            "anthropic-messages",
        ]
        .into_iter()
        .map(|api| Schema::constant(Data::String(api.into())))
        .collect(),
    )
}

pub(crate) fn schema() -> Schema {
    let defaults = resolve_adapter_options(&DeepSeekConfig::default()).expect("DeepSeek defaults");
    let model = Schema::object(indexmap::IndexMap::from([
        ("id".into(), Schema::string().required(true)),
        ("api".into(), protocol_schema()),
        ("enabled".into(), Schema::boolean()),
        ("name".into(), Schema::string()),
        ("description".into(), Schema::string()),
        ("contextWindow".into(), Schema::number().min(1.0).step(1.0)),
        ("maxTokens".into(), Schema::number().min(1.0).step(1.0)),
        ("compat".into(), super::provider_compatibility::schema()),
        (
            "inputModalities".into(),
            Schema::array(Schema::union(vec![
                Schema::constant(Data::String("text".into())),
                Schema::constant(Data::String("image".into())),
            ]))
            .min(1.0),
        ),
        ("toolUpdate".into(), Schema::union(vec![
            Schema::constant(Data::String("in-history".into())),
            Schema::constant(Data::String("addition-only".into())),
        ])),
        ("imagePixelBudget".into(), Schema::union(vec![
            Schema::number().min(1.0).step(1.0),
            Schema::constant(Data::String("low".into())),
        ])),
        (
            "imageTargetBytes".into(),
            Schema::number().min(1.0).max(33_554_432.0).step(1.0),
        ),
        // Legacy modality flag kept for existing saved settings.
        ("imageInput".into(), Schema::boolean()),
        (
            "systemPromptUpdate".into(),
            Schema::constant(Data::String("in-history".into())),
        ),
        ("source".into(), Schema::string()),
        ("accountScope".into(), Schema::string()),
    ]));
    let models = defaults
        .models
        .iter()
        .map(|model| {
            let mut value = serde_json::to_value(model).expect("catalog JSON");
            value
                .as_object_mut()
                .unwrap()
                .retain(|_, value| !value.is_null());
            value
        })
        .collect::<Vec<_>>();
    Schema::object(indexmap::IndexMap::from([
        ("api".into(), protocol_schema()),
        ("compat".into(), super::provider_compatibility::schema()),
        (
            "modelPreferences".into(),
            super::provider_auth_catalog::preferences_schema(),
        ),
        ("legacyModelScope".into(), Schema::string()),
        ("modelCatalogScope".into(), Schema::string()),
        ("catalogRevision".into(), Schema::string()),
        (
            "apiKeyEnv".into(),
            Schema::string()
                .role("credential-ref", None)
                .default(Data::String(defaults.api_key_env)),
        ),
        (
            "baseURL".into(),
            Schema::string().default(Data::String(defaults.base_url)),
        ),
        // Anonymous OpenAI-compatible route: send no Authorization header.
        // The flag must be declared here so schema validation keeps it and
        // config() can map it into the adapter configuration.
        ("keyless".into(), Schema::boolean()),
        (
            "thinking".into(),
            Schema::union(vec![
                Schema::constant(Data::String("enabled".into())),
                Schema::constant(Data::String("disabled".into())),
            ]),
        ),
        (
            "reasoningEffort".into(),
            Schema::union(vec![
                Schema::constant(Data::String("off".into())),
                Schema::constant(Data::String("low".into())),
                Schema::constant(Data::String("high".into())),
                Schema::constant(Data::String("max".into())),
            ]),
        ),
        (
            "streamIdleTimeoutMs".into(),
            Schema::number().min(1.0).step(1.0),
        ),
        ("filesApiTimeoutMs".into(), Schema::number().min(1.0).step(1.0)),
        ("maxRequestFilesBytes".into(), Schema::number().min(1.0).step(1.0)),
        ("maxInlineRequestImageBytes".into(), Schema::number().min(1.0).step(1.0)),
        ("maxImagesPerRequest".into(), Schema::number().min(1.0).step(1.0)),
        ("imageOffloadByteQuantum".into(), Schema::number().min(1.0).step(1.0)),
        ("inlineImageOffloadByteQuantum".into(), Schema::number().min(1.0).step(1.0)),
        ("imageOffloadCountQuantum".into(), Schema::number().min(1.0).step(1.0)),
        ("fileUploadConcurrency".into(), Schema::number().min(1.0).step(1.0)),
        ("fileUploadMaxRetries".into(), Schema::number().min(0.0).step(1.0)),
        ("fileUploadRetryDelayMs".into(), Schema::number().min(0.0).step(1.0)),
        ("fileExpiresAfterSeconds".into(), Schema::number().min(1.0).step(1.0)),
        ("fileRefreshMarginSeconds".into(), Schema::number().min(0.0).step(1.0)),
        ("fileQuotaCleanupBatch".into(), Schema::number().min(1.0).step(1.0)),
        ("retryPolicy".into(), Schema::any()),
        (
            "maxTokens".into(),
            Schema::number()
                .min(1.0)
                .step(1.0)
                .default(Data::Number(defaults.max_tokens as f64)),
        ),
        (
            "defaultContextWindow".into(),
            Schema::number()
                .min(1.0)
                .step(1.0)
                .default(Data::Number(defaults.default_context_window as f64)),
        ),
        (
            "models".into(),
            Schema::array(model).default(super::json_to_settings_data(&serde_json::json!(models))),
        ),
    ]))
}

pub(crate) fn config(value: &Value) -> Result<DeepSeekConfig, String> {
    let mut value = value.clone();
    super::model_capabilities::normalize_capacity_numbers(&mut value);
    if let Some(reference) = value.get("apiKeyEnv").and_then(Value::as_str) {
        validate_api_key_reference(reference)?;
    }
    let models: Option<Vec<DeepSeekCatalogModel>> = value
        .get("models")
        .map(|v| {
            serde_json::from_value(v.clone()).map_err(|e| format!("DeepSeek model catalog: {e}"))
        })
        .transpose()?;
    if let Some(models) = &models {
        let mut seen = std::collections::HashSet::new();
        for model in models {
            if model.id.trim().is_empty()
                || model.id.trim() != model.id
                || !seen.insert(model.id.clone())
            {
                return Err("DeepSeek model IDs must be non-empty, trimmed and unique".into());
            }
            if model.context_window == Some(0) || model.max_tokens == Some(0) {
                return Err("DeepSeek model capacities must be positive".into());
            }
            if let (Some(output), Some(context)) = (model.max_tokens, model.context_window) {
                if output > context {
                    return Err("DeepSeek maximum output cannot exceed its context window".into());
                }
            }
        }
    }
    let config = DeepSeekConfig {
        api: value.get("api").and_then(Value::as_str).map(str::to_string),
        compat: value
            .get("compat")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| format!("DeepSeek compat: {error}"))?,
        api_key_env: value
            .get("apiKeyEnv")
            .and_then(Value::as_str)
            .map(str::to_string),
        keyless: value.get("keyless").and_then(Value::as_bool).unwrap_or(false),
        base_url: value
            .get("baseURL")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| std::env::var("DEEPSEEK_BASE_URL").ok())
            .or_else(|| std::env::var("DSH_DEEPSEEK_BASE_URL").ok()),
        max_tokens: value.get("maxTokens").and_then(Value::as_u64),
        default_context_window: value.get("defaultContextWindow").and_then(Value::as_u64),
        thinking: value
            .get("thinking")
            .and_then(Value::as_str)
            .map(|value| match value {
                "disabled" => dsh_llm_deepseek::ThinkingMode::Disabled,
                _ => dsh_llm_deepseek::ThinkingMode::Enabled,
            }),
        reasoning_effort: value
            .get("reasoningEffort")
            .and_then(Value::as_str)
            .map(|value| match value {
                "off" => dsh_llm_deepseek::DeepSeekReasoningEffort::Off,
                "low" => dsh_llm_deepseek::DeepSeekReasoningEffort::Low,
                "max" => dsh_llm_deepseek::DeepSeekReasoningEffort::Max,
                _ => dsh_llm_deepseek::DeepSeekReasoningEffort::High,
            }),
        stream_idle_timeout_ms: value.get("streamIdleTimeoutMs").and_then(Value::as_u64),
        files_api_timeout_ms: value.get("filesApiTimeoutMs").and_then(Value::as_u64),
        retry_policy: value.get("retryPolicy").cloned(),
        models,
        ..Default::default()
    };
    resolve_adapter_options(&config).map_err(|error| error.failure.message)?;
    Ok(config)
}

/// OAuth records contain refresh tokens and account metadata, not API keys.
/// Keep them inaccessible to native key/discovery resolvers, including on
/// case-insensitive environment-variable platforms.
pub(crate) fn validate_api_key_reference(reference: &str) -> Result<(), String> {
    if reference
        .trim()
        .to_ascii_uppercase()
        .starts_with("DSH_OAUTH_")
    {
        return Err("OAuth session credentials require their account provider and cannot be used as a DeepSeek API key".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_messages_defaults_and_explicit_protocol_survive_settings_validation() {
        for (value, expected) in [
            (serde_json::json!({}), "deepseek-messages"),
            (
                serde_json::json!({"baseURL":"https://api.deepseek.com"}),
                "deepseek-messages",
            ),
            (
                serde_json::json!({"api":"openai-completions","baseURL":"https://api.deepseek.com"}),
                "openai-completions",
            ),
            (
                serde_json::json!({"api":"anthropic-messages","baseURL":"https://gateway.test/anthropic"}),
                "anthropic-messages",
            ),
        ] {
            let parsed =
                Schema::validate(&schema(), super::super::json_to_settings_data(&value)).unwrap();
            let parsed = parsed.to_json().unwrap();
            assert_eq!(
                resolve_adapter_options(&config(&parsed).unwrap())
                    .unwrap()
                    .api,
                expected
            );
        }
        assert!(config(&serde_json::json!({"api":"unsupported"})).is_err());
    }
    #[test]
    fn keyless_setting_survives_schema_and_maps_into_the_adapter_config() {
        // The anonymous OpenAI-compatible route needs the stored flag to
        // survive schema validation AND reach DeepSeekConfig.keyless; the
        // mapping previously dropped it, so keyless routes still demanded a
        // DEEPSEEK_API_KEY credential and failed with MISSING_CREDENTIAL.
        let value = serde_json::json!({"api":"openai-completions","keyless":true});
        let parsed =
            Schema::validate(&schema(), super::super::json_to_settings_data(&value)).unwrap();
        let parsed = parsed.to_json().unwrap();
        assert!(
            parsed.get("keyless").and_then(Value::as_bool).unwrap_or(false),
            "schema validation must keep the keyless field"
        );
        let mapped = config(&parsed).unwrap();
        assert!(mapped.keyless, "config() must map the stored keyless flag");
        assert!(
            !config(&serde_json::json!({})).unwrap().keyless,
            "absent keyless stays false"
        );
        assert!(
            Schema::validate(
                &schema(),
                super::super::json_to_settings_data(&serde_json::json!({"keyless":"yes"}))
            )
            .is_err(),
            "non-boolean keyless must fail schema validation"
        );
    }
    #[tokio::test]
    async fn native_catalog_settings_affect_visibility_capacity_and_names() {
        use dsh_llm::LlmAdapter;
        let value = serde_json::json!({"models":[{"id":"deepseek-v4-flash","enabled":false},{"id":"custom","name":"Custom model","contextWindow":32000,"maxTokens":4000}]});
        let options = resolve_adapter_options(&config(&value).unwrap()).unwrap();
        let adapter =
            dsh_llm_deepseek::DeepSeekAdapter::new(dsh_llm_deepseek::DeepSeekAdapterOptions {
                options: std::sync::Arc::new(move || Ok(options.clone())),
                resolve_api_key: std::sync::Arc::new(|_| Box::pin(async { Ok(Some("test-key".into())) })),
                resolve_attachments: None,
                provider_name: None,
                reasoning_wire_format: dsh_llm_deepseek::ReasoningWireFormat::DeepSeek,
            });
        let catalog = adapter.list_models("deepseek").await;
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog[0].name, "Custom model");
        let model = adapter.resolve_model("deepseek", "custom", None).await;
        assert_eq!(model.context.unwrap().context_window, 32000);
        assert_eq!(model.default_max_tokens, Some(4000));
    }
    #[test]
    fn duplicate_ids_and_inverted_capacity_are_rejected() {
        assert!(config(&serde_json::json!({"models":[{"id":"same"},{"id":"same"}]})).is_err());
        assert!(
            config(
                &serde_json::json!({"models":[{"id":"large","contextWindow":100,"maxTokens":200}]})
            )
            .is_err()
        );
    }

    #[test]
    fn latest_dsh_deepseek_model_capabilities_round_trip() {
        let parsed = Schema::validate(
            &schema(),
            super::super::json_to_settings_data(&serde_json::json!({
                "thinking": "disabled",
                "reasoningEffort": "off",
                "streamIdleTimeoutMs": 12345,
                "filesApiTimeoutMs": 54321,
                "models": [{
                    "id": "custom-vision",
                    "name": "Custom Vision",
                    "contextWindow": 1048576,
                    "inputModalities": ["text", "image"],
                    "toolUpdate": "addition-only",
                    "systemPromptUpdate": "in-history",
                    "imagePixelBudget": "low",
                    "imageTargetBytes": 2097152
                }]
            })),
        )
        .unwrap()
        .to_json()
        .unwrap();
        let config = config(&parsed).unwrap();
        assert_eq!(
            config.thinking,
            Some(dsh_llm_deepseek::ThinkingMode::Disabled)
        );
        assert_eq!(
            config.reasoning_effort,
            Some(dsh_llm_deepseek::DeepSeekReasoningEffort::Off)
        );
        assert_eq!(config.stream_idle_timeout_ms, Some(12345));
        assert_eq!(config.files_api_timeout_ms, Some(54321));
        let resolved = resolve_adapter_options(&config).unwrap();
        let model = resolved.models.iter().find(|m| m.id == "custom-vision").unwrap();
        assert_eq!(
            model.input_modalities,
            Some(vec![
                dsh_llm::ModelModality::Text,
                dsh_llm::ModelModality::Image
            ])
        );
        assert_eq!(
            model.tool_update,
            Some(dsh_llm::ToolUpdate::AdditionOnly)
        );
        assert_eq!(
            model.image_pixel_budget,
            Some(dsh_llm_deepseek::ImagePixelBudget::Preset(
                dsh_llm_deepseek::ImagePixelBudgetPreset::Low
            ))
        );
        assert_eq!(model.image_target_bytes, Some(2_097_152));
    }

    #[test]
    fn latest_dsh_default_catalog_has_flash_and_pro() {
        let resolved = resolve_adapter_options(&DeepSeekConfig::default()).unwrap();
        let ids = resolved
            .models
            .iter()
            .map(|model| model.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["deepseek-flash", "deepseek-v4-pro"]);
        let flash = &resolved.models[0];
        assert_eq!(flash.name.as_deref(), Some("DeepSeek-V4.1-Flash"));
        assert_eq!(flash.context_window, Some(1_048_576));
        assert_eq!(flash.tool_update, Some(dsh_llm::ToolUpdate::AdditionOnly));
        assert_eq!(
            flash.input_modalities,
            Some(vec![
                dsh_llm::ModelModality::Text,
                dsh_llm::ModelModality::Image
            ])
        );
        let pro = &resolved.models[1];
        assert_eq!(pro.context_window, Some(1_048_576));
        assert_eq!(pro.input_modalities, Some(vec![dsh_llm::ModelModality::Text]));
    }

    #[test]
    fn latest_dsh_invalid_model_capabilities_are_rejected() {
        for value in [
            serde_json::json!({"models":[{"id":"x","inputModalities":[]}]}),
            serde_json::json!({"models":[{"id":"x","inputModalities":["text","text"]}]}),
            serde_json::json!({"models":[{"id":"x","inputModalities":["text"],"imagePixelBudget":"low"}]}),
            serde_json::json!({"models":[{"id":"x","inputModalities":["text","image"],"imagePixelBudget":0}]}),
            serde_json::json!({"models":[{"id":"x","inputModalities":["text","image"],"imageTargetBytes":0}]}),
            serde_json::json!({"thinking":"disabled","reasoningEffort":"high"}),
        ] {
            assert!(config(&value).is_err(), "{value}");
        }
    }

    #[test]
    fn oauth_session_references_never_reach_native_key_or_discovery_resolvers() {
        for reference in [
            "DSH_OAUTH_ANTHROPIC_SESSION",
            "dsh_oauth_openai_codex_session",
            " DSH_OAUTH_NOUS_SESSION ",
        ] {
            assert!(validate_api_key_reference(reference).is_err());
            assert!(
                config(
                    &serde_json::json!({"apiKeyEnv": reference,"baseURL":"https://example.com/v1"})
                )
                .is_err()
            );
        }
        assert!(config(&serde_json::json!({"apiKeyEnv":"DEEPSEEK_API_KEY"})).is_ok());
    }
}
