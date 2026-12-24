//! Proves the fan-out the design spec requires: "scheduler spawns one task
//! per (target × metric)". One target configured for a plugin with two
//! metrics must become two independently-scheduled tasks, not one — the gap
//! this task exists to close (see `crates/core/src/supervisor.rs`'s module
//! doc). A two-metric `MetricFactory` stands in for `WebVitalsPlugin`, the
//! same way every other supervisor test in this crate avoids a dependency on
//! a concrete plugin crate.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore};
use tokio_util::sync::CancellationToken;

/// A metric that always reports one fixed `Outcome`. The factory below
/// schedules two of them (`uptime` and `tls`) under two distinct keys, which
/// the scheduler stamps on every probe, so their independence is actually
/// observable.
struct KeyedMetric {
    metric_id: &'static str,
    outcome: Outcome,
}

#[async_trait::async_trait]
impl Metric for KeyedMetric {
    fn id(&self) -> &str {
        self.metric_id
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(20)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: self.outcome.clone(),
            latency: Some(Duration::from_millis(5)),
            samples: Vec::new(),
        }
    }
}

fn named(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.interval = Duration::from_millis(20);
    // One Down probe must confirm the state immediately, so the test can
    // observe the two tasks' independent state after a single tick each,
    // rather than entangling this test with `state::evaluate`'s
    // flap-suppression threshold, which is exercised elsewhere.
    t.failure_threshold = 1;
    t
}

/// A `MetricFactory` mirroring `WebVitalsPlugin::metrics()`: every target
/// gets both an `uptime` and a `tls` pair from one factory call, each an
/// independent `ScriptedMetric` so their outcomes never entangle.
fn web_vitals_style_factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let uptime_key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let uptime: Arc<dyn Metric> = Arc::new(KeyedMetric {
            metric_id: "uptime",
            outcome: Outcome::Up { status: 200 },
        });

        let tls_key = TargetKey::new(t.id.clone(), "web-vitals", "tls");
        let tls: Arc<dyn Metric> = Arc::new(KeyedMetric {
            metric_id: "tls",
            outcome: Outcome::Down {
                reason: beacon_core::domain::DownReason::Check(
                    "certificate expires in 2 days".into(),
                ),
            },
        });

        let uptime_interval = uptime.interval();
        let tls_interval = tls.interval();
        Ok(vec![
            (uptime_key, uptime, uptime_interval),
            (tls_key, tls, tls_interval),
        ])
    })
}

#[tokio::test]
async fn one_target_with_two_metrics_becomes_two_scheduled_tasks() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![];
    let s = Supervisor::new(
        Arc::clone(&store),
        notifiers,
        web_vitals_style_factory(),
        CancellationToken::new(),
    );

    let report = s.apply(vec![named("site")]).await;

    // One target, two metrics: the target's name appears twice in `added`,
    // once per spawned (target, metric) pair — proof `apply` spawned two
    // tasks, not one, for the one target configured.
    assert_eq!(
        report.added,
        vec!["site".to_string(), "site".to_string()],
        "a target with two metrics must spawn two tasks: {report:?}"
    );

    // Let both tasks' tickers fire at least once.
    tokio::time::sleep(Duration::from_millis(100)).await;

    let uptime_key = TargetKey::new(TargetId("site".into()), "web-vitals", "uptime");
    let tls_key = TargetKey::new(TargetId("site".into()), "web-vitals", "tls");

    // Independent state: uptime's task recorded Up, tls's task recorded
    // Down, under their own keys. A supervisor that only ever ran one task
    // per target could not produce this — one of the two keys would still
    // read back as `Unknown`, the state a target that was never probed at
    // all would show.
    let uptime_state = store.load_state(&uptime_key).await.unwrap();
    let tls_state = store.load_state(&tls_key).await.unwrap();
    assert_eq!(
        uptime_state.state,
        beacon_core::domain::HealthState::Up,
        "the uptime task's own state must reflect its own scripted outcome"
    );
    assert_eq!(
        tls_state.state,
        beacon_core::domain::HealthState::Down,
        "the tls task's own state must reflect its own scripted outcome, independent of uptime's"
    );

    // Removing the target must cancel both tasks, not just one.
    let removed_report = s.apply(vec![]).await;
    assert_eq!(
        removed_report.removed,
        vec!["site".to_string(), "site".to_string()],
        "removing the target must cancel both its (target, metric) tasks: {removed_report:?}"
    );

    // The running map must be genuinely empty after removal, not merely
    // reported empty: re-applying the same target must restart both tasks
    // from scratch (`added.len() == 2`), which only holds if nothing was
    // left behind under either key from the first run.
    let restarted = s.apply(vec![named("site")]).await;
    assert_eq!(
        restarted.added,
        vec!["site".to_string(), "site".to_string()],
        "both tasks must restart from scratch after a full removal: {restarted:?}"
    );

    s.shutdown().await;
}

/// A `MetricFactory` whose metric set can be toggled between one metric
/// (`uptime` only) and two (`uptime` + `tls`) between calls, to exercise
/// adding or removing a metric from a plugin between reloads — a live code
/// path once a plugin ships a second metric, but with no prior regression
/// test.
fn toggleable_factory(two_metrics: Arc<std::sync::atomic::AtomicBool>) -> MetricFactory {
    Arc::new(move |t: &Target| {
        let uptime_key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let uptime: Arc<dyn Metric> = Arc::new(KeyedMetric {
            metric_id: "uptime",
            outcome: Outcome::Up { status: 200 },
        });
        let uptime_interval = uptime.interval();

        let mut pairs = vec![(uptime_key, uptime, uptime_interval)];

        if two_metrics.load(std::sync::atomic::Ordering::SeqCst) {
            let tls_key = TargetKey::new(t.id.clone(), "web-vitals", "tls");
            let tls: Arc<dyn Metric> = Arc::new(KeyedMetric {
                metric_id: "tls",
                outcome: Outcome::Up { status: 0 },
            });
            let tls_interval = tls.interval();
            pairs.push((tls_key, tls, tls_interval));
        }

        Ok(pairs)
    })
}

#[tokio::test]
async fn adding_a_metric_to_a_plugin_between_reloads_spawns_only_the_new_task() {
    // A plugin gaining a second metric (exactly what this task did to
    // web-vitals: uptime existed, tls was added) must not disturb the first
    // metric's already-running task — only the new pair should be reported
    // `added`, and the existing one must stay `unchanged`.
    use std::sync::atomic::AtomicBool;

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let two_metrics = Arc::new(AtomicBool::new(false));
    let s = Supervisor::new(
        Arc::clone(&store),
        vec![],
        toggleable_factory(Arc::clone(&two_metrics)),
        CancellationToken::new(),
    );

    let first = s.apply(vec![named("site")]).await;
    assert_eq!(
        first.added,
        vec!["site".to_string()],
        "only uptime exists yet"
    );

    two_metrics.store(true, std::sync::atomic::Ordering::SeqCst);
    let second = s.apply(vec![named("site")]).await;

    assert_eq!(
        second.added,
        vec!["site".to_string()],
        "only the newly-declared tls pair must be reported added: {second:?}"
    );
    assert_eq!(
        second.unchanged,
        vec!["site".to_string()],
        "the pre-existing uptime task must be left running, not respawned: {second:?}"
    );
    assert!(
        second.replaced.is_empty(),
        "adding a metric must not replace the existing one: {second:?}"
    );

    tokio::time::sleep(Duration::from_millis(60)).await;
    let uptime_key = TargetKey::new(TargetId("site".into()), "web-vitals", "uptime");
    let tls_key = TargetKey::new(TargetId("site".into()), "web-vitals", "tls");
    assert_eq!(
        store.load_state(&uptime_key).await.unwrap().state,
        beacon_core::domain::HealthState::Up
    );
    assert_eq!(
        store.load_state(&tls_key).await.unwrap().state,
        beacon_core::domain::HealthState::Up
    );

    s.shutdown().await;
}

#[tokio::test]
async fn removing_a_metric_from_a_plugin_between_reloads_cancels_only_that_task() {
    // The inverse: a plugin losing a metric must cancel only that metric's
    // task, leaving the remaining one running untouched.
    use std::sync::atomic::AtomicBool;

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let two_metrics = Arc::new(AtomicBool::new(true));
    let s = Supervisor::new(
        Arc::clone(&store),
        vec![],
        toggleable_factory(Arc::clone(&two_metrics)),
        CancellationToken::new(),
    );

    let first = s.apply(vec![named("site")]).await;
    assert_eq!(
        first.added,
        vec!["site".to_string(), "site".to_string()],
        "both uptime and tls must start"
    );

    two_metrics.store(false, std::sync::atomic::Ordering::SeqCst);
    let second = s.apply(vec![named("site")]).await;

    assert_eq!(
        second.removed,
        vec!["site".to_string()],
        "only the dropped tls pair must be reported removed: {second:?}"
    );
    assert_eq!(
        second.unchanged,
        vec!["site".to_string()],
        "the surviving uptime task must be left running, not respawned: {second:?}"
    );
    assert!(second.added.is_empty());
    assert!(second.replaced.is_empty());

    s.shutdown().await;
}

#[tokio::test]
async fn editing_a_target_while_also_adding_a_metric_reports_both_correctly() {
    // The exact scenario a name-keyed added/replaced reconciliation gets
    // wrong: a reload that both edits an existing target (forcing its
    // existing uptime task to be replaced) and adds a new metric to the
    // plugin (a brand-new tls task) in the same `apply` call. Both tasks
    // spawn either way; the bug was in the *report*, not the scheduling —
    // a name-keyed lookup at the bottom of `apply` cannot tell the new tls
    // pair apart from the replaced uptime pair sharing the same target name,
    // so the new pair's `added` entry silently disappeared.
    use std::sync::atomic::AtomicBool;

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let two_metrics = Arc::new(AtomicBool::new(false));
    let s = Supervisor::new(
        Arc::clone(&store),
        vec![],
        toggleable_factory(Arc::clone(&two_metrics)),
        CancellationToken::new(),
    );

    let first = s.apply(vec![named("site")]).await;
    assert_eq!(
        first.added,
        vec!["site".to_string()],
        "only uptime exists yet"
    );

    // Edit the target (interval change forces a replace) and add tls in the
    // same reload.
    let mut edited = named("site");
    edited.interval = Duration::from_millis(80);
    two_metrics.store(true, std::sync::atomic::Ordering::SeqCst);
    let second = s.apply(vec![edited]).await;

    assert_eq!(
        second.replaced,
        vec!["site".to_string()],
        "the edited uptime pair must be reported replaced: {second:?}"
    );
    assert_eq!(
        second.added,
        vec!["site".to_string()],
        "the brand-new tls pair must still be reported added, not swallowed by the replace: {second:?}"
    );
    assert!(
        second.unchanged.is_empty(),
        "nothing should be unchanged: {second:?}"
    );

    // Confirm both tasks are genuinely running under their own keys, not
    // just correctly reported.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let uptime_key = TargetKey::new(TargetId("site".into()), "web-vitals", "uptime");
    let tls_key = TargetKey::new(TargetId("site".into()), "web-vitals", "tls");
    assert_eq!(
        store.load_state(&uptime_key).await.unwrap().state,
        beacon_core::domain::HealthState::Up
    );
    assert_eq!(
        store.load_state(&tls_key).await.unwrap().state,
        beacon_core::domain::HealthState::Up
    );

    s.shutdown().await;
}
