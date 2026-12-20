//! Typert Remote wire model. Rust port of the
//! `@deepseek-ai/dsh-typert-protocol` Remote half (`packages/typert/protocol/src/types.ts`
//! + `remote-error.ts` + the api-gateway `remote-error-codes.ts` merge) —
//! the descriptor/envelope/error vocabulary the Host Gateway, services, and
//! consumers share.
//!
//! # Wire notes (aligned with dsh-v0.2.3-alpha.4)
//!
//! - Canonical endpoint identity is `<namespace>/<method>` (TS
//!   `typertEndpoint`); the legacy 103-method table spells the same
//!   endpoints with a `.` separator and both grammars resolve on the
//!   HTTP carrier.
//! - A unary call's request envelope is
//!   `{ namespace, method, args }` (TS `RemoteInvocation.request`); the
//!   response is the `RemoteResult` discriminated on the boolean `ok`
//!   member: `{ ok: true, value }` or
//!   `{ ok: false, error: RemoteError }`.
//! - A `RemoteError` carries the structural marker `isDSHRemoteError: true`
//!   plus `code`/`message`/`details`; discrimination is always by `code`,
//!   never by type identity.
//! - Stream methods (`mode: "stream"`) are rejected on the unary carrier
//!   with `gateway/signature-invalid` exactly as the official Gateway
//!   refuses them ("stream Remote methods must be opened through the
//!   stream carrier"); the `/api/remote.mux` WebSocket carrier belongs to
//!   the later Remote-stream milestone.

pub use crate::RemoteError;
use serde::{Deserialize, Serialize};

/// Codec marker of one parameter or result (TS `TypertCodec` mode). The
/// generated Zod layers have no Rust counterpart; the runtime validates
/// JSON-shaped values only, so every codec today is `strict` JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteCodec {
    #[serde(rename = "strict")]
    Strict,
}

impl RemoteCodec {
    /// The wire literal of this codec marker.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Strict => "strict",
        }
    }
}

/// Default codec for descriptors the Rust side declares by hand.
pub const REMOTE_CODEC_JSON: RemoteCodec = RemoteCodec::Strict;

/// Invocation mode (TS `InvocationDescriptor.mode`): absent for unary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemoteMode {
    #[serde(rename = "stream")]
    Stream,
}

/// Receiver selection (TS `InvocationDescriptor.invocation`): a direct
/// Service method, or a Context kind whose wire identity replaces the
/// declared Host parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RemoteInvocation {
    Direct,
    Context {
        context: String,
        wire: String,
        codec: RemoteCodec,
    },
}

/// One ordered business parameter (TS `InvocationParameterDescriptor`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteParameterDescriptor {
    /// Source parameter name.
    pub name: String,
    /// Wire field carrying the value (defaults to the source name).
    pub wire: String,
    /// Codec validating the value before the method sees it.
    pub codec: RemoteCodec,
}

/// Carrier-independent description of one exported Remote method (TS
/// `InvocationDescriptor`; generated-only fields are optional here).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteMethodDescriptor {
    /// Globally stable identity; `"<namespace>/<method>"` when omitted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Cordis service key owning the method.
    pub service: String,
    /// Wire namespace (defaults to the service key).
    pub namespace: String,
    /// Public instance method name.
    pub method: String,
    /// Service member invoked when the exported name is an alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implementation: Option<String>,
    /// Present for stream calls; absent for unary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<RemoteMode>,
    /// Receiver selection.
    pub invocation: RemoteInvocation,
    /// Ordered business parameters.
    #[serde(default)]
    pub parameters: Vec<RemoteParameterDescriptor>,
    /// Codec of the unary result (or each stream item).
    pub result: RemoteCodec,
    /// Source-owned method documentation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl RemoteMethodDescriptor {
    /// Canonical endpoint of this method: `"<namespace>/<method>"`.
    pub fn endpoint(&self) -> String {
        remote_endpoint(&self.namespace, &self.method)
    }

    /// The stable generated identity (`endpoint` when `id` is absent).
    pub fn identity(&self) -> String {
        self.id.clone().unwrap_or_else(|| self.endpoint())
    }

    /// Start a direct unary descriptor builder.
    pub fn direct(service: &str, method: &str) -> Self {
        Self {
            id: None,
            service: service.to_string(),
            namespace: service.to_string(),
            method: method.to_string(),
            implementation: None,
            mode: None,
            invocation: RemoteInvocation::Direct,
            parameters: Vec::new(),
            result: REMOTE_CODEC_JSON,
            description: None,
        }
    }

    /// Declare one JSON parameter (`wire` defaults to `name`).
    pub fn with_parameter(mut self, name: &str, wire: Option<&str>) -> Self {
        self.parameters.push(RemoteParameterDescriptor {
            name: name.to_string(),
            wire: wire.unwrap_or(name).to_string(),
            codec: REMOTE_CODEC_JSON,
        });
        self
    }

    /// Mark the method as a stream producer.
    pub fn as_stream(mut self) -> Self {
        self.mode = Some(RemoteMode::Stream);
        self
    }

    /// Attach source documentation.
    pub fn with_description(mut self, description: &str) -> Self {
        self.description = Some(description.to_string());
        self
    }

    /// Alias the implementation member behind an exported name.
    pub fn with_implementation(mut self, implementation: &str) -> Self {
        self.implementation = Some(implementation.to_string());
        self
    }
}

/// One Remote service's published methods (TS contribution scope: the
/// registry stores descriptors per package; the Rust gateway stores one
/// descriptor per endpoint inside a per-service group).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteServiceDescriptor {
    /// Cordis service key owning the methods.
    pub key: String,
    /// Wire namespace (defaults to the service key).
    pub namespace: String,
    /// Published methods, in declaration order.
    pub methods: Vec<RemoteMethodDescriptor>,
}

/// The canonical endpoint grammar: `"<namespace>/<method>"` (TS
/// `typertEndpoint`).
pub fn remote_endpoint(namespace: &str, method: &str) -> String {
    format!("{namespace}/{method}")
}

/// Split one endpoint into its namespace and method segments.
pub fn split_endpoint(endpoint: &str) -> Option<(&str, &str)> {
    let (namespace, method) = endpoint.split_once('/')?;
    (!namespace.is_empty() && !method.is_empty()).then_some((namespace, method))
}

/// The legacy wire grammar maps the same endpoint onto
/// `"<namespace>.<method>"` (the 103-method table separator).
pub fn legacy_method_name(endpoint: &str) -> Option<String> {
    let (namespace, method) = split_endpoint(endpoint)?;
    Some(format!("{namespace}.{method}"))
}

/// Unary request envelope (TS `RemoteInvocation.request`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteRequest {
    pub namespace: String,
    pub method: String,
    #[serde(default)]
    pub args: serde_json::Value,
}

impl RemoteRequest {
    /// Build one request from an endpoint and named args.
    pub fn from_endpoint(endpoint: &str, args: serde_json::Value) -> Option<Self> {
        let (namespace, method) = split_endpoint(endpoint)?;
        Some(Self {
            namespace: namespace.to_string(),
            method: method.to_string(),
            args,
        })
    }

    /// The canonical endpoint this request targets.
    pub fn endpoint(&self) -> String {
        remote_endpoint(&self.namespace, &self.method)
    }
}

/// Extract the named wire arguments of one unary payload. The payload may
/// carry the full envelope (`{ namespace, method, args }`) or a bare args
/// object; anything else is a `gateway/arguments-invalid` fault.
pub fn remote_args_of(payload: &serde_json::Value) -> Result<serde_json::Value, RemoteError> {
    if let Ok(request) = serde_json::from_value::<RemoteRequest>(payload.clone()) {
        return Ok(request.args);
    }
    if payload.is_object() {
        return Ok(payload.clone());
    }
    Err(gateway_arguments_invalid(
        "",
        "Remote payload must be an args object or a {namespace, method, args} envelope",
        Some("args"),
    ))
}

// ---------------------------------------------------------------------------
// Remote failure vocabulary
// ---------------------------------------------------------------------------

/// Universal carrier code: owner-side business validation refused the
/// request (`details.issues` carries codec output when one produced it).
pub const GATEWAY_BAD_REQUEST: &str = "gateway/bad-request";
/// Universal carrier code: the call was cancelled by the carrier signal or
/// the backend.
pub const GATEWAY_CANCELLED: &str = "gateway/cancelled";
/// Universal carrier code: carrier, dispatch, or unclassified Host failure.
pub const GATEWAY_INTERNAL: &str = "gateway/internal";

/// Gateway infrastructure codes merged into the shared Remote failure
/// vocabulary (api-gateway `remote-error-codes.ts`, exact literals). Each
/// carries `{ endpoint, field? }` details.
pub const GATEWAY_FAULT_CODES: &[&str] = &[
    "gateway/ambiguous-endpoint",
    "gateway/arguments-invalid",
    "gateway/binding-invalid",
    "gateway/context-failed",
    "gateway/context-not-found",
    "gateway/context-unavailable",
    "gateway/definition-unavailable",
    "gateway/input-invalid",
    "gateway/interactions-forbidden",
    "gateway/invocation-unavailable",
    "gateway/lookup-failed",
    "gateway/lookup-not-found",
    "gateway/lookup-unavailable",
    "gateway/method-unavailable",
    "gateway/peer-disposed",
    "gateway/protocol",
    "gateway/provider-mismatch",
    "gateway/result-invalid",
    "gateway/service-unavailable",
    "gateway/signature-invalid",
    "gateway/uplink-overflow",
];

/// Whether `code` belongs to the shared Remote failure vocabulary.
pub fn is_remote_error_code(code: &str) -> bool {
    code == GATEWAY_BAD_REQUEST
        || code == GATEWAY_CANCELLED
        || code == GATEWAY_INTERNAL
        || GATEWAY_FAULT_CODES.contains(&code)
}

/// Build one gateway infrastructure fault with the shared
/// `{ endpoint, field? }` details shape.
pub fn gateway_fault(
    code: &str,
    endpoint: impl Into<String>,
    message: impl Into<String>,
    field: Option<&str>,
) -> RemoteError {
    debug_assert!(
        GATEWAY_FAULT_CODES.contains(&code),
        "gateway_fault requires a declared infrastructure code"
    );
    let endpoint = endpoint.into();
    RemoteError::new(
        code,
        message,
        serde_json::json!({
            "endpoint": endpoint,
            "field": field,
        }),
    )
}

/// `gateway/arguments-invalid`: named wire arguments failed validation.
pub fn gateway_arguments_invalid(
    endpoint: impl Into<String>,
    message: impl Into<String>,
    field: Option<&str>,
) -> RemoteError {
    gateway_fault("gateway/arguments-invalid", endpoint, message, field)
}

/// `gateway/invocation-unavailable`: no live descriptor for the endpoint.
pub fn gateway_invocation_unavailable(endpoint: impl Into<String>) -> RemoteError {
    gateway_fault(
        "gateway/invocation-unavailable",
        endpoint,
        "Remote endpoint is not mounted",
        None,
    )
}

/// `gateway/signature-invalid`: the method's mode does not fit the carrier.
pub fn gateway_signature_invalid(endpoint: impl Into<String>, message: &str) -> RemoteError {
    gateway_fault("gateway/signature-invalid", endpoint, message, None)
}

/// `gateway/result-invalid`: the handler produced a value the descriptor
/// does not admit.
pub fn gateway_result_invalid(endpoint: impl Into<String>, message: &str) -> RemoteError {
    gateway_fault("gateway/result-invalid", endpoint, message, Some("result"))
}

/// Universal `gateway/cancelled` failure.
pub fn gateway_cancelled(endpoint: impl Into<String>, message: impl Into<String>) -> RemoteError {
    let _ = &endpoint;
    RemoteError::new(GATEWAY_CANCELLED, message, serde_json::json!({}))
}

/// Universal `gateway/internal` failure.
pub fn gateway_internal(message: impl Into<String>) -> RemoteError {
    RemoteError::new(GATEWAY_INTERNAL, message, serde_json::json!({}))
}

/// Universal `gateway/bad-request` failure with codec issues.
pub fn gateway_bad_request(message: impl Into<String>, issues: serde_json::Value) -> RemoteError {
    RemoteError::new(GATEWAY_BAD_REQUEST, message, serde_json::json!({ "issues": issues }))
}

// ---------------------------------------------------------------------------
// RemoteResult envelope
// ---------------------------------------------------------------------------

/// One Remote call's wire outcome (TS `RemoteResult<T>`): the `ok` literal
/// discriminates; the error branch carries the shared failure vocabulary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(untagged)]
pub enum RemoteOutcome {
    Ok {
        ok: bool,
        value: serde_json::Value,
    },
    Err {
        ok: bool,
        error: RemoteError,
    },
}

impl RemoteOutcome {
    /// The success branch.
    pub fn ok(value: serde_json::Value) -> Self {
        Self::Ok {
            ok: true,
            value,
        }
    }

    /// The failure branch.
    pub fn fail(error: RemoteError) -> Self {
        Self::Err {
            ok: false,
            error,
        }
    }

    /// Serialize onto the shared result slot (`WireRpcResult`-shaped), so
    /// the four-quadrant RPC carrier can answer a Remote call without a
    /// second envelope type.
    pub fn into_wire_result(self) -> serde_json::Value {
        match self {
            Self::Ok { value, .. } => serde_json::json!({ "ok": true, "value": value }),
            Self::Err { error, .. } => serde_json::json!({ "ok": false, "error": error }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn endpoint_grammar_matches_official() {
        assert_eq!(remote_endpoint("pluginManager", "listPlugins"), "pluginManager/listPlugins");
        assert_eq!(split_endpoint("session/list"), Some(("session", "list")));
        assert_eq!(split_endpoint("session"), None);
        assert_eq!(split_endpoint("/list"), None);
        assert_eq!(
            legacy_method_name("pluginManager/listPlugins"),
            Some("pluginManager.listPlugins".to_string())
        );
    }

    #[test]
    fn descriptor_serializes_camel_case_like_official() {
        let descriptor = RemoteMethodDescriptor::direct("pluginInventory", "list")
            .with_description("Read the current plugin inventory");
        let value = serde_json::to_value(&descriptor).expect("descriptor serializes");
        assert_eq!(value["service"], "pluginInventory");
        assert_eq!(value["namespace"], "pluginInventory");
        assert_eq!(value["method"], "list");
        assert_eq!(value["invocation"]["kind"], "direct");
        assert_eq!(value["result"], "strict");
        // Generated-only fields stay absent instead of serializing null.
        assert!(value.get("mode").is_none());
        assert!(value.get("implementation").is_none());
        let round: RemoteMethodDescriptor =
            serde_json::from_value(value).expect("descriptor round-trips");
        assert_eq!(round, descriptor);
        assert_eq!(round.endpoint(), "pluginInventory/list");
    }

    #[test]
    fn request_envelope_round_trips() {
        let request = RemoteRequest::from_endpoint("session/list", json!({ "query": 1 }))
            .expect("endpoint splits");
        assert_eq!(request.namespace, "session");
        assert_eq!(request.method, "list");
        let value = serde_json::to_value(&request).expect("request serializes");
        assert_eq!(value["namespace"], "session");
        assert_eq!(value["args"]["query"], 1);
        let round: RemoteRequest = serde_json::from_value(value).expect("request round-trips");
        assert_eq!(round, request);
    }

    #[test]
    fn remote_args_accepts_envelope_and_bare_args() {
        let envelope = json!({ "namespace": "s", "method": "m", "args": { "a": 1 } });
        assert_eq!(remote_args_of(&envelope).expect("envelope"), json!({ "a": 1 }));
        assert_eq!(
            remote_args_of(&json!({ "a": 1 })).expect("bare object"),
            json!({ "a": 1 })
        );
        let fault = remote_args_of(&json!("scalar")).expect_err("scalar refused");
        assert_eq!(fault.code, "gateway/arguments-invalid");
    }

    #[test]
    fn gateway_faults_carry_official_codes_and_details() {
        let fault = gateway_fault("gateway/signature-invalid", "a/b", "stream carrier required", Some("mode"));
        assert_eq!(fault.code, "gateway/signature-invalid");
        assert!(fault.is_dsh_remote_error);
        assert_eq!(fault.details["endpoint"], "a/b");
        assert_eq!(fault.details["field"], "mode");
        assert!(is_remote_error_code("gateway/invocation-unavailable"));
        assert!(is_remote_error_code("gateway/cancelled"));
        assert!(!is_remote_error_code("gateway/made-up"));
    }

    #[test]
    fn outcome_envelope_matches_remote_result() {
        let ok = RemoteOutcome::ok(json!(7));
        assert_eq!(
            serde_json::to_value(&ok).expect("ok serializes"),
            json!({ "ok": true, "value": 7 })
        );
        let failure = RemoteOutcome::fail(gateway_invocation_unavailable("a/b"));
        let wire = failure.clone().into_wire_result();
        assert_eq!(wire["ok"], false);
        assert_eq!(wire["error"]["isDSHRemoteError"], true);
        assert_eq!(wire["error"]["code"], "gateway/invocation-unavailable");
        assert_eq!(failure, serde_json::from_value(wire).expect("outcome round-trips"));
    }
}
