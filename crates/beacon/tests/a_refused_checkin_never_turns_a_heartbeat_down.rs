//! A check-in BEACON refused never becomes a Down alarm.
//!
//! Rationale: while the database cannot be written, `/ping` answers 503
//! and the check-in is not stored. The failure count is held in memory
//! meanwhile, so thresholds keep counting; if the refused check-in were
//! forgotten, the heartbeat would read "no check-in for ..." once
//! `period + grace` passed from the last stored one, and a Down alarm
//! would go out for a job that did check in. That reports BEACON's own
//! fault as an outage. This trace runs the production pieces end to end:
//! a heartbeat target from TOML, the real `/ping` route, the real
//! heartbeat plugin reading through `StoreCheckIns`, `probe_once`, a real
//! `SqliteStore` whose writer refuses writes (`PRAGMA query_only`, as a
//! read-only filesystem does) and a recording notifier.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use beacon_core::api::test_router_with;
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::domain::{HealthState, Outcome, Target, TargetKey};
use beacon_core::notify::Notifier;
use beacon_core::plugin::Metric;
use beacon_core::scheduler::probe_once;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::RecordingNotifier;
use beacon_daemon::wiring::{load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use tower::ServiceExt;

/// The job's secret; well-formed, and only ever in the config and the path.
const TOKEN: &str = "refusedHeartbeatToken_0123456";

/// The job's period, with no grace: a check-in older than this is late.
const PERIOD: Duration = Duration::from_secs(4);

/// One heartbeat target from TOML, at the default failure threshold.
fn heartbeat_target() -> Target {
    let config: Config = toml::from_str(&format!(
        r#"
[[target]]
name = "nightly"
heartbeat = "{TOKEN}"

[target.settings.heartbeat.checkin]
period = "{}s"
grace = "0s"
"#,
        PERIOD.as_secs()
    ))
    .unwrap();
    let (mut targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);
    targets.remove(0)
}

/// The job's `GET /ping/<token>`: the status code it is answered with.
async fn ping(app: &axum::Router) -> u16 {
    app.clone()
        .oneshot(
            axum::http::Request::builder()
                .uri(format!("/ping/{TOKEN}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test]
async fn a_checkin_answered_503_does_not_turn_the_heartbeat_down() {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = Arc::new(SqliteStore::open(&dir.path().join("h.db")).unwrap());
    let store: Arc<dyn Store> = sqlite.clone();
    // BEACON has listened for an hour, so a miss now is a proven one, not
    // one excused by a restart.
    let started = chrono::Utc::now() - chrono::TimeDelta::hours(1);
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), started)),
            proxmox: None,
        },
    )
    .unwrap();
    let metric: Arc<dyn Metric> = plugins
        .iter()
        .find(|p| p.id() == "heartbeat")
        .expect("the heartbeat plugin is wired")
        .metrics()
        .into_iter()
        .find(|m| m.id() == "checkin")
        .expect("the heartbeat plugin has its checkin metric");
    let target = heartbeat_target();
    let threshold = target.failure_threshold as usize;
    let key = TargetKey::new(target.id.clone(), "heartbeat", "checkin");
    let app = test_router_with(Arc::clone(&store), vec![target.clone()], plugins, None);
    let notifier = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![notifier.clone()];
    let probe = || probe_once(&key, &target, &metric, &store, &notifiers, None, None);

    // The job checks in on time, and BEACON stores it.
    let stored_at = Instant::now();
    assert_eq!(ping(&app).await, 200, "the stored check-in");
    for _ in 0..threshold {
        probe().await;
    }

    // The disk fills. The job's next run checks in on time and is refused.
    sqlite.make_writer_read_only_for_test().await;
    tokio::time::sleep(PERIOD / 2).await;
    assert_eq!(ping(&app).await, 503, "the database cannot be written");
    let refused_at = Instant::now();

    // Past the period from the stored check-in, inside it from the
    // refused one.
    tokio::time::sleep(
        (stored_at + PERIOD + Duration::from_secs(1)).saturating_duration_since(Instant::now()),
    )
    .await;
    for _ in 0..threshold + 2 {
        probe().await;
    }
    let outcome = metric.probe(&target).await.outcome;
    assert!(
        refused_at.elapsed() < PERIOD,
        "the probes ran too late to tell the two check-ins apart"
    );

    let downs: Vec<_> = notifier
        .sent()
        .into_iter()
        .filter(|e| e.state_change().is_some_and(|c| c.to == HealthState::Down))
        .collect();
    assert!(
        downs.is_empty(),
        "a job that checked in was alarmed as Down: {downs:?}"
    );
    assert!(
        matches!(outcome, Outcome::Up { .. }),
        "the refused check-in was not counted: {outcome:?}"
    );
}
