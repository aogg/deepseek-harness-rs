//! Official-compatible subagent model selection setting and child
//! model-selection projection helpers. Rust port of
//! `packages/subagent/tool-subagent/src/model-selection-settings.ts` and the
//! settings-facing subset of `model-selection.ts`.

use std::sync::Arc;

use cordis::Service;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

use crate::error::SubagentError;

/// Cordis service name exposed to tools and plugins.
pub const SUBAGENT_MODEL_SELECTION_SERVICE: &str = "subagentModelSelection";
/// Host settings namespace carrying the live opt-in and route allowlist.
pub const SUBAGENT_MODEL_SELECTION_NAMESPACE: &str = "subagent-model-selection-settings";

/// One exact provider/model pair authorized for explicit child selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AllowedModelRoute {
    pub provider: String,
    pub model: String,
}

/// Validate a route list with the official `INVALID_MODEL_SELECTION_SETTINGS`
/// diagnostics.
pub fn assert_allowed_model_routes(routes: &[AllowedModelRoute]) -> Result<(), SubagentError> {
    let mut seen = std::collections::HashSet::new();
    for route in routes {
        if route.provider.trim().is_empty() || route.model.trim().is_empty() {
            return Err(SubagentError::new(
                "INVALID_MODEL_SELECTION_SETTINGS",
                "subagent model selection requires non-empty provider and model ids",
            ));
        }
        if !seen.insert((route.provider.as_str(), route.model.as_str())) {
            return Err(SubagentError::new(
                "INVALID_MODEL_SELECTION_SETTINGS",
                format!(
                    "subagent model selection repeats route \"{}/{}\"",
                    route.provider, route.model
                ),
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default)]
struct Snapshot {
    enabled: bool,
    allowed_models: Vec<AllowedModelRoute>,
    default_model: Option<AllowedModelRoute>,
    invalid: Option<String>,
}

/// Host-owned live preference for model-selectable child delegation.
/// Every read samples the current snapshot, so settings edits apply to the
/// next delegation in every Session.
#[derive(Debug, Clone, Default)]
pub struct SubagentModelSelectionConfig {
    snapshot: Arc<RwLock<Snapshot>>,
}

impl SubagentModelSelectionConfig {
    /// Build a snapshot from decoded Host settings. `invalid` records a
    /// malformed settings document that only rejects calls while enabled.
    pub fn new(
        enabled: bool,
        allowed_models: Vec<AllowedModelRoute>,
        default_model: Option<AllowedModelRoute>,
        invalid: Option<String>,
    ) -> Self {
        Self {
            snapshot: Arc::new(RwLock::new(Snapshot {
                enabled,
                allowed_models,
                default_model,
                invalid,
            })),
        }
    }

    /// Replace the live snapshot after a settings update.
    pub fn update(
        &self,
        enabled: bool,
        allowed_models: Vec<AllowedModelRoute>,
        default_model: Option<AllowedModelRoute>,
        invalid: Option<String>,
    ) {
        *self.snapshot.write() = Snapshot {
            enabled,
            allowed_models,
            default_model,
            invalid,
        };
    }

    /// Routes the setting currently authorizes, or `None` while disabled.
    /// Disabled settings do not read or validate routes.
    pub fn allowed_routes(&self) -> Result<Option<Vec<AllowedModelRoute>>, SubagentError> {
        let snapshot = self.snapshot.read().clone();
        if !snapshot.enabled {
            return Ok(None);
        }
        if let Some(reason) = snapshot.invalid {
            return Err(SubagentError::new(
                "INVALID_MODEL_SELECTION_SETTINGS",
                reason,
            ));
        }
        assert_allowed_model_routes(&snapshot.allowed_models)?;
        if snapshot.allowed_models.is_empty() {
            return Err(SubagentError::new(
                "INVALID_MODEL_SELECTION_SETTINGS",
                "enabled subagent model selection requires at least one allowed model",
            ));
        }
        Ok(Some(snapshot.allowed_models))
    }

    /// Route used for children delegated without route fields; independent of
    /// `enabled` and `allowedModels`.
    pub fn default_route(&self) -> Option<AllowedModelRoute> {
        self.snapshot.read().default_model.clone()
    }
}

impl Service for SubagentModelSelectionConfig {
    fn service_name(&self) -> &'static str {
        SUBAGENT_MODEL_SELECTION_SERVICE
    }
}

/// Record a child's complete initial selection on its own session log and
/// install the live selection projection so later switches (RPC, maintenance,
/// nested delegation) observe the recorded choice.
///
/// A freshly created child records its initial choice even when it equals the
/// creator's. A resumed child keeps its durable selection and only has the
/// projection ensured.
pub async fn record_child_model_selection(
    agent: &Arc<dyn dsh_agent::Agent>,
    options: &dsh_agent::AgentOptions,
    record_initial: bool,
) {
    let initial = dsh_agent::ModelSelection::from_agent_options(options);
    if record_initial {
        if let Some(selection) = &initial {
            let _ = dsh_agent::append_model_selection(agent.session(), selection);
        }
        let state = dsh_agent::ensure_agent_model_selection(agent).await;
        if let Some(selection) = initial {
            state.lock().current = Some(selection);
        }
    } else {
        let _ = dsh_agent::ensure_agent_model_selection(agent).await;
    }
}