//! A metric that caches something per target (a client, a fetch slot) must
//! hear when a target stops running on it, or the cache grows with every
//! target ever removed. The supervisor calls `Metric::forget` once the target
//! has no running task left, after its tasks have stopped, and never for a
//! target that is still running: an edit, a failed rebuild, or another
//! metric still probing it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::{Outcome, Target, TargetId, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::Metric;
use beacon_core::store::Store;
use beacon_core::supervisor::{MetricFactory, Supervisor};
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric};
use tokio_util::sync::CancellationToken;

const INTERVAL: Duration = Duration::from_millis(50);

fn t(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.interval = INTERVAL;
    t
}

fn scripted() -> Arc<ScriptedMetric> {
    Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]))
}

/// Every target gets the one shared `metric` under `web-vitals`/`uptime`, so
/// the test can read what the supervisor told it.
fn shared_factory(metric: &Arc<ScriptedMetric>) -> MetricFactory {
    let metric = Arc::clone(metric);
    Arc::new(move |t: &Target| {
        let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
        let m: Arc<dyn Metric> = Arc::clone(&metric) as Arc<dyn Metric>;
        Ok(vec![(key, m, INTERVAL)])
    })
}

fn supervisor(factory: MetricFactory) -> Supervisor {
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![];
    Supervisor::new(store, notifiers, factory, CancellationToken::new())
}

/// Poll `f` for up to 5 s.
async fn wait_until(mut f: impl FnMut() -> bool) {
    for _ in 0..500 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not met within 5 s");
}

#[tokio::test]
async fn a_removed_target_is_forgotten_once_after_its_task_stops() {
    let metric = scripted();
    let sup = supervisor(shared_factory(&metric));

    sup.apply(vec![t("a")]).await;
    wait_until(|| metric.call_count() >= 1).await;
    sup.apply(vec![]).await;
    let calls = metric.call_count();
    tokio::time::sleep(Duration::from_millis(150)).await;

    assert_eq!(metric.call_count(), calls, "a probe ran after removal");
    assert_eq!(metric.forgotten(), vec![(TargetId("a".into()), calls)]);
    sup.shutdown().await;
}

#[tokio::test]
async fn an_edited_target_is_not_forgotten() {
    let metric = scripted();
    let sup = supervisor(shared_factory(&metric));

    sup.apply(vec![t("a")]).await;
    let mut edited = t("a");
    edited.timeout = Duration::from_secs(20);
    let report = sup.apply(vec![edited]).await;

    assert_eq!(report.replaced, vec!["a".to_string()], "{report:?}");
    assert!(
        metric.forgotten().is_empty(),
        "an edited target still runs: {:?}",
        metric.forgotten()
    );
    sup.shutdown().await;
}

#[tokio::test]
async fn a_build_failed_target_is_not_forgotten() {
    let metric = scripted();
    let builds = Arc::new(AtomicUsize::new(0));
    let factory: MetricFactory = {
        let metric = Arc::clone(&metric);
        let builds = Arc::clone(&builds);
        Arc::new(move |t: &Target| {
            if builds.fetch_add(1, Ordering::SeqCst) == 1 {
                return Err("client build failed".to_string());
            }
            let key = TargetKey::new(t.id.clone(), "web-vitals", "uptime");
            let m: Arc<dyn Metric> = Arc::clone(&metric) as Arc<dyn Metric>;
            Ok(vec![(key, m, INTERVAL)])
        })
    };
    let sup = supervisor(factory);

    sup.apply(vec![t("a")]).await;
    let report = sup.apply(vec![t("a")]).await;
    assert_eq!(report.failed.len(), 1, "{report:?}");

    assert!(
        metric.forgotten().is_empty(),
        "a build-failed target keeps running: {:?}",
        metric.forgotten()
    );
    let calls = metric.call_count();
    wait_until(|| metric.call_count() > calls).await;
    sup.shutdown().await;
}

#[tokio::test]
async fn a_target_still_running_another_metric_is_not_forgotten() {
    let m1 = Arc::new(
        ScriptedMetric::new(vec![Outcome::Up { status: 200 }])
            .with_id("tls")
            .https_only(),
    );
    let m2 = scripted();
    let factory: MetricFactory = {
        let m1 = Arc::clone(&m1);
        let m2 = Arc::clone(&m2);
        Arc::new(move |t: &Target| {
            let mut pairs = Vec::new();
            for (id, m) in [("tls", &m1), ("uptime", &m2)] {
                if m.applies_to(t) {
                    let key = TargetKey::new(t.id.clone(), "web-vitals", id);
                    let m: Arc<dyn Metric> = Arc::clone(m) as Arc<dyn Metric>;
                    pairs.push((key, m, INTERVAL));
                }
            }
            Ok(pairs)
        })
    };
    let sup = supervisor(factory);

    sup.apply(vec![t("a")]).await;
    let mut http = t("a");
    http.address = beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    let report = sup.apply(vec![http]).await;
    assert_eq!(report.removed, vec!["a".to_string()], "{report:?}");

    assert!(m1.forgotten().is_empty(), "{:?}", m1.forgotten());
    assert!(m2.forgotten().is_empty(), "{:?}", m2.forgotten());
    sup.shutdown().await;
}

#[tokio::test]
async fn one_metric_serving_two_keys_is_forgotten_once() {
    let metric = scripted();
    let factory: MetricFactory = {
        let metric = Arc::clone(&metric);
        Arc::new(move |t: &Target| {
            let pairs = ["uptime", "tls"]
                .into_iter()
                .map(|id| {
                    let key = TargetKey::new(t.id.clone(), "web-vitals", id);
                    let m: Arc<dyn Metric> = Arc::clone(&metric) as Arc<dyn Metric>;
                    (key, m, INTERVAL)
                })
                .collect();
            Ok(pairs)
        })
    };
    let sup = supervisor(factory);

    sup.apply(vec![t("a")]).await;
    let report = sup.apply(vec![]).await;
    assert_eq!(report.removed.len(), 2, "{report:?}");

    let forgotten = metric.forgotten();
    assert_eq!(forgotten.len(), 1, "{forgotten:?}");
    assert_eq!(forgotten[0].0, TargetId("a".into()));
    sup.shutdown().await;
}

#[tokio::test]
async fn a_metric_that_stopped_applying_is_forgotten_once_the_target_is_removed() {
    let m1 = Arc::new(
        ScriptedMetric::new(vec![Outcome::Up { status: 200 }])
            .with_id("tls")
            .https_only(),
    );
    let m2 = scripted();
    let factory: MetricFactory = {
        let m1 = Arc::clone(&m1);
        let m2 = Arc::clone(&m2);
        Arc::new(move |t: &Target| {
            let mut pairs = Vec::new();
            for (id, m) in [("tls", &m1), ("uptime", &m2)] {
                if m.applies_to(t) {
                    let key = TargetKey::new(t.id.clone(), "web-vitals", id);
                    let m: Arc<dyn Metric> = Arc::clone(m) as Arc<dyn Metric>;
                    pairs.push((key, m, INTERVAL));
                }
            }
            Ok(pairs)
        })
    };
    let sup = supervisor(factory);

    sup.apply(vec![t("a")]).await;
    let mut http = t("a");
    http.address = beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    sup.apply(vec![http]).await;
    assert!(m1.forgotten().is_empty(), "{:?}", m1.forgotten());

    let report = sup.apply(vec![]).await;
    assert_eq!(report.removed, vec!["a".to_string()], "{report:?}");

    let ids = |m: &ScriptedMetric| {
        m.forgotten()
            .into_iter()
            .map(|(id, _)| id)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        ids(&m1),
        vec![TargetId("a".into())],
        "the metric that stopped applying earlier must hear the removal"
    );
    assert_eq!(ids(&m2), vec![TargetId("a".into())]);
    sup.shutdown().await;
}
