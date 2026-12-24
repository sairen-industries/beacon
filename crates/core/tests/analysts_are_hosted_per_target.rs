//! Each target's analysts live in one host fed by every metric of that
//! target, off the probe path.
//!
//! Rationale: analysts used to be built per (target, metric) task, so an
//! analyst taking inputs from two metrics never saw both and never ran.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::analyst_host::{AnalystFeed, AnalystHost, AnalystSlot, HostConfig};
use beacon_core::domain::{Outcome, ProbeResult, Signal, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Measurement, Metric, Sample};
use beacon_core::status_board::AnalystStatusBoard;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore};
use chrono::Utc;
use tokio_util::sync::CancellationToken;

/// Emits one named sample every probe.
struct Emits(&'static str, Sample, f64);

#[async_trait]
impl Metric for Emits {
    fn id(&self) -> &str {
        self.0
    }
    fn interval(&self) -> Duration {
        Duration::from_millis(15)
    }
    fn samples(&self) -> &[Sample] {
        std::slice::from_ref(&self.1)
    }
    async fn probe(&self, _t: &Target) -> Measurement {
        Measurement {
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![(self.1.name.into(), self.2)],
        }
    }
}

/// Every vector an analyst saw, with the instance that saw it.
type Log = Arc<Mutex<Vec<(usize, Vec<f64>)>>>;

/// Needs both `x` and `y`; records every vector it sees under its instance number.
struct Pair {
    instance: usize,
    log: Log,
}

#[async_trait]
impl Analyst for Pair {
    fn id(&self) -> &str {
        "pair"
    }
    fn inputs(&self) -> &[&str] {
        &["x", "y"]
    }
    async fn observe(&mut self, _t: &TargetId, s: &[f64], _dt: Duration) -> Vec<Signal> {
        self.log.lock().unwrap().push((self.instance, s.to_vec()));
        vec![]
    }
}

/// The instance numbers of every `Tracked` analyst still alive.
type Live = Arc<Mutex<BTreeSet<usize>>>;

/// A `Pair` listed in `live` from construction until it is dropped, so a
/// test can see which instances a host keeps whether or not any is fed.
struct Tracked {
    pair: Pair,
    live: Live,
}

impl Tracked {
    fn new(instance: usize, log: &Log, live: &Live) -> Self {
        live.lock().unwrap().insert(instance);
        Self {
            pair: Pair {
                instance,
                log: Arc::clone(log),
            },
            live: Arc::clone(live),
        }
    }
}

impl Drop for Tracked {
    fn drop(&mut self) {
        if let Ok(mut live) = self.live.lock() {
            live.remove(&self.pair.instance);
        }
    }
}

#[async_trait]
impl Analyst for Tracked {
    fn id(&self) -> &str {
        self.pair.id()
    }
    fn inputs(&self) -> &[&str] {
        self.pair.inputs()
    }
    async fn observe(&mut self, t: &TargetId, s: &[f64], dt: Duration) -> Vec<Signal> {
        self.pair.observe(t, s, dt).await
    }
}

fn two_metric_factory() -> MetricFactory {
    Arc::new(|t: &Target| {
        let a: Arc<dyn Metric> = Arc::new(Emits("a", Sample::count("x"), 1.0));
        let b: Arc<dyn Metric> = Arc::new(Emits("b", Sample::count("y"), 2.0));
        Ok(vec![
            (
                TargetKey::new(t.id.clone(), "p", "a"),
                a,
                Duration::from_millis(15),
            ),
            (
                TargetKey::new(t.id.clone(), "p", "b"),
                b,
                Duration::from_millis(15),
            ),
        ])
    })
}

async fn wait_for(mut f: impl FnMut() -> bool) -> bool {
    for _ in 0..200 {
        if f() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

#[tokio::test]
async fn one_analyst_sees_samples_from_every_metric_of_its_target() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let built = Arc::new(AtomicUsize::new(0));
    let (l, b) = (Arc::clone(&log), Arc::clone(&built));
    let s = Supervisor::new(
        Arc::new(FakeStore::new()),
        vec![],
        two_metric_factory(),
        CancellationToken::new(),
    )
    .with_analyst_factory(Arc::new(move |_t: &Target| {
        let instance = b.fetch_add(1, Ordering::SeqCst);
        vec![AnalystSlot::Run {
            plugin_id: "p".into(),
            analyst: Box::new(Pair {
                instance,
                log: Arc::clone(&l),
            }),
        }]
    }));
    s.apply(vec![sample_target()]).await;
    let saw_both = wait_for(|| {
        log.lock()
            .unwrap()
            .iter()
            .any(|(_, v)| v == &vec![1.0, 2.0])
    })
    .await;
    s.shutdown().await;
    assert!(
        saw_both,
        "the analyst never saw x and y together: {:?}",
        log.lock().unwrap()
    );
    assert_eq!(
        built.load(Ordering::SeqCst),
        1,
        "one analyst instance per target, not one per metric"
    );
}

#[tokio::test]
async fn the_host_survives_an_edit_that_replaces_the_metric_tasks() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let live: Live = Arc::new(Mutex::new(BTreeSet::new()));
    let built = Arc::new(AtomicUsize::new(0));
    let (l, v, b) = (Arc::clone(&log), Arc::clone(&live), Arc::clone(&built));
    let s = Supervisor::new(
        Arc::new(FakeStore::new()),
        vec![],
        two_metric_factory(),
        CancellationToken::new(),
    )
    .with_analyst_factory(Arc::new(move |_t: &Target| {
        let instance = b.fetch_add(1, Ordering::SeqCst);
        vec![AnalystSlot::Run {
            plugin_id: "p".into(),
            analyst: Box::new(Tracked::new(instance, &l, &v)),
        }]
    }));
    let mut t = sample_target();
    s.apply(vec![t.clone()]).await;
    let fed_before = wait_for(|| !log.lock().unwrap().is_empty()).await;
    t.timeout += Duration::from_secs(1); // an edit: every metric task is replaced
    let report = s.apply(vec![t]).await;
    assert!(
        !report.replaced.is_empty(),
        "the edit must replace the metric tasks: {report:?}"
    );
    let before = log.lock().unwrap().len();
    let only_original = wait_for(|| *live.lock().unwrap() == BTreeSet::from([0])).await;
    let live_after = live.lock().unwrap().clone();
    let fed_after = wait_for(|| log.lock().unwrap().len() > before + 3).await;
    s.shutdown().await;
    assert!(
        only_original,
        "the edit must keep the original instance and leave no new one running, so learned state survives: live instances {live_after:?}"
    );
    assert!(
        fed_before && fed_after,
        "the host must be fed before ({fed_before}) and after ({fed_after}) the edit"
    );
    let first = log.lock().unwrap()[0].0;
    assert!(
        log.lock().unwrap().iter().all(|(i, _)| *i == first),
        "every observation after the edit must reach the original instance, so learned state survives"
    );
}

#[tokio::test]
async fn an_edit_that_makes_an_analyst_inapplicable_drops_it() {
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let live: Live = Arc::new(Mutex::new(BTreeSet::new()));
    let built = Arc::new(AtomicUsize::new(0));
    let (l, v, b) = (Arc::clone(&log), Arc::clone(&live), Arc::clone(&built));
    let s = Supervisor::new(
        Arc::new(FakeStore::new()),
        vec![],
        two_metric_factory(),
        CancellationToken::new(),
    )
    .with_analyst_factory(Arc::new(move |t: &Target| {
        if t.url().is_some_and(|u| u.scheme() == "https") {
            let instance = b.fetch_add(1, Ordering::SeqCst);
            vec![AnalystSlot::Run {
                plugin_id: "p".into(),
                analyst: Box::new(Tracked::new(instance, &l, &v)),
            }]
        } else {
            vec![AnalystSlot::NotApplicable {
                plugin_id: "p".into(),
                analyst_id: "pair".into(),
                missing: vec!["y".into()],
            }]
        }
    }));
    let mut t = sample_target();
    t.address = beacon_core::domain::Address::Url("https://example.com/".parse().unwrap());
    s.apply(vec![t.clone()]).await;
    let observed = wait_for(|| !log.lock().unwrap().is_empty()).await;
    t.address = beacon_core::domain::Address::Url("http://example.com/".parse().unwrap());
    s.apply(vec![t]).await;
    let dropped = wait_for(|| live.lock().unwrap().is_empty()).await;
    let live_after = live.lock().unwrap().clone();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let settled = log.lock().unwrap().len();
    tokio::time::sleep(Duration::from_millis(150)).await;
    s.shutdown().await;
    assert!(
        dropped,
        "an edit that makes an analyst inapplicable must drop its instance: live instances {live_after:?}"
    );
    assert!(observed, "the analyst must observe while it applies");
    assert_eq!(
        log.lock().unwrap().len(),
        settled,
        "an inapplicable analyst must stop observing"
    );
}

/// Observes slowly, so its queue fills.
struct Slow;

#[async_trait]
impl Analyst for Slow {
    fn id(&self) -> &str {
        "slow"
    }
    fn inputs(&self) -> &[&str] {
        &["x"]
    }
    async fn observe(&mut self, _t: &TargetId, _s: &[f64], _dt: Duration) -> Vec<Signal> {
        tokio::time::sleep(Duration::from_millis(500)).await;
        vec![]
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_queue_drops_results_instead_of_blocking_the_probe() {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let host = AnalystHost::spawn(
        TargetId("t".into()),
        vec![AnalystSlot::Run {
            plugin_id: "p".into(),
            analyst: Box::new(Slow),
        }],
        BTreeSet::new(),
        store,
        AnalystStatusBoard::default(),
        HostConfig {
            queue: 4,
            ..HostConfig::default()
        },
        &CancellationToken::new(),
    );
    let feed: AnalystFeed = host.feed();
    let result = ProbeResult {
        key: TargetKey::new(TargetId("t".into()), "p", "a"),
        at: Utc::now(),
        outcome: Outcome::Up { status: 200 },
        latency: None,
        samples: vec![("x".into(), 1.0)],
    };
    let start = std::time::Instant::now();
    for _ in 0..50 {
        feed.offer(&result);
    }
    assert!(
        start.elapsed() < Duration::from_millis(100),
        "offer blocked for {:?}",
        start.elapsed()
    );
    assert!(
        feed.dropped() > 0,
        "a full queue must drop, and count what it dropped"
    );
    host.stop().await;
}
