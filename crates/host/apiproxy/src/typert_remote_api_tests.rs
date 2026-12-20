//! Typert Remote HTTP carrier tests (5.1): the legacy table resolves first
//! (dotted and slash grammar), the gateway registry answers everything else
//! through the shared RemoteResult envelope, and the bridge exposes the
//! 103 legacy methods for reflection.

use super::*;
use crate::fetch::handler::{CarrierRequest, to_fetch_handler};
use serde_json::{Value, json};
use std::sync::Arc;

async fn post(handler: &crate::fetch::handler::FetchHandler, path: &str, body: Value) -> (u16, Value) {
    let response = handler
        .handle(CarrierRequest {
            method: http::Method::POST,
            path: path.to_string(),
            query: Vec::new(),
            headers: vec![(
                "content-type".to_string(),
                "application/json".to_string(),
            )],
            body: Some(body.to_string().into_bytes()),
        })
        .await;
    let status = response.status().as_u16();
    match response.into_body() {
        crate::fetch::handler::Body::Bytes(bytes) => {
            let value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!(null));
            (status, value)
        }
        crate::fetch::handler::Body::Stream(_) => (status, json!(null)),
    }
}

async fn fixture() -> Arc<crate::fetch::handler::FetchHandler> {
    let ctx = Context::root();
    let _sessions = dsh_session::SessionStore::install(&ctx);
    let _agents = dsh_agent::AgentRegistry::install(&ctx);
    let service = ApiProxyService::install(&ctx, ApiProxyDefaults::default());
    Arc::new(to_fetch_handler(service))
}

#[tokio::test]
async fn legacy_dotted_path_still_answers_the_rpc_envelope() {
    let handler = fixture().await;
    let (status, value) = post(
        &handler,
        "/api/pluginInventory.list",
        json!({ "rpcId": "legacy-1", "type": "client-request", "method": "pluginInventory.list", "payload": {} }),
    )
    .await;
    assert_eq!(status, 200, "legacy route must keep working: {value}");
    assert_eq!(value["type"], "server-response");
    assert_eq!(value["rpcId"], "legacy-1");
    // Without a loader service the inventory fails as a business error —
    // the shape is what this test pins, not the outcome.
    assert_eq!(value["result"]["ok"], false);
}

#[tokio::test]
async fn remote_registry_lists_bridged_and_native_endpoints() {
    let handler = fixture().await;
    let (status, value) = post(&handler, "/api/remoteRegistry/list", json!({})).await;
    assert_eq!(status, 200);
    assert_eq!(value["ok"], true, "gateway failures: {value}");
    let endpoints = value["value"]["endpoints"]
        .as_array()
        .expect("endpoints array")
        .iter()
        .map(|descriptor| {
            format!(
                "{}/{}",
                descriptor["namespace"].as_str().unwrap_or(""),
                descriptor["method"].as_str().unwrap_or("")
            )
        })
        .collect::<Vec<_>>();
    // The bridge registers every legacy method…
    assert!(endpoints.contains(&"session/list".to_string()));
    assert!(endpoints.contains(&"session/prompt".to_string()));
    assert!(endpoints.contains(&"pluginInventory/getConfig".to_string()));
    // …and the native example service is live.
    assert!(endpoints.contains(&"remoteRegistry/list".to_string()));
    assert!(endpoints.contains(&"remoteRegistry/describe".to_string()));
    // 103 legacy methods + 2 introspection methods.
    assert_eq!(
        endpoints.len(),
        crate::api::rpc_map::CLIENT_REQUEST_METHODS.len() + 2,
        "bridge must register exactly the legacy table + introspection"
    );
}

#[tokio::test]
async fn describe_returns_descriptor_or_invocation_unavailable() {
    let handler = fixture().await;
    let (status, value) = post(
        &handler,
        "/api/remoteRegistry/describe",
        json!({ "rpcId": "desc-1", "endpoint": "session/list" }),
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(value["ok"], true);
    assert_eq!(value["rpcId"], "desc-1");
    assert_eq!(value["value"]["descriptor"]["service"], "session");
    assert_eq!(value["value"]["descriptor"]["implementation"], "list");

    let (_, missing) = post(
        &handler,
        "/api/remoteRegistry/describe",
        json!({ "endpoint": "absent/thing" }),
    )
    .await;
    assert_eq!(missing["ok"], false);
    assert_eq!(
        missing["error"]["code"], "gateway/invocation-unavailable",
        "shared failure vocabulary on the wire"
    );
    assert_eq!(missing["error"]["isDSHRemoteError"], true);
    assert_eq!(missing["error"]["details"]["endpoint"], "absent/thing");
}

#[tokio::test]
async fn unknown_endpoint_keeps_the_plain_carrier_404() {
    let handler = fixture().await;
    let response = handler
        .handle(CarrierRequest {
            method: http::Method::POST,
            path: "/api/nope/missing".to_string(),
            query: Vec::new(),
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: Some(b"{}".to_vec()),
        })
        .await;
    assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn arguments_invalid_rides_the_error_branch() {
    let handler = fixture().await;
    let (_, value) = post(&handler, "/api/remoteRegistry/describe", json!("scalar")).await;
    assert_eq!(value["ok"], false);
    assert_eq!(value["error"]["code"], "gateway/arguments-invalid");
}
