//! Dynamic runner interface-layer tests (5.4): the default runtime answers
//! every route with the stable unimplemented failure, and the gateway
//! registration exposes the official method face.

use super::*;
use dsh_typert_gateway::RemoteServiceRegistry;
use serde_json::json;
use std::time::Duration;

fn registry() -> Arc<RemoteServiceRegistry> {
    RemoteServiceRegistry::new(Duration::from_secs(5))
}

#[tokio::test]
async fn every_route_refuses_with_the_stable_unimplemented_error() {
    let registry = registry();
    install_dynamic_plugin_runtime(&registry, Arc::new(NoDynamicPluginRuntime));
    for (endpoint, args) in [
        (
            "dynamicCordisRunner/define",
            json!({ "definition": { "id": "a", "source": "1+1" } }),
        ),
        ("dynamicCordisRunner/undefine", json!({ "id": "a" })),
        ("dynamicCordisRunner/run", json!({ "id": "a", "args": {} })),
        ("dynamicCordisRunner/stop", json!({ "id": "a" })),
        ("dynamicCordisRunner/inspect", json!({})),
    ] {
        let outcome = registry.try_dispatch(endpoint, args, None).await;
        let Err(error) = outcome else {
            panic!("{endpoint} must refuse on the interface layer");
        };
        assert_eq!(error.code, "dynamic-runner/unimplemented", "{endpoint}");
        assert!(error.message.contains("docs/dynamic-plugin-runtime-evaluation"));
        assert_eq!(error.details["route"], endpoint.rsplit('/').next().unwrap());
    }
}

/// A minimal mounted runtime proving the contract routes verbatim.
struct EchoRuntime;

impl DynamicPluginRuntime for EchoRuntime {
    fn define(
        &self,
        _definition: DynamicPluginDefinition,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { Ok(()) })
    }

    fn undefine(
        &self,
        _id: String,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { Ok(()) })
    }

    fn run(
        &self,
        id: String,
        _args: serde_json::Value,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<serde_json::Value, DynamicPluginError>> {
        Box::pin(async move { Ok(json!({ "ran": id })) })
    }

    fn stop(
        &self,
        _id: String,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<(), DynamicPluginError>> {
        Box::pin(async { Ok(()) })
    }

    fn inspect(
        &self,
        _signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<Vec<DynamicPluginInspection>, DynamicPluginError>> {
        Box::pin(async {
            Ok(vec![DynamicPluginInspection {
                id: "a".to_string(),
                state: "stopped".to_string(),
                detail: String::new(),
            }])
        })
    }
}

#[tokio::test]
async fn mounted_runtime_routes_are_used_verbatim() {
    let registry = registry();
    install_dynamic_plugin_runtime(&registry, Arc::new(EchoRuntime));
    let value = registry
        .try_dispatch(
            "dynamicCordisRunner/run",
            json!({ "id": "a", "args": {} }),
            None,
        )
        .await
        .expect("mounted runtime handles run");
    assert_eq!(value["value"]["ran"], "a");
    let value = registry
        .try_dispatch("dynamicCordisRunner/inspect", json!({}), None)
        .await
        .expect("mounted runtime inspects");
    assert_eq!(value["plugins"][0]["state"], "stopped");
}

#[test]
fn missing_id_is_rejected_not_unimplemented() {
    let runtime = NoDynamicPluginRuntime;
    let error = futures::executor::block_on(dispatch_dynamic(
        &runtime,
        "run",
        json!({}),
        RemoteCallSignal::new(),
    ))
    .expect_err("id required");
    assert_eq!(error.wire_code(), "dynamic-runner/rejected");
}
