//! Official 0.4-grammar Typert Remote surface served by the Rust host:
//! the `/api/remote.mux` stream openers (`$events`, `workspace/follow`,
//! `session/control`, `session/follow`) and native unary adapters over the
//! existing legacy implementations.

use std::{
    collections::HashSet,
    sync::{Arc, Weak},
};

use dsh_typert_gateway::{
    RemoteCallSignal, RemoteError, RemoteHandler, RemoteServiceRegistry, RemoteStream,
};
use dsh_typert_protocol::remote::{
    RemoteMethodDescriptor, gateway_arguments_invalid, gateway_internal,
};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::fetch::handler::{AbortSignal, ApiProxyCarrier};
use crate::interactions::MuxResources;
use crate::proxy::ApiProxyService;

type ItemResult = Result<Value, RemoteError>;

pub(crate) fn install(service: &Arc<ApiProxyService>, registry: &Arc<RemoteServiceRegistry>) {
    install_unary_adapters(service, registry);
    let events_weak = Arc::downgrade(service);
    registry.register_stream(
        "$events",
        Arc::new(move |_args, signal| {
            let weak = events_weak.clone();
            Box::pin(async move {
                let service = upgrade(&weak, "$events")?;
                events_stream(service, signal).await
            })
        }),
    );
    let workspace_weak = Arc::downgrade(service);
    registry.register_stream(
        "workspace/follow",
        Arc::new(move |_args, signal| {
            let weak = workspace_weak.clone();
            Box::pin(async move {
                let service = upgrade(&weak, "workspace/follow")?;
                workspace_follow_stream(service, signal).await
            })
        }),
    );
    let control_weak = Arc::downgrade(service);
    registry.register_stream(
        "session/control",
        Arc::new(move |_args, signal| {
            let weak = control_weak.clone();
            Box::pin(async move {
                let service = upgrade(&weak, "session/control")?;
                session_control_stream(service, signal).await
            })
        }),
    );
    let follow_weak = Arc::downgrade(service);
    registry.register_stream(
        "session/follow",
        Arc::new(move |args, signal| {
            let weak = follow_weak.clone();
            Box::pin(async move {
                let service = upgrade(&weak, "session/follow")?;
                session_follow_stream(service, args, signal).await
            })
        }),
    );
    registry.register_stream(
        "account/watch",
        Arc::new(move |_args, signal| {
            Box::pin(async move { account_watch_stream(signal).await })
        }),
    );
}

async fn account_watch_stream(signal: RemoteCallSignal) -> Result<RemoteStream, RemoteError> {
    let (tx, rx) = mpsc::unbounded_channel::<ItemResult>();
    // 首次引导里的「开始使用」弹窗由官方 ui-settings-account 插槽提供；它依赖 account/watch
    // 初始 snapshot。当前 Rust Host 未接入 DeepSeek 账号登录服务，这里返回官方未登录快照，
    // 让用户看到与官方一致的登录/API Key 选择弹窗。
    let _ = tx.send(Ok(json!({
        "type": "snapshot",
        "state": {
            "status": "signed-out",
            "links": {
                "usageUrl": "https://platform.deepseek.com/usage",
                "topUpUrl": "https://platform.deepseek.com/top_up"
            },
            "attempt": null
        }
    })));
    let hold_signal = signal.clone();
    tokio::spawn(async move {
        hold_signal.cancelled().await;
        drop(tx);
    });
    Ok(channel_stream(rx, signal, MuxResources::listeners(Vec::new())))
}

fn upgrade(
    weak: &Weak<ApiProxyService>,
    endpoint: &str,
) -> Result<Arc<ApiProxyService>, RemoteError> {
    weak.upgrade()
        .ok_or_else(|| gateway_internal(format!("{endpoint}: api proxy service is gone")))
}

fn uuid_v4() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Invoke one legacy client-request implementation with a flat payload.
pub(crate) async fn invoke_legacy(
    service: &Arc<ApiProxyService>,
    method: &'static str,
    payload: Value,
) -> Result<Value, RemoteError> {
    let request = crate::api::rpc::RpcRequest {
        rpc_id: crate::api::rpc::rpc_id(uuid_v4()),
        payload,
    };
    let abort = AbortSignal::new();
    let response = ApiProxyCarrier::invoke(service.as_ref(), method, request, abort).await;
    match response.result {
        crate::api::rpc::RpcResult::Ok { value, .. } => Ok(value),
        crate::api::rpc::RpcResult::Err { error, .. } => {
            let wire = serde_json::to_value(&error).unwrap_or(Value::Null);
            let code = wire
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("gateway/internal")
                .to_string();
            let details = wire.get("details").cloned().unwrap_or_else(|| json!({}));
            let details = if details.is_object() {
                details
            } else {
                json!({})
            };
            Err(RemoteError::new(code, error.message().to_string(), details))
        }
    }
}

/// Unwrap the generated single-parameter Remote envelope
/// (`{request: ...}` / `{_request: ...}`) into the legacy flat payload.
fn unwrap_envelope(args: &Value) -> Value {
    if let Some(object) = args.as_object() {
        if object.len() == 1 {
            if let Some(request) = object.get("request") {
                return request.clone();
            }
            if let Some(request) = object.get("_request") {
                return request.clone();
            }
        }
    }
    args.clone()
}

fn request_field(args: &Value) -> Result<Value, RemoteError> {
    args.get("request")
        .cloned()
        .filter(Value::is_object)
        .ok_or_else(|| {
            gateway_arguments_invalid(
                "remote",
                "expected the generated Remote envelope {args:{request:...}}",
                Some("request"),
            )
        })
}

fn projections_registry(
    service: &ApiProxyService,
) -> Option<Arc<dsh_session_projection::SessionProjectionRegistry>> {
    service
        .host_ctx()
        .get_typed::<Arc<dsh_session_projection::SessionProjectionRegistry>>(
            "sessionProjections",
            false,
        )
        .map(|slot| slot.as_ref().clone())
}

/// Browser wire event for the rc.2 front-end. Unlike the Rust host log, the
/// official foldSurface rejects `assistant/message` carrying `sourceEventSeqs`
/// (it embeds its source stream); strip that legacy provenance marker on the
/// wire copy.
fn rc2_wire_event(event: &dsh_session::SessionEvent) -> dsh_session::SessionEvent {
    let mut cloned = crate::public_event::clone_for_browser(event);
    if cloned.type_ == "assistant/message" {
        cloned.source_event_seqs = None;
        // rc.2 folds every durable assistant settlement through its embedded
        // compact stream; the Rust host records the message without it.
        if let Some(data) = cloned.data.as_object_mut() {
            if !data.get("stream").is_some_and(Value::is_array) {
                data.insert("stream".into(), Value::Array(Vec::new()));
            }
        }
    }
    cloned
}

/// Map one projection view from the Rust host's legacy shape to the rc.2
/// wire shape the client expects. The model-selection view is
/// `{lastUsed, next}` on the wire, while the legacy host emits the bare
/// selection (or null).
fn rc2_projection_value(key: &str, value: Value) -> Value {
    if key == "modelSelection" {
        let already_wire = value
            .as_object()
            .is_some_and(|object| object.contains_key("lastUsed") && object.contains_key("next"));
        if !already_wire {
            let selection = if value.is_object() {
                value
            } else {
                Value::Null
            };
            return json!({"lastUsed": selection, "next": selection});
        }
    }
    value
}

fn rc2_projection_values(values: &mut serde_json::Map<String, Value>) {
    for (key, value) in values.iter_mut() {
        if key == "modelSelection" {
            let current = std::mem::replace(value, Value::Null);
            *value = rc2_projection_value(key, current);
        }
    }
}

fn projection_baseline(service: &ApiProxyService, session: &dsh_session::Session) -> Value {
    match projections_registry(service) {
        Some(registry) => match registry.try_snapshot(session) {
            Ok(snapshot) => {
                let mut values = snapshot.values;
                rc2_projection_values(&mut values);
                json!({
                    "asOfSeq": snapshot.as_of_seq,
                    "values": Value::Object(values),
                })
            }
            Err(_) => json!({
                "asOfSeq": session.seq().get() as i64 - 1,
                "values": {},
            }),
        },
        None => json!({
            "asOfSeq": session.seq().get() as i64 - 1,
            "values": {},
        }),
    }
}

fn summary_json(service: &ApiProxyService, session: &dsh_session::Session) -> Option<Value> {
    let registry = projections_registry(service);
    let summary = service
        .summarize_attached(session, registry.as_deref())
        .ok()?;
    let attached = service
        .sessions()
        .is_some_and(|store| store.get(session.id()).is_some());
    let available = service
        .agents()
        .is_some_and(|agents| agents.get(session.id()).is_some());
    let mut value = serde_json::to_value(summary).ok()?;
    if let Some(object) = value.as_object_mut() {
        object.insert("agentAvailable".into(), Value::Bool(available));
        if let Some(projections) = object.get_mut("projections").and_then(Value::as_object_mut) {
            projections.insert(
                "kind".into(),
                Value::String(if attached { "sequenced" } else { "cached" }.into()),
            );
            if let Some(values) = projections.get_mut("values").and_then(Value::as_object_mut) {
                rc2_projection_values(values);
            }
        }
    }
    Some(value)
}

fn workspace_baseline(service: &ApiProxyService) -> Value {
    let registry = service.workspace_registry();
    let workspaces = registry
        .as_ref()
        .and_then(|registry| registry.list().ok())
        .unwrap_or_default();
    let archived: Vec<String> = registry
        .as_ref()
        .map(|registry| {
            registry
                .archived_session_ids()
                .into_iter()
                .map(|id| id.to_string())
                .collect()
        })
        .unwrap_or_default();
    let mut items = Vec::new();
    let mut environments = Vec::new();
    for workspace in workspaces {
        let created_at = workspace.created_at();
        let updated_at = workspace.updated_at();
        let path = workspace.path();
        let mut default_id = workspace.default_environment_id();
        let mut env_views: Vec<Value> = workspace
            .environments()
            .into_iter()
            .map(|environment| {
                json!({
                    "environmentId": environment.environment_id,
                    "resources": environment.resources.into_iter().map(|resource| json!({
                        "kind": resource.kind,
                        "path": resource.path,
                    })).collect::<Vec<_>>(),
                    "createdAt": environment.created_at,
                    "updatedAt": environment.updated_at,
                })
            })
            .collect();
        if default_id.is_empty()
            || !env_views
                .iter()
                .any(|env| env["environmentId"].as_str() == Some(default_id.as_str()))
        {
            let synthesized = if default_id.is_empty() {
                format!("env-{}", workspace.id())
            } else {
                default_id.clone()
            };
            env_views.push(json!({
                "environmentId": synthesized,
                "resources": [{"kind": "dir", "path": path}],
                "createdAt": created_at,
                "updatedAt": updated_at,
            }));
            default_id = synthesized;
        }
        if let Some(environment) = env_views
            .iter()
            .find(|env| env["environmentId"].as_str() == Some(default_id.as_str()))
            .cloned()
        {
            environments.push(environment);
        }
        items.push(json!({
            "workspaceId": workspace.id().to_string(),
            "defaultEnvironmentId": default_id,
            "path": path,
            "title": workspace.title(),
            "sessionIds": workspace.session_ids().iter().map(|id| id.to_string()).collect::<Vec<_>>(),
            "createdAt": created_at,
            "updatedAt": updated_at,
        }));
    }
    json!({
        "items": items,
        "environments": environments,
        "archivedSessionIds": archived,
        "pinnedSessionIds": [],
    })
}

fn channel_stream(
    rx: mpsc::UnboundedReceiver<ItemResult>,
    signal: RemoteCallSignal,
    resources: MuxResources,
) -> RemoteStream {
    Box::pin(futures::stream::unfold(
        (rx, signal, resources),
        |(mut rx, signal, resources)| async move {
            tokio::select! {
                biased;
                _ = signal.cancelled() => None,
                item = rx.recv() => item.map(|value| (value, (rx, signal, resources))),
            }
        },
    ))
}

fn take_disposer(ctx: &cordis::Context, disposer: cordis::Disposer) -> cordis::Disposer {
    let _ = ctx.fiber.disposables.delete(&disposer);
    disposer
}

async fn events_stream(
    service: Arc<ApiProxyService>,
    signal: RemoteCallSignal,
) -> Result<RemoteStream, RemoteError> {
    let (tx, rx) = mpsc::unbounded_channel::<ItemResult>();
    let client_id = uuid_v4();
    let home = std::env::var("HOME").unwrap_or_default();
    let _ = tx.send(Ok(json!({
        "type": "ready",
        "clientId": client_id,
        "host": {"home": home},
    })));
    let ctx = service.host_ctx().clone();
    let mut disposers = Vec::new();

    // session/created → api-session/added
    {
        let tx = tx.clone();
        let service = service.clone();
        let disposer = ctx
            .on(
                "session/created",
                Arc::new(move |_dispatch_ctx, args| {
                    let tx = tx.clone();
                    let service = service.clone();
                    Box::pin(async move {
                        if let Some(session) = args
                            .first()
                            .and_then(|value| cordis::downcast::<dsh_session::Session>(value))
                        {
                            if let Some(summary) = summary_json(&service, session) {
                                let _ = tx.send(Ok(json!({
                                    "type": "emit",
                                    "event": "api-session/added",
                                    "args": [summary],
                                })));
                            }
                        }
                        None
                    })
                }),
                cordis::EventOptions::default().global(true),
            )
            .await;
        disposers.push(take_disposer(&ctx, disposer));
    }
    // workspace/session-deleted → api-session/removed
    {
        let tx = tx.clone();
        let disposer = ctx
            .on(
                "workspace/session-deleted",
                Arc::new(move |_dispatch_ctx, args| {
                    let tx = tx.clone();
                    Box::pin(async move {
                        if let Some(session_id) = args
                            .first()
                            .and_then(|value| cordis::downcast::<dsh_session::SessionId>(value))
                        {
                            let _ = tx.send(Ok(json!({
                                "type": "emit",
                                "event": "api-session/removed",
                                "args": [session_id.to_string()],
                            })));
                        }
                        None
                    })
                }),
                cordis::EventOptions::default().global(true),
            )
            .await;
        disposers.push(take_disposer(&ctx, disposer));
    }
    // agent/status → api-session/status
    {
        let tx = tx.clone();
        let disposer = ctx
            .on(
                "agent/status",
                Arc::new(move |_dispatch_ctx, args| {
                    let tx = tx.clone();
                    Box::pin(async move {
                        if let Some(payload) = args.first().and_then(|value| {
                            cordis::downcast::<dsh_agent::AgentStatusPayload>(value)
                        }) {
                            let running = payload.status == dsh_agent::AgentStatus::Running;
                            let _ = tx.send(Ok(json!({
                                "type": "emit",
                                "event": "api-session/status",
                                "args": [payload.agent.id().to_string(), running],
                            })));
                        }
                        None
                    })
                }),
                cordis::EventOptions::default().global(true),
            )
            .await;
        disposers.push(take_disposer(&ctx, disposer));
    }
    // session/event user/message → api-session/activity
    {
        let tx = tx.clone();
        let disposer = ctx
            .on(
                "session/event",
                Arc::new(move |_dispatch_ctx, args| {
                    let tx = tx.clone();
                    Box::pin(async move {
                        let session = args
                            .first()
                            .and_then(|value| cordis::downcast::<dsh_session::Session>(value));
                        let event = args
                            .get(1)
                            .and_then(|value| cordis::downcast::<dsh_session::SessionEvent>(value));
                        if let (Some(session), Some(event)) = (session, event) {
                            if event.type_ == "user/message" {
                                let _ = tx.send(Ok(json!({
                                    "type": "emit",
                                    "event": "api-session/activity",
                                    "args": [session.id().to_string(), event.time],
                                })));
                            }
                        }
                        None
                    })
                }),
                cordis::EventOptions::default().global(true),
            )
            .await;
        disposers.push(take_disposer(&ctx, disposer));
    }

    let resources = MuxResources::listeners(disposers);
    Ok(channel_stream(rx, signal, resources))
}

async fn workspace_follow_stream(
    service: Arc<ApiProxyService>,
    signal: RemoteCallSignal,
) -> Result<RemoteStream, RemoteError> {
    let (tx, rx) = mpsc::unbounded_channel::<ItemResult>();
    let baseline = workspace_baseline(&service);
    let _ = tx.send(Ok(json!({"type": "baseline", "value": baseline})));
    let ctx = service.host_ctx().clone();
    let tx_for_listener = tx.clone();
    let service_for_listener = service.clone();
    let disposer = ctx
        .on(
            "domain/changed",
            Arc::new(move |_dispatch_ctx, args| {
                let tx = tx_for_listener.clone();
                let service = service_for_listener.clone();
                Box::pin(async move {
                    if let Some(change) = args.first().and_then(|value| {
                        cordis::downcast::<dsh_storage_domain::DomainChanged>(value)
                    }) {
                        let domain = match change {
                            dsh_storage_domain::DomainChanged::Put { domain, .. } => {
                                domain.as_str()
                            }
                            dsh_storage_domain::DomainChanged::Deleted { domain, .. } => {
                                domain.as_str()
                            }
                        };
                        if domain == "workspace" {
                            let _ = tx.send(Ok(json!({
                                "type": "replace",
                                "value": workspace_baseline(&service),
                            })));
                        }
                    }
                    None
                })
            }),
            cordis::EventOptions::default().global(true),
        )
        .await;
    let resources = MuxResources::listeners(vec![take_disposer(&ctx, disposer)]);
    Ok(channel_stream(rx, signal, resources))
}

async fn session_control_stream(
    service: Arc<ApiProxyService>,
    signal: RemoteCallSignal,
) -> Result<RemoteStream, RemoteError> {
    let (tx, rx) = mpsc::unbounded_channel::<ItemResult>();
    let mut projections = serde_json::Map::new();
    if let Some(store) = service.sessions() {
        for session in store.list() {
            projections.insert(
                session.id().to_string(),
                projection_baseline(&service, &session),
            );
        }
    }
    let _ = tx.send(Ok(json!({
        "type": "baseline",
        "value": {"projections": Value::Object(projections)},
    })));
    let ctx = service.host_ctx().clone();
    let mut disposers = Vec::new();
    if let Some(registry) = projections_registry(&service) {
        let tx = tx.clone();
        let listener: dsh_session_projection::ProjectionChangeListener =
            Arc::new(move |session, key, value, seq| {
                let value = rc2_projection_value(key, value.clone());
                let _ = tx.send(Ok(json!({
                    "type": "projection",
                    "sessionId": session.id().to_string(),
                    "seq": seq,
                    "changes": [{"key": key, "val": value}],
                })));
            });
        let disposer = registry.on_changed(&ctx, listener);
        disposers.push(take_disposer(&ctx, disposer));
    }
    let resources = MuxResources::listeners(disposers);
    Ok(channel_stream(rx, signal, resources))
}

async fn session_follow_stream(
    service: Arc<ApiProxyService>,
    args: Value,
    signal: RemoteCallSignal,
) -> Result<RemoteStream, RemoteError> {
    let request = request_field(&args)?;
    let address = request.get("address").cloned().unwrap_or(Value::Null);
    let Some(session_id) = address.get("sessionId").and_then(Value::as_str) else {
        return Err(gateway_arguments_invalid(
            "session/follow",
            "address.sessionId is required",
            Some("request"),
        ));
    };
    let id = dsh_session::session_id(session_id);
    let Some(session) = service.sessions().and_then(|store| store.get(&id)) else {
        return Err(RemoteError::new(
            "session/not-found",
            format!("session {session_id} is not attached"),
            json!({"sessionId": session_id}),
        ));
    };

    let (tx, rx) = mpsc::unbounded_channel::<ItemResult>();
    let ctx = service.host_ctx().clone();
    let target = id.clone();
    let tx_for_listener = tx.clone();
    let disposer = ctx
        .on(
            "session/event",
            Arc::new(move |_dispatch_ctx, args| {
                let tx = tx_for_listener.clone();
                let target = target.clone();
                Box::pin(async move {
                    let session = args
                        .first()
                        .and_then(|value| cordis::downcast::<dsh_session::Session>(value));
                    let event = args
                        .get(1)
                        .and_then(|value| cordis::downcast::<dsh_session::SessionEvent>(value));
                    if let (Some(session), Some(event)) = (session, event) {
                        if session.id() == &target {
                            let event = rc2_wire_event(event);
                            if let Ok(value) = serde_json::to_value(&event) {
                                let _ = tx.send(Ok(json!({"type": "event", "event": value})));
                            }
                        }
                    }
                    None
                })
            }),
            cordis::EventOptions::default().global(true),
        )
        .await;
    let resources = MuxResources::listeners(vec![take_disposer(&ctx, disposer)]);

    let events = session.events();
    let cursor = events
        .last()
        .map(|event| event.seq.get() as i64)
        .unwrap_or(-1);
    let records: Vec<Value> = events
        .iter()
        .map(|event| {
            json!({
                "type": "event",
                "event": serde_json::to_value(rc2_wire_event(event))
                    .unwrap_or(Value::Null),
            })
        })
        .collect();
    let header = serde_json::to_value(session.header()).unwrap_or(Value::Null);
    let snapshot = json!({
        "type": "snapshot",
        "header": header,
        "cursor": cursor,
        "records": records,
        "hasMore": false,
        "projections": projection_baseline(&service, &session),
        "assistantStream": {"revision": 0},
    });

    let tail = channel_stream(rx, signal, resources);
    let filtered = futures::StreamExt::filter_map(tail, move |item| async move {
        if let Ok(value) = &item {
            if value.get("type").and_then(Value::as_str) == Some("event") {
                let seq = value
                    .pointer("/event/seq")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MIN);
                if seq <= cursor {
                    return None;
                }
            }
        }
        Some(item)
    });
    Ok(Box::pin(futures::StreamExt::chain(
        futures::stream::once(async move { Ok(snapshot) }),
        filtered,
    )))
}

fn install_unary_adapters(service: &Arc<ApiProxyService>, registry: &Arc<RemoteServiceRegistry>) {
    // Generic native adapters: every legacy method becomes reachable with
    // the official args envelope and unwraps its single `request` payload.
    for legacy in crate::api::rpc_map::CLIENT_REQUEST_METHODS {
        let Some((namespace, method)) = legacy.split_once('.') else {
            continue;
        };
        let weak = Arc::downgrade(service);
        let endpoint = legacy.replace('.', "/");
        let handler: RemoteHandler = Arc::new(move |args, _signal| {
            let weak = weak.clone();
            let endpoint = endpoint.clone();
            Box::pin(async move {
                let service = upgrade(&weak, &endpoint)?;
                let payload = unwrap_envelope(&args);
                invoke_legacy(&service, legacy, payload).await
            }) as BoxFuture<'static, ItemResult>
        });
        registry.register_native_method(RemoteMethodDescriptor::direct(namespace, method), handler);
    }

    // session/create: legacy payload already matches the official request.
    register_unary(
        registry,
        service,
        "session",
        "create",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                invoke_legacy(&service, "session.create", request).await
            })
        },
    );

    // session/list: legacy rows + rc.2 `agentAvailable` and projections kind.
    register_unary(
        registry,
        service,
        "session",
        "list",
        |service, args, _signal| {
            Box::pin(async move {
                let payload = args
                    .get("_request")
                    .or_else(|| args.get("request"))
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let mut value = invoke_legacy(&service, "session.list", payload).await?;
                let attached: HashSet<String> = service
                    .sessions()
                    .map(|store| {
                        store
                            .list()
                            .iter()
                            .map(|session| session.id().to_string())
                            .collect()
                    })
                    .unwrap_or_default();
                let agents = service.agents();
                if let Some(items) = value.get_mut("items").and_then(Value::as_array_mut) {
                    for item in items {
                        let id = item
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let is_attached = attached.contains(&id);
                        let available = agents.as_ref().is_some_and(|registry| {
                            registry.get(&dsh_session::session_id(id.clone())).is_some()
                        });
                        if let Some(object) = item.as_object_mut() {
                            object.insert("agentAvailable".into(), Value::Bool(available));
                            if let Some(projections) =
                                object.get_mut("projections").and_then(Value::as_object_mut)
                            {
                                projections.insert(
                                    "kind".into(),
                                    Value::String(
                                        if is_attached { "sequenced" } else { "cached" }.into(),
                                    ),
                                );
                                if let Some(values) =
                                    projections.get_mut("values").and_then(Value::as_object_mut)
                                {
                                    rc2_projection_values(values);
                                }
                            }
                        }
                    }
                }
                Ok(value)
            })
        },
    );

    // session/prompt: unwrap request.
    register_unary(
        registry,
        service,
        "session",
        "prompt",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                invoke_legacy(&service, "session.prompt", request).await
            })
        },
    );

    for (endpoint_method, legacy) in [
        ("rename", "session.rename"),
        ("selectModel", "session.selectModel"),
        ("cancel", "session.cancel"),
        ("updateQueue", "session.updateQueue"),
        ("fork", "session.fork"),
    ] {
        register_unary(
            registry,
            service,
            "session",
            endpoint_method,
            move |service, args, _signal| {
                Box::pin(async move {
                    let request = request_field(&args)?;
                    invoke_legacy(&service, legacy, request).await
                })
            },
        );
    }

    // workspace/initializeDefault: first-use default Workspace (or the
    // first existing one). Legacy `workspace.create` owns the durable record.
    register_unary(
        registry,
        service,
        "workspace",
        "initializeDefault",
        |service, _args, _signal| {
            Box::pin(async move {
                let baseline = workspace_baseline(&service);
                if let Some(first) = baseline
                    .get("items")
                    .and_then(Value::as_array)
                    .and_then(|items| items.first())
                {
                    return Ok(json!({"workspace": first}));
                }
                if service
                    .sessions()
                    .is_some_and(|store| !store.list().is_empty())
                {
                    return Ok(Value::Null);
                }
                let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
                let documents = std::process::Command::new("xdg-user-dir")
                    .arg("DOCUMENTS")
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok())
                    .map(|value| value.trim().to_string())
                    .filter(|value| !value.is_empty() && value != &home)
                    .unwrap_or_else(|| format!("{home}/Documents"));
                let directory = format!("{documents}/deepseek-harness/default-workspace");
                std::fs::create_dir_all(&directory)
                    .map_err(|error| gateway_internal(format!("initializeDefault: {error}")))?;
                let value =
                    invoke_legacy(&service, "workspace.create", json!({"path": directory})).await?;
                Ok(json!({"workspace": value.get("workspace").cloned().unwrap_or(Value::Null)}))
            })
        },
    );

    // agentPresets/list + select: rc.2 roster vocabulary over the legacy
    // agentPreset implementation.
    register_unary(
        registry,
        service,
        "agentPresets",
        "list",
        |service, _args, _signal| {
            Box::pin(async move {
                let value = invoke_legacy(&service, "agentPreset.list", json!({})).await?;
                let builtin_order = |id: &str| match id {
                    "standard" => Some(1),
                    "chat" => Some(2),
                    "ptc" => Some(3),
                    "minimal" => Some(4),
                    "cordis" => Some(5),
                    _ => None,
                };
                let presets: Vec<Value> = value
                    .get("presets")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|row| {
                        let id = row.get("id").and_then(Value::as_str).unwrap_or_default();
                        if let Some(order) = builtin_order(id) {
                            return json!({
                                "id": id,
                                "order": order,
                                "isDefault": row.get("isDefault").cloned().unwrap_or(json!(false)),
                            });
                        }
                        let mut out = json!({
                            "id": id,
                            "order": row.get("order").cloned().unwrap_or(Value::Null),
                            "isDefault": row.get("isDefault").cloned().unwrap_or(json!(false)),
                            "source": row.get("trust").cloned().unwrap_or_else(|| json!("user")),
                        });
                        if let Some(name) = row.get("name").cloned().filter(|v| !v.is_null()) {
                            out["name"] = name;
                        }
                        if let Some(description) = row.get("description").cloned().filter(|v| !v.is_null()) {
                            out["description"] = description;
                        }
                        out
                    })
                    .collect();
                Ok(json!({"presets": presets}))
            })
        },
    );
    // agentPresets/composed + label: the preset a live Session's Agent is
    // composed under and its display metadata.
    register_unary(
        registry,
        service,
        "agentPresets",
        "composed",
        |service, args, _signal| {
            Box::pin(async move {
                let Some(agent_id) = args.get("agentId").and_then(Value::as_str) else {
                    return Err(gateway_arguments_invalid(
                        "agentPresets/composed",
                        "agentId is required",
                        Some("agentId"),
                    ));
                };
                let id = dsh_session::session_id(agent_id);
                let preset = service
                    .sessions()
                    .and_then(|store| store.get(&id))
                    .and_then(|session| session.header().agent_preset.clone());
                Ok(preset.map(Value::String).unwrap_or(Value::Null))
            })
        },
    );
    register_unary(
        registry,
        service,
        "agentPresets",
        "label",
        |service, args, _signal| {
            Box::pin(async move {
                let Some(agent_id) = args.get("agentId").and_then(Value::as_str) else {
                    return Err(gateway_arguments_invalid(
                        "agentPresets/label",
                        "agentId is required",
                        Some("agentId"),
                    ));
                };
                let id = dsh_session::session_id(agent_id);
                let Some(preset) = service
                    .sessions()
                    .and_then(|store| store.get(&id))
                    .and_then(|session| session.header().agent_preset.clone())
                else {
                    return Ok(Value::Null);
                };
                let listed = invoke_legacy(&service, "agentPreset.list", json!({})).await?;
                let row = listed
                    .get("presets")
                    .and_then(Value::as_array)
                    .and_then(|rows| {
                        rows.iter().find(|row| {
                            row.get("id").and_then(Value::as_str) == Some(preset.as_str())
                        })
                    })
                    .cloned();
                Ok(row
                    .map(|row| {
                        let mut label = json!({"id": preset});
                        if let Some(name) = row.get("name").cloned().filter(|v| !v.is_null()) {
                            label["name"] = name;
                        }
                        if let Some(description) =
                            row.get("description").cloned().filter(|v| !v.is_null())
                        {
                            label["description"] = description;
                        }
                        label
                    })
                    .unwrap_or_else(|| json!({"id": preset})))
            })
        },
    );
    register_unary(
        registry,
        service,
        "agentPresets",
        "select",
        |service, args, _signal| {
            Box::pin(async move {
                let agent_id = args.get("agentId").and_then(Value::as_str).ok_or_else(|| {
                    gateway_arguments_invalid(
                        "agentPresets/select",
                        "agentId is required",
                        Some("agentId"),
                    )
                })?;
                let agent_preset =
                    args.get("agentPreset")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            gateway_arguments_invalid(
                                "agentPresets/select",
                                "agentPreset is required",
                                Some("agentPreset"),
                            )
                        })?;
                let value = invoke_legacy(
                    &service,
                    "agentPreset.select",
                    json!({"sessionId": agent_id, "agentPreset": agent_preset}),
                )
                .await?;
                Ok(value
                    .get("agentPreset")
                    .cloned()
                    .unwrap_or_else(|| json!(agent_preset)))
            })
        },
    );

    // skills/list: rc.2 plural endpoint over the legacy skill.list payload.
    register_unary(
        registry,
        service,
        "skills",
        "list",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                invoke_legacy(&service, "skill.list", request).await
            })
        },
    );

    // permissionPresets/catalog: names equal values so the rc.2 client
    // localizes built-in preset names; descriptions are owned by the client.
    register_unary(
        registry,
        service,
        "permissionPresets",
        "catalog",
        |_service, _args, _signal| {
            Box::pin(async move {
                Ok(json!({
                    "options": [
                        {"value": "read-only", "name": "read-only"},
                        {"value": "workspace-write", "name": "workspace-write"},
                        {"value": "danger-full-access", "name": "danger-full-access"},
                    ],
                    "defaultOptions": [
                        {"value": "read-only", "name": "read-only"},
                        {"value": "workspace-write", "name": "workspace-write"},
                        {"value": "danger-full-access", "name": "danger-full-access"},
                    ],
                    "defaultPreset": "workspace-write",
                }))
            })
        },
    );

    // web/listProviders: official rc.2 provider catalog (search + fetch).
    register_unary(
        registry,
        service,
        "web",
        "listProviders",
        |_service, _args, _signal| {
            Box::pin(async move {
                Ok(serde_json::from_str::<Value>(include_str!("official_web_providers.json"))
                    .unwrap_or_else(|_| json!({"search": [], "fetch": []})))
            })
        },
    );

    // remoteConnection/* and deviceHub/*: bridge to the host's real remote
    // connection / browser session state (registered after web server setup).
    let remote_ops = |service: &ApiProxyService| -> Result<Arc<dyn crate::remote_bridge::RemoteConnectionOps>, RemoteError> {
        service
            .remote_connection_ops()
            .ok_or_else(|| gateway_internal("remoteConnection: bridge is not installed"))
    };
    register_unary(
        registry,
        service,
        "remoteConnection",
        "status",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let ticket = args.get("id").and_then(Value::as_str);
                Ok(ops.status(ticket))
            })
        },
    );
    register_unary(
        registry,
        service,
        "remoteConnection",
        "create",
        move |service, _args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                ops.create_ticket().map_err(gateway_internal)
            })
        },
    );
    register_unary(
        registry,
        service,
        "remoteConnection",
        "cancel",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("remoteConnection/cancel", "id is required", Some("id")))?;
                let value = ops.cancel_ticket(id);
                Ok(value.get("ticket").cloned().unwrap_or(value))
            })
        },
    );
    register_unary(
        registry,
        service,
        "remoteConnection",
        "loginUrl",
        move |service, _args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                Ok(Value::String(ops.login_url().map_err(gateway_internal)?))
            })
        },
    );
    register_unary(
        registry,
        service,
        "remoteConnection",
        "pairingRequests",
        move |service, _args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                Ok(ops.pairing_requests())
            })
        },
    );
    register_unary(
        registry,
        service,
        "remoteConnection",
        "decidePairing",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let id = args
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("remoteConnection/decidePairing", "id is required", Some("id")))?;
                let decision = args
                    .get("decision")
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("remoteConnection/decidePairing", "decision is required", Some("decision")))?;
                Ok(ops.decide_pairing(id, decision))
            })
        },
    );
    register_unary(
        registry,
        service,
        "deviceHub",
        "list",
        move |service, _args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let mut value = ops.devices();
                if let Some(object) = value.as_object_mut() {
                    object.insert("hostId".into(), Value::String(ops.host_id()));
                }
                Ok(value)
            })
        },
    );
    register_unary(
        registry,
        service,
        "deviceHub",
        "requestLogout",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let device_id = args
                    .get("deviceId")
                    .or_else(|| args.get("id"))
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("deviceHub/requestLogout", "deviceId is required", Some("deviceId")))?;
                let current = args.get("currentDeviceId").and_then(Value::as_str);
                ops.request_logout(device_id, current).map_err(gateway_internal)
            })
        },
    );
    register_unary(
        registry,
        service,
        "deviceHub",
        "reportBrowserDetails",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let details = args.get("details").unwrap_or(&args);
                ops.report_browser_details(details);
                Ok(Value::Null)
            })
        },
    );
    register_unary(
        registry,
        service,
        "deviceHub",
        "reportRecognition",
        move |service, args, _signal| {
            Box::pin(async move {
                let ops = remote_ops(&service)?;
                let source = args.get("source").and_then(Value::as_str).unwrap_or("");
                let evidence = args.get("evidence").cloned().unwrap_or(Value::Null);
                ops.report_recognition(source, &evidence);
                Ok(Value::Null)
            })
        },
    );

    // dynamicCordisRunner: the dynamic-package panel is not hosted here;
    // answer empty inventory and accept inspect manifests.
    register_unary(
        registry,
        service,
        "dynamicCordisRunner",
        "inventory",
        |_service, _args, _signal| Box::pin(async move { Ok(json!([])) }),
    );
    register_unary(
        registry,
        service,
        "dynamicCordisRunner",
        "syncInspectManifest",
        |_service, _args, _signal| Box::pin(async move { Ok(Value::Null) }),
    );

    // llm/listProviders + llm/listConfigurableProviders: rc.2 model settings
    // reads these directly (Rust legacy names were llm.providers / models.*).
    register_unary(
        registry,
        service,
        "llm",
        "listProviders",
        |_service, _args, _signal| {
            Box::pin(async move {
                Ok(serde_json::from_str::<Value>(include_str!("official_llm_providers.json"))
                    .unwrap_or_else(|_| json!([])))
            })
        },
    );
    register_unary(
        registry,
        service,
        "llm",
        "listConfigurableProviders",
        |_service, _args, _signal| {
            Box::pin(async move {
                Ok(serde_json::from_str::<Value>(include_str!(
                    "official_llm_configurable_providers.json"
                ))
                .unwrap_or_else(|_| json!([])))
            })
        },
    );

    // credentials/describe: official rc.2 returns the bare map keyed by
    // credential reference; the legacy Rust contract wrapped it in
    // `{credentials: ...}`.
    register_unary(
        registry,
        service,
        "credentials",
        "describe",
        |service, args, _signal| {
            Box::pin(async move {
                let payload = unwrap_envelope(&args);
                let value = invoke_legacy(&service, "credentials.describe", payload).await?;
                Ok(value.get("credentials").cloned().unwrap_or(value))
            })
        },
    );

    // models/catalog: official rc.2 exposes only the session-title auxiliary
    // slot (the older Rust catalog also listed translation/report/review).
    register_unary(
        registry,
        service,
        "models",
        "catalog",
        |service, args, _signal| {
            Box::pin(async move {
                let payload = unwrap_envelope(&args);
                let mut value = invoke_legacy(&service, "models.catalog", payload).await?;
                if let Some(slots) = value.get_mut("auxiliarySlots").and_then(Value::as_array_mut) {
                    slots.retain(|slot| slot.get("id").and_then(Value::as_str) == Some("session-title"));
                    for slot in slots.iter_mut() {
                        if let Some(object) = slot.as_object_mut() {
                            object.insert(
                                "label".into(),
                                json!({
                                    "en": "Session titles",
                                    "zh": "会话标题",
                                    "ja": "セッションのタイトル",
                                    "de": "Sitzungstitel",
                                    "es": "Títulos de sesión",
                                    "fr": "Titres de session",
                                    "pt": "Títulos de sessão",
                                    "ru": "Названия сессий"
                                }),
                            );
                            object.insert("notice".into(), Value::String("sessionLog".into()));
                            object.insert("defaultModel".into(), Value::String("auxiliary".into()));
                            object.insert("defaultEffort".into(), Value::String("lowest".into()));
                            object.insert(
                                "settingsNs".into(),
                                Value::String("auxiliary-model-session-title".into()),
                            );
                        }
                    }
                }
                Ok(value)
            })
        },
    );

    // directoryPicker/list + createDirectory: rc.2 workspace picker RPC names
    // over the existing host directory listing/creation implementations.
    register_unary(
        registry,
        service,
        "directoryPicker",
        "list",
        |service, args, _signal| {
            Box::pin(async move {
                let path = args.get("path").and_then(Value::as_str);
                let payload = match path {
                    Some(path) => json!({"path": path}),
                    None => json!({}),
                };
                invoke_legacy(&service, "host.listDirectory", payload).await
            })
        },
    );
    register_unary(
        registry,
        service,
        "directoryPicker",
        "createDirectory",
        |service, args, _signal| {
            Box::pin(async move {
                let path = args
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("directoryPicker/createDirectory", "path is required", Some("path")))?;
                let name = args
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| gateway_arguments_invalid("directoryPicker/createDirectory", "name is required", Some("name")))?;
                let value = invoke_legacy(
                    &service,
                    "host.createDirectory",
                    json!({"path": path, "name": name}),
                )
                .await?;
                Ok(value.get("path").cloned().unwrap_or(value))
            })
        },
    );

    // productAnalytics/report: accepted best-effort telemetry call.
    register_unary(
        registry,
        service,
        "productAnalytics",
        "report",
        |_service, _args, _signal| Box::pin(async move { Ok(Value::Null) }),
    );

    // session/projections: one consistent projection cut.
    register_unary(
        registry,
        service,
        "session",
        "projections",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                let Some(session_id) = request.get("sessionId").and_then(Value::as_str) else {
                    return Err(gateway_arguments_invalid(
                        "session/projections",
                        "sessionId is required",
                        Some("request"),
                    ));
                };
                let id = dsh_session::session_id(session_id);
                let Some(session) = service.sessions().and_then(|store| store.get(&id)) else {
                    return Ok(Value::Null);
                };
                let Some(registry) = projections_registry(&service) else {
                    return Ok(Value::Null);
                };
                let snapshot = registry
                    .try_snapshot(&session)
                    .map_err(|error| gateway_internal(format!("session/projections: {error}")))?;
                let mut values = snapshot.values;
                rc2_projection_values(&mut values);
                Ok(json!({
                    "kind": "sequenced",
                    "asOfSeq": snapshot.as_of_seq,
                    "values": Value::Object(values),
                }))
            })
        },
    );

    // session/state: passive live state snapshot.
    register_unary(
        registry,
        service,
        "session",
        "state",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                let Some(session_id) = request.get("sessionId").and_then(Value::as_str) else {
                    return Err(gateway_arguments_invalid(
                        "session/state",
                        "sessionId is required",
                        Some("request"),
                    ));
                };
                let id = dsh_session::session_id(session_id);
                let session = service.sessions().and_then(|store| store.get(&id));
                let attached = session.is_some();
                let running = service
                    .agents()
                    .and_then(|agents| agents.get(&id))
                    .is_some_and(|agent| agent.status() == dsh_agent::AgentStatus::Running);
                let cursor = session
                    .map(|session| session.seq().get() as i64 - 1)
                    .unwrap_or(-1);
                Ok(json!({
                    "cursor": cursor,
                    "active": attached,
                    "running": running,
                    "queue": if attached { json!([]) } else { Value::Null },
                    "pendingInput": [],
                }))
            })
        },
    );

    // session/events: backward history page of durable wire events.
    register_unary(
        registry,
        service,
        "session",
        "events",
        |service, args, _signal| {
            Box::pin(async move {
                let request = request_field(&args)?;
                let address = request.get("address").cloned().unwrap_or(Value::Null);
                let Some(session_id) = address.get("sessionId").and_then(Value::as_str) else {
                    return Err(gateway_arguments_invalid(
                        "session/events",
                        "address.sessionId is required",
                        Some("request"),
                    ));
                };
                let id = dsh_session::session_id(session_id);
                let Some(session) = service.sessions().and_then(|store| store.get(&id)) else {
                    return Ok(json!({"records": [], "hasMore": false, "cursor": -1}));
                };
                let events = session.events();
                let through = request
                    .get("throughSeq")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX);
                let before = request
                    .get("beforeSeq")
                    .and_then(Value::as_i64)
                    .unwrap_or(i64::MAX);
                let max_messages = request
                    .get("maxMessages")
                    .and_then(Value::as_u64)
                    .unwrap_or(100)
                    .max(1) as usize;
                let mut selected: Vec<&dsh_session::SessionEvent> = events
                    .iter()
                    .filter(|event| {
                        let seq = event.seq.get() as i64;
                        seq <= through && seq < before
                    })
                    .collect();
                let total = selected.len();
                if total > max_messages {
                    selected = selected.split_off(total - max_messages);
                }
                let records: Vec<Value> = selected
                    .iter()
                    .map(|event| {
                        json!({
                            "type": "event",
                            "event": serde_json::to_value(rc2_wire_event(event))
                                .unwrap_or(Value::Null),
                        })
                    })
                    .collect();
                let cursor = selected
                    .last()
                    .map(|event| event.seq.get() as i64)
                    .unwrap_or(-1);
                Ok(json!({
                    "records": records,
                    "hasMore": total > selected.len(),
                    "cursor": cursor,
                }))
            })
        },
    );
}

fn register_unary<F>(
    registry: &Arc<RemoteServiceRegistry>,
    service: &Arc<ApiProxyService>,
    namespace: &str,
    method: &str,
    handler: F,
) where
    F: Fn(Arc<ApiProxyService>, Value, RemoteCallSignal) -> BoxFuture<'static, ItemResult>
        + Send
        + Sync
        + 'static,
{
    let weak = Arc::downgrade(service);
    let endpoint = format!("{namespace}/{method}");
    let handler = Arc::new(handler);
    let remote: RemoteHandler = Arc::new(move |args, signal| {
        let weak = weak.clone();
        let handler = handler.clone();
        let endpoint = endpoint.clone();
        Box::pin(async move {
            let service = upgrade(&weak, &endpoint)?;
            handler(service, args, signal).await
        })
    });
    registry.register_native_method(RemoteMethodDescriptor::direct(namespace, method), remote);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rc2_projection_value_wraps_bare_model_selection() {
        let wrapped = rc2_projection_value("modelSelection", Value::Null);
        assert_eq!(wrapped, json!({"lastUsed": null, "next": null}));
        let selection = json!({"provider": "deepseek-official", "model": "deepseek-v4"});
        let wrapped = rc2_projection_value("modelSelection", selection.clone());
        assert_eq!(wrapped, json!({"lastUsed": selection, "next": selection}));
        // Already wire-shaped values are not wrapped twice.
        assert_eq!(
            rc2_projection_value("modelSelection", wrapped.clone()),
            wrapped
        );
        // Other projections pass through unchanged.
        assert_eq!(rc2_projection_value("title", json!("hi")), json!("hi"));
    }

    #[test]
    fn rc2_wire_event_strips_assistant_source_provenance_and_adds_stream() {
        let event: dsh_session::SessionEvent = serde_json::from_value(json!({
            "type": "assistant/message",
            "seq": 5,
            "time": 1,
            "sourceEventSeqs": [1, 2],
            "data": {"turn": 1, "step": 1, "message": {"id": "m1", "role": "assistant", "content": [{"type": "text", "text": "ok"}]}},
        }))
        .expect("event");
        let wire = rc2_wire_event(&event);
        assert_eq!(wire.source_event_seqs, None);
        assert_eq!(wire.data["stream"], json!([]));
        assert_eq!(wire.data["message"]["content"][0]["text"], "ok");
        // The original log event is not mutated.
        assert_eq!(event.source_event_seqs, Some(vec![1, 2]));
    }

    #[test]
    fn request_field_requires_object_request() {
        assert!(request_field(&json!({})).is_err());
        assert_eq!(
            request_field(&json!({"request": {"sessionId": "s"}})).unwrap()["sessionId"],
            "s"
        );
        assert!(request_field(&json!({"_request": {}})).is_err());
    }
}
