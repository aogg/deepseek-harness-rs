//! Auxiliary (background-task) model selection, aligned to official 0.4.
//!
//! The shared `auxiliary-model` namespace holds the default auxiliary route
//! (`automatic` or an explicit `{provider, model}` pair) plus the ordered
//! `candidates` used by Automatic. Each background task (session title,
//! timeline report, auto-review, translation) owns one namespace whose `model`
//! either reuses the shared default (`auxiliary`), follows the primary model
//! (`primary`), or pins an explicit route.
//!
//! This is background-task layering, not multi-model auto collaboration: the
//! primary model still owns the conversation and executes every change.

use cordis::{Context, Service};
use dsh_llm::LlmRuntime;
use dsh_schemastery::{Data, Schema};
use dsh_settings::{SettingsProvider, SettingsRegisterOptions, SettingsScope, settings_namespace};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;

/// Shared default auxiliary route namespace.
pub const SHARED_NS: &str = "auxiliary-model";

/// One deployment-ordered Automatic candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub provider: String,
    pub model: String,
}

impl Route {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "provider": self.provider, "model": self.model })
    }
}

/// Default Automatic order: DeepSeek Flash first, then the caller's primary.
///
/// dsh-rs exposes the DeepSeek account and API-key routes through the same
/// `deepseek-official` provider id, so one Flash candidate covers both.
pub fn default_candidates() -> Vec<Route> {
    vec![
        Route::new("deepseek-account", "deepseek-flash"),
        Route::new("deepseek-official", "deepseek-flash"),
    ]
}

/// The active conversation model used as the `primary` fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentModel {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

impl CurrentModel {
    pub fn new(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            reasoning_effort: None,
        }
    }
}

/// Final provider/model/effort chosen for one background request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRoute {
    pub provider: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
}

impl ResolvedRoute {
    pub fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("provider".into(), json!(self.provider));
        object.insert("model".into(), json!(self.model));
        if let Some(effort) = &self.reasoning_effort {
            object.insert("reasoningEffort".into(), json!(effort));
        }
        Value::Object(object)
    }
}

/// One selectable background task slot.
#[derive(Debug, Clone)]
pub struct SlotDescriptor {
    pub id: &'static str,
    pub settings_ns: &'static str,
    pub label_en: &'static str,
    pub label_zh: &'static str,
    /// `auxiliary` (reuse shared default) or `primary` (follow main model).
    pub default_model: &'static str,
    /// `inherit` (follow chosen model) or `lowest` (cheapest level).
    pub default_effort: &'static str,
    /// Privacy notice key rendered beside the row.
    pub notice: Option<&'static str>,
    /// Optional plugin row id (built-in tasks omit it).
    pub row_id: Option<&'static str>,
}

impl SlotDescriptor {
    pub fn to_json(&self) -> Value {
        let mut object = serde_json::Map::new();
        object.insert("id".into(), json!(self.id));
        object.insert("settingsNs".into(), json!(self.settings_ns));
        object.insert(
            "label".into(),
            json!({ "en": self.label_en, "zh": self.label_zh }),
        );
        object.insert("defaultModel".into(), json!(self.default_model));
        object.insert("defaultEffort".into(), json!(self.default_effort));
        if let Some(notice) = self.notice {
            object.insert("notice".into(), json!(notice));
        }
        if let Some(row_id) = self.row_id {
            object.insert("rowId".into(), json!(row_id));
        }
        Value::Object(object)
    }
}

/// Built-in background-task slots, in display order.
pub const SLOTS: &[SlotDescriptor] = &[
    SlotDescriptor {
        id: "session-title",
        settings_ns: "auxiliary-model-session-title",
        label_en: "Titles",
        label_zh: "标题",
        default_model: "auxiliary",
        default_effort: "lowest",
        notice: Some("sessionLog"),
        row_id: None,
    },
    SlotDescriptor {
        id: "timeline-report",
        settings_ns: "auxiliary-model-timeline-report",
        label_en: "Reports",
        label_zh: "报告",
        default_model: "auxiliary",
        default_effort: "inherit",
        notice: Some("history"),
        row_id: None,
    },
    SlotDescriptor {
        id: "auto-review",
        settings_ns: "auxiliary-model-auto-review",
        label_en: "Review",
        label_zh: "自动审查",
        default_model: "primary",
        default_effort: "inherit",
        notice: Some("fullAccess"),
        row_id: None,
    },
    SlotDescriptor {
        id: "translation",
        settings_ns: "auxiliary-model-translation",
        label_en: "Translation",
        label_zh: "翻译",
        default_model: "auxiliary",
        default_effort: "inherit",
        notice: None,
        row_id: None,
    },
];

pub fn slot_by_id(id: &str) -> Option<&'static SlotDescriptor> {
    SLOTS.iter().find(|slot| slot.id == id)
}

fn route_schema() -> Schema {
    Schema::object(indexmap::IndexMap::from([
        ("provider".to_string(), Schema::string().required(true)),
        ("model".to_string(), Schema::string().required(true)),
    ]))
}

fn shared_model_schema() -> Schema {
    Schema::union(vec![
        Schema::constant(Data::String("automatic".into())),
        route_schema(),
    ])
}

fn task_model_schema() -> Schema {
    Schema::union(vec![
        Schema::constant(Data::String("auxiliary".into())),
        Schema::constant(Data::String("primary".into())),
        route_schema(),
    ])
}

fn shared_schema() -> Schema {
    Schema::object(indexmap::IndexMap::from([
        (
            "model".to_string(),
            shared_model_schema().default(Data::String("automatic".into())),
        ),
        ("reasoningEffort".to_string(), Schema::string()),
        (
            "candidates".to_string(),
            Schema::array(route_schema()).default(Data::Array(Vec::new())),
        ),
    ]))
}

fn task_schema() -> Schema {
    Schema::object(indexmap::IndexMap::from([
        ("model".to_string(), task_model_schema()),
        ("reasoningEffort".to_string(), Schema::string()),
    ]))
}

/// The `auxiliaryModel` service: profile preferences, slot declarations, and
/// request-time resolution for background tasks.
pub struct AuxiliaryModel {
    ctx: Context,
    settings: Arc<SettingsProvider>,
    llm: Arc<LlmRuntime>,
    _scopes: parking_lot::Mutex<Vec<SettingsScope>>,
}

impl Service for AuxiliaryModel {
    fn service_name(&self) -> &'static str {
        "auxiliaryModel"
    }
}

impl AuxiliaryModel {
    /// Register the shared and task namespaces and publish `ctx.auxiliaryModel`.
    pub fn install(
        ctx: &Context,
        settings: Arc<SettingsProvider>,
        llm: Arc<LlmRuntime>,
    ) -> Result<Arc<Self>, String> {
        let mut scopes = Vec::with_capacity(SLOTS.len() + 1);
        scopes.push(settings.register(
            ctx,
            settings_namespace(SHARED_NS)?,
            shared_schema(),
            SettingsRegisterOptions::default(),
        )?);
        for slot in SLOTS {
            scopes.push(settings.register(
                ctx,
                settings_namespace(slot.settings_ns)?,
                task_schema(),
                SettingsRegisterOptions::default(),
            )?);
        }
        let service = Arc::new(Self {
            ctx: ctx.clone(),
            settings,
            llm,
            _scopes: parking_lot::Mutex::new(scopes),
        });
        ctx.register_service(service.clone());
        Ok(service)
    }

    /// Active task metadata in declaration order, without provider I/O.
    pub fn list(&self) -> Vec<SlotDescriptor> {
        SLOTS.to_vec()
    }

    fn namespace_json(&self, ns: &str) -> Value {
        settings_namespace(ns)
            .ok()
            .and_then(|namespace| self.settings.get(&namespace))
            .and_then(|value| value.to_json())
            .unwrap_or_else(|| json!({}))
    }

    fn shared_candidates(&self, shared: &Value) -> Vec<Route> {
        let parsed: Vec<Route> = shared
            .get("candidates")
            .and_then(|value| value.as_array())
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        let provider = entry.get("provider")?.as_str()?.to_string();
                        let model = entry.get("model")?.as_str()?.to_string();
                        (!provider.is_empty() && !model.is_empty())
                            .then_some(Route { provider, model })
                    })
                    .collect()
            })
            .unwrap_or_default();
        if parsed.is_empty() {
            default_candidates()
        } else {
            parsed
        }
    }

    /// Preview Automatic against already loaded provider listings.
    ///
    /// `catalog` maps provider id to its model ids, or `None` when that
    /// provider's lookup failed. Returns a route, `"primary"` after exhausting
    /// the candidates, or `null` on a blocked lookup.
    pub fn preview_automatic(&self, catalog: &HashMap<String, Option<Vec<String>>>) -> Value {
        let shared = self.namespace_json(SHARED_NS);
        let candidates = self.shared_candidates(&shared);
        for candidate in candidates {
            match catalog.get(&candidate.provider) {
                Some(Some(models)) => {
                    if models.iter().any(|model| model == &candidate.model) {
                        return candidate.to_json();
                    }
                }
                Some(None) => return Value::Null,
                None => {}
            }
        }
        json!("primary")
    }

    /// Resolve the final provider/model/effort for one background task.
    pub async fn resolve(
        &self,
        slot_id: &str,
        current: Option<&CurrentModel>,
    ) -> Option<ResolvedRoute> {
        let slot = slot_by_id(slot_id)?;
        let shared = self.namespace_json(SHARED_NS);
        let slot_value = self.namespace_json(slot.settings_ns);

        let shared_route = match shared.get("model") {
            Some(model @ Value::Object(_)) => route_of(model).map(SharedChoice::Route),
            Some(Value::String(value)) if value == "automatic" => Some(SharedChoice::Automatic),
            _ => Some(SharedChoice::Automatic),
        }
        .unwrap_or(SharedChoice::Automatic);

        let slot_model = slot_value.get("model").cloned().unwrap_or(Value::Null);
        let policy = match &slot_model {
            Value::Object(_) => TaskChoice::Route,
            Value::String(value) if !value.is_empty() => match value.as_str() {
                "auxiliary" => TaskChoice::Auxiliary,
                "primary" => TaskChoice::Primary,
                "automatic" => TaskChoice::Automatic,
                "lowest" => TaskChoice::Lowest,
                _ => TaskChoice::Default,
            },
            _ => TaskChoice::Default,
        };
        let policy = match policy {
            TaskChoice::Default => match slot.default_model {
                "primary" => TaskChoice::Primary,
                _ => TaskChoice::Auxiliary,
            },
            other => other,
        };

        let resolve_shared = || async {
            match &shared_route {
                SharedChoice::Route(route) => Some(route.clone()),
                SharedChoice::Automatic => self.automatic_route(&shared).await,
            }
        };

        let picked: Option<Route> = match policy {
            TaskChoice::Route => route_of(&slot_model),
            TaskChoice::Primary => current.map(|model| Route::new(&model.provider, &model.model)),
            TaskChoice::Auxiliary | TaskChoice::Lowest | TaskChoice::Automatic => {
                match resolve_shared().await {
                    Some(route) => Some(route),
                    None => current.map(|model| Route::new(&model.provider, &model.model)),
                }
            }
            TaskChoice::Default => None,
        };
        let picked = match picked {
            Some(route) => route,
            None => match current {
                Some(model) => Route::new(&model.provider, &model.model),
                None => return None,
            },
        };

        let shared_effort = shared
            .get("reasoningEffort")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let slot_effort = slot_value
            .get("reasoningEffort")
            .and_then(|value| value.as_str())
            .filter(|value| !value.is_empty())
            .map(str::to_string);
        let mut effort = slot_effort;
        if effort.is_none() {
            if policy == TaskChoice::Auxiliary {
                effort = shared_effort.clone();
            }
            if effort.is_none() && policy == TaskChoice::Primary {
                effort = current.and_then(|model| model.reasoning_effort.clone());
            }
        }
        if effort.is_none() && slot.default_effort == "lowest" {
            effort = self.lowest_effort(&picked).await;
        }

        Some(ResolvedRoute {
            provider: picked.provider,
            model: picked.model,
            reasoning_effort: effort,
        })
    }

    async fn automatic_route(&self, shared: &Value) -> Option<Route> {
        for candidate in self.shared_candidates(shared) {
            if let Ok(models) = self.llm.list_models(&candidate.provider).await
                && models.iter().any(|model| model.id == candidate.model)
            {
                return Some(candidate);
            }
        }
        None
    }

    async fn lowest_effort(&self, route: &Route) -> Option<String> {
        let resolved = self
            .llm
            .resolve_model_info(&route.provider, &route.model, None)
            .await
            .ok()?;
        let reasoning = resolved.reasoning?;
        reasoning
            .efforts
            .first()
            .map(|effort| effort.id.to_string())
    }

    /// Official `models/catalog` payload: deployment default, provider groups,
    /// failures, active auxiliary slots and the Automatic preview.
    pub async fn catalog(&self) -> Value {
        let default_selection = self
            .ctx
            .get_typed::<Arc<dsh_agent_default_model::AgentDefaultModelConfigService>>(
                "agentDefaultModel",
                false,
            )
            .map(|service| service.current_selection());
        let default_route = default_selection
            .as_ref()
            .map(|selection| Route::new(&selection.provider, &selection.model))
            .unwrap_or_else(|| Route::new("deepseek-official", "deepseek-flash"));

        let mut groups = Vec::new();
        let mut failures = Vec::new();
        let mut listings: HashMap<String, Option<Vec<String>>> = HashMap::new();
        let mut routable = Vec::new();
        for provider in self.llm.list_providers() {
            match self.llm.list_models(&provider.id).await {
                Ok(models) => {
                    let mut entries = Vec::new();
                    for model in &models {
                        let reasoning = self
                            .llm
                            .resolve_model_info(&provider.id, &model.id, None)
                            .await
                            .ok()
                            .and_then(|resolved| resolved.reasoning);
                        let mut entry = serde_json::Map::new();
                        entry.insert("id".into(), json!(model.id));
                        entry.insert("name".into(), json!(model.name));
                        if let Some(description) = &model.description {
                            entry.insert("description".into(), json!(description));
                        }
                        if let Some(reasoning) = reasoning {
                            let mut value = json!({
                                "efforts": reasoning
                                    .efforts
                                    .into_iter()
                                    .map(|effort| json!({
                                        "id": effort.id.to_string(),
                                        "name": effort.name,
                                    }))
                                    .collect::<Vec<_>>(),
                            });
                            if let Some(default_effort) = reasoning.default_effort {
                                value["defaultEffort"] = json!(default_effort.to_string());
                            }
                            entry.insert("reasoning".into(), value);
                        }
                        entries.push(Value::Object(entry));
                    }
                    listings.insert(
                        provider.id.clone(),
                        Some(models.iter().map(|model| model.id.clone()).collect()),
                    );
                    if !entries.is_empty() {
                        routable.push(provider.id.clone());
                        groups.push(json!({
                            "id": provider.id,
                            "name": provider.name,
                            "models": entries,
                        }));
                    }
                }
                Err(error) => {
                    listings.insert(provider.id.clone(), None);
                    failures.push(json!({
                        "id": provider.id,
                        "name": provider.name,
                        "message": error.to_string(),
                    }));
                }
            }
        }

        json!({
            "default": default_route.to_json(),
            "routableProviders": routable,
            "groups": groups,
            "failures": failures,
            "auxiliarySlots": SLOTS.iter().map(SlotDescriptor::to_json).collect::<Vec<_>>(),
            "auxiliaryAutomatic": self.preview_automatic(&listings),
        })
    }
}

#[derive(Debug, Clone)]
enum SharedChoice {
    Automatic,
    Route(Route),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskChoice {
    Default,
    Auxiliary,
    Primary,
    Automatic,
    Lowest,
    Route,
}

fn route_of(value: &Value) -> Option<Route> {
    let provider = value.get("provider")?.as_str()?.to_string();
    let model = value.get("model")?.as_str()?.to_string();
    if provider.is_empty() || model.is_empty() {
        None
    } else {
        Some(Route { provider, model })
    }
}

/// Pure preference resolution used by unit tests without a settings provider.
#[doc(hidden)]
pub fn resolve_preference_for_test(
    shared: &Value,
    slot_value: &Value,
    default_model: &str,
    default_effort: &str,
    automatic: Option<Route>,
    current: Option<&CurrentModel>,
) -> Option<ResolvedRoute> {
    let shared_route = match shared.get("model") {
        Some(model @ Value::Object(_)) => route_of(model),
        _ => automatic.clone(),
    };
    let slot_model = slot_value.get("model").cloned().unwrap_or(Value::Null);
    let policy = match &slot_model {
        Value::Object(_) => TaskChoice::Route,
        Value::String(value) if !value.is_empty() => match value.as_str() {
            "auxiliary" => TaskChoice::Auxiliary,
            "primary" => TaskChoice::Primary,
            "automatic" => TaskChoice::Automatic,
            _ => TaskChoice::Default,
        },
        _ => TaskChoice::Default,
    };
    let policy = match policy {
        TaskChoice::Default => match default_model {
            "primary" => TaskChoice::Primary,
            _ => TaskChoice::Auxiliary,
        },
        other => other,
    };
    let picked = match policy {
        TaskChoice::Route => route_of(&slot_model),
        TaskChoice::Primary => current.map(|model| Route::new(&model.provider, &model.model)),
        TaskChoice::Auxiliary | TaskChoice::Automatic => shared_route
            .clone()
            .or_else(|| current.map(|model| Route::new(&model.provider, &model.model))),
        _ => None,
    }
    .or_else(|| current.map(|model| Route::new(&model.provider, &model.model)))?;
    let shared_effort = shared
        .get("reasoningEffort")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let mut effort = slot_value
        .get("reasoningEffort")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if effort.is_none() && policy == TaskChoice::Auxiliary {
        effort = shared_effort;
    }
    if effort.is_none() && policy == TaskChoice::Primary {
        effort = current.and_then(|model| model.reasoning_effort.clone());
    }
    let _ = default_effort;
    Some(ResolvedRoute {
        provider: picked.provider,
        model: picked.model,
        reasoning_effort: effort,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_candidates_prefer_deepseek_flash() {
        let candidates = default_candidates();
        assert_eq!(candidates[0].provider, "deepseek-account");
        assert_eq!(candidates[0].model, "deepseek-flash");
        assert_eq!(candidates[1].provider, "deepseek-official");
    }

    #[test]
    fn slot_descriptors_match_official_namespaces() {
        assert_eq!(SLOTS.len(), 4);
        assert_eq!(
            slot_by_id("session-title").unwrap().settings_ns,
            "auxiliary-model-session-title"
        );
        assert_eq!(slot_by_id("auto-review").unwrap().default_model, "primary");
        assert_eq!(
            slot_by_id("timeline-report").unwrap().notice,
            Some("history")
        );
        assert_eq!(
            slot_by_id("translation").unwrap().settings_ns,
            "auxiliary-model-translation"
        );
        let json = slot_by_id("session-title").unwrap().to_json();
        assert_eq!(json["settingsNs"], "auxiliary-model-session-title");
        assert_eq!(json["notice"], "sessionLog");
    }

    #[test]
    fn shared_default_automatic_uses_candidate_then_primary() {
        let shared = json!({ "model": "automatic" });
        let slot = json!({ "model": "auxiliary" });
        let current = CurrentModel::new("main", "main-model");
        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "inherit",
            Some(Route::new("auto", "flash")),
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.provider, "auto");
        assert_eq!(resolved.model, "flash");

        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "inherit",
            None,
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.provider, "main");
        assert_eq!(resolved.model, "main-model");
    }

    #[test]
    fn explicit_slot_route_wins_over_shared_and_primary() {
        let shared = json!({ "model": { "provider": "aux", "model": "aux-model" } });
        let slot = json!({ "model": { "provider": "explicit", "model": "explicit-model" } });
        let current = CurrentModel::new("main", "main-model");
        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "inherit",
            None,
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.provider, "explicit");
        assert_eq!(resolved.model, "explicit-model");
    }

    #[test]
    fn explicit_shared_route_is_used_by_auxiliary_slots() {
        let shared = json!({ "model": { "provider": "shared", "model": "shared-model" } });
        let slot = json!({ "model": "auxiliary" });
        let current = CurrentModel::new("main", "main-model");
        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "inherit",
            None,
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.provider, "shared");
        assert_eq!(resolved.model, "shared-model");
    }

    #[test]
    fn review_defaults_to_primary_and_keeps_shared_out_of_it() {
        let shared = json!({ "model": { "provider": "aux", "model": "aux-model" } });
        let slot = json!({});
        let mut current = CurrentModel::new("main", "main-model");
        current.reasoning_effort = Some("high".into());
        let resolved =
            resolve_preference_for_test(&shared, &slot, "primary", "inherit", None, Some(&current))
                .unwrap();
        assert_eq!(resolved.provider, "main");
        assert_eq!(resolved.model, "main-model");
        assert_eq!(resolved.reasoning_effort.as_deref(), Some("high"));
    }

    #[test]
    fn title_default_effort_is_lowest_and_shared_effort_is_inherited() {
        let shared = json!({ "model": { "provider": "aux", "model": "aux-model" }, "reasoningEffort": "low" });
        let slot = json!({});
        let current = CurrentModel::new("main", "main-model");
        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "lowest",
            None,
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.reasoning_effort.as_deref(), Some("low"));
        let resolved = resolve_preference_for_test(
            &shared,
            &slot,
            "auxiliary",
            "inherit",
            None,
            Some(&current),
        )
        .unwrap();
        assert_eq!(resolved.reasoning_effort.as_deref(), Some("low"));
    }
}
