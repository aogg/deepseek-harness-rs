//! 持久化 append 提交路径 golden（性能优化 #2 回归钉）。
//!
//! coordinator::append 原实现做 to_value → snapshot 深拷贝 → from_value
//! 三重 JSON 往返；改为在类型化事件上原地校验后，钉住两类零改契约：
//! 1. 盘上事件行与输入事件的直接序列化逐字节一致（round-trip：写侧不再
//!    经过 Value 树重建，读回事件与输入 deep-equal）；
//! 2. 非 JSON 数据（-0）批次拒绝文案逐字节不变，且失败批次不落盘。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use cordis::Context;
use dsh_session::{SessionEvent, SessionHeader, SessionStore};
use dsh_session_persistence::SessionPersistenceApi;
use dsh_session_persistence_jsonl::{
    JsonlCompression, JsonlConfig, JsonlSessionPersistence, log_path,
};
use serde_json::{Value, json};

fn root(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("session-append-golden-{name}-{}", uuid::Uuid::new_v4()))
}

async fn close(ctx: &Context) {
    // Root fibers are permanent; drain their owned effects as plugin unload
    // does, rather than calling the child-fiber-only dispose entry point.
    for disposer in ctx.fiber.disposables.clear() {
        disposer().await;
    }
}

fn backend(root: &Path, compression: JsonlCompression) -> (Context, Arc<JsonlSessionPersistence>) {
    let ctx = Context::root();
    SessionStore::install(&ctx);
    let persistence = JsonlSessionPersistence::install(
        &ctx,
        JsonlConfig {
            root: root.to_string_lossy().into_owned(),
            pack_chunks: false,
            compression,
            ..Default::default()
        },
    )
    .unwrap();
    (ctx, persistence)
}

fn header(id: &str) -> SessionHeader {
    serde_json::from_value(
        json!({"version":4,"id":id,"createdAt":1700000000000i64,"isSeeded":false,"delegationDepth":0}),
    )
    .unwrap()
}

fn event(seq: u64, type_: &str, data: Value) -> SessionEvent {
    serde_json::from_value(json!({
        "seq": seq, "time": 1700000000000i64, "type": type_, "data": data,
    }))
    .unwrap()
}

fn sample_events() -> Vec<SessionEvent> {
    vec![
        event(0, "turn/start", json!({"turn": 1})),
        event(
            1,
            "feedback/record",
            json!({
                "text": "héllo→世界",
                "big": 18446744073709551615u64,
                "float": 0.15625,
                "nested": {"path": [1, 2, {"b": null}], "flag": false, "empty": {}},
            }),
        ),
        event(
            2,
            "turn/end",
            json!({"turn": 1, "reason": {"kind": "completed"}}),
        ),
    ]
}

#[tokio::test]
async fn append_batch_persists_lines_identical_to_input_serialization() {
    for compression in [JsonlCompression::None, JsonlCompression::Zstd] {
        let root = root("roundtrip");
        let (ctx, backend) = backend(&root, compression);
        let meta = header("append-golden");
        let path = log_path(&root.to_string_lossy(), None, &meta.id, compression);
        backend.create(meta.clone(), None).await.unwrap();

        let events = sample_events();
        backend.append(&meta.id, &events).await.unwrap();

        // 盘上（解码后）事件行逐字节 == 输入事件的直接序列化。
        let artifact = backend.read_raw(&meta.id).await.unwrap().unwrap();
        let lines: Vec<&str> = artifact.content.split('\n').collect();
        let body = &lines[1..lines.len() - 1];
        assert_eq!(
            body.len(),
            events.len(),
            "exactly one persisted line per event: {body:?}"
        );
        for (line, expected) in body.iter().zip(&events) {
            assert_eq!(line, &serde_json::to_string(expected).unwrap());
        }
        // 原始文件字节在无后续写入时保持稳定。
        let before = std::fs::read(&path).unwrap();
        let inspected = backend.inspect(&meta.id).await.unwrap();
        assert_eq!(inspected.events, events);
        assert_eq!(std::fs::read(&path).unwrap(), before);

        close(&ctx).await;
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn append_batch_rejects_negative_zero_with_stable_message_and_no_write() {
    let root = root("negzero");
    let (ctx, backend) = backend(&root, JsonlCompression::None);
    let meta = header("append-golden");
    let path = log_path(
        &root.to_string_lossy(),
        None,
        &meta.id,
        JsonlCompression::None,
    );
    backend.create(meta.clone(), None).await.unwrap();

    let mut events = vec![event(0, "turn/start", json!({"turn": 1}))];
    events.push(event(
        1,
        "feedback/record",
        json!({"v": serde_json::Number::from_f64(-0.0).unwrap()}),
    ));
    let error = backend
        .append(&meta.id, &events)
        .await
        .expect_err("negative zero batch must be rejected");
    assert_eq!(
        error,
        "session event batch is not losslessly JSON-serializable because it contains non-JSON-serializable data"
    );
    // 校验失败发生在任何落盘之前。
    assert!(!path.exists(), "rejected batch must not touch the log");

    close(&ctx).await;
    std::fs::remove_dir_all(root).unwrap();
}
