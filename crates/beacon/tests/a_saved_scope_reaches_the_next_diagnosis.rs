//! Built by the real wiring, a scope saved from the API while the target's
//! check runs is the one its next outage is diagnosed with, with no restart
//! and no respawn of the check.
//!
//! Rationale: a scope-only save leaves the probe task running with the
//! target it was spawned with, and the task offers that copy when it opens
//! an outage. Only the daemon's own assembly (`build_diagnosis` over the
//! same `targets` list the API's `reload` replaces, the supervisor from
//! `build_supervisor(..).with_diagnosis(feed)`, `api::router` over the same
//! store) shows that the save reaches the verdict.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::StatusCode;
use beacon_core::api::{router, AppState};
use beacon_core::config::writer::ConfigWriter;
use beacon_core::config::{Config, StoreSection};
use beacon_core::diagnosis::{ChangeAction, ChangeEvent, Fact};
use beacon_core::domain::{DownReason, Outcome};
use beacon_core::evidence::EvidenceSources;
use beacon_core::notify::{Notifier, NotifierSet};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{FakeChangeSource, FakeFactSource, RecordingNotifier, ScriptedMetric};
use beacon_daemon::wiring::{build_diagnosis, build_supervisor};
use chrono::{SubsecRound, Utc};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// The guest behind the target once the scope is saved.
const GUEST: &str = "pve/ct/999";
/// The same guest as evidence names it (`ScopeItem::key`).
const GUEST_KEY: &str = "proxmox:pve/ct/999";
const NO_SCOPE: &str = "scope: the target names nothing behind it";

/// One plugin holding one scripted availability metric.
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
async fn a_scope_saved_while_the_check_runs_is_the_one_diagnosed() {
    let dir = tempfile::tempdir().unwrap();
    let config_path = dir.path().join("beacon.toml");
    std::fs::write(
        &config_path,
        format!(
            r#"[store]
path = "{db}"

[[target]]
name = "app02"
url = "https://app02.example.com/"
failure_threshold = 3

[target.settings.trace.uptime]
interval = "1s"
"#,
            db = dir.path().join("t.db").display(),
        ),
    )
    .unwrap();
    let (loaded, errors) = Config::load(&config_path).unwrap().into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert!(
        loaded[0].scope.is_empty(),
        "the target starts with no scope"
    );

    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("t.db")).unwrap());
    let metric = Arc::new(ScriptedMetric::new(vec![up(), up(), up(), up(), down()]).availability());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(TracePlugin(metric))];
    let recorder = Arc::new(RecordingNotifier::with_follow_ups());
    let notifiers = NotifierSet::new(vec![Arc::clone(&recorder) as Arc<dyn Notifier>]);
    let cancel = CancellationToken::new();
    let targets = Arc::new(tokio::sync::RwLock::new(loaded.clone()));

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
    assert!(supervisor.apply(loaded).await.failed.is_empty());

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

    // The scope is saved while the check is still Up.
    let (status, body) = send(
        &app,
        "PUT",
        "/api/targets/app02",
        Some(&json!({"name": "app02", "scope": {"guest": GUEST}})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // The reload replaced the test's notifier with the file's (none), so
    // the verdict is read from the incidents API, not from a follow-up.
    let until = Instant::now() + Duration::from_secs(20);
    let cause = loop {
        let (status, incidents) = send(&app, "GET", "/api/incidents?range=24h", None).await;
        assert_eq!(status, StatusCode::OK, "{incidents}");
        let done = incidents.as_array().unwrap().iter().find_map(|i| {
            let ours = i["kind"] == "incident" && i["target"] == "app02";
            (ours && i["cause"]["pending"] == false).then(|| i["cause"].clone())
        });
        if let Some(cause) = done {
            break cause;
        }
        assert!(
            Instant::now() < until,
            "no diagnosed incident within 20 s: {incidents}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    assert_eq!(cause["cause"], "clean_stop", "{cause}");
    let evidence = cause["evidence"].as_array().cloned().unwrap_or_default();
    assert!(
        !evidence
            .iter()
            .any(|e| e.as_str().is_some_and(|e| e.starts_with(NO_SCOPE))),
        "{cause}"
    );

    cancel.cancel();
    supervisor.shutdown().await;
    diagnosis.stop().await;
}
