//! Asserted over the whole serialized response body, not field by field. A
//! per-field assertion is exactly what let AlertEvent.target_url leak past
//! four separate reviews in v0.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{router, AppState};
use beacon_core::domain::{
    HealthState, ProbeResult, RecordedChange, Signal, TargetId, TargetKey, TargetState,
};
use beacon_core::store::{
    ChangeRow, HistoryRow, PingError, SignalRow, StatusRow, Store, StoreError,
};
use beacon_core::testing::{sample_target, FakeStore};
use chrono::Utc;
use tokio::sync::RwLock;

async fn body_of(path: &str, state: AppState) -> String {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let app = router(state);
    let res = app
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn state_with_credentialed_target() -> AppState {
    let mut t = sample_target();
    t.address = beacon_core::domain::Address::Url(
        "https://svc:hunter2@internal.corp/health".parse().unwrap(),
    );

    // A real config path is needed because AppState carries one, but no read
    // endpoint touches it — the file only has to exist.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(&path, "[store]\npath = \"/tmp/t.db\"\n").unwrap();
    std::mem::forget(dir); // keep the temp dir alive for the test's lifetime

    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let factory = beacon_core::testing::scripted_metric_factory(beacon_core::domain::Outcome::Up {
        status: 200,
    });

    AppState {
        store: Arc::clone(&store),
        targets: Arc::new(RwLock::new(vec![t])),
        token: None,
        writer: Arc::new(beacon_core::config::writer::ConfigWriter::new(path.clone())),
        supervisor: Arc::new(beacon_core::supervisor::Supervisor::new(
            store,
            vec![],
            factory,
            tokio_util::sync::CancellationToken::new(),
        )),
        config_path: path,
        plugins: Arc::new(Vec::new()),
        metrics_token: None,
        display_token: None,
        retention: beacon_core::config::StoreSection::default().retention,
    }
}

#[tokio::test]
async fn the_targets_response_contains_no_credentials() {
    let body = body_of("/api/targets", state_with_credentialed_target()).await;

    assert!(!body.contains("hunter2"), "password in response: {body}");
    assert!(!body.contains("svc:"), "username in response: {body}");
    assert!(body.contains("internal.corp"), "host should still be shown");
}

#[tokio::test]
async fn the_status_response_contains_no_credentials() {
    let st = state_with_credentialed_target();
    let mut state = TargetState::unknown(Utc::now());
    state.state = HealthState::Down;
    st.store
        .save_state(
            &TargetKey::new(TargetId("api".into()), "web-vitals", "uptime"),
            &state,
        )
        .await
        .unwrap();

    let body = body_of("/api/status", st).await;

    assert!(!body.contains("hunter2"), "password in response: {body}");
}

#[tokio::test]
async fn health_is_reachable_without_a_token() {
    let body = body_of("/api/health", state_with_credentialed_target()).await;
    assert!(body.contains("ok"));
}

#[tokio::test]
async fn a_query_string_secret_never_reaches_the_api() {
    let mut t = sample_target();
    t.address = beacon_core::domain::Address::Url(
        "https://internal.corp/health?api_key=SECRETKEY123"
            .parse()
            .unwrap(),
    );

    let state = AppState {
        targets: Arc::new(RwLock::new(vec![t])),
        ..state_with_credentialed_target()
    };
    let body = body_of("/api/targets", state).await;

    assert!(
        !body.contains("SECRETKEY123"),
        "query secret in response: {body}"
    );
    assert!(body.contains("internal.corp"), "host should still be shown");
}

#[tokio::test]
async fn a_store_failure_does_not_reveal_the_database_path() {
    // A store whose every call fails, to exercise the 500 path.
    struct BrokenStore;

    #[async_trait::async_trait]
    impl Store for BrokenStore {
        async fn record(&self, _r: &ProbeResult) -> Result<i64, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn load_state(&self, _key: &TargetKey) -> Result<TargetState, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn save_state(&self, _key: &TargetKey, _s: &TargetState) -> Result<(), StoreError> {
            Ok(())
        }
        async fn status(&self) -> Result<Vec<StatusRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn history(
            &self,
            _key: &TargetKey,
            _l: i64,
            _b: Option<chrono::DateTime<chrono::Utc>>,
        ) -> Result<Vec<HistoryRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn latest_down_reason(
            &self,
            _key: &TargetKey,
        ) -> Result<Option<beacon_core::domain::DownReason>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn series(
            &self,
            _key: &TargetKey,
            _sample: &str,
            _since: chrono::DateTime<chrono::Utc>,
            _bucket_secs: i64,
        ) -> Result<Vec<beacon_core::store::SeriesPoint>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn uptime(
            &self,
            _now: chrono::DateTime<chrono::Utc>,
        ) -> Result<Vec<beacon_core::store::UptimeRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn open_diagnosis(
            &self,
            _incident: &beacon_core::diagnosis::IncidentRef,
            _diagnoser: &str,
            _detected_at: chrono::DateTime<Utc>,
        ) -> Result<bool, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn finish_diagnosis(
            &self,
            _incident: &beacon_core::diagnosis::IncidentRef,
            _diagnoser: &str,
            _verdict: &beacon_core::diagnosis::Verdict,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn diagnosis(
            &self,
            _incident: &beacon_core::diagnosis::IncidentRef,
            _diagnoser: &str,
        ) -> Result<Option<beacon_core::store::DiagnosisRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn diagnoses_since(
            &self,
            _from: chrono::DateTime<Utc>,
        ) -> Result<Vec<beacon_core::store::DiagnosisRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn pending_diagnoses(
            &self,
        ) -> Result<Vec<beacon_core::store::DiagnosisRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn note_delivered(
            &self,
            _incident: &beacon_core::diagnosis::IncidentRef,
            _diagnoser: &str,
            _notifiers: &[(String, Option<String>)],
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn find_group(
            &self,
            _target: &TargetId,
            _cause: beacon_core::diagnosis::Cause,
            _explained_by: Option<i64>,
            _opened_since: chrono::DateTime<Utc>,
        ) -> Result<Option<beacon_core::store::GroupRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn assign_group(
            &self,
            _incident: &beacon_core::diagnosis::IncidentRef,
            _diagnoser: &str,
            _choice: beacon_core::store::GroupChoice,
        ) -> Result<beacon_core::store::GroupRow, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn group(
            &self,
            _id: i64,
        ) -> Result<Option<beacon_core::store::GroupRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn group_members(
            &self,
            _id: i64,
        ) -> Result<Vec<beacon_core::diagnosis::IncidentRef>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn mark_followup_sent(
            &self,
            _id: i64,
            _at: chrono::DateTime<Utc>,
        ) -> Result<bool, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn answer_group(
            &self,
            _id: i64,
            _answer: &beacon_core::diagnosis::AnswerRecord,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn record_signal(
            &self,
            _target: &TargetId,
            _plugin_id: &str,
            _signal: &Signal,
            _at: chrono::DateTime<chrono::Utc>,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn signals(&self, _id: &TargetId, _limit: i64) -> Result<Vec<SignalRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn recent_signals(
            &self,
            _targets: &[TargetId],
            _limit: i64,
        ) -> Result<Vec<SignalRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn save_analyst_state(
            &self,
            _target: &TargetId,
            _plugin_id: &str,
            _analyst_id: &str,
            _checkpoint: &beacon_core::plugin::Checkpoint,
            _steps: u64,
            _at: chrono::DateTime<chrono::Utc>,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn load_analyst_state(
            &self,
            _target: &TargetId,
            _plugin_id: &str,
            _analyst_id: &str,
        ) -> Result<Option<beacon_core::plugin::Checkpoint>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn add_silence(
            &self,
            _silence: &beacon_core::store::NewSilence,
        ) -> Result<beacon_core::store::Silence, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn silences(
            &self,
            _now: chrono::DateTime<chrono::Utc>,
        ) -> Result<Vec<beacon_core::store::Silence>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn end_silence(
            &self,
            _id: i64,
            _now: chrono::DateTime<chrono::Utc>,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn active_silence(
            &self,
            _target: &TargetId,
            _at: chrono::DateTime<chrono::Utc>,
        ) -> Result<Option<beacon_core::store::Silence>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn record_change(
            &self,
            _key: &TargetKey,
            _change: &RecordedChange,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn changes(
            &self,
            _since: chrono::DateTime<Utc>,
        ) -> Result<Vec<ChangeRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn key_changes(
            &self,
            _key: &TargetKey,
            _since: chrono::DateTime<Utc>,
        ) -> Result<Vec<ChangeRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn record_change_events(
            &self,
            _events: &[beacon_core::diagnosis::ChangeEvent],
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn change_events_in(
            &self,
            _scopes: &[String],
            _from: chrono::DateTime<Utc>,
            _to: chrono::DateTime<Utc>,
        ) -> Result<Vec<beacon_core::diagnosis::StoredChangeEvent>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn change_event(
            &self,
            _id: i64,
        ) -> Result<Option<beacon_core::diagnosis::StoredChangeEvent>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn target_silences(
            &self,
            _target: &TargetId,
            _from: chrono::DateTime<Utc>,
            _to: chrono::DateTime<Utc>,
        ) -> Result<Vec<beacon_core::store::Silence>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn oldest_kept_probe(&self) -> Result<Option<chrono::DateTime<Utc>>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn prune(&self, _keep: std::time::Duration) -> Result<u64, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn record_checkin(
            &self,
            _token_hash: &str,
            _kind: beacon_core::store::CheckInKind,
            _reason: Option<&str>,
            _now: chrono::DateTime<Utc>,
        ) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn checkin(
            &self,
            _token_hash: &str,
        ) -> Result<Option<beacon_core::store::CheckInRow>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn note_first_seen(
            &self,
            _token_hash: &str,
            _now: chrono::DateTime<Utc>,
        ) -> Result<chrono::DateTime<Utc>, StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
        async fn ping(&self, _now: chrono::DateTime<Utc>) -> Result<(), PingError> {
            Err(PingError::Read(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            )))
        }
        async fn rename_target(&self, _old: &TargetId, _new: &TargetId) -> Result<(), StoreError> {
            Err(StoreError::Open(
                "/home/deploy/secret/beacon.db".into(),
                "disk I/O error".into(),
            ))
        }
    }

    let state = AppState {
        store: Arc::new(BrokenStore),
        ..state_with_credentialed_target()
    };
    let body = body_of("/api/status", state).await;

    assert!(
        !body.contains("/home/deploy/secret"),
        "database path leaked: {body}"
    );
    assert!(
        !body.contains("beacon.db"),
        "database filename leaked: {body}"
    );
}

/// A heartbeat target's plugin, as registered: one `checkin` metric that
/// applies to every target here, so status, history, incidents and reports
/// all list the target's rows.
struct Heartbeat;

impl beacon_core::plugin::Plugin for Heartbeat {
    fn id(&self) -> &str {
        "heartbeat"
    }
    fn metrics(&self) -> Vec<Arc<dyn beacon_core::plugin::Metric>> {
        vec![Arc::new(
            beacon_core::testing::ScriptedMetric::new(vec![beacon_core::domain::Outcome::Up {
                status: 0,
            }])
            .with_id("checkin"),
        )]
    }
    fn intelligence(&self) -> Vec<Box<dyn beacon_core::plugin::Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> beacon_core::plugin::UiManifest {
        beacon_core::plugin::Plugin::ui(&beacon_core::testing::StubPlugin)
    }
}

/// GET `path`, returning its status code and whole body.
async fn get(path: &str, state: AppState) -> (u16, String) {
    use axum::body::Body;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    let res = router(state)
        .oneshot(
            axum::http::Request::builder()
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let code = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, String::from_utf8(bytes.to_vec()).unwrap())
}

#[tokio::test]
async fn a_heartbeat_token_appears_only_in_the_config_view() {
    use beacon_core::domain::{Address, DownReason, HeartbeatToken, Outcome};

    const TOKEN: &str = "leakGuardHeartbeatToken_0123";

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("beacon.toml");
    std::fs::write(
        &path,
        format!(
            "[store]\npath = \"{}\"\n\n[[target]]\nname = \"nightly\"\nheartbeat = \"{TOKEN}\"\n",
            dir.path().join("t.db").display()
        ),
    )
    .unwrap();

    let mut t = sample_target();
    t.id = TargetId("nightly".into());
    t.name = "nightly".into();
    t.address = Address::Heartbeat {
        token: HeartbeatToken::parse(TOKEN).unwrap(),
    };

    // Probe rows and a state change under the heartbeat target, so every
    // listing below has something of it to show.
    let store: Arc<dyn Store> = Arc::new(FakeStore::new());
    let key = TargetKey::new(t.id.clone(), "heartbeat", "checkin");
    let reason = DownReason::Check("no check-in for 2h (expected every 1h, grace 0s)".into());
    let now = Utc::now();
    for (ago, outcome) in [
        (120, Outcome::Up { status: 0 }),
        (
            60,
            Outcome::Down {
                reason: reason.clone(),
            },
        ),
    ] {
        store
            .record(&ProbeResult {
                key: key.clone(),
                at: now - chrono::Duration::minutes(ago),
                outcome,
                latency: None,
                samples: vec![
                    ("since_checkin_seconds".into(), 7200.0),
                    ("period_seconds".into(), 3600.0),
                ],
            })
            .await
            .unwrap();
    }
    let mut state = TargetState::unknown(now - chrono::Duration::minutes(60));
    state.state = HealthState::Down;
    store.save_state(&key, &state).await.unwrap();
    store
        .record_change(
            &key,
            &RecordedChange::State {
                from: HealthState::Up,
                to: HealthState::Down,
                reason: Some(reason),
                at: now - chrono::Duration::minutes(60),
            },
        )
        .await
        .unwrap();

    let st = AppState {
        store,
        targets: Arc::new(RwLock::new(vec![t])),
        config_path: path.clone(),
        writer: Arc::new(beacon_core::config::writer::ConfigWriter::new(path)),
        plugins: Arc::new(vec![Arc::new(Heartbeat)]),
        ..state_with_credentialed_target()
    };

    // Each listing, and a word proving it shows the heartbeat's rows (a
    // history row carries no name, so its reason stands in).
    let rfc3339 = |t: chrono::DateTime<Utc>| t.format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let report = format!(
        "/api/reports?from={}&to={}",
        rfc3339(now - chrono::Duration::days(1)),
        rfc3339(now + chrono::Duration::minutes(1))
    );
    for (listing, shown) in [
        ("/api/status", "nightly"),
        ("/api/targets", "nightly"),
        (
            "/api/targets/nightly/history?plugin=heartbeat&metric=checkin",
            "no check-in for",
        ),
        ("/api/incidents", "nightly"),
        (report.as_str(), "nightly"),
        ("/metrics", "nightly"),
    ] {
        let (code, body) = get(listing, st.clone()).await;
        assert_eq!(code, 200, "{listing}: {body}");
        assert!(body.contains(shown), "{listing} shows the target: {body}");
        assert!(!body.contains(TOKEN), "token in {listing}: {body}");
    }

    let (code, body) = get("/api/targets/nightly/config", st).await;
    assert_eq!(code, 200, "{body}");
    assert!(
        body.contains(TOKEN),
        "the config view is where the ping URL comes from: {body}"
    );
}
