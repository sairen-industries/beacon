//! Editing one target must never disturb another. A supervisor bug that drops
//! a target silently means a service stops being monitored while the UI still
//! shows it — the failure this product exists to prevent.

use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric};
use tokio_util::sync::CancellationToken;

/// One (key, metric) pair per target, under `web-vitals`/`uptime` — the
/// one-to-many `MetricFactory` shape collapsed to the single-pair case most
/// of these tests want. `supervisor_fans_out_one_task_per_metric.rs` below
/// (in this same crate's `tests/`) proves the actual multi-pair fan-out.
fn factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> =
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    })
}

fn named(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.interval = Duration::from_millis(50);
    t
}

fn supervisor() -> Supervisor {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![];
    Supervisor::new(store, notifiers, factory(), CancellationToken::new())
}

#[tokio::test]
async fn a_new_target_is_spawned() {
    let s = supervisor();
    let report = s.apply(vec![named("api")]).await;

    assert_eq!(report.added, vec!["api".to_string()]);
    assert!(report.removed.is_empty());
    s.shutdown().await;
}

#[tokio::test]
async fn an_unchanged_target_is_left_running() {
    let s = supervisor();
    s.apply(vec![named("api")]).await;

    let report = s.apply(vec![named("api")]).await;

    assert_eq!(report.unchanged, vec!["api".to_string()]);
    assert!(
        report.replaced.is_empty(),
        "an identical target must not be restarted"
    );
    assert!(report.added.is_empty());
    s.shutdown().await;
}

#[tokio::test]
async fn editing_one_target_does_not_restart_another() {
    let s = supervisor();
    s.apply(vec![named("api"), named("web")]).await;

    let mut edited = named("api");
    edited.interval = Duration::from_millis(80);

    let report = s.apply(vec![edited, named("web")]).await;

    assert_eq!(report.replaced, vec!["api".to_string()]);
    assert_eq!(
        report.unchanged,
        vec!["web".to_string()],
        "the untouched target must keep running"
    );
    s.shutdown().await;
}

#[tokio::test]
async fn a_changed_reminder_interval_replaces_the_running_task() {
    let s = supervisor();
    s.apply(vec![named("api")]).await;

    let mut edited = named("api");
    edited.remind_every = Some(Duration::from_secs(3600));

    let report = s.apply(vec![edited]).await;

    assert_eq!(
        report.replaced,
        vec!["api".to_string()],
        "the running task must pick up the new reminder interval"
    );
    assert!(report.unchanged.is_empty());
    s.shutdown().await;
}

#[tokio::test]
async fn a_removed_target_is_cancelled() {
    let s = supervisor();
    s.apply(vec![named("api"), named("web")]).await;

    let report = s.apply(vec![named("web")]).await;

    assert_eq!(report.removed, vec!["api".to_string()]);
    assert_eq!(report.unchanged, vec!["web".to_string()]);
    s.shutdown().await;
}

#[tokio::test]
async fn a_metric_that_fails_to_build_is_reported_not_fatal() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let failing: MetricFactory =
        Arc::new(|t: &Target| Err(format!("cannot build client for {}", t.name)));
    let s = Supervisor::new(store, vec![], failing, CancellationToken::new());
    // A single failing metric must fail the whole target, not just that one
    // pair — see the `MetricFactory` doc on why a partial fan-out is not an
    // acceptable outcome.

    let report = s.apply(vec![named("api")]).await;

    assert!(report.added.is_empty());
    assert_eq!(report.failed.len(), 1);
    assert_eq!(report.failed[0].0, "api");
    s.shutdown().await;
}

#[tokio::test]
async fn a_target_whose_build_starts_failing_on_reload_keeps_its_already_running_tasks() {
    // A target that built successfully once must not be torn down just
    // because a *later* reload's build attempt fails: the key computation
    // itself now happens inside the (fallible) factory call (see
    // `MetricFactory`'s one-to-many shape), so a build failure on reload
    // must not be indistinguishable from "this target was removed from
    // configuration" — that would silently stop monitoring a target the
    // customer still believes is configured, exactly the failure this
    // module's doc warns about.
    use std::sync::atomic::{AtomicBool, Ordering};

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let fail_next = Arc::new(AtomicBool::new(false));
    let fail_next_for_factory = Arc::clone(&fail_next);
    let factory: MetricFactory = Arc::new(move |t: &Target| {
        if fail_next_for_factory.load(Ordering::SeqCst) {
            return Err(format!("cannot build client for {}", t.name));
        }
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> =
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]));
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    });
    let s = Supervisor::new(store, vec![], factory, CancellationToken::new());

    let first = s.apply(vec![named("api")]).await;
    assert_eq!(
        first.added,
        vec!["api".to_string()],
        "the target must start successfully first"
    );

    fail_next.store(true, Ordering::SeqCst);
    let second = s.apply(vec![named("api")]).await;

    assert_eq!(
        second.failed.len(),
        1,
        "the failing reload must be reported"
    );
    assert_eq!(second.failed[0].0, "api");
    assert!(
        second.removed.is_empty(),
        "a target whose reload build failed must not be reported removed: {second:?}"
    );

    // The strongest proof: apply once more with a working factory and the
    // target must still be `unchanged` (never respawned), meaning its
    // original task genuinely survived the failing reload in between.
    fail_next.store(false, Ordering::SeqCst);
    let third = s.apply(vec![named("api")]).await;
    assert_eq!(
        third.unchanged,
        vec!["api".to_string()],
        "the original task must have survived the failing reload untouched: {third:?}"
    );

    s.shutdown().await;
}

#[tokio::test]
async fn applying_an_empty_list_removes_everything() {
    let s = supervisor();
    s.apply(vec![named("api")]).await;

    let report = s.apply(vec![]).await;

    assert_eq!(report.removed, vec!["api".to_string()]);
    s.shutdown().await;
}

/// A metric that panics, to prove a dead task is detected and respawned
/// rather than sitting in the map reported as healthy forever.
struct PanickingMetric;

#[async_trait::async_trait]
impl Metric for PanickingMetric {
    fn id(&self) -> &str {
        "panicking"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        panic!("metric exploded");
    }
}

#[tokio::test]
async fn a_panicked_target_task_is_detected_and_respawned() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory: MetricFactory = Arc::new(|t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "panicking");
        let metric: Arc<dyn Metric> = Arc::new(PanickingMetric);
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    });
    let s = Supervisor::new(store, vec![], factory, CancellationToken::new());

    let mut t = named("api");
    t.interval = Duration::from_millis(10);
    s.apply(vec![t.clone()]).await;

    // Let the ticker fire so the probe panics.
    tokio::time::sleep(Duration::from_millis(80)).await;

    let report = s.apply(vec![t]).await;

    assert!(
        report.unchanged.is_empty(),
        "a dead task must not be reported unchanged: {report:?}"
    );
    assert_eq!(
        report.replaced,
        vec!["api".to_string()],
        "a dead task must be respawned"
    );
    s.shutdown().await;
}

#[tokio::test]
async fn apply_after_root_cancellation_starts_nothing_and_reports_failure() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let cancel = CancellationToken::new();
    let s = Supervisor::new(store, vec![], factory(), cancel.clone());

    cancel.cancel();
    let report = s.apply(vec![named("api")]).await;

    assert!(
        report.added.is_empty(),
        "nothing may be reported started during shutdown"
    );
    assert_eq!(
        report.failed.len(),
        1,
        "the caller must be told the reload was refused"
    );
    s.shutdown().await;
}

/// A metric that emits one named sample per probe, so a wired analyst has
/// something to observe.
struct SamplingMetric;

#[async_trait::async_trait]
impl Metric for SamplingMetric {
    fn id(&self) -> &str {
        "sampling"
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }
    fn samples(&self) -> &[Sample] {
        const { &[Sample::count("latency_ms")] }
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(5)),
            samples: vec![("latency_ms".into(), 5.0)],
        }
    }
}

/// An analyst that always emits one signal, to prove the wiring reaches it.
struct AlwaysSignals;

#[async_trait::async_trait]
impl beacon_core::plugin::Analyst for AlwaysSignals {
    fn id(&self) -> &str {
        "always-signals"
    }
    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }
    async fn observe(
        &mut self,
        _target: &TargetId,
        _samples: &[f64],
        _dt: Duration,
    ) -> Vec<beacon_core::domain::Signal> {
        vec![beacon_core::domain::Signal {
            analyst_id: "always-signals".into(),
            severity: beacon_core::domain::Severity::Info,
            summary: "observed".into(),
            detail: None,
        }]
    }
}

#[tokio::test]
async fn an_analyst_wired_through_the_supervisor_has_its_signals_recorded() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let metric_factory: MetricFactory = Arc::new(|t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(SamplingMetric);
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    });

    let s = Supervisor::new(
        Arc::clone(&store),
        vec![],
        metric_factory,
        CancellationToken::new(),
    )
    .with_analyst_factory(Arc::new(|_t: &Target| {
        vec![beacon_core::analyst_host::AnalystSlot::Run {
            plugin_id: "web-vitals".into(),
            analyst: Box::new(AlwaysSignals),
        }]
    }));

    let mut t = named("api");
    t.interval = Duration::from_millis(10);
    s.apply(vec![t]).await;

    // Let a few ticks fire so the analyst is fed.
    tokio::time::sleep(Duration::from_millis(120)).await;

    let Ok(signals) = store.signals(&TargetId("api".into()), 10).await else {
        panic!("signals query must succeed");
    };
    assert!(
        !signals.is_empty(),
        "an analyst wired through Supervisor::with_analyst_factory must have its signals recorded"
    );
    assert_eq!(signals[0].analyst_id, "always-signals");

    s.shutdown().await;
}

// Positive control (Review Focus 6): a scope edit must not respawn the
// task, which would discard its progress toward its thresholds. Readers take
// it from the published list.
#[tokio::test]
async fn a_scope_edit_leaves_the_task_running() {
    let s = supervisor();
    let t = named("api");
    s.apply(vec![t.clone()]).await;

    let mut scoped = t.clone();
    scoped.scope = beacon_core::diagnosis::Scope {
        items: beacon_core::diagnosis::ScopeItem::parse_guest("pve1/ct/101")
            .into_iter()
            .collect(),
    };
    assert!(!scoped.scope.is_empty());
    let report = s.apply(vec![scoped.clone()]).await;
    assert_eq!(report.unchanged, vec!["api".to_string()], "{report:?}");
    assert!(
        report.replaced.is_empty() && report.added.is_empty(),
        "{report:?}"
    );
    s.shutdown().await;
}
