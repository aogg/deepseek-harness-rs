//! Native example service: registry introspection over the gateway itself
//! (`remoteRegistry/list` + `remoteRegistry/describe`). This is the smallest
//! live demonstration of a Rust Remote service; the legacy bridge exercises
//! the second (`session/list`).

use std::sync::Arc;

use dsh_typert_protocol::remote::{
    RemoteMethodDescriptor, RemoteServiceDescriptor, gateway_invocation_unavailable,
};
use futures::future::BoxFuture;
use serde_json::json;

use crate::registry::{RemoteHandler, RemoteServiceRegistry};

/// The service key + namespace of the introspection service.
pub const SERVICE_NAME: &str = "remoteRegistry";

/// Mount `remoteRegistry.list` and `remoteRegistry.describe` on `registry`.
/// The handlers observe the registry through a `Weak`, so the service can
/// never keep a dead registry alive.
pub fn install_registry_introspection(registry: &Arc<RemoteServiceRegistry>) {
    let service = RemoteServiceDescriptor {
        key: SERVICE_NAME.to_string(),
        namespace: SERVICE_NAME.to_string(),
        methods: vec![
            RemoteMethodDescriptor::direct(SERVICE_NAME, "list")
                .with_description("List every Remote endpoint this gateway serves"),
            RemoteMethodDescriptor::direct(SERVICE_NAME, "describe")
                .with_parameter("endpoint", None)
                .with_description("Describe one Remote endpoint by canonical name"),
        ],
    };
    let weak_list = Arc::downgrade(registry);
    let weak_describe = Arc::downgrade(registry);
    registry.register_service(
        service,
        move |method: &RemoteMethodDescriptor| -> RemoteHandler {
            match method.method.as_str() {
                "list" => {
                    let weak = weak_list.clone();
                    Arc::new(move |_args, _signal| {
                        let weak = weak.clone();
                        Box::pin(async move {
                            let Some(registry) = weak.upgrade() else {
                                return Err(gateway_invocation_unavailable(SERVICE_NAME));
                            };
                            Ok(json!({ "endpoints": registry.list() }))
                        }) as BoxFuture<'static, _>
                    })
                }
                "describe" => {
                    let weak = weak_describe.clone();
                    Arc::new(move |args, _signal| {
                        let weak = weak.clone();
                        Box::pin(async move {
                            let endpoint = args
                                .get("endpoint")
                                .and_then(serde_json::Value::as_str)
                                .ok_or_else(|| {
                                    dsh_typert_protocol::remote::gateway_arguments_invalid(
                                        "remoteRegistry/describe",
                                        "describe requires an endpoint string",
                                        Some("endpoint"),
                                    )
                                })?;
                            let Some(registration) = weak
                                .upgrade()
                                .and_then(|registry| registry.get(endpoint))
                            else {
                                return Err(gateway_invocation_unavailable(endpoint));
                            };
                            Ok(json!({ "descriptor": registration.descriptor }))
                        }) as BoxFuture<'static, _>
                    })
                }
                other => {
                    let other = other.to_string();
                    Arc::new(move |_args, _signal| {
                        let other = other.clone();
                        Box::pin(async move {
                            Err(gateway_invocation_unavailable(format!(
                                "remoteRegistry/{other}"
                            )))
                        }) as BoxFuture<'static, _>
                    })
                }
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    fn registry() -> Arc<RemoteServiceRegistry> {
        RemoteServiceRegistry::new(std::time::Duration::from_secs(5))
    }

    #[tokio::test]
    async fn list_reports_served_endpoints() {
        let registry = registry();
        install_registry_introspection(&registry);
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "ping"),
            Arc::new(|_args, _signal| {
                Box::pin(async move { Ok(json!(null)) }) as BoxFuture<'static, _>
            }),
        );
        let value = registry
            .try_dispatch("remoteRegistry/list", json!({}), None)
            .await
            .expect("introspection works");
        let endpoints = value["endpoints"]
            .as_array()
            .expect("endpoints array")
            .iter()
            .filter_map(|descriptor| {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase")]
                struct Probe {
                    namespace: String,
                    method: String,
                }
                serde_json::from_value::<Probe>(descriptor.clone())
                    .ok()
                    .map(|probe| format!("{}/{}", probe.namespace, probe.method))
            })
            .collect::<Vec<_>>();
        assert!(endpoints.contains(&"demo/ping".to_string()));
        assert!(endpoints.contains(&"remoteRegistry/list".to_string()));
    }

    #[tokio::test]
    async fn describe_returns_descriptor_or_unavailable() {
        let registry = registry();
        install_registry_introspection(&registry);
        let found = registry
            .try_dispatch(
                "remoteRegistry/describe",
                json!({ "endpoint": "remoteRegistry/list" }),
                None,
            )
            .await
            .expect("descriptor found");
        assert_eq!(found["descriptor"]["method"], "list");

        let failure = registry
            .try_dispatch(
                "remoteRegistry/describe",
                json!({ "endpoint": "absent/thing" }),
                None,
            )
            .await
            .expect_err("absent endpoint");
        assert_eq!(failure.code, "gateway/invocation-unavailable");
    }
}
