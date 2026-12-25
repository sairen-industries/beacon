//! Built by the real wiring, a guest someone shut down gives one Down alert,
//! then one follow-up asking "Planned?", and the operator's answer shows on
//! the incident.
//!
//! Rationale (cause verifier, plan Task 18): the scheduler's offers, the
//! diagnosis host, the cause rules, the store and the incidents API each
//! have their own tests, which drive the host with hand-made events or seed
//! the store by hand. Only the daemon's own assembly (`build_diagnosis`, the
//! supervisor from `build_supervisor(..).with_diagnosis(feed)` sharing one
//! notifier set, and `api::router` over the same `SqliteStore`) proves a
//! confirmed Down on an availability check reaches the host, that the
//! follow-up waits for the alert's delivery, and that the answer the API
//! takes is the one it lists.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::StatusCode;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::StoreSection;
use beacon_core::diagnosis::{Cause, ChangeAction, ChangeEvent, Fact, Scope, ScopeItem};
use beacon_core::domain::{DownReason, HealthState, Outcome, Target, TargetId};
use beacon_core::evidence::EvidenceSources;
use beacon_core::notify::{AlertEvent, AlertKind, FollowUp, Notifier, NotifierSet};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{
    sample_target, FakeChangeSource, FakeFactSource, RecordingNotifier, ScriptedMetric,
};
use beacon_daemon::wiring::{build_diagnosis, build_supervisor};
use chrono::{SecondsFormat, SubsecRound, Utc};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// The guest behind the target, as `[target.scope] guest` names it.
const GUEST: &str = "pve/ct/999";
/// The same guest as evidence names it (`ScopeItem::key`).
const GUEST_KEY: &str = "proxmox:pve/ct/999";

/// One plugin holding one scripted availability metric, shared so every
/// `metrics()` call hands out the same script.
struct TracePlugin(Arc<ScriptedMetric>);

impl Plugin for TracePlugin {
    fn id(&self) -> &str {
        "trace"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::clone(&self.0) as Arc<dyn Metric>]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        vec![]
    }
    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "trace".into(),
            nav_label: "Trace".into(),
            settings_schema: vec![],
            target_kinds: Vec::new(),
        }
    }
}

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

/// `app02`, behind the guest, probed once a second, Down after three fails.
fn app02() -> Target {
    let mut target = sample_target();
    target.id = TargetId("app02".into());
    target.name = "app02".into();
    target.failure_threshold = 3;
    target.scope = Scope {
        items: vec![ScopeItem::parse_guest(GUEST).unwrap()],
    };
    let interval: BTreeMap<String, String> =
        BTreeMap::from([("interval".to_string(), "1s".to_string())]);
    target
        .settings
        .entry("trace".to_string())
        .or_default()
        .insert(
            "uptime".to_string(),
            toml::Value::try_from(interval).unwrap(),
        );
    target
}

/// Proxmox's view of the guest: started two days ago, shut down by
/// root@pam half a minute before the test began, not running now.
fn shutdown_sources() -> EvidenceSources {
    let now = Utc::now().trunc_subsecs(0);
    let started = now - chrono::TimeDelta::days(2);
    let events = vec![
        ChangeEvent {
            at: started,
            source: "proxmox".into(),
            action: ChangeAction::Start,
            actor: Some("root@pam".into()),
            summary: "start of ct 999".into(),
            link: "UPID:pve:start".into(),
            scope: GUEST_KEY.into(),
        },
        ChangeEvent {
            at: now - chrono::TimeDelta::seconds(30),
            source: "proxmox".into(),
            action: ChangeAction::Shutdown,
            actor: Some("root@pam".into()),
            summary: "shutdown of ct 999".into(),
            link: "UPID:pve:shutdown".into(),
            scope: GUEST_KEY.into(),
        },
    ];
    let facts = vec![Fact::Guest {
        scope: GUEST_KEY.into(),
        running: false,
        last_start: Some(started),
    }];
    EvidenceSources {
        changes: vec![Arc::new(FakeChangeSource::new("proxmox", events))],
        facts: vec![Arc::new(FakeFactSource::new("proxmox", facts))],
    }
}

/// Poll `check` every 20 ms for up to `limit`; the first `Some` it gives.
async fn within<T>(limit: Duration, mut check: impl FnMut() -> Option<T>) -> Option<T> {
    let until = Instant::now() + limit;
    loop {
        if let Some(found) = check() {
            return Some(found);
        }
        if Instant::now() >= until {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn follow_ups(sent: &[AlertEvent]) -> Vec<FollowUp> {
    sent.iter()
        .filter_map(|e| match &e.kind {
            AlertKind::FollowUp(f) => Some(f.clone()),
            _ => None,
        })
        .collect()
}

/// Send `method` `uri` with an optional JSON body; the status and the body.
async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> (StatusCode, Value) {
    let req = axum::http::Request::builder().method(method).uri(uri);
    let req = match body {
        Some(b) => req
            .header("content-type", "application/json")
            .body(Body::from(b.to_string())),
        None => req.body(Body::empty()),
    }
    .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    let text = String::from_utf8(bytes.to_vec()).unwrap();
    let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
    (status, value)
}

#[tokio::test]
async fn a_shutdown_gives_one_alert_then_one_planned_question_and_the_answer_shows() {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let metric =
        Arc::new(ScriptedMetric::new(vec![up(), up(), down(), down(), down()]).availability());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin(metric))];
    let target = app02();

    let recorder = Arc::new(RecordingNotifier::with_follow_ups());
    // One set for alerting and follow-ups, as the daemon builds it.
    let notifiers = NotifierSet::new(vec![Arc::clone(&recorder) as Arc<dyn Notifier>]);
    let cancel = CancellationToken::new();
    let targets = Arc::new(tokio::sync::RwLock::new(vec![target.clone()]));

    let (diagnosis, feed) = build_diagnosis(
        Arc::clone(&store),
        notifiers.clone(),
        shutdown_sources(),
        Arc::clone(&targets),
        &plugins,
        &cancel,
    );
    let supervisor = Arc::new(
        build_supervisor(
            Arc::clone(&store),
            notifiers,
            plugins.clone(),
            cancel.clone(),
        )
        .with_diagnosis(feed),
    );
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());

    let config_path = dir.path().join("beacon.toml");
    let app = router(AppState {
        store: Arc::clone(&store),
        targets,
        token: None,
        writer: Arc::new(ConfigWriter::new(config_path.clone())),
        supervisor: Arc::clone(&supervisor),
        config_path,
        plugins: Arc::new(plugins),
        metrics_token: None,
        display_token: None,
        retention: StoreSection::default().retention,
    });

    // 1. The first event is the Down alert, naming its incident.
    let first = within(Duration::from_secs(15), || recorder.sent().first().cloned())
        .await
        .expect("no alert arrived");
    match &first.kind {
        AlertKind::StateChange(change) => {
            assert_eq!(change.to, HealthState::Down, "{first:?}")
        }
        other => panic!("the first event is not the Down alert: {other:?}"),
    }
    let incident = first
        .incident
        .clone()
        .unwrap_or_else(|| panic!("the Down alert names no incident: {first:?}"));

    // 2. Within 6 s, one follow-up: a clean stop, asking, the same incident.
    let follow_up = within(Duration::from_secs(6), || {
        follow_ups(&recorder.sent()).first().cloned()
    })
    .await
    .unwrap_or_else(|| {
        panic!(
            "no follow-up within 6 s of the Down alert: {:?}",
            recorder.sent()
        )
    });
    assert_eq!(follow_up.cause, Cause::CleanStop, "{follow_up:?}");
    assert!(
        follow_up.ask,
        "a clean stop asks \"Planned?\": {follow_up:?}"
    );
    assert_eq!(
        follow_up.incidents.first(),
        Some(&incident),
        "{follow_up:?}"
    );
    assert_eq!(
        follow_up.actor.as_deref(),
        Some("root@pam"),
        "{follow_up:?}"
    );
    // Probes keep coming back Down meanwhile: still only one follow-up.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let sent = recorder.sent();
    assert_eq!(follow_ups(&sent).len(), 1, "one follow-up only: {sent:?}");

    // 3. The operator answers "planned".
    let answer = json!({
        "target_id": incident.key.target.0,
        "plugin": incident.key.plugin,
        "metric": incident.key.metric,
        "started_at": incident.started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "answer": "planned",
        "answered_by": "ops",
    });
    let (status, body) = send(&app, "POST", "/api/incidents/answer", Some(&answer)).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // 4. The incident lists its cause with the answer.
    let (status, incidents) = send(&app, "GET", "/api/incidents?range=24h", None).await;
    assert_eq!(status, StatusCode::OK, "{incidents}");
    let listed: Vec<&Value> = incidents
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["kind"] == "incident" && i["target"] == "app02")
        .collect();
    assert_eq!(listed.len(), 1, "one outage, one incident: {incidents}");
    let cause = &listed[0]["cause"];
    assert_eq!(cause["cause"], "clean_stop", "{incidents}");
    assert_eq!(cause["answer"]["answer"], "planned", "{incidents}");
    assert_eq!(cause["answer"]["by"], "ops", "{incidents}");

    cancel.cancel();
    supervisor.shutdown().await;
    diagnosis.stop().await;
}
