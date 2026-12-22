use super::*;
use cordis::{BoxFuture, Context};
use dsh_agent::{AgentCancelCause, AgentOptions, AgentStatus, CancelOptions, Inbox, InboxTarget};
use dsh_scope::ScopeKey;
use dsh_session::{
    Session, SessionEvent, SessionHeader, SessionSeq, SessionStore, SurfaceIntent, SurfaceOp,
    session_id,
};
use dsh_session_query::SurfaceEvent;

struct FixtureAgent {
    ctx: Context,
    session: Session,
    inbox: Inbox,
    key: ScopeKey,
    options: AgentOptions,
}
impl Agent for FixtureAgent {
    fn id(&self) -> &SessionId {
        self.session.id()
    }
    fn options(&self) -> &AgentOptions {
        &self.options
    }
    fn session(&self) -> &Session {
        &self.session
    }
    fn inbox(&self) -> &Inbox {
        &self.inbox
    }
    fn status(&self) -> AgentStatus {
        AgentStatus::Idle
    }
    fn ctx(&self) -> &Context {
        &self.ctx
    }
    fn scope_key(&self) -> &ScopeKey {
        &self.key
    }
    fn cancel(&self, _: AgentCancelCause, _: Option<&CancelOptions>) {}
    fn when_idle(&self) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }
    fn run_maintenance(
        &self,
        task: Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>,
    ) -> BoxFuture<'static, ()> {
        task()
    }
    fn send(&self, _: UserMessage, _: InboxTarget, _: bool) {}
    fn followup(&self, _: UserMessage) {}
    fn steer(&self, _: UserMessage) {}
    fn inject(&self, _: UserMessage) {}
}
fn append(session: &Session, text: &str) {
    let message = create_user_message(
        vec![ContentBlock::Text { text: text.into() }],
        MessageSource::User {
            rpc_id: None,
            client_time_zone: None,
        },
    );
    session
        .append(
            "user/message",
            serde_json::to_value(message).unwrap(),
            Some(SurfaceIntent {
                surface_op: SurfaceOp::Append,
                source_event_seqs: None,
            }),
        )
        .unwrap();
}
async fn setup() -> (Context, Session, Arc<dyn Agent>, Arc<SessionQueryEngine>) {
    let ctx = Context::root();
    let sessions = SessionStore::install(&ctx);
    let source = sessions
        .create(&ctx, Some(session_id("source")), None)
        .await
        .unwrap();
    let target = sessions
        .create(&ctx, Some(session_id("recipient")), None)
        .await
        .unwrap();
    let inbox = Inbox::new(&target, Default::default()).unwrap();
    let agent: Arc<dyn Agent> = Arc::new(FixtureAgent {
        ctx: ctx.clone(),
        session: target,
        inbox,
        key: ScopeKey::new(),
        options: Default::default(),
    });
    let query = SessionQueryEngine::build(&ctx, &Default::default(), None).unwrap();
    (ctx, source, agent, query)
}
fn reference(source: &Session) -> Vec<SessionReferenceInput> {
    vec![SessionReferenceInput {
        session_id: source.id().clone(),
        label: Some("中文引用".into()),
    }]
}
fn reference_json(prepared: PreparedReferencedMessage) -> serde_json::Value {
    let message = prepared.additional_context.unwrap();
    let ContentBlock::Text { text } = &message.content[0] else {
        panic!("text")
    };
    serde_json::from_str(
        text.strip_prefix(PROMPT_PREFIX)
            .unwrap()
            .strip_suffix(PROMPT_SUFFIX)
            .unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn truncated_unicode_reference_has_immutable_readable_snapshot() {
    let (ctx, source, agent, query) = setup().await;
    let root = std::env::temp_dir().join(format!("dsh-reference-中文-{}", std::process::id()));
    let store = dsh_spill_local::LocalSpillStore::install(
        &ctx,
        dsh_spill_local::Config {
            root: Some(root.to_string_lossy().into()),
        },
    )
    .unwrap();
    append(&source, "hidden_fact=钢琴最终速度是123");
    for i in 0..10_000 {
        append(&source, &format!("{i}: {}", "长会话<背景>".repeat(8)));
    }
    let resolver = SessionReferenceResolver::build(
        query.clone(),
        &Config {
            max_reference_bytes: Some(4096),
            ..Default::default()
        },
    )
    .unwrap();
    let start = std::time::Instant::now();
    let value = reference_json(
        resolver
            .prepare(&agent, &[], &reference(&source), None)
            .await
            .unwrap(),
    );
    eprintln!(
        "10k reference preparation: {}ms",
        start.elapsed().as_millis()
    );
    assert_eq!(value[0]["fullSnapshot"]["status"], "saved");
    assert!(value[0]["retention"]["omitted_messages"].as_u64().unwrap() > 0);
    let locator = value[0]["fullSnapshot"]["locator"].as_str().unwrap();
    assert!(std::path::Path::new(locator).starts_with(store.root()));
    let full = std::fs::read_to_string(locator).unwrap();
    assert!(full.contains("钢琴最终速度是123"));
    let full_value: serde_json::Value = serde_json::from_str(&full).unwrap();
    assert_eq!(
        full_value["capturedThroughSeq"],
        value[0]["capturedThroughSeq"]
    );
    append(&source, "a later message must not enter the saved snapshot");
    assert_eq!(std::fs::read_to_string(locator).unwrap(), full);
    assert!(!full.contains("a later message"));
    let _ = std::fs::remove_file(locator);
    if let Some(parent) = std::path::Path::new(locator).parent() {
        let _ = std::fs::remove_dir(parent);
    }
    let _ = std::fs::remove_dir(root);
}

#[tokio::test]
async fn unavailable_storage_and_small_references_have_honest_metadata() {
    let (_ctx, source, agent, query) = setup().await;
    append(&source, &"超长行".repeat(10_000));
    let resolver = SessionReferenceResolver::build(
        query,
        &Config {
            max_reference_bytes: Some(4096),
            ..Default::default()
        },
    )
    .unwrap();
    let value = reference_json(
        resolver
            .prepare(&agent, &[], &reference(&source), None)
            .await
            .unwrap(),
    );
    assert_eq!(value[0]["fullSnapshot"]["status"], "unavailable");
    assert!(value[0]["fullSnapshot"].get("locator").is_none());
    let snapshot = resolver.query.read_surface(source.id()).await.unwrap();
    assert_eq!(
        full_projection_text(&snapshot, "long", 1024).unwrap_err(),
        "snapshot exceeds storage limit"
    );
    let (_ctx, short, agent, query) = setup().await;
    append(&short, "short context");
    let resolver = SessionReferenceResolver::build(query, &Default::default()).unwrap();
    let value = reference_json(
        resolver
            .prepare(&agent, &[], &reference(&short), None)
            .await
            .unwrap(),
    );
    assert_eq!(value[0]["fullSnapshot"]["status"], "not-needed");
}

#[test]
fn request_budget_tracks_context_capacity_and_current_input() {
    assert!(
        reference_request_budget(Some(128_000), 0) < reference_request_budget(Some(1_000_000), 0)
    );
    assert_eq!(
        reference_request_budget(None, 0),
        DEFAULT_MAX_REFERENCE_BYTES
    );
    assert!(
        reference_request_budget(Some(128_000), 10_000)
            < reference_request_budget(Some(128_000), 0)
    );
}

// ---------------------------------------------------------------------------
// 截断循环线性化（性能优化 #11）的 golden / 复杂度 / 边界测试。
// ---------------------------------------------------------------------------

/// Build a surface snapshot whose projected conversation is exactly `items`:
/// each entry is `(checkpoint, text)`; `checkpoint` marks a `compact` plugin
/// message (survives the drop pass), otherwise a plain user message. Empty
/// texts are dropped by projection, mirroring real inputs.
fn truncation_snapshot(items: &[(bool, String)]) -> SessionSurfaceSnapshot {
    let mut events = Vec::new();
    for (seq, (checkpoint, text)) in items.iter().enumerate() {
        let source = if *checkpoint {
            MessageSource::Plugin {
                plugin: "compact".into(),
                form: None,
                sections: None,
                summary: None,
                compaction_id: None,
                source_command_id: None,
            }
        } else {
            MessageSource::User {
                rpc_id: None,
                client_time_zone: None,
            }
        };
        let message = create_user_message(vec![ContentBlock::Text { text: text.clone() }], source);
        events.push(SurfaceEvent {
            seq: seq as u64,
            event: SessionEvent {
                type_: "user/message".into(),
                seq: SessionSeq::new(seq as u64).unwrap(),
                time: 0,
                data: serde_json::to_value(message).unwrap(),
                ignorable: None,
                surface_op: None,
                source_event_seqs: None,
            },
        });
    }
    SessionSurfaceSnapshot {
        session: SessionHeader {
            version: 3,
            id: session_id("truncation-golden"),
            created_at: 0,
            cwd: Some("/tmp/参考目录".into()),
            parent_session: None,
            is_seeded: false,
            origin: None,
            delegation_depth: None,
            agent_preset: None,
        },
        captured_through_seq: Some(items.len() as u64),
        events,
    }
}

/// 朴素 O(k·n) 参考实现：与线性化前的旧算法逐句相同 —— 每轮全量重扫描
/// 最长项、并全量重新序列化整份会话来计 rendered size。仅用于 golden
/// 对比，断言线性化后的输出与它逐字节一致。
fn naive_retain_referenced_session(
    snapshot: &SessionSurfaceSnapshot,
    label: &str,
    max_bytes: usize,
) -> Option<(ReferencedSessionData, ReferenceRetentionStats)> {
    let mut retained = project_session_conversation(snapshot);
    let original_messages = retained.len();
    let compacted = retained.iter().any(|item| item.checkpoint);
    let mut omitted_messages = 0;
    let mut dropped_omitted_bytes = 0;
    let data = |retained: &[ProjectedItem]| -> ReferencedSessionData {
        ReferencedSessionData {
            session_id: snapshot.session.id.as_str().to_string(),
            label: label.to_string(),
            cwd: snapshot.session.cwd.clone(),
            captured_through_seq: snapshot.captured_through_seq,
            conversation: retained
                .iter()
                .map(|item| ReferencedConversationItem {
                    role: item.role.clone(),
                    text: item.text.clone(),
                })
                .collect(),
        }
    };
    let size = |retained: &[ProjectedItem]| -> usize {
        struct CountBytes(usize);
        impl std::io::Write for CountBytes {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                // Model-facing JSON escapes '<' as six-byte \u003c.
                self.0 += bytes.len() + bytes.iter().filter(|&&byte| byte == b'<').count() * 5;
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = CountBytes(0);
        serde_json::to_writer(
            &mut count,
            &ProjectedSnapshot {
                session_id: &snapshot.session.id,
                label,
                captured_through_seq: snapshot.captured_through_seq,
                cwd: &snapshot.session.cwd,
                conversation: retained,
            },
        )
        .expect("reference JSON byte count");
        count.0
    };

    let mut rendered_bytes = size(&retained);
    let newest_index = retained.len().saturating_sub(1);
    let mut index = 0;
    retained.retain(|item| {
        let drop = rendered_bytes > max_bytes && !item.checkpoint && index != newest_index;
        index += 1;
        if drop {
            let bytes =
                stringify_tag_safe_json(&serde_json::json!({"role": item.role, "text": item.text}))
                    .len();
            rendered_bytes = rendered_bytes.saturating_sub(bytes + 1);
            omitted_messages += 1;
            dropped_omitted_bytes += item
                .original_text
                .as_ref()
                .map_or(item.text.len(), String::len);
        }
        !drop
    });

    while size(&retained) > max_bytes {
        let mut longest_index: Option<usize> = None;
        let mut longest_bytes = 0;
        for (index, item) in retained.iter().enumerate() {
            let bytes = item.text.len();
            if bytes > longest_bytes {
                longest_bytes = bytes;
                longest_index = Some(index);
            }
        }
        let Some(longest_index) = longest_index else {
            return None;
        };
        if longest_bytes == 0 {
            return None;
        }
        let overflow = size(&retained) - max_bytes;
        let target = longest_bytes.saturating_sub(overflow).max(0);
        let original = retained[longest_index]
            .original_text
            .as_ref()
            .unwrap_or(&retained[longest_index].text);
        let shortened = truncate_with_notice(original, target);
        if shortened.0 == retained[longest_index].text {
            return None;
        }
        retained[longest_index] = ProjectedItem {
            role: retained[longest_index].role.clone(),
            text: shortened.0,
            checkpoint: retained[longest_index].checkpoint,
            original_text: Some(original.clone()),
            omitted_bytes: shortened.1,
        };
    }

    let retained_omitted: usize = retained.iter().map(|item| item.omitted_bytes).sum();
    let omitted_bytes = retained_omitted + dropped_omitted_bytes;
    Some((
        data(&retained),
        ReferenceRetentionStats {
            compacted,
            original_messages,
            retained_messages: retained.len(),
            omitted_messages,
            omitted_bytes,
            truncated: omitted_messages > 0 || omitted_bytes > 0,
        },
    ))
}

fn assert_truncation_golden(items: &[(bool, String)], label: &str, max_bytes: usize) {
    let snapshot = truncation_snapshot(items);
    assert_eq!(
        retain_referenced_session(&snapshot, label, max_bytes),
        naive_retain_referenced_session(&snapshot, label, max_bytes),
        "linearized truncation diverged from the naive O(k·n) reference \
         (items={}, max_bytes={})",
        items.len(),
        max_bytes,
    );
}

/// 边界组：空会话、单字符、单条多字节、纯 '<'、恰需一轮 / 不需截断。
#[test]
fn truncated_reference_matches_naive_reference_on_boundaries() {
    let label = "边界";
    // 空会话：cap 小于固定开销时两边都必须同样返回 None。
    assert_truncation_golden(&[], label, 1);
    assert_truncation_golden(&[], label, usize::MAX);
    // 单条单字符：不截断 / 恰需截断（target 归零极端）。
    assert_truncation_golden(&[(false, "a".into())], label, usize::MAX);
    assert_truncation_golden(&[(false, "a".into())], label, 40);
    assert_truncation_golden(&[(false, "a".into())], label, 1);
    // 单条多字节字符：截断不得撕裂 UTF-8 边界。
    assert_truncation_golden(&[(false, "钢".into())], label, usize::MAX);
    assert_truncation_golden(&[(false, "钢".into())], label, 60);
    assert_truncation_golden(&[(false, "钢".into())], label, 3);
    assert_truncation_golden(&[(false, "😀".into())], label, 40);
    // 纯 '<'：size 计账走 +5 路径。
    assert_truncation_golden(&[(false, "<".repeat(4))], label, 64);
    assert_truncation_golden(&[(false, "<".repeat(4))], label, 16);
    // 单条 checkpoint（永不进入 drop pass，只走截断循环）。
    assert_truncation_golden(&[(true, "锚".repeat(30))], label, 80);
}

/// golden（随机）：确定性 xorshift 生成含多字节 / '<' / 引号 / 反斜杠 /
/// 控制字符的混合文本与 checkpoint，多档 cap 下断言新旧结果一致。
#[test]
fn truncated_reference_matches_naive_reference_on_random_inputs() {
    let alphabet = [
        "a", "中", "<", ">", "\"", "\\", "\n", "😀", "钢", " ", "%", "\u{7}",
    ];
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for _case in 0..200 {
        let count = (next() % 24) as usize;
        let mut items = Vec::new();
        for _ in 0..count {
            let len = (next() % 48) as usize;
            let mut text = String::new();
            for _ in 0..len {
                text.push_str(alphabet[(next() % alphabet.len() as u64) as usize]);
            }
            items.push((next() % 4 == 0, text));
        }
        let caps = [
            1usize,
            24,
            96,
            384,
            1536,
            usize::MAX,
            40 + (next() % 2000) as usize,
        ];
        for max_bytes in caps {
            assert_truncation_golden(&items, "随机引用", max_bytes);
        }
    }
}

/// golden（构造 + cap 扫描）：'<' 密度不均的混合文本在连续 cap 下逼近每
/// 一档截断轮次，含巨型单项渐进截断与等长并列（首索引优先）路径。
#[test]
fn truncated_reference_matches_naive_reference_across_byte_cap_sweep() {
    let items = [
        (false, "<".repeat(60) + &"a".repeat(5000) + &"<".repeat(60)),
        (true, "x".repeat(200)),
        (true, "<".repeat(140)),
        (false, "中文".repeat(40)),
        (true, "y".repeat(140)),
        (false, "<".repeat(140)),
        (false, "尾部保留".into()),
    ];
    for max_bytes in (1usize..=8000).step_by(7) {
        assert_truncation_golden(&items, "扫描引用", max_bytes);
    }
}

/// 复杂度 sanity：'<' 重的 checkpoint 文本让每轮把一个最长项归零而溢出仍
/// 大，强制出 ~n 个截断轮次（旧实现每轮还要全量重新序列化整份会话）。
/// 宽松断言：只比较同一输入下新旧实现的相对耗时，避免绝对阈值 flaky。
#[test]
fn truncated_reference_loop_cost_does_not_scale_with_rounds_times_items() {
    let items: Vec<(bool, String)> = (0..220).map(|_| (true, "<".repeat(140))).collect();
    let snapshot = truncation_snapshot(&items);

    let naive_start = std::time::Instant::now();
    let naive = naive_retain_referenced_session(&snapshot, "复杂度", 30_000);
    let naive_elapsed = naive_start.elapsed();

    let start = std::time::Instant::now();
    let linear = retain_referenced_session(&snapshot, "复杂度", 30_000);
    let linear_elapsed = start.elapsed();

    assert_eq!(linear, naive);
    assert!(
        linear_elapsed * 3 < naive_elapsed,
        "linearized truncation must beat the naive O(k·n) reference: \
         linear={linear_elapsed:?} naive={naive_elapsed:?}"
    );
}
