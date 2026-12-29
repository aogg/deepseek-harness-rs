//! 官方 V4 存储格式 fixture 等价验证（第四步 4.1）。
//!
//! 按官方持久化实现（dsh-v0.2.3-alpha.4 的 session-persistence-jsonl +
//! session-format-v3-to-v4 codec 链）的编码规则构造官方合法 V4 日志：
//! - 物理容器 = 多帧 zstd 拼接（官方 `compressZstdFrame`：独立可解码、
//!   checksum 开启）；首帧 = 恰好一行 header 记录；事件帧 = `eventLines(events)
//!   + "\\n"`，官方 V4 写侧每事件一行（v2 起 assistant 流内嵌进 message，
//!   不再打包物理行）。
//! - V4 header 键序/键集与官方 `encodeHeader` 一致；事件信封键序与官方
//!   `encodeEvent` 一致。
//!
//! 生成器：`cargo test -p dsh-session-persistence-jsonl
//! --test official_v4_conformance -- --ignored write_official_fixtures`
//! 会把 fixture 字节写入 `tests/fixtures/official-v4/`；提交后的字节由
//! 其余测试直接验证（不依赖生成步骤）。

use std::path::{Path, PathBuf};

use dsh_session_persistence::SessionPersistenceApi;
use dsh_session_persistence_jsonl::{
    JsonlCompression, JsonlConfig, JsonlSessionPersistence, scan_log,
};
use serde_json::{Value, json};

const FIXTURE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/official-v4");

/// 全局 header 读计数器是进程级静态：驱动后端的测试串行执行，保证量化断言
/// 不被并发测试的 header 读污染。
static BACKEND_SERIAL: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

// ---------------------------------------------------------------------------
// 官方格式字节构造（镜像官方 encoder 的键序与形状）
// ---------------------------------------------------------------------------

/// 官方 V4 header 行（`sessionFormatCatalog.encodeCurrentHeader` 的键序：
/// type, version, id, createdAt, cwd?, parentSession?, isSeeded, origin?,
/// delegationDepth, agentPreset?）。V4 无 seedLength，精确继承数在
/// session/end-seed 事件上。
fn official_header_line(
    id: &str,
    created_at: i64,
    cwd: Option<&str>,
    parent_session: Option<&str>,
    is_seeded: bool,
    origin: Option<&str>,
    delegation_depth: u64,
    agent_preset: Option<&str>,
) -> String {
    let mut header = json!({
        "type": "session",
        "version": 4,
        "id": id,
        "createdAt": created_at,
        "isSeeded": is_seeded,
        "delegationDepth": delegation_depth,
    });
    let object = header.as_object_mut().expect("header object");
    // 按 V2 encodeHeader 的插入序放可选键：cwd, parentSession, isSeeded,
    // origin, delegationDepth, agentPreset。
    let mut ordered = serde_json::Map::new();
    ordered.insert("type".into(), json!("session"));
    ordered.insert("version".into(), json!(4));
    ordered.insert("id".into(), json!(id));
    ordered.insert("createdAt".into(), json!(created_at));
    if let Some(cwd) = cwd {
        ordered.insert("cwd".into(), json!(cwd));
    }
    if let Some(parent) = parent_session {
        ordered.insert("parentSession".into(), json!(parent));
    }
    ordered.insert("isSeeded".into(), json!(is_seeded));
    if let Some(origin) = origin {
        ordered.insert("origin".into(), json!(origin));
    }
    ordered.insert("delegationDepth".into(), json!(delegation_depth));
    if let Some(preset) = agent_preset {
        ordered.insert("agentPreset".into(), json!(preset));
    }
    *object = ordered;
    format!("{header}\n")
}

/// 官方事件行信封键序：type, seq, time, data, ignorable?, sourceEventSeqs?,
/// surfaceOp?。
fn event_row(
    kind: &str,
    seq: u64,
    time: i64,
    data: Value,
    ignorable: Option<bool>,
    source_event_seqs: Option<Value>,
    surface_op: Option<Value>,
) -> Value {
    let mut row = serde_json::Map::new();
    row.insert("type".into(), json!(kind));
    row.insert("seq".into(), json!(seq));
    row.insert("time".into(), json!(time));
    row.insert("data".into(), data);
    if let Some(true) = ignorable {
        row.insert("ignorable".into(), json!(true));
    }
    if let Some(refs) = source_event_seqs {
        row.insert("sourceEventSeqs".into(), refs);
    }
    if let Some(op) = surface_op {
        row.insert("surfaceOp".into(), op);
    }
    Value::Object(row)
}

fn lines_jsonl(rows: &[Value]) -> String {
    let mut out = String::new();
    for row in rows {
        out.push_str(&row.to_string());
        out.push('\n');
    }
    out
}

/// 官方写侧的帧序列：首帧 header，其后每个事件批一个帧
/// （`compressZstdFrame(header)` + 每个 `compressZstdFrame(eventLines + "\\n")`）。
fn official_zstd(header_line: &str, batches: &[String]) -> Vec<u8> {
    let mut out = dsh_session_persistence_jsonl::compress_zstd_frame(header_line.as_bytes())
        .expect("header frame");
    for batch in batches {
        out.extend(
            dsh_session_persistence_jsonl::compress_zstd_frame(batch.as_bytes())
                .expect("event frame"),
        );
    }
    out
}

// ---------------------------------------------------------------------------
// 一个官方合法的最小 V4 会话体（与 tests/native_runtime.rs 的已验证序列同构）
// ---------------------------------------------------------------------------

fn minimal_turn_rows() -> Vec<Value> {
    (0_u64..)
        .zip([
            event_row("turn/start", 0, 0, json!({"turn": 1}), None, None, None),
            event_row("step/start", 1, 1, json!({"turn": 1, "step": 1}), None, None, None),
            event_row(
                "system/message",
                2,
                2,
                json!({"turn": 1, "step": 1, "message": {
                    "id": "s", "role": "system",
                    "source": {"kind": "system-prompt"},
                    "content": []
                }}),
                None,
                None,
                Some(json!("append")),
            ),
            event_row(
                "user/message",
                3,
                3,
                json!({"id": "u", "role": "user", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "官方格式验证"}]}),
                None,
                None,
                Some(json!("append")),
            ),
            event_row(
                "request/header",
                4,
                4,
                json!({"header": {"config": {"provider": "mock", "model": "model"},
                    "tools": [{"name": "read", "description": "Read",
                        "parameters": {"type": "object", "properties": {}},
                        "deferLoading": true}]}}),
                None,
                None,
                None,
            ),
            event_row(
                "assistant/message",
                5,
                5,
                json!({"turn": 1, "step": 1, "message": {
                    "id": "a", "role": "assistant",
                    "source": {"kind": "model", "provider": "mock", "model": "model"},
                    "content": [{"type": "text", "text": "回复"}]
                }, "stream": [
                    {"type": "chunk", "time": 5,
                        "chunk": {"type": "text-delta", "index": 0, "text": "回"}},
                    {"type": "chunk", "time": 6,
                        "chunk": {"type": "text-delta", "index": 0, "text": "复"}}
                ]}),
                None,
                None,
                Some(json!("append")),
            ),
            event_row("step/end", 6, 7, json!({"turn": 1, "step": 1}), None, None, None),
            event_row(
                "turn/end",
                7,
                8,
                json!({"turn": 1, "reason": {"kind": "completed"}}),
                None,
                None,
                None,
            ),
        ])
        .map(|(seq, mut row)| {
            row["seq"] = json!(seq);
            row
        })
        .collect()
}

// ---------------------------------------------------------------------------
// fixture 清单
// ---------------------------------------------------------------------------

struct OfficialFixture {
    /// 用例名（tests/fixtures/official-v4/<case>/ 目录）。
    name: &'static str,
    /// 目录内的规范代际文件名（session.v4.jsonl[.zstd]）。
    file_name: &'static str,
    compression: JsonlCompression,
    bytes: Vec<u8>,
    /// 独立可解码帧数（zstd）。
    frames: usize,
    /// 末帧被截断（torn tail）。
    torn: bool,
    /// 期望读回的事件数（读侧完整扫描）。
    events: usize,
}

fn official_fixtures() -> Vec<OfficialFixture> {
    let mut fixtures = Vec::new();

    // 1. 最小官方 V4 会话：最简 header 键集 + 单事件帧。
    {
        let header = official_header_line("official-minimal", 1_000, None, None, false, None, 0, None);
        let rows = minimal_turn_rows();
        let events = rows.len();
        fixtures.push(OfficialFixture {
            name: "v4-minimal-session",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events,
        });
        // 同一体的明文（compression none）变体；id 不同以免与 zstd 生成
        // 同目录代际歧义。
        let plain_header =
            official_header_line("official-minimal-plain", 1_000, None, None, false, None, 0, None);
        fixtures.push(OfficialFixture {
            name: "v4-minimal-session-plain",
            file_name: "session.v4.jsonl",
            compression: JsonlCompression::None,
            bytes: format!("{plain_header}{}", lines_jsonl(&rows)).into_bytes(),
            frames: 0,
            torn: false,
            events,
        });
    }

    // 2. 完整 header（cwd/parentSession/origin/agentPreset/delegationDepth）
    //    + 多事件帧（官方 append 每批一帧）+ 官方词汇内事件 + ignorable
    //    未知的插件事件（官方兼容机制：可跳过）。
    {
        let header = official_header_line(
            "official-full",
            2_000,
            Some("/work/official"),
            Some("official-minimal"),
            false,
            Some("subagent"),
            1,
            Some("code"),
        );
        let mut rows = minimal_turn_rows();
        let next = rows.len() as u64;
        // 官方 alpha.4 词汇里的会话级事件（session/title 为关系校验成员；
        // 用户标题引用为空、source.kind = "user"）。
        rows.push(event_row(
            "session/title",
            next,
            9,
            json!({"title": "官方会话", "source": {"kind": "user"}, "messageSeqs": []}),
            None,
            None,
            None,
        ));
        // 新 harness 的未知识件（ignorable）：官方与 Rust 都必须可跳过。
        rows.push(event_row(
            "future/plugin-event",
            next + 1,
            10,
            json!({"payload": {"type": "tool-result", "nested": true}}),
            Some(true),
            None,
            None,
        ));
        let mid = rows.len() / 2;
        let (first, second) = rows.split_at(mid);
        fixtures.push(OfficialFixture {
            name: "v4-multiframe-batched",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(
                &header,
                &[lines_jsonl(first), lines_jsonl(second)],
            ),
            frames: 3,
            torn: false,
            events: rows.len(),
        });
    }

    // 3. origin: "side"（官方 v2.3 线新增的会话来源；V4 header 合法取值
    //    subagent|side）。修复前 Rust 读侧拒绝该 header。
    {
        let header = official_header_line(
            "official-side",
            3_000,
            Some("/work/official"),
            Some("official-minimal"),
            false,
            Some("side"),
            1,
            None,
        );
        let rows = minimal_turn_rows();
        fixtures.push(OfficialFixture {
            name: "v4-origin-side",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events: rows.len(),
        });
    }

    // 4. seeded 会话：isSeeded=true + 精确继承标记（session/end-seed）。
    {
        let header = official_header_line(
            "official-seeded",
            4_000,
            None,
            Some("official-minimal"),
            true,
            None,
            1,
            None,
        );
        let mut rows = minimal_turn_rows();
        let cut = rows.len() as u64;
        rows.push(event_row(
            "session/end-seed",
            cut,
            20,
            json!({"inherited": true}),
            None,
            None,
            None,
        ));
        fixtures.push(OfficialFixture {
            name: "v4-seeded",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events: rows.len(),
        });
    }

    // 5. sourceEventSeqs 范围编码 + surfaceOp replace（官方 encodeSeqRanges
    //    把连续引用折叠为 [start,end]）。
    {
        let header = official_header_line("official-refs", 5_000, None, None, false, None, 0, None);
        let rows = vec![
            event_row("turn/start", 0, 0, json!({"turn": 1}), None, None, None),
            event_row("step/start", 1, 1, json!({"turn": 1, "step": 1}), None, None, None),
            event_row(
                "user/message",
                2,
                2,
                json!({"id": "u1", "role": "user", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "第一版"}]}),
                None,
                None,
                Some(json!("append")),
            ),
            event_row(
                "assistant/message",
                3,
                3,
                json!({"turn": 1, "step": 1, "message": {
                    "id": "a1", "role": "assistant",
                    "source": {"kind": "model", "provider": "mock", "model": "model"},
                    "content": [{"type": "text", "text": "好"}]
                }}),
                None,
                None,
                Some(json!("append")),
            ),
            // 替换 seq 2 的用户消息；官方把 [2,2] 这样的单元折叠进范围编码。
            event_row(
                "user/message",
                4,
                4,
                json!({"id": "u2", "role": "user", "source": {"kind": "user"},
                    "content": [{"type": "text", "text": "改后的输入"}]}),
                None,
                Some(json!([[2, 2]])),
                Some(json!({"op": "replace", "startSeq": 2, "endSeq": 2})),
            ),
            event_row("step/end", 5, 5, json!({"turn": 1, "step": 1}), None, None, None),
            event_row(
                "turn/end",
                6,
                6,
                json!({"turn": 1, "reason": {"kind": "completed"}}),
                None,
                None,
                None,
            ),
        ];
        fixtures.push(OfficialFixture {
            name: "v4-source-refs-replace",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events: rows.len(),
        });
    }

    // 6. 官方词汇独有事件类型（Rust 词汇表缺失的六类）：官方读侧接受
    //    （required + ignorable 混合）；修复前 Rust 读侧拒绝 required 行。
    {
        let header = official_header_line("official-vocab", 6_000, None, None, false, None, 0, None);
        let mut rows = minimal_turn_rows();
        let next = rows.len() as u64;
        for (offset, (kind, data)) in [
            ("job/registered", json!({"jobId": "j1", "command": "review"})),
            ("job/settled", json!({"jobId": "j1", "status": "completed"})),
            ("team/mode", json!({"mode": "team"})),
            ("working-directory/change", json!({"from": "/a", "to": "/b"})),
            ("workspace-root/change", json!({"root": "/b"})),
            ("action-cards/decision", json!({"cardId": "c1", "decision": "ok"})),
        ]
        .into_iter()
        .enumerate()
        {
            let ignorable = offset % 2 == 1; // 一半 required，一半 ignorable。
            rows.push(event_row(
                kind,
                next + offset as u64,
                30 + offset as i64,
                data,
                if ignorable { Some(true) } else { None },
                None,
                None,
            ));
        }
        fixtures.push(OfficialFixture {
            name: "v4-official-vocab",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events: rows.len(),
        });
    }

    // 7. 撕裂尾帧：合法日志 + 最后一个事件帧被截断（官方读侧按
    //    recoverable-tail 接受前缀）。
    {
        let header = official_header_line("official-torn", 7_000, None, None, false, None, 0, None);
        let rows = minimal_turn_rows();
        let mut bytes = official_zstd(&header, &[lines_jsonl(&rows[..4])]);
        let tail = dsh_session_persistence_jsonl::compress_zstd_frame(
            lines_jsonl(&rows[4..]).as_bytes(),
        )
        .expect("tail frame");
        bytes.extend_from_slice(&tail[..tail.len() - 3]);
        fixtures.push(OfficialFixture {
            name: "v4-torn-tail",
            file_name: "session.v4.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes,
            frames: 2,
            torn: true,
            events: 4,
        });
    }

    // 8. v0/v1 时代的物理打包行（text-chunks / reasoning-chunks /
    //    tool-call-chunks）：官方在 format v2 把流内嵌进 message 前的写法；
    //    v4 文件不再含物理打包行，但读侧必须仍能展开历史代。
    {
        let header = format!(
            "{}\n",
            json!({
                "type": "session", "version": 3, "id": "official-v3-packed",
                "createdAt": 8_000, "isSeeded": false, "delegationDepth": 0,
            })
        );
        let rows = vec![
            // 三个 delta 的 text 打包行。
            json!({"type": "text-chunks", "seq0": 0, "time0": 0,
                "data": {"turn": 1, "step": 1, "index": 0, "dt": [1, 1],
                    "texts": ["你", "好", "呀"]}}),
            json!({"type": "reasoning-chunks", "seq0": 3, "time0": 4,
                "data": {"turn": 1, "step": 1, "index": 1, "dt": [],
                    "texts": ["想"]}}),
            json!({"type": "tool-call-chunks", "seq0": 4, "time0": 7,
                "data": {"turn": 1, "step": 1, "index": 2, "dt": [1],
                    "id": "call-1", "name": "read", "args": ["{", "}"]}}),
        ];
        fixtures.push(OfficialFixture {
            name: "v3-packed-rows",
            file_name: "session.v3.jsonl.zstd",
            compression: JsonlCompression::Zstd,
            bytes: official_zstd(&header, &[lines_jsonl(&rows)]),
            frames: 2,
            torn: false,
            events: 6,
        });
    }

    fixtures
}

fn write_fixtures(root: &Path) {
    std::fs::create_dir_all(root).expect("fixture dir");
    for fixture in official_fixtures() {
        let directory = root.join(fixture.name);
        std::fs::create_dir_all(&directory).expect("case dir");
        std::fs::write(directory.join(fixture.file_name), &fixture.bytes)
            .expect("write fixture");
    }
}

/// 生成器（一次性）：写入提交用的 fixture 字节。
#[test]
#[ignore]
fn write_official_fixtures() {
    write_fixtures(Path::new(FIXTURE_DIR));
}

fn fixture_path(name: &str) -> PathBuf {
    let case = official_fixtures()
        .into_iter()
        .find(|fixture| fixture.name == name)
        .expect("fixture defined");
    Path::new(FIXTURE_DIR).join(name).join(case.file_name)
}

fn read_fixture(name: &str) -> Vec<u8> {
    std::fs::read(fixture_path(name)).expect("committed fixture present; run the ignored generator")
}

fn fixture(name: &str) -> OfficialFixture {
    let expected = official_fixtures()
        .into_iter()
        .find(|fixture| fixture.name == name)
        .expect("fixture defined");
    let bytes = read_fixture(name);
    // 提交字节与生成器输出一致（防漂移）。
    assert_eq!(
        bytes, expected.bytes,
        "fixture {name} drifted from the generator"
    );
    OfficialFixture { bytes, ..expected }
}

/// 把一个 fixture 摆进合法的存储布局：<root>/<project>/<encoded-id>/<file>。
fn stage_fixture(root: &Path, name: &str) -> (PathBuf, JsonlCompression) {
    let stored = fixture(name);
    let compression = stored.compression;
    let header_bytes = first_plaintext_line(&stored);
    let header_line = std::str::from_utf8(&header_bytes).expect("utf8 header");
    let header: Value = serde_json::from_str(header_line.trim_end()).expect("header json");
    let id = header["id"].as_str().expect("header id").to_owned();
    let cwd = header["cwd"].as_str();
    let directory = dsh_session_persistence_jsonl::session_dir(
        &root.to_string_lossy(),
        cwd,
        &dsh_session::session_id(id.clone()),
    );
    std::fs::create_dir_all(&directory).expect("session dir");
    let path = directory.join(stored.file_name);
    std::fs::write(&path, &stored.bytes).expect("stage fixture");
    (path, compression)
}

/// 首帧明文（fixture 的 header 行）。
fn first_plaintext_line(stored: &OfficialFixture) -> Vec<u8> {
    match stored.compression {
        JsonlCompression::Zstd => {
            let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&stored.bytes)
                .expect("fixture frames scan");
            let first = scan.frames.first().expect("header frame");
            dsh_session_persistence_jsonl::decode_zstd_header_line(
                &stored.bytes[first.start..first.end],
            )
            .expect("header line")
            .into_bytes()
        }
        JsonlCompression::None => stored
            .bytes
            .split(|byte| *byte == b'\n')
            .next()
            .expect("header line")
            .to_vec(),
    }
}

fn temp_root(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "official-v4-conformance-{tag}-{}",
        uuid::Uuid::new_v4()
    ))
}

async fn install_backend(root: &Path) -> (cordis::Context, std::sync::Arc<JsonlSessionPersistence>) {
    let ctx = cordis::Context::root();
    dsh_session::SessionStore::install(&ctx);
    let backend = JsonlSessionPersistence::install(
        &ctx,
        JsonlConfig {
            root: root.to_string_lossy().into_owned(),
            compression: JsonlCompression::Zstd,
            ..Default::default()
        },
    )
    .expect("backend");
    (ctx, backend)
}

async fn close_ctx(ctx: &cordis::Context) {
    for disposer in ctx.fiber.disposables.clear() {
        disposer().await;
    }
}

// ---------------------------------------------------------------------------
// 一致性测试（读提交的 fixture 字节）
// ---------------------------------------------------------------------------

#[test]
fn fixture_frames_scan_structurally() {
    for expected in official_fixtures() {
        match expected.compression {
            JsonlCompression::Zstd => {
                let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&expected.bytes)
                    .unwrap_or_else(|error| panic!("{}: {error}", expected.name));
                assert_eq!(
                    scan.frames.len(),
                    expected.frames,
                    "{} frame count",
                    expected.name
                );
                assert_eq!(
                    scan.torn_start.is_some(),
                    expected.torn,
                    "{} torn tail",
                    expected.name
                );
                // 首帧必须恰好一行 header（官方 assertZstdHeaderFrame 契约）。
                let first = scan.frames.first().expect("header frame");
                let line = dsh_session_persistence_jsonl::decode_zstd_header_line(
                    &expected.bytes[first.start..first.end],
                )
                .unwrap_or_else(|error| panic!("{}: {error}", expected.name));
                let header: Value =
                    serde_json::from_str(&line).expect("header line is one JSON object");
                assert_eq!(header["type"], "session");
                if header["version"] == 4 {
                    assert!(
                        header.get("seedLength").is_none(),
                        "V4 header has no seedLength"
                    );
                }
            }
            JsonlCompression::None => {
                let scan = scan_log(&expected.bytes)
                    .unwrap_or_else(|error| panic!("{}: {error}", expected.name));
                assert_eq!(scan.events.len(), expected.events, "{} events", expected.name);
            }
        }
    }
}

/// 官方 header 字段经「只读首帧」的冷读路径（read_snapshot/list）无损到达。
#[tokio::test]
async fn header_only_cold_read_preserves_official_headers() {
    let _serial = BACKEND_SERIAL.lock();
    let cases: Vec<(&str, Value)> = vec![
        (
            "v4-minimal-session",
            json!({"version": 4, "id": "official-minimal", "createdAt": 1000,
                "isSeeded": false, "delegationDepth": 0}),
        ),
        (
            "v4-minimal-session-plain",
            json!({"version": 4, "id": "official-minimal-plain", "createdAt": 1000,
                "isSeeded": false, "delegationDepth": 0}),
        ),
        (
            "v4-multiframe-batched",
            json!({"version": 4, "id": "official-full", "createdAt": 2000,
                "cwd": "/work/official", "parentSession": "official-minimal",
                "isSeeded": false, "origin": "subagent", "delegationDepth": 1,
                "agentPreset": "code"}),
        ),
        (
            "v4-origin-side",
            json!({"version": 4, "id": "official-side", "createdAt": 3000,
                "cwd": "/work/official", "parentSession": "official-minimal",
                "isSeeded": false, "origin": "side", "delegationDepth": 1}),
        ),
        (
            "v4-seeded",
            json!({"version": 4, "id": "official-seeded", "createdAt": 4000,
                "parentSession": "official-minimal", "isSeeded": true,
                "delegationDepth": 1}),
        ),
        (
            "v4-source-refs-replace",
            json!({"version": 4, "id": "official-refs", "createdAt": 5000,
                "isSeeded": false, "delegationDepth": 0}),
        ),
        (
            "v4-official-vocab",
            json!({"version": 4, "id": "official-vocab", "createdAt": 6000,
                "isSeeded": false, "delegationDepth": 0}),
        ),
        (
            "v3-packed-rows",
            json!({"version": 3, "id": "official-v3-packed", "createdAt": 8000,
                "isSeeded": false, "delegationDepth": 0}),
        ),
    ];
    let root = temp_root("headers");
    for (name, expected) in &cases {
        let (path, compression) = stage_fixture(&root, name);
        let expected_id = expected["id"].as_str().expect("id").to_owned();
        let header_bytes = first_plaintext_line(&fixture(name));
        let header: Value = serde_json::from_str(
            std::str::from_utf8(&header_bytes).expect("utf8 header").trim_end(),
        )
        .expect("header json");
        if compression == JsonlCompression::Zstd && header["version"] == 4 {
            // 只读首帧的验证路径（v4_artifact 双遍扫描以 header 帧为界）。
            dsh_session_persistence_jsonl::v4_artifact::validate_v4_artifact(
                &path,
                compression,
                &expected_id,
                &|| false,
            )
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        }
    }
    // 逐会话 header 冷读（read_snapshot：read_authority_header + revision）。
    let (ctx, backend) = install_backend(&root).await;
    for (name, expected) in &cases {
        let id = expected["id"].as_str().expect("id");
        let snapshot = backend
            .read_snapshot(&dsh_session::session_id(id))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"))
            .unwrap_or_else(|| panic!("{name}: session missing from snapshot read"));
        let actual = serde_json::to_value(&snapshot.header).expect("header json");
        for (key, value) in expected.as_object().expect("expected object") {
            assert_eq!(
                actual.get(key),
                Some(value),
                "{name}: header field {key} mismatch: {actual}"
            );
        }
    }
    close_ctx(&ctx).await;
    drop(backend);
    let _ = std::fs::remove_dir_all(&root);
}

/// 官方 fixture 全体经列表路径可见（含 origin:side）。
#[tokio::test]
async fn listing_sees_every_official_fixture() {
    let _serial = BACKEND_SERIAL.lock();
    let root = temp_root("listing");
    let names = [
        "v4-minimal-session",
        "v4-multiframe-batched",
        "v4-origin-side",
        "v4-seeded",
        "v4-source-refs-replace",
        "v4-official-vocab",
        "v3-packed-rows",
    ];
    for name in names {
        stage_fixture(&root, name);
    }
    let (ctx, backend) = install_backend(&root).await;
    let listed = backend.list().await.expect("list official fixtures");
    let mut ids: Vec<String> = listed.iter().map(|header| header.id.to_string()).collect();
    ids.sort();
    let mut expected: Vec<String> = [
        "official-full",
        "official-minimal",
        "official-side",
        "official-seeded",
        "official-refs",
        "official-vocab",
        "official-v3-packed",
    ]
    .iter()
    .map(|id| id.to_string())
    .collect();
    expected.sort();
    assert_eq!(ids, expected, "listing sees every official fixture");
    let side = listed
        .iter()
        .find(|header| header.id.as_str() == "official-side")
        .expect("side session listed");
    assert_eq!(side.origin.as_deref(), Some("side"));
    close_ctx(&ctx).await;
    drop(backend);
    let _ = std::fs::remove_dir_all(&root);
}

/// 全量扫描：官方事件体无损读回（事件数、流内嵌、引用范围展开、
/// ignorable 未知事件保留）。
#[tokio::test]
async fn full_scan_reproduces_official_event_bodies() {
    let _serial = BACKEND_SERIAL.lock();
    let root = temp_root("bodies");
    let (ctx, backend) = install_backend(&root).await;

    // 最小会话 + 内嵌 assistant 流。
    {
        let (path, compression) = stage_fixture(&root, "v4-minimal-session");
        let verified = dsh_session_persistence_jsonl::v4_artifact::validate_v4_artifact(
            &path,
            compression,
            "official-minimal",
            &|| false,
        )
        .expect("minimal artifact validates");
        assert_eq!(verified.lifecycle.event_count, 8);
        assert_eq!(verified.framing.frames, 2);
        let restored = backend
            .load(&dsh_session::session_id("official-minimal"))
            .await
            .expect("load minimal");
        let assistant = restored
            .events
            .iter()
            .find(|event| event.type_ == "assistant/message")
            .expect("assistant event");
        let stream = assistant.data["stream"].as_array().expect("embedded stream");
        assert_eq!(stream.len(), 2, "raw chunk records survive");
        assert_eq!(stream[0]["chunk"]["text"], "回");
        assert_eq!(stream[1]["chunk"]["text"], "复");
    }

    // 完整 header + 多帧 + ignorable 未知识件。
    {
        stage_fixture(&root, "v4-multiframe-batched");
        let restored = backend
            .load(&dsh_session::session_id("official-full"))
            .await
            .expect("load full");
        let ignorable = restored
            .events
            .iter()
            .find(|event| event.type_ == "future/plugin-event")
            .expect("ignorable plugin event retained");
        assert_eq!(ignorable.ignorable, Some(true));
        assert_eq!(ignorable.data["payload"]["type"], "tool-result");
        let title = restored
            .events
            .iter()
            .find(|event| event.type_ == "session/title")
            .expect("title event");
        assert_eq!(title.data["title"], "官方会话");
    }

    // 引用范围展开 + surfaceOp replace。
    {
        stage_fixture(&root, "v4-source-refs-replace");
        let restored = backend
            .load(&dsh_session::session_id("official-refs"))
            .await
            .expect("load refs");
        let replacement = restored
            .events
            .iter()
            .find(|event| event.seq.get() == 4)
            .expect("replacement event");
        assert_eq!(
            replacement.source_event_seqs,
            Some(vec![2]),
            "range-encoded [2,2] expands to one source"
        );
        assert_eq!(
            replacement.surface_op,
            Some(dsh_session::SurfaceOp::Replace { start: 2, end: 2 })
        );
    }

    // seeded：继承标记与精确 cut。
    {
        stage_fixture(&root, "v4-seeded");
        let listed = backend
            .read_list_metadata(&dsh_session::session_id("official-seeded"))
            .await
            .expect("seeded metadata");
        assert_eq!(listed.inherited_event_count.get(), 8, "cut = marker seq");
        assert!(listed.meta.is_seeded);
    }

    // 官方词汇独有事件（修复读侧词汇后必须整段可读）。
    {
        stage_fixture(&root, "v4-official-vocab");
        let restored = backend
            .load(&dsh_session::session_id("official-vocab"))
            .await
            .expect("load official vocabulary");
        for kind in [
            "job/registered",
            "job/settled",
            "team/mode",
            "working-directory/change",
            "workspace-root/change",
            "action-cards/decision",
        ] {
            assert!(
                restored.events.iter().any(|event| event.type_ == kind),
                "official event {kind} readable"
            );
        }
    }

    // 撕裂尾帧：可恢复前缀（读侧不抛、不半发布；暴露的行 = 物理前缀里
    // 完整换行终止的记录，与官方 recoverable-tail 语义一致）。
    {
        let stored = fixture("v4-torn-tail");
        stage_fixture(&root, "v4-torn-tail");
        let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&stored.bytes)
            .expect("torn frames scan");
        let torn_start = scan.torn_start.expect("torn fixture has torn tail");
        let prefix = dsh_session_persistence_jsonl::decompress_zstd_prefix(&stored.bytes[torn_start..]);
        let complete_rows = prefix.iter().filter(|byte| **byte == b'\n').count() as i64;
        // 前置完整事件帧携带的事件行数（首帧是 header，不计入）。
        let mut prior_events = 0_i64;
        for frame in scan.frames.iter().skip(1) {
            let plaintext =
                dsh_session_persistence_jsonl::decompress_zstd_frame(&stored.bytes[frame.start..frame.end])
                    .expect("complete body frame");
            prior_events += plaintext.iter().filter(|byte| **byte == b'\n').count() as i64;
        }
        let metadata = backend
            .read_list_metadata(&dsh_session::session_id("official-torn"))
            .await
            .expect("torn metadata readable");
        assert_eq!(
            metadata.last_seq,
            prior_events + complete_rows - 1,
            "exposed rows = complete plaintext rows of the recoverable prefix"
        );
    }

    close_ctx(&ctx).await;
    drop(backend);
    let _ = std::fs::remove_dir_all(&root);
}

/// v0/v1 时代物理打包行（text-chunks / reasoning-chunks / tool-call-chunks）
/// 的展开等价性：官方 `expandAssistantChunkRun` 语义（seq0+i、time 累加 dt、
/// 三种 delta 形状）。
#[test]
fn legacy_packed_rows_expand_like_official() {
    let stored = fixture("v3-packed-rows");
    let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&stored.bytes).expect("frames");
    let mut plaintext = String::new();
    for frame in &scan.frames {
        plaintext.push_str(&String::from_utf8(
            dsh_session_persistence_jsonl::decode_zstd_frames(&stored.bytes, std::slice::from_ref(frame))
                .expect("frame plaintext")
                .into_iter()
                .next()
                .expect("one buffer"),
        )
        .expect("utf8"));
    }
    let mut events = Vec::new();
    for line in plaintext.lines().skip(1) {
        let record: Value = serde_json::from_str(line).expect("row json");
        events.extend(dsh_session::decode_storage_record(&record).expect("storage record"));
    }
    assert_eq!(events.len(), 6, "3+1+2 packed members expand in order");
    let texts: Vec<&str> = events[..3]
        .iter()
        .map(|event| event.data["chunk"]["text"].as_str().expect("delta text"))
        .collect();
    assert_eq!(texts, ["你", "好", "呀"]);
    for (index, event) in events.iter().enumerate() {
        assert_eq!(event.seq.get(), index as u64, "dense expansion");
        assert_eq!(event.type_, "assistant/chunk");
        assert_eq!(event.data["turn"], 1);
        assert_eq!(event.data["step"], 1);
    }
    assert_eq!(events[0].time, 0);
    assert_eq!(events[1].time, 1);
    assert_eq!(events[2].time, 2);
    assert_eq!(events[3].time, 4, "reasoning run starts at time0");
    let tool = &events[4];
    assert_eq!(tool.data["chunk"]["type"], "tool-call-delta");
    assert_eq!(tool.data["chunk"]["id"], "call-1");
    assert_eq!(tool.data["chunk"]["argumentsDelta"], "{");
    assert_eq!(events[5].data["chunk"]["argumentsDelta"], "}");
    assert_eq!(events[5].time, 8, "tool run time0 + dt");
}


// ---------------------------------------------------------------------------
// 负向对照：官方拒绝的输入，Rust 读侧同样拒绝（扩兼容未放松校验）
// ---------------------------------------------------------------------------

#[test]
fn official_refusals_stay_refused() {
    // 非法 origin（合法集只有 subagent|side）。
    let bad_origin = official_header_line(
        "official-bad-origin",
        9_000,
        None,
        None,
        false,
        Some("bogus"),
        0,
        None,
    );
    let bytes = official_zstd(&bad_origin, &[String::new()]);
    let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&bytes).expect("frames");
    let line = dsh_session_persistence_jsonl::decode_zstd_header_line(
        &bytes[scan.frames[0].start..scan.frames[0].end],
    )
    .expect("header line");
    assert!(
        dsh_session_persistence_jsonl::parse_header_meta(&line).is_none(),
        "origin \"bogus\" must stay refused"
    );

    // V4 header 携带 seedLength（V4 帧化禁止）。
    let seeded_header = format!(
        "{}\n",
        json!({"type": "session", "version": 4, "id": "official-seed-length",
            "createdAt": 1, "seedLength": 3, "isSeeded": true,
            "delegationDepth": 0})
    );
    let line = seeded_header.trim_end();
    assert!(
        dsh_session_persistence_jsonl::parse_header_meta(line).is_none(),
        "V4 header with seedLength must stay refused"
    );

    // 未知事件类型缺 ignorable 标记（官方 refuse 语义）。
    let header = official_header_line("official-unknown-required", 9_100, None, None, false, None, 0, None);
    let rows = vec![event_row(
        "future/plugin-event",
        0,
        0,
        json!({"payload": 1}),
        None,
        None,
        None,
    )];
    let bytes = official_zstd(&header, &[lines_jsonl(&rows)]);
    let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&bytes).expect("frames");
    let header_line = dsh_session_persistence_jsonl::decode_zstd_header_line(
        &bytes[scan.frames[0].start..scan.frames[0].end],
    )
    .expect("header line");
    let mut scanner =
        dsh_session::format_v4::V4Decoder::new(
            serde_json::from_str::<Value>(&header_line).expect("header json"),
            dsh_session::format_v4::V4Recovery::RecoverableTail,
        )
        .expect("decoder");
    // 未知识件的「必需」变体是硬拒绝：owned structural refusal 先于
    // recoverable-tail 抑制（官方 assertV4RowAdmission 同语义）。
    let error = scanner
        .decode_row(rows[0].clone())
        .expect_err("unknown required row is a hard refusal");
    assert!(error.contains("unknown required V4 event"));

    // seq 空洞（官方 dense-seq 契约）。
    let rows = vec![
        event_row("turn/start", 0, 0, json!({"turn": 1}), None, None, None),
        event_row("step/start", 2, 1, json!({"turn": 1, "step": 1}), None, None, None),
    ];
    let header = official_header_line("official-seq-gap", 9_200, None, None, false, None, 0, None);
    let bytes = official_zstd(&header, &[lines_jsonl(&rows)]);
    let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&bytes).expect("frames");
    let header_line = dsh_session_persistence_jsonl::decode_zstd_header_line(
        &bytes[scan.frames[0].start..scan.frames[0].end],
    )
    .expect("header line");
    let mut scanner = dsh_session::format_v4::V4Decoder::new(
        serde_json::from_str::<Value>(&header_line).expect("header json"),
        dsh_session::format_v4::V4Recovery::Strict,
    )
    .expect("decoder");
    assert!(scanner.decode_row(rows[0].clone()).is_ok());
    assert!(
        scanner.decode_row(rows[1].clone()).is_err(),
        "seq gap must stay refused in strict mode"
    );
}

// ---------------------------------------------------------------------------
// 4.2 冷读行为锁定与量化（官方 4fb2e4d4fd / 0601f94e2d / v0.2.1 yield 对齐）
// ---------------------------------------------------------------------------

/// 冷读量化：首次列表 = 编码检查遍历为每个代际文件解压一次 header；
/// 复用后（文件未变）的列表 = 零 header 解压（只 readdir + stat）。
/// 文件被改写后仅该目录重新解压一次。
#[tokio::test]
async fn listing_header_reuse_quantified_on_official_fixtures() {
    let _serial = BACKEND_SERIAL.lock();
    let root = temp_root("cache");
    let names = [
        "v4-minimal-session",
        "v4-multiframe-batched",
        "v4-origin-side",
        "v4-seeded",
        "v4-source-refs-replace",
        "v4-official-vocab",
    ];
    for name in names {
        stage_fixture(&root, name);
    }
    let (ctx, backend) = install_backend(&root).await;

    // 冷读：编码检查（ensure_root_encoding）完成全部首帧解压。
    let (cold_decodes, cold_bytes) = {
        dsh_session_persistence_jsonl::take_header_read_stats();
        let listed = backend.list().await.expect("cold list");
        assert_eq!(listed.len(), names.len());
        dsh_session_persistence_jsonl::take_header_read_stats()
    };
    assert_eq!(
        cold_decodes,
        names.len() as u64,
        "cold listing decodes exactly one header frame per generation file"
    );
    assert!(cold_bytes > 0, "cold listing decompresses header bytes");

    // 热读：文件代未变 → 零解压（官方 listedHeaders 复用语义）。
    let (warm_decodes, warm_bytes) = {
        dsh_session_persistence_jsonl::take_header_read_stats();
        let listed = backend.list().await.expect("warm list");
        assert_eq!(listed.len(), names.len());
        dsh_session_persistence_jsonl::take_header_read_stats()
    };
    assert_eq!(
        (warm_decodes, warm_bytes),
        (0, 0),
        "warm listing must not decompress any header frame"
    );

    // 单个文件被改写（追加一个事件帧，文件代变化）→ 仅该目录重读一次。
    let target = dsh_session_persistence_jsonl::session_dir(
        &root.to_string_lossy(),
        None,
        &dsh_session::session_id("official-minimal"),
    )
    .join("session.v4.jsonl.zstd");
    let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&std::fs::read(&target).unwrap())
        .unwrap();
    let extra = dsh_session_persistence_jsonl::compress_zstd_frame(
        format!(
            "{}\n",
            json!({"type":"ignorable-marker","seq":8,"time":99,"ignorable":true,"data":{}})
        )
        .as_bytes(),
    )
    .unwrap();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&target)
        .unwrap();
    use std::io::Write;
    file.write_all(&extra).unwrap();
    drop(file);
    let _ = scan;
    let (invalidate_decodes, _) = {
        dsh_session_persistence_jsonl::take_header_read_stats();
        let listed = backend.list().await.expect("post-append list");
        assert_eq!(listed.len(), names.len());
        dsh_session_persistence_jsonl::take_header_read_stats()
    };
    assert_eq!(
        invalidate_decodes, 1,
        "only the changed Session directory re-reads its header"
    );

    // 删除一个 Session → 缓存条目随本轮列表重建而丢弃，行数减少。
    let stale = dsh_session_persistence_jsonl::session_dir(
        &root.to_string_lossy(),
        None,
        &dsh_session::session_id("official-vocab"),
    );
    std::fs::remove_dir_all(&stale).unwrap();
    let listed = backend.list().await.expect("post-delete list");
    assert_eq!(listed.len(), names.len() - 1, "deleted session leaves the listing");

    close_ctx(&ctx).await;
    drop(backend);
    let _ = std::fs::remove_dir_all(&root);
}

/// 每行的冷读帧读取量（读字节 = 压缩帧字节，解压字节 = 明文字节），
/// 量化自官方 fixture（v4_artifact framing：physical/plaintext/frames）。
#[test]
fn fixture_level_cold_read_byte_accounting() {
    for case in [
        "v4-minimal-session",
        "v4-multiframe-batched",
        "v4-origin-side",
        "v4-seeded",
        "v4-source-refs-replace",
        "v4-official-vocab",
        "v4-torn-tail",
        "v3-packed-rows",
    ] {
        let stored = fixture(case);
        let path = fixture_path(case);
        let header_bytes = first_plaintext_line(&stored);
        let header: Value =
            serde_json::from_str(std::str::from_utf8(&header_bytes).unwrap().trim_end()).unwrap();
        if header["version"] != 4 || stored.torn {
            // 历史 v3 打包行 fixture 不在 V4 双遍校验范围（§5）；撕裂尾帧
            // 只做结构量化（validate_v4_artifact 要求完整末帧）。
            let scan = dsh_session_persistence_jsonl::scan_zstd_frames(&stored.bytes).unwrap();
            println!(
                "{case}: complete_frames={} torn={} physical_bytes={} (structural scan)",
                scan.frames.len(),
                scan.torn_start.is_some(),
                stored.bytes.len()
            );
            continue;
        }
        let expected_id = header["id"].as_str().unwrap().to_owned();
        let verified = dsh_session_persistence_jsonl::v4_artifact::validate_v4_artifact(
            &path,
            stored.compression,
            &expected_id,
            &|| false,
        )
        .unwrap_or_else(|error| panic!("{case}: {error}"));
        let framing = &verified.framing;
        println!(
            "{case}: frames={} physical_bytes={} plaintext_bytes={} recovered_tail={}",
            framing.frames, framing.physical_bytes, framing.plaintext_bytes, framing.recovered_tail
        );
        // 冷读首帧只占整份日志的一小部分（header-only 契约的量化上界）。
        if framing.frames > 1 {
            assert!(
                framing.plaintext_bytes > 0 && framing.physical_bytes >= framing.frames,
                "{case} framing accounting is coherent"
            );
        }
    }
}
