//! C2/C3: a metric's task must tick at its own resolved interval, never at
//! `target.interval`.
//!
//! Rationale: `Metric::interval()` had zero call sites before this fix, and
//! `crates/core/src/scheduler.rs::run_target` built its ticker from
//! `target.interval` unconditionally -- so with the example config's
//! `interval = "30s"`, a TLS metric documented to default to an hourly
//! cadence (see `TlsConfig`'s doc, "a handshake per 30s against a customer's
//! site is rude") actually ran 120x more often than intended. This proves
//! the fix at the `Supervisor`/`run_target` level, independent of
//! `crates/beacon/src/wiring.rs`'s concrete wiring: a target with a slow
//! `target.interval` and a `MetricFactory` that resolves a fast per-metric
//! interval must probe at the fast rate, not the slow one.

#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, Target, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::{Measurement, Metric, Sample};
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore};
use tokio_util::sync::CancellationToken;

/// Counts every `probe()` call so the test can observe how many times the
/// task actually ticked, independent of `FakeStore`'s state (which only
/// shows the *latest* outcome, not how many probes produced it).
struct CountingMetric {
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Metric for CountingMetric {
    fn id(&self) -> &str {
        "uptime"
    }
    // Deliberately irrelevant: `MetricFactory` below overrides this with an
    // explicit resolved interval per pair, exactly like the real
    // `metric_factory_for` in `crates/beacon/src/wiring.rs` does via
    // `Target::resolve_metric_interval`. This value is never read by
    // `run_target` after the fix -- if it were, this test would tick at 10s
    // and see ~0 probes in the test's short window, not several.
    fn interval(&self) -> Duration {
        Duration::from_secs(10)
    }
    fn samples(&self) -> &[Sample] {
        &[]
    }
    async fn probe(&self, _target: &Target) -> Measurement {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(1)),
            samples: Vec::new(),
        }
    }
}

#[tokio::test]
async fn the_tasks_ticker_uses_the_resolved_metric_interval_not_target_interval() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_factory = Arc::clone(&calls);

    // The target's own `interval` is set very slow (10s): if `run_target`
    // still ticked on `target.interval` (the pre-fix bug), essentially zero
    // probes would land inside this test's ~150ms observation window.
    let mut target = sample_target();
    target.interval = Duration::from_secs(10);

    let factory: MetricFactory = Arc::new(move |t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(CountingMetric {
            calls: Arc::clone(&calls_for_factory),
        });
        // The resolved per-task interval handed to the supervisor is fast
        // (20ms), completely independent of `t.interval` (10s) -- mirroring
        // how `metric_factory_for` in `crates/beacon/src/wiring.rs` resolves
        // one via `Target::resolve_metric_interval`, separately from
        // `target.interval`.
        Ok(vec![(key, metric, Duration::from_millis(20))])
    });

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![];
    let s = Supervisor::new(store, notifiers, factory, CancellationToken::new());

    let report = s.apply(vec![target]).await;
    assert_eq!(report.added, vec!["api".to_string()]);

    // With a 20ms tick, well over 100ms should yield several probes. With
    // the pre-fix `target.interval` (10s) ticker, this window would see at
    // most one (the tick that fires immediately... actually zero, since
    // `tokio::time::interval` does not fire immediately for a `Delay`
    // MissedTickBehavior -- the first tick is after one full interval).
    tokio::time::sleep(Duration::from_millis(150)).await;

    let seen = calls.load(Ordering::SeqCst);
    assert!(
        seen >= 3,
        "expected several probes from a 20ms metric interval within 150ms, got {seen}; \
         this metric's own resolved interval must drive the ticker, not target.interval (10s)"
    );

    s.shutdown().await;
}

/// Coordinator re-review follow-up to C2/C3: `MetricFactory` is itself a
/// public injection point (see its doc in `crates/core/src/supervisor.rs`),
/// so a plugin host could hand `Supervisor::apply` a zero `Duration`
/// directly, with no config file or `Target::resolve_metric_interval`
/// involved at all -- `Target::resolve_metric_interval` rejecting `"0s"`
/// (see `crates/core/src/domain.rs`'s own tests) only covers the one known
/// config-driven source of a zero.
///
/// `tokio::time::interval` panics on a zero period ("period must be
/// non-zero"). Before `run_target`'s own defensive guard existed, that
/// panic was caught only at the task-spawn boundary (so the daemon itself
/// survived), but `Supervisor::apply` had already reported the pair
/// `added` by the time the spawned task died -- exactly the "customer
/// believes they are monitored and are not" failure `supervisor.rs`'s own
/// module doc exists to prevent. This proves the fallback is not just
/// "does not crash": the task keeps ticking and probing on the metric's own
/// declared default interval, by observing real ticks within a short
/// window using a metric whose `interval()` is fast.
#[tokio::test]
async fn a_zero_interval_falls_back_to_the_metrics_own_default_and_keeps_ticking() {
    /// Same shape as `CountingMetric` above, but with a fast `interval()` so
    /// this test can observe real ticks within a short window, proving the
    /// fallback in `run_target` uses `metric.interval()` (fast here), not
    /// some other hardcoded value.
    struct FastCountingMetric {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Metric for FastCountingMetric {
        fn id(&self) -> &str {
            "uptime"
        }
        fn interval(&self) -> Duration {
            Duration::from_millis(20)
        }
        fn samples(&self) -> &[Sample] {
            &[]
        }
        async fn probe(&self, _target: &Target) -> Measurement {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Measurement {
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(1)),
                samples: Vec::new(),
            }
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_for_factory = Arc::clone(&calls);
    let target = sample_target();

    let factory: MetricFactory = Arc::new(move |t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let metric: Arc<dyn Metric> = Arc::new(FastCountingMetric {
            calls: Arc::clone(&calls_for_factory),
        });
        Ok(vec![(key, metric, Duration::ZERO)])
    });

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let s = Supervisor::new(store, vec![], factory, CancellationToken::new());

    let report = s.apply(vec![target]).await;
    assert_eq!(report.added, vec!["api".to_string()]);

    tokio::time::sleep(Duration::from_millis(150)).await;

    let seen = calls.load(Ordering::SeqCst);
    assert!(
        seen >= 3,
        "a zero interval must fall back to the metric's own 20ms default and keep ticking on it, \
         not silently die; got {seen} probes in 150ms"
    );

    s.shutdown().await;
}
