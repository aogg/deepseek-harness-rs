//! Browser- and Host-safe contract for the standalone session full-text search
//! service — Rust port of official `@deepseek-ai/dsh-session-search`
//! (dsh 0.4.0-alpha.2). The SQLite provider lives in
//! `dsh-session-search-sqlite`; existing `dsh-session-query*` crates stay for
//! older callers such as session log export.

use serde::{Deserialize, Serialize};

/// Closed error codes raised by the search service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum SessionSearchErrorCode {
    /// The caller's signal aborted the search.
    SessionSearchAborted,
    /// The provider was closed; it accepts no further queries.
    SessionSearchClosed,
    /// No usable `ctx.sessionSearch`: none is mounted, or it is disabled.
    SessionSearchDisabled,
    /// The provider's index could not be opened, read, or written.
    SessionSearchIndexFailed,
    /// The provider configuration was rejected when it loaded.
    SessionSearchInvalidConfig,
    /// A filter, range, or field selection of the request was rejected.
    SessionSearchInvalidFilter,
    /// The requested `limit` is not a positive integer within `max_limit`.
    SessionSearchInvalidLimit,
    /// The search text is empty, contains NUL, or is not a string.
    SessionSearchInvalidQuery,
    /// `search_session()` named a session the source does not store.
    SessionSearchSessionNotFound,
    /// The store the provider reads sessions from is missing or unreadable.
    SessionSearchSourceUnavailable,
}

impl SessionSearchErrorCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SessionSearchAborted => "SESSION_SEARCH_ABORTED",
            Self::SessionSearchClosed => "SESSION_SEARCH_CLOSED",
            Self::SessionSearchDisabled => "SESSION_SEARCH_DISABLED",
            Self::SessionSearchIndexFailed => "SESSION_SEARCH_INDEX_FAILED",
            Self::SessionSearchInvalidConfig => "SESSION_SEARCH_INVALID_CONFIG",
            Self::SessionSearchInvalidFilter => "SESSION_SEARCH_INVALID_FILTER",
            Self::SessionSearchInvalidLimit => "SESSION_SEARCH_INVALID_LIMIT",
            Self::SessionSearchInvalidQuery => "SESSION_SEARCH_INVALID_QUERY",
            Self::SessionSearchSessionNotFound => "SESSION_SEARCH_SESSION_NOT_FOUND",
            Self::SessionSearchSourceUnavailable => "SESSION_SEARCH_SOURCE_UNAVAILABLE",
        }
    }
}

/// Searchable semantic field kinds across titles and events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionSearchField {
    /// Session title (metadata or title events).
    Title,
    /// Text the user sent.
    Prompt,
    /// Assistant response text.
    Response,
    /// Model thinking text.
    Thinking,
    /// Tool call arguments.
    ToolCall,
    /// Tool results.
    ToolResult,
}

impl SessionSearchField {
    pub const ALL: [Self; 6] = [
        Self::Title,
        Self::Prompt,
        Self::Response,
        Self::Thinking,
        Self::ToolCall,
        Self::ToolResult,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Prompt => "prompt",
            Self::Response => "response",
            Self::Thinking => "thinking",
            Self::ToolCall => "tool-call",
            Self::ToolResult => "tool-result",
        }
    }
}

/// Inclusive range over non-negative epoch milliseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchNumberRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<u64>,
}

/// Global or workspace-scoped search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SessionSearchScope {
    Global,
    Workspace { paths: Vec<String> },
}

impl Default for SessionSearchScope {
    fn default() -> Self {
        Self::Global
    }
}

/// Half-open UTF-16 code-unit highlight interval `[start, end)` within a snippet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchHighlightSpan {
    pub start: usize,
    pub end: usize,
}

/// Highlighted excerpt from one matched field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchMatch {
    pub field: SessionSearchField,
    /// Event sequence, or `None` when matched from session metadata.
    pub seq: Option<u64>,
    /// Event or title timestamp in Unix epoch milliseconds.
    pub time: u64,
    /// Bounded plain-text excerpt containing the matched terms.
    pub snippet: String,
    /// Non-overlapping, ascending UTF-16 intervals within `snippet`.
    pub highlights: Vec<SessionSearchHighlightSpan>,
}

/// Ranked session hit carrying metadata and one representative match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchSessionHit {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub created_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    #[serde(rename = "match")]
    pub representative: SessionSearchMatch,
}

/// Cross-session or workspace-scoped search request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchQuery {
    pub query: String,
    #[serde(default)]
    pub scope: SessionSearchScope,
    #[serde(default)]
    pub require_cwd: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<SessionSearchField>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include_session_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exclude_session_ids: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<SessionSearchNumberRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_time: Option<SessionSearchNumberRange>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Incremental frame emitted by the streaming search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum SessionSearchStreamFrame {
    Matches {
        items: Vec<SessionSearchSessionHit>,
    },
    Done {
        #[serde(rename = "hasMore")]
        has_more: bool,
        complete: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        progress: Option<SessionSearchProgress>,
    },
}

/// Incomplete coverage detail carried by the `done` frame.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchProgress {
    pub state: SessionSearchProgressState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counts: Option<SessionSearchProgressCounts>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SessionSearchProgressState {
    Indexing,
    Settled,
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchProgressCounts {
    pub indexed: u64,
    pub total: u64,
}

/// Complete collected result of a cross-session search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchResult {
    pub items: Vec<SessionSearchSessionHit>,
    pub has_more: bool,
    pub complete: bool,
}

/// Static capabilities and current availability of a mounted provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchCapabilities {
    pub enabled: bool,
    pub indexed_fields: Vec<SessionSearchField>,
    pub max_limit: usize,
}

/// Provider configuration; field names and defaults match official alpha.2.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchConfig {
    #[serde(
        default = "default_index_path",
        skip_serializing_if = "Option::is_none"
    )]
    pub index_path: Option<String>,
    #[serde(default = "default_true")]
    pub index_thinking: bool,
    #[serde(default)]
    pub index_tool_results: bool,
    #[serde(default = "default_max_tool_call_bytes")]
    pub max_tool_call_bytes: usize,
    #[serde(default = "default_max_tool_result_bytes")]
    pub max_tool_result_bytes: usize,
    #[serde(default = "default_max_message_bytes")]
    pub max_message_bytes: usize,
    #[serde(default = "default_fields")]
    pub default_fields: Vec<SessionSearchField>,
    #[serde(default = "default_weights")]
    pub weights: SessionSearchWeights,
    #[serde(default = "default_limit")]
    pub default_limit: usize,
    #[serde(default = "default_max_limit")]
    pub max_limit: usize,
    #[serde(default = "default_refresh_interval_ms")]
    pub refresh_interval_ms: u64,
    #[serde(default = "default_active_search_refresh_ms")]
    pub active_search_refresh_ms: u64,
    #[serde(default = "default_build_sessions")]
    pub build_sessions: usize,
    #[serde(default = "default_build_slice_ms")]
    pub build_slice_ms: u64,
    #[serde(default = "default_query_wait_ms")]
    pub query_wait_ms: u64,
    #[serde(default = "default_background_pause_ms")]
    pub background_pause_ms: u64,
    #[serde(default = "default_warmup_cooldown_multiplier")]
    pub warmup_cooldown_multiplier: u64,
    #[serde(default = "default_max_warmup_pause_ms")]
    pub max_warmup_pause_ms: u64,
    #[serde(default = "default_warmup_delay_ms")]
    pub warmup_delay_ms: u64,
    #[serde(default = "default_true")]
    pub warmup: bool,
}

impl Default for SessionSearchConfig {
    fn default() -> Self {
        serde_json::from_value(serde_json::json!({}))
            .expect("SessionSearchConfig defaults are valid")
    }
}

/// Field weights: title > prompt > response > tool-call > thinking > tool-result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSearchWeights {
    #[serde(default = "w_title")]
    pub title: f64,
    #[serde(default = "w_prompt")]
    pub prompt: f64,
    #[serde(default = "w_response")]
    pub response: f64,
    #[serde(default = "w_tool_call")]
    pub tool_call: f64,
    #[serde(default = "w_thinking")]
    pub thinking: f64,
    #[serde(default = "w_tool_result")]
    pub tool_result: f64,
}

impl Default for SessionSearchWeights {
    fn default() -> Self {
        serde_json::from_value(serde_json::json!({}))
            .expect("SessionSearchWeights defaults are valid")
    }
}

fn default_index_path() -> Option<String> {
    None
}
fn default_true() -> bool {
    true
}
fn default_max_tool_call_bytes() -> usize {
    1_048_576
}
fn default_max_tool_result_bytes() -> usize {
    4096
}
fn default_max_message_bytes() -> usize {
    1_048_576
}
fn default_fields() -> Vec<SessionSearchField> {
    vec![
        SessionSearchField::Title,
        SessionSearchField::Prompt,
        SessionSearchField::Response,
        SessionSearchField::Thinking,
        SessionSearchField::ToolCall,
    ]
}
fn default_weights() -> SessionSearchWeights {
    SessionSearchWeights::default()
}
fn default_limit() -> usize {
    20
}
fn default_max_limit() -> usize {
    100
}
fn default_refresh_interval_ms() -> u64 {
    86_400_000
}
fn default_active_search_refresh_ms() -> u64 {
    5000
}
fn default_build_sessions() -> usize {
    2
}
fn default_build_slice_ms() -> u64 {
    50
}
fn default_query_wait_ms() -> u64 {
    250
}
fn default_background_pause_ms() -> u64 {
    5
}
fn default_warmup_cooldown_multiplier() -> u64 {
    3
}
fn default_max_warmup_pause_ms() -> u64 {
    2000
}
fn default_warmup_delay_ms() -> u64 {
    5000
}
fn w_title() -> f64 {
    4.0
}
fn w_prompt() -> f64 {
    3.0
}
fn w_response() -> f64 {
    2.0
}
fn w_tool_call() -> f64 {
    1.5
}
fn w_thinking() -> f64 {
    1.0
}
fn w_tool_result() -> f64 {
    0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_defaults_match_official_alpha2_values() {
        let config = SessionSearchConfig::default();
        assert!(config.index_thinking);
        assert!(!config.index_tool_results);
        assert_eq!(config.max_tool_call_bytes, 1_048_576);
        assert_eq!(config.max_tool_result_bytes, 4096);
        assert_eq!(config.max_message_bytes, 1_048_576);
        assert_eq!(
            config.default_fields,
            vec![
                SessionSearchField::Title,
                SessionSearchField::Prompt,
                SessionSearchField::Response,
                SessionSearchField::Thinking,
                SessionSearchField::ToolCall,
            ]
        );
        assert_eq!(config.weights.title, 4.0);
        assert_eq!(config.weights.prompt, 3.0);
        assert_eq!(config.weights.response, 2.0);
        assert_eq!(config.weights.tool_call, 1.5);
        assert_eq!(config.weights.thinking, 1.0);
        assert_eq!(config.weights.tool_result, 0.5);
        assert_eq!(config.default_limit, 20);
        assert_eq!(config.max_limit, 100);
        assert_eq!(config.refresh_interval_ms, 86_400_000);
        assert_eq!(config.active_search_refresh_ms, 5000);
        assert_eq!(config.build_sessions, 2);
        assert_eq!(config.build_slice_ms, 50);
        assert_eq!(config.query_wait_ms, 250);
        assert_eq!(config.background_pause_ms, 5);
        assert_eq!(config.warmup_cooldown_multiplier, 3);
        assert_eq!(config.max_warmup_pause_ms, 2000);
        assert_eq!(config.warmup_delay_ms, 5000);
        assert!(config.warmup);
        assert!(config.index_path.is_none());
    }

    #[test]
    fn wire_names_match_official_contract() {
        assert_eq!(
            serde_json::to_value(SessionSearchField::ToolCall).unwrap(),
            serde_json::json!("tool-call")
        );
        assert_eq!(
            serde_json::to_value(SessionSearchField::ToolResult).unwrap(),
            serde_json::json!("tool-result")
        );
        assert_eq!(
            serde_json::to_value(SessionSearchErrorCode::SessionSearchAborted).unwrap(),
            serde_json::json!("SESSION_SEARCH_ABORTED")
        );
        let frame = SessionSearchStreamFrame::Done {
            has_more: false,
            complete: true,
            progress: Some(SessionSearchProgress {
                state: SessionSearchProgressState::Indexing,
                counts: Some(SessionSearchProgressCounts {
                    indexed: 3,
                    total: 10,
                }),
            }),
        };
        assert_eq!(
            serde_json::to_value(&frame).unwrap(),
            serde_json::json!({"type":"done","hasMore":false,"complete":true,"progress":{"state":"indexing","counts":{"indexed":3,"total":10}}})
        );
        let query = SessionSearchQuery {
            query: "foo".into(),
            scope: SessionSearchScope::Workspace {
                paths: vec!["/w".into()],
            },
            require_cwd: false,
            fields: None,
            include_session_ids: None,
            exclude_session_ids: None,
            created_at: None,
            event_time: None,
            limit: None,
        };
        let value = serde_json::to_value(&query).unwrap();
        assert_eq!(
            value["scope"],
            serde_json::json!({"kind":"workspace","paths":["/w"]})
        );
        assert_eq!(value["requireCwd"], serde_json::json!(false));
    }
}
