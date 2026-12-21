//! Event-driven wake tests for the abort/exit seam (#3 轮询改事件驱动).
//!
//! Contract: `abort_event: None` keeps the legacy 15 ms predicate poll; a
//! carried watch event must wake the abort watcher and exit waiters at the
//! event instant (well under one tick), and dropping the event source must
//! degrade back to the predicate poll without losing closure-only aborts.

use dsh_subprocess::*;
use dsh_subprocess_local::{SpawnInternals, spawn_subprocess};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn spec(
    mode: &str,
    rest: &[&str],
    signal: Option<SubprocessAbort>,
    abort_event: Option<tokio::sync::watch::Receiver<bool>>,
) -> SubprocessSpawnSpec {
    let mut argv = vec![
        env!("CARGO_BIN_EXE_child").to_string(),
        mode.to_string(),
    ];
    argv.extend(rest.iter().map(|value| (*value).to_string()));
    SubprocessSpawnSpec {
        argv,
        cwd: std::env::temp_dir().to_string_lossy().into(),
        stdio: SubprocessStdio {
            stdin: SubprocessStdinMode::Ignore,
            stdout: SubprocessOutputMode::Collect(SubprocessCollect {
                max_bytes: 4096,
                spill: None,
            }),
            stderr: SubprocessOutputMode::Collect(SubprocessCollect {
                max_bytes: 4096,
                spill: None,
            }),
        },
        grace_ms: 100,
        signal,
        abort_event,
        env: None,
    }
}

fn never() -> SubprocessAbort {
    Arc::new(|| false)
}

fn flag_predicate(flag: &Arc<AtomicBool>) -> SubprocessAbort {
    let flag = Arc::clone(flag);
    Arc::new(move || flag.load(Ordering::SeqCst))
}

/// (a) Abort event wakes the terminate watcher at the event instant: the
/// predicate never flips, so only the event can fire the escalation. A
/// regressed 15 ms-poll watcher never sees the abort and the assertion
/// window closes long before the child's own exit.
#[tokio::test]
async fn abort_event_fires_termination_without_predicate_poll() {
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = spawn_subprocess(
        spec("sleep", &["5000"], Some(never()), Some(rx)),
        SpawnInternals::default(),
    )
    .unwrap();
    // Let the abort watcher settle onto its event wait.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let fired_at = Arc::new(Mutex::new(None::<Instant>));
    let fired_for_task = Arc::clone(&fired_at);
    let sender = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        *fired_for_task.lock().unwrap() = Some(Instant::now());
        let _ = tx.send_replace(true);
    });

    // Exit-side contract: `false` = the wait left through the abort arm.
    // The fired event reaches the waiter's own abort arm instantly, which
    // is the direct evidence that the event wakes waiters without a poll
    // tick; the watcher's terminate is proven separately by `done()`
    // settling long before the child's own exit.
    let aborted = tokio::time::timeout(Duration::from_secs(2), handle.wait_for_exit(Some(never())))
        .await
        .expect("abort event must resolve the wait long before the child exits on its own");
    assert!(
        !aborted,
        "the fired event must exit the wait through the abort path (false)"
    );
    sender.await.unwrap();

    let sent = fired_at
        .lock()
        .unwrap()
        .expect("event fired before the wait resolved");
    let reaction = sent.elapsed();
    assert!(
        reaction < Duration::from_millis(200),
        "event-driven abort must wake the waiter immediately, took {reaction:?} (a 15 ms poll would never see it)"
    );

    // The watcher's terminate escalation must also have landed: the tree
    // settles well inside the child's own 5 s lifetime.
    tokio::time::timeout(Duration::from_secs(2), handle.done())
        .await
        .expect("terminated tree settles inside the child's own lifetime")
        .expect("terminated tree settles cleanly");
}

/// (b1) Closure-only abort (no event) keeps the legacy poll: a predicate
/// flip still starts the terminate escalation.
#[tokio::test]
async fn closure_only_abort_still_terminates_via_poll() {
    let flag = Arc::new(AtomicBool::new(false));
    let handle = spawn_subprocess(
        spec("sleep", &["5000"], Some(flag_predicate(&flag)), None),
        SpawnInternals::default(),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    flag.store(true, Ordering::SeqCst);
    let exited = tokio::time::timeout(Duration::from_secs(2), handle.wait_for_exit(Some(never())))
        .await
        .expect("closure-only abort must still terminate the tree");
    assert!(exited);
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "legacy poll reacts within a few ticks, took {:?}",
        started.elapsed()
    );
}

/// (b2) Closure-only predicate keeps resolving `wait_for_exit` through the
/// legacy probe even while a sibling event channel exists on the spawn spec.
#[tokio::test]
async fn closure_only_wait_predicate_still_resolves() {
    let flag = Arc::new(AtomicBool::new(false));
    let handle = spawn_subprocess(
        spec("sleep", &["5000"], Some(never()), None),
        SpawnInternals::default(),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    flag.store(true, Ordering::SeqCst);
    let aborted = tokio::time::timeout(
        Duration::from_secs(2),
        handle.wait_for_exit(Some(flag_predicate(&flag))),
    )
    .await
    .expect("closure-only wait predicate must resolve");
    assert!(
        !aborted,
        "a predicate flip must exit the wait through the abort path (false), not the tree-exit path"
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "legacy probe reacts within a few ticks, took {:?}",
        started.elapsed()
    );
}

/// (drop, watcher side) A predicate flip with nobody awake is invisible to
/// the event wait; dropping the event source must degrade the watcher back
/// to the predicate poll so the closure still lands.
#[tokio::test]
async fn dropped_event_source_degrades_watcher_to_predicate_poll() {
    let flag = Arc::new(AtomicBool::new(false));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = spawn_subprocess(
        spec("sleep", &["5000"], Some(flag_predicate(&flag)), Some(rx)),
        SpawnInternals::default(),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let started = Instant::now();
    // Flip while the watcher sleeps on `changed()` — no wake is delivered.
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Dropping the source ends the event stream: the watcher must degrade.
    drop(tx);

    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.done())
        .await
        .expect("degraded watcher must still terminate on the closure flip");
    outcome.expect("terminated tree settles");
    assert!(
        started.elapsed() < Duration::from_millis(1_500),
        "degraded poll reacts promptly, took {:?}",
        started.elapsed()
    );
}

/// (drop, wait side) Same degradation for the `wait_for_exit` abort arm: a
/// predicate flip nobody wakes resolves once the event source drops.
#[tokio::test]
async fn dropped_event_source_degrades_wait_to_predicate_poll() {
    let flag = Arc::new(AtomicBool::new(false));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let handle = spawn_subprocess(
        spec("sleep", &["5000"], Some(never()), Some(rx)),
        SpawnInternals::default(),
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;

    let waiter_flag = Arc::clone(&flag);
    let waiter = {
        let handle = handle.clone();
        let pred: SubprocessAbort = Arc::new(move || waiter_flag.load(Ordering::SeqCst));
        tokio::spawn(async move { handle.wait_for_exit(Some(pred)).await })
    };
    // The wait is now parked on `changed()`; flip the predicate unobserved,
    // then drop the source to force the legacy-poll degradation.
    tokio::time::sleep(Duration::from_millis(50)).await;
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(tx);

    let started = Instant::now();
    let aborted = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("degraded wait must resolve via the predicate poll")
        .unwrap();
    assert!(
        !aborted,
        "the closure flip must exit the wait through the abort path (false), not the tree-exit path"
    );
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "degraded probe reacts promptly, took {:?}",
        started.elapsed()
    );
}

/// (c) Tree exit is reported immediately after settlement: the exit event
/// fires before `done()` resolves, so the wait must confirm without
/// consuming a 15 ms probe tick.
#[tokio::test]
async fn tree_exit_event_settles_wait_without_probe_tick() {
    let handle = spawn_subprocess(spec("exit", &["0"], None, None), SpawnInternals::default())
        .unwrap();
    let outcome = tokio::time::timeout(Duration::from_secs(2), handle.done())
        .await
        .expect("short child settles")
        .expect("child exits cleanly");
    assert_eq!(outcome.exit_code, Some(0));

    let started = Instant::now();
    let exited = handle.wait_for_exit(Some(never())).await;
    assert!(exited);
    assert!(
        started.elapsed() < Duration::from_millis(15),
        "exit event must settle the wait without a probe tick, took {:?}",
        started.elapsed()
    );
}

/// (c) A waiter parked before the exit is woken by the event when the child
/// leaves — no periodic probing keeps the wait alive in between.
#[tokio::test]
async fn tree_exit_event_wakes_waiters_waiting_before_exit() {
    let handle = spawn_subprocess(spec("sleep", &["300"], None, None), SpawnInternals::default())
        .unwrap();
    let waiter = {
        let handle = handle.clone();
        tokio::spawn(async move { handle.wait_for_exit(Some(never())).await })
    };
    // Park the waiter well before the child exits.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let exited = tokio::time::timeout(Duration::from_secs(2), waiter)
        .await
        .expect("tree exit event wakes the parked waiter")
        .expect("waiter task completes");
    assert!(exited);
}
