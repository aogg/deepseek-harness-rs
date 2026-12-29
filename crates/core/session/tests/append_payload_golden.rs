//! Append-path payload golden（性能优化 #2 回归钉）。
//!
//! append_core 改为原地校验 + 消费调用方 data（消除 snapshot 深拷贝）后，
//! 钉住四类零改契约：
//! 1. append 产生的事件 JSON 与直接序列化等价（data/surfaceOp/sourceEventSeqs
//!    原样保留，信封与持久化编码一致）；
//! 2. 非 JSON 数据（-0）拒绝文案逐字节不变，且失败不推进 seq；
//! 3. message 形状 / 旧 request-header 校验文案逐字节不变；
//! 4. emit 分支监听者收到的事件值与 append 返回值 deep-equal（契约：
//!    `downcast::<SessionEvent>` 的载荷语义守恒）。

use std::sync::Arc;

use parking_lot::Mutex;

use cordis::{Context, EventOptions, Listener, downcast};
use dsh_session::{
    CreateSessionOptions, Session, SessionEvent, SessionSeq, SessionStore, SurfaceIntent,
    SurfaceOp, session_id, turn_start_data,
};

fn message_data() -> serde_json::Value {
    // user/message 的 data 就是 message 对象本身（TS 形状）。
    serde_json::json!({
        "id": "golden-message",
        "role": "user",
        "source": {"kind": "user"},
        "content": [{"type": "text", "text": "héllo→世界"}],
    })
}

fn seq(value: u64) -> SessionSeq {
    SessionSeq::new(value).unwrap()
}

#[test]
fn append_event_json_matches_direct_serialization() {
    let session = Session::create(session_id("append-golden"), None, None, None).unwrap();
    let data = serde_json::json!({
        "nested": {"path": [1, 2, 3], "unicode": "héllo→世界", "flag": false},
        "big": 18446744073709551615u64,
        "float": 0.15625,
        "empty": {},
        "null": null,
    });
    let appended = session.append("turn/start", data.clone(), None).unwrap();
    assert_eq!(appended.data, data);
    assert_eq!(appended.seq, seq(0));
    let golden = serde_json::json!({
        "type": "turn/start",
        "seq": 0,
        "time": appended.time,
        "data": data,
    });
    assert_eq!(serde_json::to_value(&appended).unwrap(), golden);
    // 持久化信封编码路径（into_json_value）与 derive 序列化同构。
    assert_eq!(appended.clone().into_json_value(), golden);
}

#[test]
fn append_preserves_surface_intent_payload() {
    let session = Session::create(session_id("surface-golden"), None, None, None).unwrap();
    session
        .append("turn/start", turn_start_data(1), None)
        .unwrap();
    let intent = SurfaceIntent {
        surface_op: SurfaceOp::Append,
        source_event_seqs: Some(vec![0]),
    };
    let appended = session
        .append("user/message", message_data(), Some(intent))
        .unwrap();
    assert_eq!(appended.surface_op, Some(SurfaceOp::Append));
    assert_eq!(appended.source_event_seqs, Some(vec![0]));
    let golden = serde_json::json!({
        "type": "user/message",
        "seq": 1,
        "time": appended.time,
        "data": message_data(),
        "surfaceOp": "append",
        "sourceEventSeqs": [0],
    });
    assert_eq!(serde_json::to_value(&appended).unwrap(), golden);
}

#[test]
fn append_rejects_negative_zero_with_stable_message() {
    let session = Session::create(session_id("neg-zero"), None, None, None).unwrap();
    let data = serde_json::json!({"v": serde_json::Number::from_f64(-0.0).unwrap()});
    let error = session
        .append("turn/start", data, None)
        .expect_err("negative zero must be rejected");
    assert_eq!(
        error,
        "session event \"turn/start\" carries non-JSON-serializable data"
    );
    // 拒绝不推进 seq：下一次合法 append 仍从 0 开始。
    let next = session
        .append("turn/start", turn_start_data(1), None)
        .unwrap();
    assert_eq!(next.seq, seq(0));
}

#[test]
fn append_shape_error_messages_stay_verbatim() {
    let session = Session::create(session_id("shape-golden"), None, None, None).unwrap();
    let missing = session
        .append(
            "user/message",
            serde_json::json!({"not": "a message"}),
            None,
        )
        .expect_err("message shape must be enforced");
    assert_eq!(
        missing,
        "session event \"user/message\" lacks an identified message"
    );
    let legacy_delta = session
        .append("request/header-delta", serde_json::json!({}), None)
        .expect_err("legacy delta codec must be refused");
    assert_eq!(
        legacy_delta,
        "session event \"request/header-delta\" uses unsupported legacy request/header-delta format"
    );
}

#[tokio::test]
async fn emit_dispatch_hands_listeners_the_appended_event_value() {
    let ctx = Context::root();
    let store = SessionStore::install(&ctx);
    let seen: Arc<Mutex<Vec<(String, SessionEvent)>>> = Arc::default();
    let sink = Arc::clone(&seen);
    let listener: Arc<Listener> = Arc::new(move |_listener_ctx, args| {
        let session = downcast::<Session>(&args[0]).expect("session arg").clone();
        let event = downcast::<SessionEvent>(&args[1])
            .expect("event arg")
            .clone();
        let sink = Arc::clone(&sink);
        Box::pin(async move {
            sink.lock()
                .push((session.id().as_str().to_string(), event));
            None
        })
    });
    let _registered = ctx.events.register(
        &ctx,
        "append-golden: session/event",
        "session/event",
        listener,
        &EventOptions::default().global(true),
    );
    let session = store
        .prepare(
            Some(session_id("emit-golden")),
            Some(CreateSessionOptions::default()),
        )
        .unwrap();
    let _detach = store.enter(&session).unwrap();
    let data = turn_start_data(7);
    let appended = session.append("turn/start", data.clone(), None).unwrap();
    assert_eq!(appended.data, data);

    let events = seen.lock().clone();
    assert_eq!(events.len(), 1, "exactly one dispatch for one append");
    assert_eq!(events[0].0, "emit-golden");
    assert_eq!(events[0].1, appended);
    // state 前缀里的事件与监听者收到的一致（同一逻辑值，三份去向守恒）。
    assert_eq!(session.event_at(seq(0)), Some(appended.clone()));
}
