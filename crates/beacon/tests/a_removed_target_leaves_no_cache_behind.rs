//! A target removed through the supervisor the binary builds leaves no
//! uptime client and no fetch slot in the web-vitals plugin, and the same
//! target added back probes normally.
//!
//! Rationale (row 6.5): `Metric::forget` only frees anything if the
//! supervisor built by `build_supervisor` / `metric_factory_for` reaches the
//! very `UptimeMetric` and `Fetcher` instances the plugin holds. A registry
//! that built fresh metrics per call would pass every unit test and still
//! leak one client and one slot per target ever removed.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::ProbeResult;
use beacon_core::notify::Notifier;
use beacon_core::plugin::Plugin;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore};
use beacon_daemon::wiring::build_supervisor;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;
use tokio_util::sync::CancellationToken;

/// Polls `done` every 20 ms for up to 5 s.
async fn poll(mut done: impl FnMut() -> bool) -> bool {
    for _ in 0..250 {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    done()
}

fn count(recorded: &[ProbeResult], metric: &str) -> usize {
    recorded.iter().filter(|r| r.key.metric == metric).count()
}

#[tokio::test]
async fn a_removed_target_leaves_no_cache_behind_and_can_come_back() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let store = Arc::new(FakeStore::new());
    let plugin = Arc::new(WebVitalsPlugin::new());
    let cancel = CancellationToken::new();
    let supervisor = build_supervisor(
        store.clone() as Arc<dyn Store>,
        Vec::<Arc<dyn Notifier>>::new(),
        vec![plugin.clone() as Arc<dyn Plugin>],
        cancel.clone(),
    );

    // An http target with an IP host: tls and dns do not apply, so the
    // caches in play are uptime's client and the fetch slot perf and
    // headers share.
    let mut target = sample_target();
    target.address = beacon_core::domain::Address::Url(server.url("/"));
    let every_200ms = || {
        toml::Value::try_from(BTreeMap::from([(
            "interval".to_string(),
            "200ms".to_string(),
        )]))
        .unwrap()
    };
    target.settings.insert(
        "web-vitals".to_string(),
        BTreeMap::from([
            ("perf".to_string(), every_200ms()),
            ("headers".to_string(), every_200ms()),
        ]),
    );
    let id = target.id.clone();

    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());
    let cached_and_fetched = poll(|| {
        plugin.cached_targets_for_test().contains(&id)
            && store
                .recorded()
                .iter()
                .any(|r| r.key.target == id && r.key.metric == "perf")
    })
    .await;
    assert!(
        cached_and_fetched,
        "the target never reached the plugin's caches with a perf result: cached {:?}",
        plugin.cached_targets_for_test()
    );

    let _ = supervisor.apply(vec![]).await;
    assert!(
        plugin.cached_targets_for_test().is_empty(),
        "a removed target is still cached: {:?}",
        plugin.cached_targets_for_test()
    );

    // Positive part: the forgotten target probes normally when added back.
    let uptime_before = count(&store.recorded(), "uptime");
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());
    let probed_again = poll(|| count(&store.recorded(), "uptime") > uptime_before).await;
    assert!(
        probed_again,
        "the re-added target recorded no new uptime result"
    );

    let _ = supervisor.apply(vec![]).await;
    cancel.cancel();
}
