//! Event-aware cancel-wait tests (#3 轮询改事件驱动).
//!
//! `wait_for_cancel` contract: a carried abort event wakes the wait at the
//! event instant (well under one poll tick), a pre-fired event resolves the
//! first pre-check immediately, and a dropped event source degrades to the
//! legacy 10 ms predicate poll so closure-only sources still resolve.

use super::transport::wait_for_cancel;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

fn never() -> Arc<dyn Fn() -> bool + Send + Sync> {
    Arc::new(|| false)
}

/// A pre-fired event resolves the wait on the first pre-check: no predicate
/// is needed at all, so a poll-only implementation would hang forever.
#[tokio::test]
async fn pre_fired_event_resolves_without_predicate() {
    let (tx, rx) = tokio::sync::watch::channel(false);
    tx.send_replace(true);

    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(1), wait_for_cancel(None, Some(rx)))
        .await
        .expect("a fired event resolves the wait with no predicate to poll");
    assert!(
        started.elapsed() < Duration::from_millis(10),
        "pre-fired event resolves on the first pre-check, took {:?}",
        started.elapsed()
    );
}

/// A live event wakes the parked wait at the abort instant even though the
/// predicate never flips — a poll-only implementation never resolves.
#[tokio::test]
async fn event_wakes_the_wait_without_predicate_poll() {
    let (tx, rx) = tokio::sync::watch::channel(false);
    let cancelled = never();

    let waiter = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_secs(1),
            wait_for_cancel(Some(cancelled), Some(rx)),
        )
        .await
        .expect("the abort event must resolve the wait")
    });
    // Park the waiter on `changed()` before firing.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    tx.send_replace(true);
    waiter.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(10),
        "event wakes the wait at the abort instant, took {:?}",
        started.elapsed()
    );
}

/// A dropped event source degrades to the legacy predicate poll: a
/// closure-side flip that nobody wakes still resolves the wait.
#[tokio::test]
async fn dropped_event_source_still_resolves_via_predicate_poll() {
    let flag = Arc::new(AtomicBool::new(false));
    let (tx, rx) = tokio::sync::watch::channel(false);
    let pred_flag = Arc::clone(&flag);
    let cancelled: Arc<dyn Fn() -> bool + Send + Sync> =
        Arc::new(move || pred_flag.load(Ordering::SeqCst));

    let waiter = tokio::spawn(async move {
        tokio::time::timeout(
            Duration::from_secs(2),
            wait_for_cancel(Some(cancelled), Some(rx)),
        )
        .await
        .expect("the degraded poll must resolve after the source drops")
    });
    // Park the wait on the event, flip the closure unobserved, then drop
    // the source: the degradation must rediscover the flip.
    tokio::time::sleep(Duration::from_millis(50)).await;
    flag.store(true, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop(tx);

    let started = Instant::now();
    waiter.await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "degraded poll reacts promptly after the source drops, took {:?}",
        started.elapsed()
    );
}
