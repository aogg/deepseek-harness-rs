//! The workspace domain declaration. Rust port of
//! `packages/workspace/workspace/src/spec.ts`: record schema and the
//! `defineDomain` spec the registry opens. The zod schema collapses into a
//! serde record type plus a JSON validation closure at the durable
//! boundary.

use std::sync::Arc;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

use dsh_session::SessionId;
use dsh_storage_domain::{DomainSpec, define_domain, domain_global, domain_table};

use crate::types::WorkspaceId;

/// Durable shape of one workspace record (TS `workspaceRecord`). `path` is
/// the `fs.realpath` canon stamped at create; `sessionIds` is the ordered
/// ownership account; timestamps are ISO-8601 strings.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceResourceRecord {
    /// Resource kind; only `dir` exists today.
    pub kind: String,
    pub path: String,
}

/// One saved environment of a workspace (official `EnvironmentRecord` shape
/// plus the record's identity, since `dsh-storage-domain` tables here are
/// row-embedded rather than keyed separately).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceEnvironmentRecord {
    #[serde(rename = "environmentId")]
    pub environment_id: String,
    pub resources: Vec<WorkspaceResourceRecord>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub path: String,
    pub title: String,
    #[serde(rename = "sessionIds")]
    pub session_ids: Vec<SessionId>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
    /// Additional local directories attached to this workspace (ordered,
    /// canonical absolute paths; the primary `path` is not repeated here).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub directories: Vec<String>,
    /// Official 0.4 workspace environment: the default environment id and
    /// every saved environment record. Legacy rows hydrate lazily.
    #[serde(
        rename = "defaultEnvironmentId",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub default_environment_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<WorkspaceEnvironmentRecord>,
}

/// Recoverable two-write mutation marker (TS `workspacePendingMutation`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "lowercase")]
pub enum WorkspacePendingMutation {
    Create {
        #[serde(rename = "workspaceId")]
        workspace_id: WorkspaceId,
    },
    Delete {
        #[serde(rename = "workspaceId")]
        workspace_id: WorkspaceId,
    },
}

/// Durable registry state (TS `workspaceDomainState`). `initialized`
/// distinguishes a valid empty registry from one that still needs the
/// header-only history bootstrap; `workspaceIds` is the authoritative
/// display order. `archivedSessionIds` defaults so records written before
/// the field parse unchanged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceDomainState {
    pub initialized: bool,
    #[serde(rename = "workspaceIds")]
    pub workspace_ids: Vec<WorkspaceId>,
    #[serde(rename = "archivedSessionIds", default)]
    pub archived_session_ids: Vec<SessionId>,
    #[serde(
        rename = "pendingMutation",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub pending_mutation: Option<WorkspacePendingMutation>,
}

impl WorkspaceDomainState {
    pub fn initial() -> Self {
        Self {
            initialized: false,
            workspace_ids: Vec::new(),
            archived_session_ids: Vec::new(),
            pending_mutation: None,
        }
    }
}

/// The durable-boundary validator for the `workspaces` table (the TS zod
/// `workspaceRecord.parse` translated).
pub fn workspace_record_schema() -> dsh_storage_domain::RecordSchema {
    Arc::new(|value: &JsonValue| {
        let object = value
            .as_object()
            .ok_or_else(|| "expected a workspace record object".to_string())?;
        for field in ["path", "title", "createdAt", "updatedAt"] {
            if !object.get(field).is_some_and(|value| value.is_string()) {
                return Err(format!("workspace record {field} must be a string"));
            }
        }
        let session_ids = object
            .get("sessionIds")
            .and_then(|value| value.as_array())
            .ok_or_else(|| "workspace record sessionIds must be an array".to_string())?;
        if !session_ids.iter().all(|id| id.is_string()) {
            return Err("workspace record sessionIds entries must be strings".to_string());
        }
        if let Some(directories) = object.get("directories")
            && !directories
                .as_array()
                .is_some_and(|items| items.iter().all(|item| item.is_string()))
        {
            return Err("workspace record directories must be an array of strings".to_string());
        }
        if let Some(id) = object.get("defaultEnvironmentId")
            && !id.is_string()
        {
            return Err("workspace record defaultEnvironmentId must be a string".to_string());
        }
        if let Some(environments) = object.get("environments") {
            let items = environments
                .as_array()
                .ok_or_else(|| "workspace record environments must be an array".to_string())?;
            for item in items {
                let env = item
                    .as_object()
                    .ok_or_else(|| "workspace environment must be an object".to_string())?;
                if !env.get("environmentId").is_some_and(|v| v.is_string())
                    || !env.get("createdAt").is_some_and(|v| v.is_string())
                    || !env.get("updatedAt").is_some_and(|v| v.is_string())
                {
                    return Err("workspace environment shape is invalid".to_string());
                }
                let resources = env
                    .get("resources")
                    .and_then(|v| v.as_array())
                    .ok_or_else(|| "workspace environment resources must be an array".to_string())?;
                if !resources.iter().all(|r| {
                    r.get("kind").and_then(|v| v.as_str()) == Some("dir")
                        && r.get("path").is_some_and(|v| v.is_string())
                }) {
                    return Err("workspace environment resources are invalid".to_string());
                }
            }
        }
        Ok(())
    })
}

/// The durable-boundary validator for the global slot (the TS zod
/// `workspaceDomainState.parse` translated).
pub fn workspace_domain_state_schema() -> dsh_storage_domain::RecordSchema {
    Arc::new(|value: &JsonValue| {
        let object = value
            .as_object()
            .ok_or_else(|| "expected a workspace domain state object".to_string())?;
        if !object
            .get("initialized")
            .is_some_and(|value| value.as_bool().is_some())
        {
            return Err("workspace domain state initialized must be a boolean".to_string());
        }
        let ids = object
            .get("workspaceIds")
            .and_then(|value| value.as_array())
            .ok_or_else(|| "workspace domain state workspaceIds must be an array".to_string())?;
        if !ids.iter().all(|id| id.is_string()) {
            return Err("workspace domain state workspaceIds entries must be strings".to_string());
        }
        let archived = object
            .get("archivedSessionIds")
            .cloned()
            .unwrap_or(JsonValue::Null);
        if !archived.is_null()
            && !archived
                .as_array()
                .is_some_and(|ids| ids.iter().all(|id| id.is_string()))
        {
            return Err(
                "workspace domain state archivedSessionIds must be an array of strings".to_string(),
            );
        }
        if let Some(pending) = object.get("pendingMutation") {
            let pending = pending
                .as_object()
                .ok_or_else(|| "workspace pendingMutation must be an object".to_string())?;
            let operation = pending.get("operation").and_then(|op| op.as_str());
            let workspace_id = pending.get("workspaceId").is_some_and(|id| id.is_string());
            if !matches!(operation, Some("create") | Some("delete")) || !workspace_id {
                return Err("workspace pendingMutation shape is invalid".to_string());
            }
        }
        Ok(())
    })
}

/// The workspace domain spec (TS `workspaceDomainSpec`): one `workspaces`
/// table plus the bootstrap/order singleton.
pub fn workspace_domain_spec() -> DomainSpec {
    define_domain(
        "workspace",
        2,
        Some(domain_global(
            workspace_domain_state_schema(),
            serde_json::to_value(WorkspaceDomainState::initial()).expect("initial state"),
        )),
        IndexMap::from([(
            "workspaces".to_string(),
            domain_table(workspace_record_schema()),
        )]),
    )
    .expect("workspace spec is valid")
}

/// Read one record from a raw stored JSON value.
pub fn record_from_value(value: &JsonValue) -> Result<WorkspaceRecord, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("stored workspace record is malformed: {error}"))
}

/// Read the domain state from a raw stored JSON value.
pub fn state_from_value(value: &JsonValue) -> Result<WorkspaceDomainState, String> {
    serde_json::from_value(value.clone())
        .map_err(|error| format!("stored workspace domain state is malformed: {error}"))
}

#[cfg(test)]
mod directory_record_tests {
    use super::*;

    #[test]
    fn records_without_directories_parse_as_legacy_shape() {
        let value = serde_json::json!({
            "path": "/tmp/ws",
            "title": "ws",
            "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z"
        });
        let record = record_from_value(&value).unwrap();
        assert!(record.directories.is_empty());
        assert!(workspace_record_schema()(&value).is_ok());
    }

    #[test]
    fn record_with_extra_directories_roundtrips_and_validates() {
        let value = serde_json::json!({
            "path": "/tmp/ws",
            "title": "ws",
            "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "directories": ["/tmp/extra-a", "/tmp/extra-b"]
        });
        assert!(workspace_record_schema()(&value).is_ok());
        let record = record_from_value(&value).unwrap();
        assert_eq!(record.directories, vec!["/tmp/extra-a", "/tmp/extra-b"]);
        let bad = serde_json::json!({
            "path": "/tmp/ws",
            "title": "ws",
            "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "directories": [1]
        });
        assert!(workspace_record_schema()(&bad).is_err());
    }

    #[test]
    fn record_with_environments_roundtrips_and_validates() {
        // Given(前提条件): 带 environments 与 defaultEnvironmentId 的工作区记录
        // When(触发动作): 反序列化并过持久层校验
        // Then(预期结果): 环境记录与资源保留；schema 接受
        let value = serde_json::json!({
            "path": "/tmp/ws",
            "title": "ws",
            "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z",
            "updatedAt": "2026-01-01T00:00:00.000Z",
            "defaultEnvironmentId": "env-ws-1",
            "environments": [{
                "environmentId": "env-ws-1",
                "createdAt": "2026-01-01T00:00:00.000Z",
                "updatedAt": "2026-01-01T00:00:00.000Z",
                "resources": [
                    {"kind": "dir", "path": "/tmp/ws"},
                    {"kind": "dir", "path": "/tmp/ws/extras"}
                ]
            }]
        });
        assert!(workspace_record_schema()(&value).is_ok());
        let record = record_from_value(&value).unwrap();
        assert_eq!(record.default_environment_id.as_deref(), Some("env-ws-1"));
        assert_eq!(record.environments.len(), 1);
        assert_eq!(record.environments[0].resources.len(), 2);
    }

    #[test]
    fn record_schema_rejects_invalid_environment_resources() {
        // Given(前提条件): 资源类型非法 / 环境缺 environmentId 的记录
        // When(触发动作): 持久层 schema 校验
        // Then(预期结果): 拒绝并返回错误
        let bad_kind = serde_json::json!({
            "path": "/tmp/ws", "title": "ws", "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z",
            "environments": [{"environmentId": "env-1", "createdAt": "2026-01-01T00:00:00.000Z",
                "updatedAt": "2026-01-01T00:00:00.000Z", "resources": [{"kind": "file", "path": "/tmp/x"}]}]
        });
        assert!(workspace_record_schema()(&bad_kind).is_err());

        let missing_id = serde_json::json!({
            "path": "/tmp/ws", "title": "ws", "sessionIds": [],
            "createdAt": "2026-01-01T00:00:00.000Z", "updatedAt": "2026-01-01T00:00:00.000Z",
            "environments": [{"createdAt": "2026-01-01T00:00:00.000Z",
                "updatedAt": "2026-01-01T00:00:00.000Z", "resources": [{"kind": "dir", "path": "/tmp/x"}]}]
        });
        assert!(workspace_record_schema()(&missing_id).is_err());
    }
}
