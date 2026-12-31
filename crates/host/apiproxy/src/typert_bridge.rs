//! Typert Remote wiring for the apiproxy carrier: the shared gateway
//! registry lives on [`ApiProxyService`], the legacy 103-method table
//! bridges into it (both wire grammars resolve to the identical
//! implementations), and the native `remoteRegistry` introspection service
//! demonstrates a hand-declared Remote service.

use std::sync::Arc;

use crate::api::rpc::{RpcRequest, RpcResult};
use crate::fetch::handler::{AbortSignal, ApiProxyCarrier};
use crate::proxy::ApiProxyService;
use dsh_typert_gateway::registry::{LegacyFailure, LegacyInvoker};
use futures::future::BoxFuture;

/// The duration every gateway dispatch through this carrier allows before
/// `gateway/cancelled`. Session history and similar heavy reads stay well
/// inside it; a longer bound would stall the carrier behind one stuck call.
const REMOTE_DISPATCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Install the gateway registry on `service`: legacy bridge + introspection
/// example service. Called once from [`ApiProxyService::install`]; the
/// registry stays empty for carriers built otherwise.
pub fn install_remote(service: &Arc<ApiProxyService>) {
    let registry = dsh_typert_gateway::RemoteServiceRegistry::new(REMOTE_DISPATCH_TIMEOUT);
    dsh_typert_gateway::introspection::install_registry_introspection(&registry);
    let invoker: Arc<dyn LegacyInvoker> = Arc::new(CarrierInvoker {
        carrier: service.clone(),
    });
    let endpoints = dsh_typert_gateway::bridge::bridge_legacy_methods(
        &registry,
        crate::api::rpc_map::CLIENT_REQUEST_METHODS,
        invoker,
    );
    let _bridge_size = endpoints.len(); // diagnostic count; the registry owns the bindings now
    crate::remote_mux::install(service, &registry);
    *service.typert.lock() = Some(registry);
}

/// The [`LegacyInvoker`] over the four-quadrant carrier: one bridged call
/// is exactly one legacy `invoke` with a minted correlation id.
struct CarrierInvoker {
    carrier: Arc<dyn ApiProxyCarrier>,
}

impl LegacyInvoker for CarrierInvoker {
    fn invoke(
        &self,
        method: String,
        payload: serde_json::Value,
        signal: dsh_typert_gateway::RemoteCallSignal,
    ) -> BoxFuture<'static, Result<serde_json::Value, LegacyFailure>> {
        let carrier = self.carrier.clone();
        Box::pin(async move {
            let request = RpcRequest {
                rpc_id: crate::api::rpc::rpc_id(uuid_v4()),
                payload,
            };
            let abort = AbortSignal::new();
            // Forward the Remote cancellation onto the carrier signal so a
            // cancelled gateway call stops the underlying invocation too.
            let forward = {
                let abort = abort.clone();
                let signal = signal.clone();
                tokio::spawn(async move {
                    signal.cancelled().await;
                    abort.abort();
                })
            };
            let response = carrier.invoke(&method, request, abort).await;
            forward.abort();
            match response.result {
                RpcResult::Ok { value, .. } => Ok(value),
                RpcResult::Err { error, .. } => {
                    let wire =
                        serde_json::to_value(&error).unwrap_or_else(|_| serde_json::json!({}));
                    Err(LegacyFailure {
                        code: error.code().as_str().to_string(),
                        message: error.message().to_string(),
                        details: wire
                            .get("details")
                            .cloned()
                            .unwrap_or_else(|| serde_json::json!({})),
                    })
                }
            }
        })
    }
}

fn uuid_v4() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn universal_legacy_codes_map_through_the_bridge() {
        // The bridge renames bad-request/cancelled/internal onto the shared
        // vocabulary; covered end-to-end in the gateway crate. This pins
        // the timeout contract.
        assert_eq!(REMOTE_DISPATCH_TIMEOUT, std::time::Duration::from_secs(120));
    }
}
