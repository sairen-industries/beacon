//! A restart must not lose a target's confirmed state, or BEACON would
//! re-alert for an outage it already reported.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, TargetId, TargetKey, TargetState,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use chrono::{TimeZone, Utc};

fn key(id: &str) -> TargetKey {
    TargetKey::new(TargetId(id.into()), "web-vitals", "uptime")
}

#[tokio::test]
async fn state_survives_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.db");
    let key = key("api");

    let mut state = TargetState::unknown(Utc::now());
    state.state = HealthState::Down;
    state.consecutive_failures = 3;

    {
        let store = SqliteStore::open(&path).unwrap();
        store.save_state(&key, &state).await.unwrap();
    }

    let reopened = SqliteStore::open(&path).unwrap();
    let loaded = reopened.load_state(&key).await.unwrap();

    assert_eq!(loaded.state, HealthState::Down);
    assert_eq!(loaded.consecutive_failures, 3);
}

#[tokio::test]
async fn unknown_target_loads_as_unknown_not_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();

    let loaded = store.load_state(&key("never-seen")).await.unwrap();

    assert_eq!(loaded.state, HealthState::Unknown);
}

#[tokio::test]
async fn recorded_results_are_appended_with_their_reason() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    let key = key("api");

    store
        .record(&ProbeResult {
            key: key.clone(),
            at: Utc::now(),
            outcome: Outcome::Down {
                reason: DownReason::BadStatus(503),
            },
            latency: Some(Duration::from_millis(120)),
            samples: Vec::new(),
        })
        .await
        .unwrap();

    let count = store.count_results(&key).await.unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn status_returns_one_row_per_known_target_with_its_latest_probe() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    let key = key("api");

    let mut state = TargetState::unknown(Utc::now());
    state.state = HealthState::Down;
    store.save_state(&key, &state).await.unwrap();

    store
        .record(&ProbeResult {
            key: key.clone(),
            at: Utc::now(),
            outcome: Outcome::Down {
                reason: DownReason::Dns,
            },
            latency: Some(Duration::from_millis(42)),
            samples: Vec::new(),
        })
        .await
        .unwrap();

    let rows = store.status().await.unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].target_id, key.target);
    assert_eq!(rows[0].plugin_id, key.plugin);
    assert_eq!(rows[0].metric_id, key.metric);
    assert_eq!(rows[0].state, HealthState::Down);
    assert_eq!(rows[0].last_outcome.as_deref(), Some("down"));
    assert_eq!(rows[0].last_latency_ms, Some(42));
}

#[tokio::test]
async fn history_returns_newest_first_and_respects_limit() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    let key = key("api");

    for i in 0..5 {
        store
            .record(&ProbeResult {
                key: key.clone(),
                at: Utc.timestamp_opt(1_700_000_000 + i, 0).unwrap(),
                outcome: Outcome::Up { status: 200 },
                latency: Some(Duration::from_millis(10)),
                samples: Vec::new(),
            })
            .await
            .unwrap();
    }

    let rows = store.history(&key, 3, None).await.unwrap();

    assert_eq!(rows.len(), 3, "limit is respected");
    assert!(rows[0].at > rows[1].at, "newest first");
}

#[test]
fn redacted_url_strips_credentials_but_keeps_the_host() {
    let url: url::Url = "https://svc:hunter2@internal.corp:8443/health"
        .parse()
        .unwrap();
    let out = beacon_core::domain::redacted_url(&url);
    assert!(!out.contains("hunter2"));
    assert!(!out.contains("svc"));
    assert!(out.contains("internal.corp"));
    assert!(out.contains("8443"), "port must survive");
}

#[test]
fn redacted_url_drops_query_and_fragment_secrets() {
    let url: url::Url = "https://host/health?api_key=SECRETKEY123#frag"
        .parse()
        .unwrap();
    let out = beacon_core::domain::redacted_url(&url);

    assert!(!out.contains("SECRETKEY123"), "query secret leaked: {out}");
    assert!(!out.contains("api_key"), "query leaked: {out}");
    assert!(!out.contains("frag"), "fragment leaked: {out}");
    assert!(out.contains("host"), "host must survive: {out}");
    assert!(out.contains("/health"), "path must survive: {out}");
}

#[tokio::test]
async fn the_fake_and_real_stores_agree_on_limit_clamping() {
    use beacon_core::testing::FakeStore;

    let dir = tempfile::tempdir().unwrap();
    let real = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();
    let fake = FakeStore::new();
    let key = key("api");

    for i in 0..3 {
        let r = ProbeResult {
            key: key.clone(),
            at: Utc.timestamp_opt(1_700_000_000 + i, 0).unwrap(),
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(10)),
            samples: Vec::new(),
        };
        real.record(&r).await.unwrap();
        fake.record(&r).await.unwrap();
    }

    for limit in [-1_i64, 0, 1, 2] {
        let a = real.history(&key, limit, None).await.unwrap().len();
        let b = fake.history(&key, limit, None).await.unwrap().len();
        assert_eq!(a, b, "stores disagree at limit={limit}: real={a} fake={b}");
    }
}

#[tokio::test]
async fn status_is_ordered_by_target_id_even_after_a_state_update() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::open(&dir.path().join("beacon.db")).unwrap();

    for name in ["charlie", "alpha", "bravo"] {
        store
            .save_state(&key(name), &TargetState::unknown(Utc::now()))
            .await
            .unwrap();
    }
    // Re-saving must not move a row: this is what diverged between the stores.
    let mut updated = TargetState::unknown(Utc::now());
    updated.state = HealthState::Down;
    store.save_state(&key("alpha"), &updated).await.unwrap();

    let ids: Vec<String> = store
        .status()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.target_id.0)
        .collect();

    assert_eq!(ids, vec!["alpha", "bravo", "charlie"]);
}
