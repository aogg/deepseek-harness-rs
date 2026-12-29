//! #4 启动扫描异步化的就绪与发现等价性测试：安装不扫描、后台发现置位就绪、
//! 发现完成后的列表结果与全量扫描一致（消失会话的缓存条目随 swap 丢弃）。

use std::time::Duration;

use super::*;
use crate::format::{log_path, session_dir};
use cordis::Context;
use dsh_session::{SESSION_FORMAT_VERSION, session_id};

fn test_header(id: &str, cwd: Option<&str>) -> SessionHeader {
    SessionHeader {
        version: SESSION_FORMAT_VERSION,
        id: session_id(id),
        created_at: 1,
        cwd: cwd.map(str::to_string),
        parent_session: None,
        is_seeded: false,
        origin: None,
        delegation_depth: None,
        agent_preset: None,
    }
}

/// 在临时根下落盘一个最小会话目录（v4 zstd 空日志）。
fn write_session(root: &Path, id: &str, cwd: Option<&str>) -> PathBuf {
    let ctx = Context::root();
    let backend = JsonlSessionPersistence::install(
        &ctx,
        JsonlConfig {
            root: root.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .unwrap();
    let header = test_header(id, cwd);
    let bytes = backend
        .encode_materialization(&header, SessionLogOffset::ZERO, &[])
        .unwrap();
    let file = log_path(
        &root.to_string_lossy(),
        cwd,
        &session_id(id),
        JsonlCompression::Zstd,
    );
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, &bytes).unwrap();
    file
}

fn fresh_backend(root: &Path) -> std::sync::Arc<JsonlSessionPersistence> {
    let ctx = Context::root();
    JsonlSessionPersistence::install(
        &ctx,
        JsonlConfig {
            root: root.to_string_lossy().into_owned(),
            ..Default::default()
        },
    )
    .unwrap()
}

/// ① 就绪不被发现阻塞：install 不触发任何扫描；后台发现任务在安装调用方
/// 继续运行的同时完成遍历并置位就绪门（root_encoding_check）。
#[tokio::test]
async fn install_returns_without_scanning_and_background_discovery_sets_the_gate() {
    let root = std::env::temp_dir().join(format!(
        "dsh-startup-discovery-{}",
        uuid::Uuid::new_v4()
    ));
    for index in 0..24 {
        write_session(&root, &format!("discovery-{index:02}"), Some("/tmp/work"));
    }

    let backend = fresh_backend(&root);
    assert!(
        !backend.root_encoding_check.initialized(),
        "install must not run the corpus walk inline"
    );
    assert!(
        backend.start_background_discovery(),
        "a runtime is available inside the test"
    );
    // 当前线程运行时里 spawn 的任务尚未被轮询：门仍未置位——调用方（就绪
    // 信号）此刻已可继续，不被全量扫描串行阻塞。
    assert!(
        !backend.root_encoding_check.initialized(),
        "start_background_discovery must return before the walk completes"
    );

    // 让后台任务运行到完成：门由后台发现置位，且列表缓存已预热。
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !backend.root_encoding_check.initialized() {
        assert!(
            std::time::Instant::now() < deadline,
            "background discovery never completed"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    backend.ensure_root_encoding().await.unwrap();
    let session_dir = session_dir(
        &root.to_string_lossy(),
        Some("/tmp/work"),
        &session_id("discovery-00"),
    );
    assert!(
        backend.listed_headers.lock().contains_key(&session_dir),
        "the background walk must prime the listing cache"
    );

    // 无运行时的线程上保持回退语义：返回 false（首次使用时仍内联扫描）。
    // 用一个从未发现过的全新后端实例，避免命中已完成的就绪门短路。
    let fallback_probe = {
        let backend = fresh_backend(&root);
        std::thread::spawn(move || backend.start_background_discovery())
            .join()
            .expect("probe thread must not panic")
    };
    assert!(
        !fallback_probe,
        "without a Tokio runtime the discovery stays inline on first use"
    );

    let _ = tokio::fs::remove_dir_all(&root).await;
}

/// ② 后台发现完成后的列表结果与全量扫描完全一致：消失会话既不出现在列表
/// 中，其列表缓存条目也在整体替换时被丢弃。
#[tokio::test]
async fn background_discovery_listing_matches_full_scan_and_drops_vanished_entries() {
    let root = std::env::temp_dir().join(format!(
        "dsh-discovery-equivalence-{}",
        uuid::Uuid::new_v4()
    ));
    for id in ["alpha", "beta", "gamma"] {
        write_session(&root, id, Some("/tmp/equivalence"));
    }

    let backend = fresh_backend(&root);
    assert!(backend.start_background_discovery());
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while !backend.root_encoding_check.initialized() {
        assert!(
            std::time::Instant::now() < deadline,
            "background discovery never completed"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let listed = |headers: &[SessionHeader]| {
        let mut ids: Vec<String> = headers
            .iter()
            .map(|header| header.id.as_str().to_string())
            .collect();
        ids.sort();
        ids
    };

    let warm = listed(&SessionPersistenceApi::list(backend.as_ref()).await.unwrap());
    assert_eq!(warm, vec!["alpha", "beta", "gamma"]);

    // gamma 从磁盘消失：随后的一次列表即全量扫描语义——gamma 不再出现，
    // 且其缓存条目被整体替换丢弃。
    let gamma_dir = session_dir(
        &root.to_string_lossy(),
        Some("/tmp/equivalence"),
        &session_id("gamma"),
    );
    std::fs::remove_dir_all(&gamma_dir).unwrap();

    let after_vanish = listed(&SessionPersistenceApi::list(backend.as_ref()).await.unwrap());
    assert_eq!(after_vanish, vec!["alpha", "beta"]);
    assert!(
        !backend.listed_headers.lock().contains_key(&gamma_dir),
        "the vanished session's cache entry must be dropped by the wholesale swap"
    );

    // 对照组：同一棵目录树上的全新后端（冷缓存全量扫描）给出相同结果。
    let reference = fresh_backend(&root);
    let full_scan = listed(&SessionPersistenceApi::list(reference.as_ref()).await.unwrap());
    assert_eq!(after_vanish, full_scan);

    // 头部字段也要逐字段一致（不只 id 集合）。
    let mut warm_headers = SessionPersistenceApi::list(backend.as_ref()).await.unwrap();
    let mut scan_headers = SessionPersistenceApi::list(reference.as_ref()).await.unwrap();
    let key = |header: &SessionHeader| header.id.as_str().to_string();
    warm_headers.sort_by_key(key);
    scan_headers.sort_by_key(key);
    assert_eq!(warm_headers.len(), scan_headers.len());
    for (warm, scanned) in warm_headers.iter().zip(scan_headers.iter()) {
        assert_eq!(warm.id, scanned.id);
        assert_eq!(warm.cwd, scanned.cwd);
        assert_eq!(warm.created_at, scanned.created_at);
        assert_eq!(warm.version, scanned.version);
        assert_eq!(warm.is_seeded, scanned.is_seeded);
    }

    let _ = tokio::fs::remove_dir_all(&root).await;
}
