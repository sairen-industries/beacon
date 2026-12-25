//! Renaming a target via `PUT /api/targets/{name}` must atomically migrate
//! its SQLite history, state, silences, reports, and diagnosed incidents so
//! nothing is silently orphaned.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use beacon_core::api::{router, AppState};
use beacon_core::cause::CAUSE_VERIFIER_ID;
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::Config;
use beacon_core::diagnosis::{Cause, IncidentRef, Verdict};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, RecordedChange, TargetId, TargetKey, TargetState,
};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{GroupChoice, NewSilence, Store};
use beacon_core::supervisor::Supervisor;
use beacon_core::testing::{scripted_metric_factory, StubPlugin};
use chrono::{Duration as ChronoDuration, Utc};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

async fn request(method: &str, uri: &str, body: Option<&str>, state: AppState) -> (u16, String) {
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(json) => {
            builder = builder.header("content-type", "application/json");
            Body::from(json.to_string())
        }
        None => Body::empty(),
    };
    let res = router(state)
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn renaming_a_target_preserves_history_uptime_reports_silences_and_incidents() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("beacon.db");
    let config_path = dir.path().join("beacon.toml");
    let config_text = format!(
        "[store]\npath = \"{}\"\n\n[[target]]\nname = \"test-web\"\nurl = \"http://192.0.2.10/\"\n",
        db_path.display()
    );
    std::fs::write(&config_path, &config_text).unwrap();

    let store_impl = Arc::new(SqliteStore::open(&db_path).unwrap());
    let store: Arc<dyn Store> = store_impl.clone();

    let now = Utc::now();
    // Truncate to whole seconds as SQLite stores epoch seconds.
    let now = chrono::DateTime::from_timestamp(now.timestamp(), 0).unwrap();
    let t_up_1 = now - ChronoDuration::minutes(10);
    let t_down = now - ChronoDuration::minutes(5);
    let t_up_2 = now - ChronoDuration::minutes(3);

    let old_id = TargetId("test-web".into());
    let old_key = TargetKey::new(old_id.clone(), "web-vitals", "uptime");

    // Seed probe history (2 Up, 1 Down).
    store
        .record(&ProbeResult {
            key: old_key.clone(),
            at: t_up_1,
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(12)),
            samples: vec![],
        })
        .await
        .unwrap();
    store
        .record(&ProbeResult {
            key: old_key.clone(),
            at: t_down,
            outcome: Outcome::Down {
                reason: DownReason::ConnectRefused,
            },
            latency: None,
            samples: vec![],
        })
        .await
        .unwrap();
    store
        .record(&ProbeResult {
            key: old_key.clone(),
            at: t_up_2,
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(15)),
            samples: vec![],
        })
        .await
        .unwrap();

    // Seed state + state_changes for an outage incident (`t_down`..`t_up_2`).
    let mut state_row = TargetState::unknown(t_up_1);
    state_row.state = HealthState::Up;
    state_row.since = t_up_2;
    store.save_state(&old_key, &state_row).await.unwrap();

    store
        .record_change(
            &old_key,
            &RecordedChange::State {
                at: t_up_1,
                from: HealthState::Unknown,
                to: HealthState::Up,
                reason: None,
            },
        )
        .await
        .unwrap();
    store
        .record_change(
            &old_key,
            &RecordedChange::State {
                at: t_down,
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(DownReason::ConnectRefused),
            },
        )
        .await
        .unwrap();
    store
        .record_change(
            &old_key,
            &RecordedChange::State {
                at: t_up_2,
                from: HealthState::Down,
                to: HealthState::Up,
                reason: None,
            },
        )
        .await
        .unwrap();

    // Seed a Cause Verifier diagnosis on the incident.
    let inc = IncidentRef {
        key: old_key.clone(),
        started_at: t_down,
    };
    assert!(store
        .open_diagnosis(&inc, CAUSE_VERIFIER_ID, t_down + ChronoDuration::seconds(5))
        .await
        .unwrap());
    let verdict = Verdict {
        cause: Cause::CleanStop,
        evidence: vec!["proxmox: shutdown of pve/vm/901 requested by root@pam".into()],
        explained_by: None,
        shared_with: vec![],
        planned_until: None,
    };
    store
        .finish_diagnosis(&inc, CAUSE_VERIFIER_ID, &verdict)
        .await
        .unwrap();
    store
        .assign_group(
            &inc,
            CAUSE_VERIFIER_ID,
            GroupChoice::New {
                target: old_id.clone(),
                cause: Cause::CleanStop,
                explained_by: None,
                opened_at: t_down,
            },
        )
        .await
        .unwrap();

    // Seed an active silence for `test-web`.
    store
        .add_silence(&NewSilence {
            target: Some(old_id.clone()),
            starts_at: now - ChronoDuration::minutes(1),
            ends_at: now + ChronoDuration::minutes(30),
            reason: Some("maintenance".into()),
            created_at: now - ChronoDuration::minutes(1),
        })
        .await
        .unwrap();

    let (loaded, errs) = Config::load(&config_path).unwrap().into_targets();
    assert!(errs.is_empty(), "{errs:?}");
    let cancel = CancellationToken::new();
    let factory = scripted_metric_factory(Outcome::Up { status: 200 });
    let state = AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(loaded)),
        token: None,
        writer: Arc::new(ConfigWriter::new(config_path.clone())),
        supervisor: Arc::new(Supervisor::new(
            Arc::clone(&store),
            vec![],
            factory,
            cancel.clone(),
        )),
        config_path,
        plugins: Arc::new(vec![Arc::new(StubPlugin)]),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    };

    // Rename `test-web` -> `test-web-main`.
    let (status, body) = request(
        "PUT",
        "/api/targets/test-web",
        Some(r#"{"name": "test-web-main"}"#),
        state.clone(),
    )
    .await;
    assert_eq!(status, 200, "rename failed: {body}");

    // 1. History is preserved under the new name.
    let (status, body) = request(
        "GET",
        "/api/targets/test-web-main/history?plugin=web-vitals&metric=uptime",
        None,
        state.clone(),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let history: Value = serde_json::from_str(&body).unwrap();
    let rows = history.as_array().unwrap();
    assert!(
        rows.len() >= 3,
        "expected >= 3 migrated history rows, got {}: {body}",
        rows.len()
    );

    // 2. Uptime is preserved under the new name.
    let (status, body) = request(
        "GET",
        "/api/targets/test-web-main/uptime",
        None,
        state.clone(),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let uptime: Value = serde_json::from_str(&body).unwrap();
    assert!(
        uptime["windows"]["24h"]["down_secs"].as_u64().unwrap_or(0) >= 120,
        "expected migrated downtime in /uptime: {body}"
    );

    // 3. Monthly report preserves measured/down time and incident count.
    let from = (now - ChronoDuration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let to = (now + ChronoDuration::minutes(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let report_uri = format!("/api/reports?from={from}&to={to}");
    let (status, body) = request("GET", &report_uri, None, state.clone()).await;
    assert_eq!(status, 200, "{body}");
    let report: Value = serde_json::from_str(&body).unwrap();
    let target_report = report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "test-web-main")
        .expect("renamed target missing from report");
    assert!(
        target_report["down_secs"].as_u64().unwrap_or(0) >= 120,
        "expected migrated down_secs in report: {target_report}"
    );
    assert!(
        target_report["incidents"].as_u64().unwrap_or(0) >= 1,
        "expected migrated incident count in report: {target_report}"
    );

    // 4. Incidents endpoint preserves the incident AND its Cause Verifier diagnosis.
    let (status, body) = request("GET", "/api/incidents?range=24h", None, state.clone()).await;
    assert_eq!(status, 200, "{body}");
    let incidents: Value = serde_json::from_str(&body).unwrap();
    let inc_row = incidents
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["target"] == "test-web-main")
        .expect("migrated incident missing from /api/incidents");
    assert_eq!(
        inc_row["cause"]["cause"], "clean_stop",
        "expected migrated cause-verifier diagnosis: {inc_row}"
    );

    // 5. Active silence is preserved under the new name.
    let (status, body) = request("GET", "/api/silences", None, state.clone()).await;
    assert_eq!(status, 200, "{body}");
    let silences: Value = serde_json::from_str(&body).unwrap();
    assert!(
        silences
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["target"] == "test-web-main"),
        "expected migrated silence under test-web-main: {body}"
    );

    cancel.cancel();
}
