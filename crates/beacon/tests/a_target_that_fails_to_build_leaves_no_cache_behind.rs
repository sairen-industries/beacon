//! A target whose build fails leaves nothing in the web-vitals caches, and
//! a running target whose edit fails to build keeps being probed.
//!
//! Rationale (row 6.5): `metric_factory_for` prepares metrics in registry
//! order, and `uptime`'s prepare caches a client before a later metric's
//! prepare can fail. A target whose build fails never enters the
//! supervisor's running set, so `Supervisor::apply` never forgets it: without
//! the factory's own cleanup, one client per such operator error stays until
//! restart.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use beacon_core::domain::Target;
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

/// Set `[target.settings.web-vitals.<metric>]` to `settings`.
fn with_settings(target: &mut Target, metric: &str, settings: &[(&str, &str)]) {
    let table: BTreeMap<String, String> = settings
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect();
    target
        .settings
        .entry("web-vitals".to_string())
        .or_default()
        .insert(metric.to_string(), toml::Value::try_from(table).unwrap());
}

#[tokio::test]
async fn a_target_that_fails_to_build_leaves_no_cache_behind() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let plugin = Arc::new(WebVitalsPlugin::new());
    let supervisor = build_supervisor(
        Arc::new(FakeStore::new()) as Arc<dyn Store>,
        Vec::<Arc<dyn Notifier>>::new(),
        vec![plugin.clone() as Arc<dyn Plugin>],
        CancellationToken::new(),
    );

    // `uptime` prepares (and caches a client) before `headers` refuses the
    // unknown check.
    let mut target = sample_target();
    target.address = beacon_core::domain::Address::Url(server.url("/"));
    with_settings(&mut target, "headers", &[("required", "no-such-check")]);

    let report = supervisor.apply(vec![target.clone()]).await;
    assert_eq!(report.failed.len(), 1, "the build must fail: {report:?}");
    assert!(
        !plugin.cached_targets_for_test().contains(&target.id),
        "a target that never started is still cached: {:?}",
        plugin.cached_targets_for_test()
    );
}

// Control: passes before the fix too. Monitoring must not stop when an edit
// to a running target fails to build: its old tasks keep probing, and
// forgetting its cache must not break them.
#[tokio::test]
async fn a_running_target_whose_edit_fails_to_build_keeps_probing() {
    let server = TestServer::start(|_| ok(&[], "ok")).await;
    let store = Arc::new(FakeStore::new());
    let plugin = Arc::new(WebVitalsPlugin::new());
    let supervisor = build_supervisor(
        store.clone() as Arc<dyn Store>,
        Vec::<Arc<dyn Notifier>>::new(),
        vec![plugin.clone() as Arc<dyn Plugin>],
        CancellationToken::new(),
    );

    let mut target = sample_target();
    target.address = beacon_core::domain::Address::Url(server.url("/"));
    with_settings(&mut target, "uptime", &[("interval", "200ms")]);
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());
    let uptime = |store: &FakeStore| {
        store
            .recorded()
            .iter()
            .filter(|r| r.key.metric == "uptime")
            .count()
    };
    assert!(poll(|| uptime(&store) >= 1).await, "never probed");

    let mut broken = target.clone();
    with_settings(&mut broken, "headers", &[("required", "no-such-check")]);
    let report = supervisor.apply(vec![broken]).await;
    assert_eq!(report.failed.len(), 1, "the edit must fail: {report:?}");

    let before = uptime(&store);
    assert!(
        poll(|| uptime(&store) >= before + 2).await,
        "the running target stopped being probed after a failed edit"
    );
    assert!(
        store
            .recorded()
            .iter()
            .filter(|r| r.key.metric == "uptime")
            .skip(before)
            .all(|r| r.outcome.tag() == "up"),
        "probes after the failed edit must still succeed"
    );
}
