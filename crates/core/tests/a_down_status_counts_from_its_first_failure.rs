//! A Down metric's `/api/status` `since` is its outage's first failing probe.
//!
//! Rationale: a change to Down is recorded at the first failing probe of its
//! run (`scheduler::change_at`), so the overview's Incidents row reads
//! "started 14:00". The problem card and the target header read `since`, and
//! `TargetState.since` is the probe that confirmed the Down, so with a
//! failure threshold of 3 at 60 s the same outage read "down for 2m" at
//! 14:04. The status view now counts a Down from the stored `outage_since`
//! (which alerts already read), so both agree. Other states, and a Down with
//! no recorded outage start (a row written before `outage_since` existed),
//! keep the confirming probe's time. Both stores are exercised: the fake one
//! other tests lean on must agree with SQLite.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{HealthState, TargetId, TargetKey, TargetState};
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::Value;

/// A whole second, as the store keeps it.
fn at(secs: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_790_000_000 + secs, 0).unwrap()
}

/// `/api/status`'s `since` for the api target's `uptime` metric, after
/// saving `state` for it.
async fn since_of(store: Arc<dyn Store>, state: TargetState) -> DateTime<Utc> {
    let key = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");
    store.save_state(&key, &state).await.unwrap();
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TwoMetricPlugin)];
    let app = test_router_with(store, vec![sample_target()], plugins, None);
    let status: Value = test_get(&app, "/api/status").await.json();
    let uptime = status[0]["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["metric"] == "uptime")
        .unwrap()
        .clone();
    let since = uptime["since"]
        .as_str()
        .unwrap_or_else(|| panic!("no since: {uptime}"));
    DateTime::parse_from_rfc3339(since)
        .unwrap()
        .with_timezone(&Utc)
}

/// A state `to`, confirmed at 120 s, whose last outage began at 0 s.
fn confirmed(to: HealthState, outage_since: Option<DateTime<Utc>>) -> TargetState {
    let mut state = TargetState::unknown(at(-600));
    state.state = to;
    state.since = at(120);
    state.streak_since = Some(at(0));
    state.outage_since = outage_since;
    state
}

async fn check(store: impl Fn() -> Arc<dyn Store>, which: &str) {
    // Confirmed at 120 s by the third failure; the first was at 0 s.
    let down = since_of(store(), confirmed(HealthState::Down, Some(at(0)))).await;
    assert_eq!(
        down,
        at(0),
        "{which}: a Down counts from its first failing probe"
    );

    // `outage_since` is kept through the recovery for the alert, but an Up
    // metric is up since its confirmation, as before.
    let up = since_of(store(), confirmed(HealthState::Up, Some(at(0)))).await;
    assert_eq!(up, at(120), "{which}: an Up keeps its confirming probe");

    // A Down with no recorded outage start keeps its confirming probe.
    let migrated = since_of(store(), confirmed(HealthState::Down, None)).await;
    assert_eq!(
        migrated,
        at(120),
        "{which}: no outage start falls back to since"
    );

    // A stored outage start after the confirmation cannot be right; the
    // earlier of the two is shown, never a Down younger than it is.
    let later = since_of(
        store(),
        confirmed(HealthState::Down, Some(at(120) + Duration::seconds(60))),
    )
    .await;
    assert_eq!(later, at(120), "{which}: never later than the confirmation");
}

#[tokio::test]
async fn a_down_metrics_since_is_its_first_failing_probe_in_sqlite() {
    let dir = tempfile::tempdir().unwrap();
    let n = std::sync::atomic::AtomicUsize::new(0);
    let path = dir.path().to_path_buf();
    check(
        || {
            let i = n.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Arc::new(SqliteStore::open(&path.join(format!("s{i}.db"))).unwrap())
        },
        "sqlite",
    )
    .await;
}

#[tokio::test]
async fn a_down_metrics_since_is_its_first_failing_probe_in_the_fake_store() {
    check(|| Arc::new(FakeStore::new()), "fake").await;
}
