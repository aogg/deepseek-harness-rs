//! A7「cordis 事件分发契约钉住」golden 测试。
//!
//! 目的：在「监听者全 Rust」窗口（#8 cordis 扇出优化）重做事件总线之前，把
//! [`cordis::EventsService`] 的分发语义钉死。未来重做实现时，本文件不许改动、
//! 必须保持全绿；任何一条变红都说明分发契约被破坏。
//!
//! 红线：这些测试只读 `crates/vendor/cordis/src/**`，不修改任何实现。
//!
//! 契约维度 → 测试映射：
//! 1. emit_raw：每监听者独立 `tokio::spawn`，某监听者 future panic / 返回错误
//!    不影响其他监听者：
//!    - `emit_listener_future_panic_does_not_prevent_other_listeners`
//!    - `emit_listener_error_return_does_not_prevent_other_listeners`
//!    - `emit_listeners_run_concurrently_in_independent_spawns`
//! 2. emit_raw：每个监听者拿到 args 的独立克隆（Vec 层独立；元素 Arc 浅共享，
//!    与 TS spread 语义对齐，非深拷贝）：
//!    - `emit_each_listener_receives_independent_args_vec_sharing_elements`
//! 3. waterfall：按注册顺序串行 await（洋葱模型）；监听者不调 `next` 即否决
//!    后续整条链并返回自身值：
//!    - `waterfall_runs_in_order_and_innermost_fallback_flows_through_next`
//!    - `waterfall_listener_without_next_vetoes_rest_and_returns_its_value`
//!    - `waterfall_inner_listener_veto_yields_dummy_to_outer_next`
//! 4. 无 bail 值时全部按序执行并返回 `None`（serial/bail 签名
//!    `Option<ArcValue>`）；waterfall 全链调 `next` 时 fallback 执行、其值经
//!    `next` 传递：
//!    - `serial_runs_all_listeners_in_order_and_returns_none_without_bail`
//!    - `serial_and_bail_share_identical_stop_at_first_bail_semantics`
//! 5. `collect(DispatchMode::Emit)` 的过滤/上下文行为（快照不执行、prepend
//!    保序、filter 过滤、global 绕过、this_arg 优先、internal/dispatch 预钩子）：
//!    - `collect_emit_mode_returns_snapshot_without_running_listeners`
//!    - `collect_emit_mode_context_filter_and_global_bypass`
//!    - `collect_listener_context_prefers_this_arg_over_registration_context`
//!    - `internal_dispatch_prehook_runs_on_collect_but_does_not_filter_listeners`
//! 6. 事件名精确过滤：监听者只收到自己订阅的事件名：
//!    - `listener_only_receives_its_subscribed_event_name`
//!
//! 「现状即契约」处均有注释：这些行为当前没有别的上报/观测通道，重做时保持
//! 行为不变即可，不要求引入新机制。

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use cordis::{
    ArcValue, Context, DispatchMode, EventOptions, Listener, ListenerOutcome, NextFn, arc,
    downcast, downcast_arc,
};
use parking_lot::Mutex;
use tokio::sync::Notify;

// ---------------------------------------------------------------------------
// 公共小工具
// ---------------------------------------------------------------------------

/// 跨监听者与主线程共享的顺序/次数追踪（parking_lot 无毒锁：监听者 panic
/// 不会让后续断言中毒）。
#[derive(Clone)]
struct Trace(Arc<Mutex<Vec<String>>>);

impl Trace {
    fn new() -> Self {
        Self(Arc::default())
    }

    fn push(&self, step: impl Into<String>) {
        self.0.lock().push(step.into());
    }

    fn steps(&self) -> Vec<String> {
        self.0.lock().clone()
    }
}

/// 从闭包构造注册用的监听者（`cordis::Listener` 的 Fn 包装）。
fn listener<F, Fut>(f: F) -> Arc<Listener>
where
    F: Fn(&Context, Vec<ArcValue>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ListenerOutcome> + Send + 'static,
{
    Arc::new(move |ctx: &Context, args: Vec<ArcValue>| Box::pin(f(ctx, args)))
}

/// 有限时间内等待计数器到达目标值。emit 路径的监听者跑在 spawn 出去的后台
/// 任务里，必须轮询等待而不是同步断言。
async fn wait_for_hits(counter: &AtomicUsize, target: usize, what: &'static str) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while counter.load(Ordering::SeqCst) < target {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timeout waiting for {what}"));
}

/// emit 路径专用：给 spawn 出去的监听者任务留出调度时间。
async fn settle_emit() {
    tokio::time::sleep(Duration::from_millis(100)).await;
}

// ---------------------------------------------------------------------------
// 维度 1：emit_raw —— 每监听者独立 tokio::spawn，future 失败彼此隔离
// ---------------------------------------------------------------------------

/// 监听者 future 在执行期 panic：spawn 任务把 panic 隔离掉（JoinHandle 被
/// `let _ =` 丢弃），同事件的其他监听者照常执行，emit 调用方也不受影响。
/// 现状即契约：spawn 任务的 panic 没有任何上报通道，纯粹被隔离丢弃。
/// 注意边界：panic 必须发生在 future 执行期；监听者闭包同步构造阶段
///（`callback(&ctx, args.clone())`）的 panic 仍在 emit 调用线程上传播，
/// 那是另一条现状语义，此处不测。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_listener_future_panic_does_not_prevent_other_listeners() {
    let ctx = Context::root();
    let survivor_hits = Arc::new(AtomicUsize::new(0));

    let panicking: Arc<Listener> = listener(|_, _| async move {
        panic!("controlled listener future panic");
    });
    let hits = survivor_hits.clone();
    let survivor: Arc<Listener> = listener(move |_, _| {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            None
        }
    });

    ctx.on("golden/panic", panicking, EventOptions::default())
        .await;
    ctx.on("golden/panic", survivor, EventOptions::default())
        .await;

    ctx.emit("golden/panic", vec![arc("payload".to_owned())]);

    wait_for_hits(&survivor_hits, 1, "survivor listener to run").await;
    assert_eq!(
        survivor_hits.load(Ordering::SeqCst),
        1,
        "同事件的存活监听者必须仍被执行"
    );
}

/// 监听者返回「错误/中止」值（`Some`）：emit 模式忽略一切监听者结果
///（`let _ = future.await`），其余监听者照常执行。
/// 现状即契约：emit 没有结果聚合、没有错误上报，结果被整体丢弃。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_listener_error_return_does_not_prevent_other_listeners() {
    let ctx = Context::root();
    let survivor_hits = Arc::new(AtomicUsize::new(0));

    let failing: Arc<Listener> = listener(|_, _| async move {
        Some(arc("listener failure".to_owned()))
    });
    let hits = survivor_hits.clone();
    let survivor: Arc<Listener> = listener(move |_, _| {
        let hits = hits.clone();
        async move {
            hits.fetch_add(1, Ordering::SeqCst);
            None
        }
    });

    ctx.on("golden/error", failing, EventOptions::default())
        .await;
    ctx.on("golden/error", survivor, EventOptions::default())
        .await;

    ctx.emit("golden/error", vec![arc("payload".to_owned())]);

    wait_for_hits(
        &survivor_hits,
        1,
        "survivor listener to run after a failing sibling",
    )
    .await;
}

/// 独立 spawn 的并发性证据：两个监听者中「先完成者通知、后完成者等待通知」，
/// 只有两者并发运行（各自独立 spawn）才能双双完成；串行执行会超时失败。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_listeners_run_concurrently_in_independent_spawns() {
    let ctx = Context::root();
    // second 先跑并发出许可；first 等到许可后才完成。
    let release_first = Arc::new(Notify::new());
    let done = Arc::new(AtomicUsize::new(0));

    let (waiter, done_c) = (release_first.clone(), done.clone());
    let first: Arc<Listener> = listener(move |_, _| {
        let waiter = waiter.clone();
        let done = done_c.clone();
        async move {
            waiter.notified().await;
            done.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    let (release, done_c2) = (release_first.clone(), done.clone());
    let second: Arc<Listener> = listener(move |_, _| {
        let release = release.clone();
        let done = done_c2.clone();
        async move {
            release.notify_one(); // 即使 first 尚未挂起，Notify 也会存下许可
            done.fetch_add(1, Ordering::SeqCst);
            None
        }
    });

    ctx.on("golden/concurrent", first, EventOptions::default())
        .await;
    ctx.on("golden/concurrent", second, EventOptions::default())
        .await;

    ctx.emit("golden/concurrent", vec![arc("payload".to_owned())]);

    wait_for_hits(
        &done,
        2,
        "both mutually-dependent listeners to complete concurrently",
    )
    .await;
}

// ---------------------------------------------------------------------------
// 维度 2：emit_raw —— 每监听者拿到 args 的独立克隆
// ---------------------------------------------------------------------------

/// emit_raw 对每个监听者做 `args.clone()`（events.rs）：
/// - Vec 层独立：监听者对自己 Vec 的增删不影响其他监听者；
/// - 元素 Arc 浅共享（与 TS spread 语义对齐）：所有监听者拿到同一底层对象，
///   `Arc::get_mut` 拿不到独占写权限；经内部可变性的写入互相可见。
/// 现状即契约：克隆深度是「容器克隆、元素共享」，不是深拷贝。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn emit_each_listener_receives_independent_args_vec_sharing_elements() {
    struct Payload(AtomicUsize);

    let ctx = Context::root();
    let payload = Arc::new(Payload(AtomicUsize::new(0)));

    let first_len = Arc::new(AtomicUsize::new(0));
    let second_len = Arc::new(AtomicUsize::new(0));
    let no_exclusive_mut = Arc::new(AtomicBool::new(false));
    let same_object = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicUsize::new(0));

    let (len1, mut1, done1) = (
        first_len.clone(),
        no_exclusive_mut.clone(),
        done.clone(),
    );
    let first: Arc<Listener> = listener(move |_, mut args| {
        let len1 = len1.clone();
        let mut1 = mut1.clone();
        let done = done1.clone();
        async move {
            let shared: Arc<Payload> = downcast_arc(&args[0]).expect("arg 0 is the payload");
            shared.0.fetch_add(1, Ordering::SeqCst); // 内部可变性写入
            args.push(arc("first-only".to_owned())); // 改自己的 Vec
            let mut probe = args[0].clone();
            // 元素被 emit_raw 的原 args 与其他监听者共享 => 拿不到独占写权限
            mut1.store(Arc::get_mut(&mut probe).is_none(), Ordering::SeqCst);
            len1.store(args.len(), Ordering::SeqCst);
            done.fetch_add(1, Ordering::SeqCst);
            None
        }
    });

    let (p2, len2, same2, done2) = (
        payload.clone(),
        second_len.clone(),
        same_object.clone(),
        done.clone(),
    );
    let second: Arc<Listener> = listener(move |_, args| {
        let p2 = p2.clone();
        let len2 = len2.clone();
        let same2 = same2.clone();
        let done = done2.clone();
        async move {
            let shared: Arc<Payload> = downcast_arc(&args[0]).expect("arg 0 is the payload");
            shared.0.fetch_add(1, Ordering::SeqCst);
            same2.store(Arc::ptr_eq(&p2, &shared), Ordering::SeqCst);
            len2.store(args.len(), Ordering::SeqCst);
            done.fetch_add(1, Ordering::SeqCst);
            None
        }
    });

    ctx.on("golden/args", first, EventOptions::default()).await;
    ctx.on("golden/args", second, EventOptions::default()).await;

    let arg: ArcValue = payload.clone(); // Arc<Payload> 直接 coerce 成 ArcValue
    ctx.emit("golden/args", vec![arg]);

    wait_for_hits(&done, 2, "both listeners to finish").await;
    assert_eq!(
        first_len.load(Ordering::SeqCst),
        2,
        "first 监听者对自己 Vec 的 push 生效"
    );
    assert_eq!(
        second_len.load(Ordering::SeqCst),
        1,
        "second 监听者的 Vec 不受 first push 影响（Vec 层独立克隆）"
    );
    assert!(
        no_exclusive_mut.load(Ordering::SeqCst),
        "共享 Arc 不得给出独占写权限（元素浅共享）"
    );
    assert!(
        same_object.load(Ordering::SeqCst),
        "second 收到的元素与发出的 payload 是同一底层对象"
    );
    assert_eq!(
        payload.0.load(Ordering::SeqCst),
        2,
        "两个监听者经各自收到的 ArcValue 写到同一底层对象"
    );
}

// ---------------------------------------------------------------------------
// 维度 3 + 4（waterfall 部分）：按注册顺序串行 await；不调 next 即否决
// ---------------------------------------------------------------------------

/// waterfall 洋葱模型：按注册顺序串行 await；每个监听者的最后一个参数是
/// `NextFn` 续延；链尾到达 fallback（只消费一次）；fallback 的值经 `next`
/// 逐层传给外层；waterfall 自身的返回值是「最外层监听者返回值
/// unwrap_or(dummy)」——最外层返回 None 时结果是 dummy 单元值，不是 fallback 值。
#[tokio::test]
async fn waterfall_runs_in_order_and_innermost_fallback_flows_through_next() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t1 = trace.clone();
    let first: Arc<Listener> = listener(move |_, args| {
        let t1 = t1.clone();
        async move {
            t1.push("w1-begin");
            let next = args
                .last()
                .and_then(downcast_arc::<NextFn>)
                .expect("waterfall 把 NextFn 续延追加为最后一个参数");
            let inner = next.call().await;
            t1.push(if downcast::<String>(&inner).is_some() {
                "w1-inner:string"
            } else {
                "w1-inner:non-string"
            });
            t1.push("w1-end");
            None // 最外层返回 None => waterfall 结果为 dummy 单元值
        }
    });
    let t2 = trace.clone();
    let second: Arc<Listener> = listener(move |_, args| {
        let t2 = t2.clone();
        async move {
            t2.push("w2-begin");
            let next = args
                .last()
                .and_then(downcast_arc::<NextFn>)
                .expect("waterfall 把 NextFn 续延追加为最后一个参数");
            let inner = next.call().await;
            t2.push(
                match downcast::<String>(&inner).map(String::as_str) {
                    Some("core") => "w2-inner:core",
                    _ => "w2-inner:other",
                },
            );
            t2.push("w2-end");
            None
        }
    });

    ctx.on("golden/waterfall", first, EventOptions::default())
        .await;
    ctx.on("golden/waterfall", second, EventOptions::default())
        .await;

    let fb_trace = trace.clone();
    let result = ctx
        .waterfall(
            "golden/waterfall",
            vec![arc("arg".to_owned())],
            Box::pin(async move {
                fb_trace.push("fallback");
                arc("core".to_owned())
            }),
        )
        .await;

    assert!(
        downcast::<()>(&result).is_some(),
        "最外层监听者返回 None => waterfall 结果是 dummy 单元值（不是 fallback 值）"
    );
    assert_eq!(
        trace.steps(),
        vec![
            "w1-begin",
            "w2-begin",
            "fallback",
            "w2-inner:core",
            "w2-end",
            "w1-inner:non-string",
            "w1-end",
        ],
        "洋葱顺序：外层先开始；fallback 值经 next 传给 w2；内层 None 在外层视角是 dummy"
    );
}

/// waterfall：监听者不调 `next` => 否决后续整条链（后续监听者与 fallback 都
/// 不执行），自身返回的 `Some` 值原样成为 waterfall 结果。
#[tokio::test]
async fn waterfall_listener_without_next_vetoes_rest_and_returns_its_value() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t1 = trace.clone();
    let first: Arc<Listener> = listener(move |_, _| {
        let t1 = t1.clone();
        async move {
            t1.push("w1");
            Some(arc("veto".to_owned())) // 不调用 next：否决后续链
        }
    });
    let t2 = trace.clone();
    let second: Arc<Listener> = listener(move |_, _| {
        let t2 = t2.clone();
        async move {
            t2.push("w2"); // 不应执行
            None
        }
    });

    ctx.on("golden/waterfall-veto", first, EventOptions::default())
        .await;
    ctx.on("golden/waterfall-veto", second, EventOptions::default())
        .await;

    let fb_trace = trace.clone();
    let result = ctx
        .waterfall(
            "golden/waterfall-veto",
            vec![],
            Box::pin(async move {
                fb_trace.push("fallback"); // 不应执行
                arc("core".to_owned())
            }),
        )
        .await;

    assert_eq!(
        downcast::<String>(&result).map(String::as_str),
        Some("veto"),
        "否决监听者的返回值成为 waterfall 结果"
    );
    assert_eq!(
        trace.steps(),
        vec!["w1"],
        "后续监听者与 fallback 均不得执行"
    );
}

/// waterfall：内层监听者否决（不调 `next`）且返回 None 时，外层经 `next`
/// 拿到的是 dummy 单元值（fallback 未消费、内层 None 也不透传）；外层自身
/// 的 `Some` 值成为 waterfall 结果。
#[tokio::test]
async fn waterfall_inner_listener_veto_yields_dummy_to_outer_next() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t1 = trace.clone();
    let first: Arc<Listener> = listener(move |_, args| {
        let t1 = t1.clone();
        async move {
            t1.push("w1-begin");
            let next = args
                .last()
                .and_then(downcast_arc::<NextFn>)
                .expect("next continuation");
            let inner = next.call().await;
            t1.push(if downcast::<()>(&inner).is_some() {
                "w1-inner:dummy"
            } else {
                "w1-inner:other"
            });
            t1.push("w1-end");
            Some(arc("outer".to_owned()))
        }
    });
    let t2 = trace.clone();
    let second: Arc<Listener> = listener(move |_, _| {
        let t2 = t2.clone();
        async move {
            t2.push("w2");
            None // 不调 next 且返回 None
        }
    });

    ctx.on("golden/waterfall-inner-veto", first, EventOptions::default())
        .await;
    ctx.on("golden/waterfall-inner-veto", second, EventOptions::default())
        .await;

    let fb_trace = trace.clone();
    let result = ctx
        .waterfall(
            "golden/waterfall-inner-veto",
            vec![],
            Box::pin(async move {
                fb_trace.push("fallback"); // 不应执行
                arc("core".to_owned())
            }),
        )
        .await;

    assert_eq!(
        downcast::<String>(&result).map(String::as_str),
        Some("outer"),
        "外层自身的 Some 值成为 waterfall 结果"
    );
    assert_eq!(
        trace.steps(),
        vec!["w1-begin", "w2", "w1-inner:dummy", "w1-end"],
        "内层否决的 None 在外层 next 视角是 dummy 单元值；fallback 不执行"
    );
}

// ---------------------------------------------------------------------------
// 维度 4（serial/bail 部分）+ 维度 3（bail 即停）
// ---------------------------------------------------------------------------

/// serial：无监听者返回 bail 值时，全部监听者按注册顺序严格串行 await，
/// serial 返回 `None`（签名 `Option<ArcValue>`，即 TS 的「未 bail」）。
/// 串行性证据：s1 在两次记录之间让出执行权，若实现是并发 join_all，
/// s2 会插到中间使 trace 失序。
#[tokio::test]
async fn serial_runs_all_listeners_in_order_and_returns_none_without_bail() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t1 = trace.clone();
    let first: Arc<Listener> = listener(move |_, _| {
        let t1 = t1.clone();
        async move {
            t1.push("s1-a");
            tokio::task::yield_now().await; // 给并发实现留出插入窗口
            t1.push("s1-b");
            None
        }
    });
    let t2 = trace.clone();
    let second: Arc<Listener> = listener(move |_, _| {
        let t2 = t2.clone();
        async move {
            t2.push("s2");
            None
        }
    });

    ctx.on("golden/serial", first, EventOptions::default()).await;
    ctx.on("golden/serial", second, EventOptions::default()).await;

    let result = ctx.serial("golden/serial", vec![arc("x".to_owned())]).await;

    assert!(result.is_none(), "无 bail 值时 serial 返回 None");
    assert_eq!(
        trace.steps(),
        vec!["s1-a", "s1-b", "s2"],
        "按注册顺序严格串行 await，后一个监听者不得提前插入"
    );
}

/// bail：第一个返回 `Some` 的监听者之后的所有监听者不执行，`Some` 值原样
/// 返回（bail 值出现即停止）。
#[tokio::test]
async fn bail_stops_at_first_bail_value_and_skips_later_listeners() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t1 = trace.clone();
    let first: Arc<Listener> = listener(move |_, _| {
        let t1 = t1.clone();
        async move {
            t1.push("b1");
            Some(arc("stop".to_owned()))
        }
    });
    let t2 = trace.clone();
    let second: Arc<Listener> = listener(move |_, _| {
        let t2 = t2.clone();
        async move {
            t2.push("b2"); // 不应执行
            None
        }
    });

    ctx.on("golden/bail", first, EventOptions::default()).await;
    ctx.on("golden/bail", second, EventOptions::default()).await;

    let result = ctx.bail("golden/bail", vec![arc("x".to_owned())]).await;

    assert_eq!(
        downcast::<String>(&result.expect("bail 值必须返回")).map(String::as_str),
        Some("stop"),
        "bail 值原样透传"
    );
    assert_eq!(
        trace.steps(),
        vec!["b1"],
        "bail 值出现即停止后续监听者"
    );
}

/// 现状即契约：Rust 移植中 serial 与 bail 行为完全一致——都按注册顺序 await、
/// 遇 `Some` 即停（events.rs 注释称与 TS 的差异仅为 async 边界）。
/// 本测试双向钉住：bail 无 bail 值时同样全跑并返回 None；serial 遇 bail 值
/// 同样停止并透传。
#[tokio::test]
async fn serial_and_bail_share_identical_stop_at_first_bail_semantics() {
    let ctx = Context::root();

    // (1) bail() 无 bail 值：全部按序执行、返回 None
    let trace_all = Trace::new();
    let ta = trace_all.clone();
    let l1: Arc<Listener> = listener(move |_, _| {
        let ta = ta.clone();
        async move {
            ta.push("b1");
            None
        }
    });
    let tb = trace_all.clone();
    let l2: Arc<Listener> = listener(move |_, _| {
        let tb = tb.clone();
        async move {
            tb.push("b2");
            None
        }
    });
    ctx.on("golden/bail-all", l1, EventOptions::default()).await;
    ctx.on("golden/bail-all", l2, EventOptions::default()).await;
    let result = ctx.bail("golden/bail-all", vec![]).await;
    assert!(result.is_none(), "bail 无 bail 值时返回 None");
    assert_eq!(trace_all.steps(), vec!["b1", "b2"], "bail 无 bail 值全跑");

    // (2) serial() 遇 bail 值：停止并透传
    let trace_stop = Trace::new();
    let ts1 = trace_stop.clone();
    let s1: Arc<Listener> = listener(move |_, _| {
        let ts1 = ts1.clone();
        async move {
            ts1.push("s1");
            Some(arc("halt".to_owned()))
        }
    });
    let ts2 = trace_stop.clone();
    let s2: Arc<Listener> = listener(move |_, _| {
        let ts2 = ts2.clone();
        async move {
            ts2.push("s2");
            None
        }
    });
    ctx.on("golden/serial-stop", s1, EventOptions::default())
        .await;
    ctx.on("golden/serial-stop", s2, EventOptions::default())
        .await;
    let result = ctx.serial("golden/serial-stop", vec![]).await;
    assert_eq!(
        downcast::<String>(&result.expect("serial 也要停止")).map(String::as_str),
        Some("halt"),
        "serial 与 bail 同样遇 Some 即停并透传"
    );
    assert_eq!(
        trace_stop.steps(),
        vec!["s1"],
        "serial 的 bail 值同样跳过后续监听者"
    );
}

// ---------------------------------------------------------------------------
// 维度 5：collect(DispatchMode::Emit) 的过滤/上下文行为
// ---------------------------------------------------------------------------

/// collect(DispatchMode::Emit)：返回监听者快照而不执行任何一个；
/// 快照保持注册顺序（`prepend` 的监听者插到最前）；未注册的事件返回空快照。
#[tokio::test]
async fn collect_emit_mode_returns_snapshot_without_running_listeners() {
    let ctx = Context::root();
    let trace = Trace::new();

    let make = |tag: &'static str, trace: Trace| {
        listener(move |_, _| {
            let trace = trace.clone();
            async move {
                trace.push(tag);
                None
            }
        })
    };
    ctx.on("golden/collect", make("l1", trace.clone()), EventOptions::default())
        .await;
    ctx.on("golden/collect", make("l2", trace.clone()), EventOptions::default())
        .await;
    ctx.on(
        "golden/collect",
        make("l0", trace.clone()),
        EventOptions::default().prepend(true),
    )
    .await;

    let args = vec![arc("x".to_owned())];
    let snapshot = ctx.collect(DispatchMode::Emit, "golden/collect", &args);
    assert_eq!(snapshot.len(), 3, "快照包含全部监听者");
    assert!(
        trace.steps().is_empty(),
        "collect 只解析监听者快照，不得执行任何监听者"
    );

    // 手动按快照顺序执行：顺序即注册顺序（prepend 者最先）
    for (listener_ctx, callback) in snapshot {
        callback(&listener_ctx, args.clone()).await;
    }
    assert_eq!(
        trace.steps(),
        vec!["l0", "l1", "l2"],
        "快照保持注册顺序，prepend 的监听者最前"
    );

    assert!(
        ctx.collect(DispatchMode::Emit, "golden/none", &[]).is_empty(),
        "未注册事件返回空快照"
    );
}

/// collect(DispatchMode::Emit) 的过滤行为：
/// - 带 filter 的 dispatch 上下文（`ctx.with_filter`）按
///   `filter(&hook.ctx)` 过滤非 global 监听者；
/// - `global` 监听者绕过 filter，永远收得到；
/// - 无 filter 的上下文全部接受；
/// - filter 收到的 target 是监听者的注册上下文（此处即 root 的 fiber）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn collect_emit_mode_context_filter_and_global_bypass() {
    let ctx = Context::root();
    let normal_hits = Arc::new(AtomicUsize::new(0));
    let global_hits = Arc::new(AtomicUsize::new(0));

    let nh = normal_hits.clone();
    let normal: Arc<Listener> = listener(move |_, _| {
        let nh = nh.clone();
        async move {
            nh.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    let gh = global_hits.clone();
    let global: Arc<Listener> = listener(move |_, _| {
        let gh = gh.clone();
        async move {
            gh.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    ctx.on("golden/filtered", normal, EventOptions::default())
        .await;
    ctx.on(
        "golden/filtered",
        global,
        EventOptions::default().global(true),
    )
    .await;

    let root_fiber = ctx.fiber.clone();
    let saw_registration_ctx = Arc::new(AtomicBool::new(false));
    let srf = saw_registration_ctx.clone();
    let rejecting = ctx.with_filter(Arc::new(move |target: &Context| {
        srf.store(
            Arc::ptr_eq(&target.fiber, &root_fiber),
            Ordering::SeqCst,
        );
        false
    }));
    rejecting.emit("golden/filtered", vec![]);
    settle_emit().await;
    assert_eq!(
        normal_hits.load(Ordering::SeqCst),
        0,
        "filter 拒绝时非 global 监听者不得执行"
    );
    assert_eq!(
        global_hits.load(Ordering::SeqCst),
        1,
        "global 监听者绕过 filter"
    );
    assert!(
        saw_registration_ctx.load(Ordering::SeqCst),
        "filter 的 target 是监听者的注册上下文"
    );

    let accepting = ctx.with_filter(Arc::new(|_: &Context| true));
    accepting.emit("golden/filtered", vec![]);
    settle_emit().await;
    assert_eq!(normal_hits.load(Ordering::SeqCst), 1, "filter 放行后执行");
    assert_eq!(
        global_hits.load(Ordering::SeqCst),
        2,
        "global 监听者持续接收"
    );

    ctx.emit("golden/filtered", vec![]); // 无 filter：全收
    settle_emit().await;
    assert_eq!(
        normal_hits.load(Ordering::SeqCst),
        2,
        "无 filter 的 dispatch 上下文接受全部非 global 监听者"
    );
    assert_eq!(global_hits.load(Ordering::SeqCst), 3);
}

/// collect 的上下文选择：`this_arg` 优先于监听者的注册上下文
///（TS `thisArg ?? hook.ctx`）；`this_arg = None` 时回退注册上下文。
/// 用两个独立 root（各自独立事件总线与 fiber）把两种上下文区分开。
#[tokio::test]
async fn collect_listener_context_prefers_this_arg_over_registration_context() {
    let owner = Context::root();
    let caller = Context::root();

    let noop: Arc<Listener> = listener(|_, _| async move { None });
    owner
        .on("golden/thisarg", noop, EventOptions::default())
        .await;

    let with_this =
        owner
            .events
            .collect(DispatchMode::Emit, Some(&caller), "golden/thisarg", &[]);
    assert_eq!(with_this.len(), 1);
    assert!(
        Arc::ptr_eq(&with_this[0].0.fiber, &caller.fiber),
        "提供 this_arg 时监听者上下文取 this_arg（优先于注册上下文）"
    );

    let without_this = owner
        .events
        .collect(DispatchMode::Emit, None, "golden/thisarg", &[]);
    assert_eq!(without_this.len(), 1);
    assert!(
        Arc::ptr_eq(&without_this[0].0.fiber, &owner.fiber),
        "this_arg=None 时监听者上下文回退为注册上下文"
    );
}

/// 非 `internal/` 前缀的 collect 会先同步运行 `internal/dispatch` 预钩子
///（Bail 模式，dispatch_args = [mode, name, args, this_arg]）：
/// - 预钩子 future 必须在首次 poll 即完成（同步契约）；
/// - 其返回值被整体忽略：即使返回 bail 值，本次 collect 的监听者解析也不受
///   影响。现状即契约：预钩子失败或挂起只会被 catch_unwind 吞成一条
///   warn 日志，没有其他上报通道；
/// - `internal/` 前缀事件不触发预钩子；
/// - `this_arg = None` 时预钩子收到的是哨兵字符串 `"<none>"`。
#[tokio::test]
async fn internal_dispatch_prehook_runs_on_collect_but_does_not_filter_listeners() {
    let ctx = Context::root();
    let trace = Trace::new();

    let t = trace.clone();
    let prehook: Arc<Listener> = listener(move |_, args| {
        let t = t.clone();
        async move {
            let mode = downcast::<String>(&args[0])
                .cloned()
                .unwrap_or_default();
            let name = downcast::<String>(&args[1])
                .cloned()
                .unwrap_or_default();
            let payload_len = downcast::<Vec<ArcValue>>(&args[2])
                .map(Vec::len)
                .unwrap_or(0);
            let this_kind = if downcast::<Context>(&args[3]).is_some() {
                "context"
            } else if downcast::<String>(&args[3]).map(String::as_str) == Some("<none>") {
                "none"
            } else {
                "other"
            };
            t.push(format!(
                "prehook:{mode}:{name}:payload{payload_len}:this-{this_kind}"
            ));
            // 返回 bail 值：按现状它不得影响监听者解析
            Some(arc(true))
        }
    });
    ctx.on("internal/dispatch", prehook, EventOptions::default())
        .await;

    let hits = Arc::new(AtomicUsize::new(0));
    let h = hits.clone();
    let plain: Arc<Listener> = listener(move |_, _| {
        let h = h.clone();
        async move {
            h.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    ctx.on("golden/plain", plain, EventOptions::default()).await;

    let args = vec![arc("x".to_owned())];
    let snapshot = ctx.collect(DispatchMode::Emit, "golden/plain", &args);
    assert_eq!(
        snapshot.len(),
        1,
        "预钩子返回 bail 值也不影响监听者解析（现状即契约）"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "collect 不执行监听者"
    );
    assert_eq!(
        trace.steps(),
        vec!["prehook:emit:golden/plain:payload1:this-context"],
        "预钩子同步收到 [mode, name, args, this_arg]；本例为 emit + Context this_arg"
    );

    // internal/ 前缀事件不触发预钩子
    ctx.collect(DispatchMode::Emit, "internal/never-prehook", &[]);
    assert_eq!(
        trace.steps().len(),
        1,
        "internal/ 前缀事件不得触发 internal/dispatch 预钩子"
    );

    // this_arg = None 时预钩子收到哨兵字符串 "<none>"
    let _ = ctx
        .events
        .collect(DispatchMode::Emit, None, "golden/none-this", &[]);
    assert_eq!(
        trace.steps().last().map(String::as_str),
        Some("prehook:emit:golden/none-this:payload0:this-none"),
        "this_arg=None 时预钩子收到哨兵字符串 <none>"
    );
}

// ---------------------------------------------------------------------------
// 维度 6：事件名精确过滤
// ---------------------------------------------------------------------------

/// hooks 按事件名精确匹配（HashMap key）：监听者只收到自己订阅的事件名；
/// 前缀/子路径事件不串扰；对无人订阅的事件 emit 不 panic 且无副作用。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn listener_only_receives_its_subscribed_event_name() {
    let ctx = Context::root();
    let a_hits = Arc::new(AtomicUsize::new(0));
    let b_hits = Arc::new(AtomicUsize::new(0));

    let ha = a_hits.clone();
    let on_a: Arc<Listener> = listener(move |_, _| {
        let ha = ha.clone();
        async move {
            ha.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    let hb = b_hits.clone();
    let on_b: Arc<Listener> = listener(move |_, _| {
        let hb = hb.clone();
        async move {
            hb.fetch_add(1, Ordering::SeqCst);
            None
        }
    });
    ctx.on("golden/event-a", on_a, EventOptions::default()).await;
    ctx.on("golden/event-b", on_b, EventOptions::default()).await;

    ctx.emit("golden/event-a", vec![]);
    settle_emit().await;
    assert_eq!(a_hits.load(Ordering::SeqCst), 1, "订阅者收到自己的事件");
    assert_eq!(
        b_hits.load(Ordering::SeqCst),
        0,
        "其他事件的订阅者不得收到"
    );

    ctx.emit("golden/event-a/child", vec![]);
    settle_emit().await;
    assert_eq!(
        a_hits.load(Ordering::SeqCst),
        1,
        "前缀/子路径事件不串扰（精确名匹配）"
    );
    assert_eq!(b_hits.load(Ordering::SeqCst), 0);

    ctx.emit("golden/event-b", vec![]);
    settle_emit().await;
    assert_eq!(b_hits.load(Ordering::SeqCst), 1);
    assert_eq!(a_hits.load(Ordering::SeqCst), 1, "a 的计数不变");

    ctx.emit("golden/nobody-listens", vec![]);
    settle_emit().await;
    assert_eq!(a_hits.load(Ordering::SeqCst), 1);
    assert_eq!(b_hits.load(Ordering::SeqCst), 1);
}
