//! The endpoint registry and unary dispatcher.

use std::{
    collections::HashMap,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use dsh_typert_protocol::remote::{
    RemoteError, RemoteMethodDescriptor, RemoteOutcome, RemoteServiceDescriptor,
    gateway_arguments_invalid, gateway_cancelled, gateway_internal, gateway_invocation_unavailable,
    gateway_signature_invalid,
};
use futures::{FutureExt, future::BoxFuture, stream::BoxStream};
use parking_lot::{Mutex, RwLock};

/// Clonable cancellation flag standing in for the TS `AbortSignal` call
/// parameter. The dispatcher folds an aborted signal into
/// `gateway/cancelled`; handlers observe it cooperatively.
#[derive(Clone, Default)]
pub struct RemoteCallSignal {
    inner: Arc<SignalInner>,
}

#[derive(Default)]
struct SignalInner {
    cancelled: AtomicBool,
    notify: tokio::sync::Notify,
}

impl RemoteCallSignal {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancel every clone of this signal.
    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::Release);
        self.inner.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::Acquire)
    }

    /// Resolve once the signal cancels (immediately when already cancelled).
    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

/// One unary Remote method handler: named wire arguments in, business value
/// or a shared-vocabulary failure out. Panics are folded into
/// `gateway/internal` by [`RemoteServiceRegistry::try_dispatch`].
pub type RemoteHandler = Arc<
    dyn Fn(
            serde_json::Value,
            RemoteCallSignal,
        ) -> BoxFuture<'static, Result<serde_json::Value, RemoteError>>
        + Send
        + Sync,
>;

/// One stream opener: named wire arguments in, a JSON item stream out.
pub type RemoteStream = BoxStream<'static, Result<serde_json::Value, RemoteError>>;
pub type RemoteStreamHandler = Arc<
    dyn Fn(
            serde_json::Value,
            RemoteCallSignal,
        ) -> BoxFuture<'static, Result<RemoteStream, RemoteError>>
        + Send
        + Sync,
>;

pub(crate) struct RegistryEntry {
    pub endpoint: String,
    pub descriptor: RemoteMethodDescriptor,
    pub handler: RemoteHandler,
    /// Native official-grammar override: the HTTP carrier prefers the
    /// Typert envelope for this endpoint over the legacy table.
    pub native: bool,
    /// Back reference used to withdraw exactly this registration.
    pub registry: Weak<RemoteServiceRegistry>,
}

pub(crate) struct StreamEntry {
    pub endpoint: String,
    pub handler: RemoteStreamHandler,
}

/// One registration; [`RemoteMethodRegistration::remove`] withdraws exactly
/// this endpoint (a later re-registration is left in place).
pub struct RemoteMethodRegistration {
    pub descriptor: RemoteMethodDescriptor,
    entry: Arc<RegistryEntry>,
}

impl RemoteMethodRegistration {
    /// Withdraw this method from its registry.
    pub fn remove(&self) -> bool {
        let Some(registry) = self.entry.registry.upgrade() else {
            return false;
        };
        let mut methods = registry.methods.write();
        match methods.get(&self.entry.endpoint) {
            Some(current) if Arc::ptr_eq(current, &self.entry) => {
                methods.remove(&self.entry.endpoint);
                true
            }
            // The endpoint was re-registered; the newer definition stays.
            _ => false,
        }
    }
}

/// Host-global Remote endpoint registry (the `TypertLocalRegistry` +
/// gateway dispatch subset). Reads are concurrent; registration replaces an
/// existing endpoint atomically.
pub struct RemoteServiceRegistry {
    methods: RwLock<HashMap<String, Arc<RegistryEntry>>>,
    streams: RwLock<HashMap<String, Arc<StreamEntry>>>,
    /// Registration-order endpoint list for stable snapshots.
    order: Mutex<Vec<String>>,
    /// Deadline applied to every dispatch.
    pub default_timeout: Duration,
}

impl Default for RemoteServiceRegistry {
    fn default() -> Self {
        Self::new_body(Duration::from_secs(30))
    }
}

impl RemoteServiceRegistry {
    /// Create the shared registry with the given default dispatch deadline.
    pub fn new(default_timeout: Duration) -> Arc<Self> {
        Arc::new(Self::new_body(default_timeout))
    }

    fn new_body(default_timeout: Duration) -> Self {
        Self {
            methods: RwLock::new(HashMap::new()),
            streams: RwLock::new(HashMap::new()),
            order: Mutex::new(Vec::new()),
            default_timeout,
        }
    }

    /// Register one method under `descriptor.endpoint()`. A duplicate
    /// endpoint replaces the previous registration atomically (the official
    /// registry refuses duplicates per fiber; the Rust host-global registry
    /// is last-writer-wins so a service reload re-binds cleanly).
    pub fn register_method(
        self: &Arc<Self>,
        descriptor: RemoteMethodDescriptor,
        handler: RemoteHandler,
    ) -> RemoteMethodRegistration {
        let endpoint = descriptor.endpoint();
        let entry = Arc::new(RegistryEntry {
            endpoint: endpoint.clone(),
            descriptor: descriptor.clone(),
            handler,
            native: false,
            registry: Arc::downgrade(self),
        });
        {
            let mut methods = self.methods.write();
            let fresh = methods.insert(endpoint.clone(), entry.clone()).is_none();
            if fresh {
                self.order.lock().push(endpoint);
            }
        }
        RemoteMethodRegistration { descriptor, entry }
    }

    /// Register one native official-grammar unary method. Unlike the legacy
    /// bridge registrations, the HTTP carrier prefers the Typert envelope for
    /// these endpoints over the legacy dotted table.
    pub fn register_native_method(
        self: &Arc<Self>,
        descriptor: RemoteMethodDescriptor,
        handler: RemoteHandler,
    ) -> RemoteMethodRegistration {
        let registration = self.register_method(descriptor, handler);
        let endpoint = registration.descriptor.endpoint();
        let current = self.methods.read().get(&endpoint).cloned();
        if let Some(entry) = current {
            let native = Arc::new(RegistryEntry {
                endpoint: entry.endpoint.clone(),
                descriptor: entry.descriptor.clone(),
                handler: entry.handler.clone(),
                native: true,
                registry: entry.registry.clone(),
            });
            self.methods.write().insert(endpoint, native);
        }
        registration
    }

    /// Register one stream endpoint opener (official mode: stream).
    pub fn register_stream(&self, endpoint: &str, handler: RemoteStreamHandler) {
        let entry = Arc::new(StreamEntry {
            endpoint: endpoint.to_string(),
            handler,
        });
        self.streams.write().insert(endpoint.to_string(), entry);
    }

    /// Whether a live native unary override exists for this endpoint.
    pub fn has_native(&self, endpoint: &str) -> bool {
        self.methods
            .read()
            .get(endpoint)
            .is_some_and(|entry| entry.native)
    }

    /// Open one stream endpoint: validate args, run the opener under the
    /// registry deadline and cancellation lifetime.
    pub async fn open_stream(
        self: &Arc<Self>,
        endpoint: &str,
        args: serde_json::Value,
        signal: RemoteCallSignal,
    ) -> Result<RemoteStream, RemoteError> {
        let entry = self.streams.read().get(endpoint).cloned();
        let Some(entry) = entry else {
            return Err(gateway_invocation_unavailable(endpoint));
        };
        if !args.is_object() {
            return Err(gateway_arguments_invalid(
                endpoint,
                "Remote arguments must be a JSON object",
                Some("args"),
            ));
        }
        let handler = entry.handler.clone();
        let future = handler(args, signal.clone());
        let invocation = async move {
            tokio::select! {
                outcome = std::panic::AssertUnwindSafe(future).catch_unwind() => {
                    match outcome {
                        Ok(result) => result,
                        Err(panic) => Err(gateway_internal(format!(
                            "Remote stream opener for {endpoint} panicked: {}",
                            panic_message(panic.as_ref())
                        ))),
                    }
                }
                _ = signal.cancelled() => Err(gateway_cancelled(
                    endpoint.to_string(),
                    "Remote stream was cancelled",
                )),
            }
        };
        match tokio::time::timeout(self.default_timeout, invocation).await {
            Ok(outcome) => outcome,
            Err(_) => Err(gateway_cancelled(
                endpoint,
                "Remote stream opening exceeded its deadline",
            )),
        }
    }

    /// Register a whole service descriptor, building one handler per method
    /// with `factory`. Returns one registration per method, in declaration
    /// order.
    pub fn register_service(
        self: &Arc<Self>,
        service: RemoteServiceDescriptor,
        factory: impl Fn(&RemoteMethodDescriptor) -> RemoteHandler,
    ) -> Vec<RemoteMethodRegistration> {
        service
            .methods
            .into_iter()
            .map(|method| {
                let handler = factory(&method);
                self.register_method(method, handler)
            })
            .collect()
    }

    /// Look up one live registration by canonical endpoint.
    pub fn get(self: &Arc<Self>, endpoint: &str) -> Option<RemoteMethodRegistration> {
        self.methods
            .read()
            .get(endpoint)
            .map(|entry| RemoteMethodRegistration {
                descriptor: entry.descriptor.clone(),
                entry: entry.clone(),
            })
    }

    /// Whether the endpoint has been registered at least once this
    /// registry's lifetime; withdrawals keep the answer `true`, mirroring
    /// the TS `TypertLocalRegistry.hasSeen`.
    pub fn has_seen(&self, endpoint: &str) -> bool {
        self.methods.read().contains_key(endpoint)
            || self.order.lock().iter().any(|seen| seen == endpoint)
    }

    /// Registration-order descriptor snapshot.
    pub fn list(&self) -> Vec<RemoteMethodDescriptor> {
        let methods = self.methods.read();
        self.order
            .lock()
            .iter()
            .filter_map(|endpoint| methods.get(endpoint).map(|entry| entry.descriptor.clone()))
            .collect()
    }

    /// Invoke one endpoint: descriptor guard, args validation, deadline,
    /// cancellation, and panic containment. Never panics; every failure is
    /// a shared-vocabulary [`RemoteError`].
    pub async fn dispatch(
        self: &Arc<Self>,
        endpoint: &str,
        args: serde_json::Value,
        signal: Option<RemoteCallSignal>,
    ) -> RemoteOutcome {
        match self.try_dispatch(endpoint, args, signal).await {
            Ok(value) => RemoteOutcome::ok(value),
            Err(error) => RemoteOutcome::fail(error),
        }
    }

    /// [`RemoteServiceRegistry::dispatch`] with the error branch explicit,
    /// for callers that need the typed failure.
    pub async fn try_dispatch(
        self: &Arc<Self>,
        endpoint: &str,
        args: serde_json::Value,
        signal: Option<RemoteCallSignal>,
    ) -> Result<serde_json::Value, RemoteError> {
        let entry = self.methods.read().get(endpoint).cloned();
        let Some(entry) = entry else {
            return Err(gateway_invocation_unavailable(endpoint));
        };
        if entry.descriptor.mode.is_some() {
            return Err(gateway_signature_invalid(
                endpoint,
                "stream Remote methods must be opened through the stream carrier",
            ));
        }
        if !args.is_object() {
            return Err(gateway_arguments_invalid(
                endpoint,
                "Remote arguments must be a JSON object",
                Some("args"),
            ));
        }
        let signal = signal.unwrap_or_default();
        let handler = entry.handler.clone();
        let endpoint_owned = endpoint.to_string();
        let future = handler(args, signal.clone());
        let deadline = self.default_timeout;
        let invocation = async move {
            tokio::select! {
                outcome = std::panic::AssertUnwindSafe(future).catch_unwind() => {
                    match outcome {
                        Ok(result) => result,
                        Err(panic) => Err(gateway_internal(format!(
                            "Remote handler for {endpoint_owned} panicked: {}",
                            panic_message(panic.as_ref())
                        ))),
                    }
                }
                _ = signal.cancelled() => Err(gateway_cancelled(
                    endpoint_owned.clone(),
                    "Remote call was cancelled",
                )),
            }
        };
        match tokio::time::timeout(deadline, invocation).await {
            Ok(outcome) => outcome,
            Err(_) => Err(gateway_cancelled(
                endpoint,
                "Remote call exceeded its deadline",
            )),
        }
    }
}

fn panic_message(panic: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = panic.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = panic.downcast_ref::<String>() {
        message.clone()
    } else {
        "panic".to_string()
    }
}

/// The adapter one legacy carrier implements to serve bridged methods: the
/// dotted method name in, the business result or a wire-shaped failure out.
/// `crates/host/apiproxy` implements this over `ApiProxyCarrier::invoke`.
pub trait LegacyInvoker: Send + Sync {
    fn invoke(
        &self,
        method: String,
        payload: serde_json::Value,
        signal: RemoteCallSignal,
    ) -> BoxFuture<'static, Result<serde_json::Value, LegacyFailure>>;
}

/// A legacy failure projected onto the shared Remote vocabulary.
#[derive(Debug, Clone)]
pub struct LegacyFailure {
    pub code: String,
    pub message: String,
    pub details: serde_json::Value,
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsh_typert_protocol::remote::{RemoteMode, gateway_result_invalid, remote_endpoint};
    use serde_json::json;
    use std::time::Duration;

    fn registry() -> Arc<RemoteServiceRegistry> {
        RemoteServiceRegistry::new(Duration::from_millis(2000))
    }

    fn handler_ok() -> RemoteHandler {
        Arc::new(|args, _signal| {
            Box::pin(async move { Ok(json!({ "echo": args })) }) as BoxFuture<'static, _>
        })
    }

    #[tokio::test]
    async fn dispatch_returns_value_envelope_on_success() {
        let registry = registry();
        registry.register_method(RemoteMethodDescriptor::direct("demo", "ping"), handler_ok());
        let outcome = registry
            .dispatch("demo/ping", json!({ "n": 1 }), None)
            .await;
        assert_eq!(outcome, RemoteOutcome::ok(json!({ "echo": { "n": 1 } })));
    }

    #[tokio::test]
    async fn unknown_endpoint_is_invocation_unavailable() {
        let registry = registry();
        let outcome = registry.dispatch("nope/missing", json!({}), None).await;
        let RemoteOutcome::Err { error, .. } = outcome else {
            panic!("expected failure");
        };
        assert_eq!(error.code, "gateway/invocation-unavailable");
        assert_eq!(error.details["endpoint"], "nope/missing");
    }

    #[tokio::test]
    async fn stream_descriptors_are_refused_on_the_unary_carrier() {
        let registry = registry();
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "stream").as_stream(),
            handler_ok(),
        );
        let error = registry
            .try_dispatch("demo/stream", json!({}), None)
            .await
            .expect_err("stream refused");
        assert_eq!(error.code, "gateway/signature-invalid");
        assert!(error.message.contains("stream carrier"));
    }

    #[tokio::test]
    async fn non_object_args_are_arguments_invalid() {
        let registry = registry();
        registry.register_method(RemoteMethodDescriptor::direct("demo", "ping"), handler_ok());
        let error = registry
            .try_dispatch("demo/ping", json!("scalar"), None)
            .await
            .expect_err("scalar refused");
        assert_eq!(error.code, "gateway/arguments-invalid");
        assert_eq!(error.details["field"], "args");
    }

    #[tokio::test]
    async fn handler_failures_pass_through_the_shared_vocabulary() {
        let registry = registry();
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "boom"),
            Arc::new(|_args, _signal| {
                Box::pin(
                    async move { Err(gateway_result_invalid("demo/boom", "result shape refused")) },
                ) as BoxFuture<'static, _>
            }),
        );
        let error = registry
            .try_dispatch("demo/boom", json!({}), None)
            .await
            .expect_err("handler failed");
        assert_eq!(error.code, "gateway/result-invalid");
    }

    #[tokio::test]
    async fn panics_fold_into_gateway_internal() {
        let registry = registry();
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "panic"),
            Arc::new(|_args, _signal| {
                Box::pin(async move {
                    panic!("handler exploded");
                    #[allow(unreachable_code)]
                    Ok(json!(null))
                }) as BoxFuture<'static, _>
            }),
        );
        let error = registry
            .try_dispatch("demo/panic", json!({}), None)
            .await
            .expect_err("panic mapped");
        assert_eq!(error.code, "gateway/internal");
        assert!(error.message.contains("panicked"));
    }

    #[tokio::test]
    async fn deadline_maps_to_gateway_cancelled() {
        let registry = RemoteServiceRegistry::new(Duration::from_millis(40));
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "slow"),
            Arc::new(|_args, _signal| {
                Box::pin(async move {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    Ok(json!(null))
                }) as BoxFuture<'static, _>
            }),
        );
        let error = registry
            .try_dispatch("demo/slow", json!({}), None)
            .await
            .expect_err("deadline hit");
        assert_eq!(error.code, "gateway/cancelled");
        assert!(error.message.contains("deadline"));
    }

    #[tokio::test]
    async fn cancellation_signal_interrupts_dispatch() {
        let registry = registry();
        let gate = Arc::new(tokio::sync::Notify::new());
        let waiter = gate.clone();
        registry.register_method(
            RemoteMethodDescriptor::direct("demo", "wait"),
            Arc::new(move |_args, signal| {
                let gate = waiter.clone();
                Box::pin(async move {
                    tokio::select! {
                        _ = tokio::time::sleep(Duration::from_secs(5)) => Ok(json!(null)),
                        _ = gate.notified() => Ok(json!("released")),
                        _ = signal.cancelled() => Err(gateway_cancelled("demo/wait", "cancelled in-handler")),
                    }
                }) as BoxFuture<'static, _>
            }),
        );
        let signal = RemoteCallSignal::new();
        let dispatched = {
            let registry = registry.clone();
            let signal = signal.clone();
            tokio::spawn(async move {
                registry
                    .try_dispatch("demo/wait", json!({}), Some(signal))
                    .await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        signal.cancel();
        let error = dispatched
            .await
            .expect("dispatch task joins")
            .expect_err("cancelled");
        assert_eq!(error.code, "gateway/cancelled");
    }

    #[tokio::test]
    async fn registrations_are_listed_in_order_and_withdrawable() {
        let registry = registry();
        registry.register_method(RemoteMethodDescriptor::direct("a", "one"), handler_ok());
        let second =
            registry.register_method(RemoteMethodDescriptor::direct("a", "two"), handler_ok());
        registry.register_method(RemoteMethodDescriptor::direct("b", "three"), handler_ok());
        let endpoints = |registry: &RemoteServiceRegistry| {
            registry
                .list()
                .iter()
                .map(|descriptor| descriptor.endpoint())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            endpoints(&registry),
            vec![
                remote_endpoint("a", "one"),
                remote_endpoint("a", "two"),
                remote_endpoint("b", "three"),
            ]
        );
        assert!(second.remove(), "withdrawal removes the exact entry");
        // hasSeen mirrors the TS registry: the endpoint history stays.
        assert!(registry.has_seen("a/two"));
        assert_eq!(
            endpoints(&registry),
            vec![remote_endpoint("a", "one"), remote_endpoint("b", "three")]
        );
    }

    #[tokio::test]
    async fn re_registration_replaces_the_previous_entry() {
        let registry = registry();
        let first = registry.register_method(
            RemoteMethodDescriptor::direct("demo", "ping").with_description("v1"),
            handler_ok(),
        );
        let second = registry.register_method(
            RemoteMethodDescriptor::direct("demo", "ping").with_description("v2"),
            handler_ok(),
        );
        assert!(
            !first.remove(),
            "the superseded registration cannot withdraw"
        );
        assert_eq!(
            registry
                .get("demo/ping")
                .expect("live")
                .descriptor
                .description
                .as_deref(),
            Some("v2")
        );
        assert!(second.remove());
        assert!(registry.get("demo/ping").is_none());
    }

    #[tokio::test]
    async fn concurrent_dispatch_is_safe() {
        let registry = registry();
        registry.register_method(RemoteMethodDescriptor::direct("demo", "ping"), handler_ok());
        let handles = (0..32)
            .map(|index| {
                let registry = registry.clone();
                tokio::spawn(async move {
                    registry
                        .try_dispatch("demo/ping", json!({ "index": index }), None)
                        .await
                })
            })
            .collect::<Vec<_>>();
        for (index, handle) in handles.into_iter().enumerate() {
            let value = handle.await.expect("task joins").expect("dispatch ok");
            assert_eq!(value["echo"]["index"], index);
        }
    }

    #[test]
    fn mode_marker_round_trips() {
        let descriptor = RemoteMethodDescriptor::direct("s", "m").as_stream();
        assert_eq!(descriptor.mode, Some(RemoteMode::Stream));
    }

    #[tokio::test]
    async fn stream_endpoint_yields_items_and_stops_on_cancel() {
        let registry = registry();
        registry.register_stream(
            "demo/watch",
            Arc::new(|args, signal| {
                Box::pin(async move {
                    let (tx, rx) = futures::channel::mpsc::unbounded();
                    let _ = tx.unbounded_send(Ok(args));
                    let watcher = signal.clone();
                    tokio::spawn(async move {
                        watcher.cancelled().await;
                        let _ = tx.unbounded_send(Err(RemoteError::new(
                            "gateway/cancelled",
                            "stream cancelled",
                            json!({}),
                        )));
                    });
                    Ok(Box::pin(rx) as RemoteStream)
                }) as BoxFuture<'static, Result<RemoteStream, RemoteError>>
            }),
        );
        let signal = RemoteCallSignal::new();
        let mut stream = registry
            .open_stream("demo/watch", json!({"cursor": 7}), signal.clone())
            .await
            .expect("stream opens");
        let first = futures::StreamExt::next(&mut stream)
            .await
            .expect("first item")
            .expect("ok item");
        assert_eq!(first["cursor"], 7);
        signal.cancel();
        let next = tokio::time::timeout(
            Duration::from_secs(1),
            futures::StreamExt::next(&mut stream),
        )
        .await
        .expect("cancel surfaces promptly")
        .expect("cancel item")
        .expect_err("cancelled");
        assert_eq!(next.code, "gateway/cancelled");
    }

    #[tokio::test]
    async fn native_registration_overrides_generic_adapter() {
        let registry = registry();
        registry.register_method(RemoteMethodDescriptor::direct("demo", "ping"), handler_ok());
        assert!(!registry.has_native("demo/ping"));
        registry.register_native_method(
            RemoteMethodDescriptor::direct("demo", "ping"),
            Arc::new(|args, _signal| Box::pin(async move { Ok(json!({"native": args})) })),
        );
        assert!(registry.has_native("demo/ping"));
        let value = registry
            .try_dispatch("demo/ping", json!({"x": 1}), None)
            .await
            .expect("native handler");
        assert_eq!(value["native"]["x"], 1);
    }

    #[tokio::test]
    async fn open_stream_rejects_unknown_endpoint_and_non_object_args() {
        let registry = registry();
        let unknown = registry
            .open_stream("missing/x", json!({}), RemoteCallSignal::new())
            .await
            .err()
            .expect("unknown endpoint");
        assert_eq!(unknown.code, "gateway/invocation-unavailable");
        registry.register_stream(
            "demo/watch",
            Arc::new(|args, _signal| {
                Box::pin(async move {
                    let (tx, rx) = futures::channel::mpsc::unbounded();
                    let _ = tx.unbounded_send(Ok(args));
                    drop(tx);
                    Ok(Box::pin(rx) as RemoteStream)
                }) as BoxFuture<'static, Result<RemoteStream, RemoteError>>
            }),
        );
        let invalid = registry
            .open_stream("demo/watch", json!([1, 2]), RemoteCallSignal::new())
            .await
            .err()
            .expect("non-object args rejected");
        assert!(
            invalid.code.contains("argument"),
            "unexpected code {}",
            invalid.code
        );
    }
}
