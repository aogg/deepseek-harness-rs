//! Legacy 103-method bridge. The dotted rpc_map table resolves to the same
//! implementations through the Typert registry, so both wire grammars
//! (`session.list` and `session/list`) name one endpoint; the HTTP carrier
//! keeps the legacy path first, so existing clients are untouched.

use std::{collections::HashMap, sync::Arc};

use dsh_typert_protocol::remote::{RemoteError, RemoteMethodDescriptor, remote_endpoint};
use futures::future::BoxFuture;

use crate::registry::{LegacyInvoker, RemoteHandler, RemoteServiceRegistry};

/// Legacy universal codes that rename onto the shared Remote vocabulary
/// (`RpcErrorCode.as_str` literals → TS `RemoteErrorDetailsMap` carriers).
fn shared_vocabulary_code(code: &str) -> String {
    match code {
        "bad-request" => "gateway/bad-request".to_string(),
        "cancelled" => "gateway/cancelled".to_string(),
        "internal" => "gateway/internal".to_string(),
        other => other.to_string(),
    }
}

/// Register every dotted method in `methods` as a bridged Remote endpoint.
/// Each handler forwards to `invoker` with the original dotted name, so the
/// implementations (and their wire behavior) are shared verbatim.
///
/// Returns the bridged canonical endpoints, in input order.
pub fn bridge_legacy_methods(
    registry: &Arc<RemoteServiceRegistry>,
    methods: &[&str],
    invoker: Arc<dyn LegacyInvoker>,
) -> Vec<String> {
    let mut endpoints = Vec::with_capacity(methods.len());
    for dotted in methods {
        let Some((namespace, method)) = dotted.split_once('.') else {
            continue;
        };
        let endpoint = remote_endpoint(namespace, method);
        let descriptor = RemoteMethodDescriptor::direct(namespace, method)
            .with_implementation(method)
            .with_description("Bridged legacy client-request method (rpc_map)");
        let invoker = invoker.clone();
        let dotted = (*dotted).to_string();
        let handler: RemoteHandler = Arc::new(move |args, signal| {
            let invoker = invoker.clone();
            let dotted = dotted.clone();
            Box::pin(async move {
                invoker
                    .invoke(dotted, args, signal)
                    .await
                    .map_err(|failure| RemoteError {
                        code: shared_vocabulary_code(&failure.code),
                        message: failure.message,
                        details: failure.details,
                        is_dsh_remote_error: true,
                    })
            }) as BoxFuture<'static, _>
        });
        registry.register_method(descriptor, handler);
        endpoints.push(endpoint);
    }
    endpoints
}

/// Bookkeeping helper for tests and diagnostics: the dotted → canonical
/// mapping of one method list.
pub fn legacy_endpoint_map<'a>(methods: &[&'a str]) -> HashMap<&'a str, String> {
    methods
        .iter()
        .filter_map(|dotted| {
            dotted
                .split_once('.')
                .map(|(namespace, method)| (*dotted, remote_endpoint(namespace, method)))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{LegacyFailure, RemoteCallSignal};
    use serde_json::json;

    struct FakeInvoker {
        fail_on: &'static str,
    }

    impl LegacyInvoker for FakeInvoker {
        fn invoke(
            &self,
            method: String,
            payload: serde_json::Value,
            _signal: RemoteCallSignal,
        ) -> BoxFuture<'static, Result<serde_json::Value, LegacyFailure>> {
            let fail_on = self.fail_on;
            Box::pin(async move {
                if method == fail_on {
                    Err(LegacyFailure {
                        code: "bad-request".to_string(),
                        message: "refused".to_string(),
                        details: json!({ "issues": [] }),
                    })
                } else {
                    Ok(json!({ "method": method, "payload": payload }))
                }
            })
        }
    }

    #[tokio::test]
    async fn bridged_methods_forward_verbatim_and_map_universal_codes() {
        let registry = RemoteServiceRegistry::new(std::time::Duration::from_secs(5));
        let endpoints = bridge_legacy_methods(
            &registry,
            &["session.list", "pluginInventory.getConfig"],
            Arc::new(FakeInvoker {
                fail_on: "session.list",
            }),
        );
        assert_eq!(
            endpoints,
            vec![
                "session/list".to_string(),
                "pluginInventory/getConfig".to_string()
            ]
        );

        let ok = registry
            .try_dispatch("pluginInventory/getConfig", json!({ "entryId": "x" }), None)
            .await
            .expect("bridged dispatch");
        assert_eq!(ok["method"], "pluginInventory.getConfig");
        assert_eq!(ok["payload"]["entryId"], "x");

        let failure = registry
            .try_dispatch("session/list", json!({}), None)
            .await
            .expect_err("invoker failure");
        assert_eq!(failure.code, "gateway/bad-request");
        assert!(failure.is_dsh_remote_error);
    }

    #[test]
    fn legacy_map_covers_dotted_names_only() {
        let map = legacy_endpoint_map(&["a.b", "not-dotted"]);
        assert_eq!(map.get("a.b").map(String::as_str), Some("a/b"));
        assert!(!map.contains_key("not-dotted"));
    }

    #[test]
    fn universal_code_renames() {
        assert_eq!(shared_vocabulary_code("bad-request"), "gateway/bad-request");
        assert_eq!(
            shared_vocabulary_code("session-not-found"),
            "session-not-found"
        );
    }
}
