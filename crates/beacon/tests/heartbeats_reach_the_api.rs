//! A heartbeat target's check-ins travel the production wiring: a job's
//! `/ping` reaches the store, the heartbeat plugin reads it back through
//! `StoreCheckIns`, and its verdict reaches `/api/status`, history and a
//! real webhook receiver.
//!
//! Rationale: every piece (the config's `heartbeat` key, the `/ping` route,
//! the `checkins` table, the `CheckIns` seam, the `checkin` metric and its
//! headline, the plugin's registration) is tested on its own. These traces
//! prove they meet: a check-in written through the router is the one the
//! running metric judges, a missed one turns the target Down on the
//! operator's own period, and a job's `/fail` reason reaches the alert's
//! headline, in the webhook and in the email text, without the token that
//! sent it. A check-in already stale in the store when BEACON starts waits
//! for the next one rather than turning the target Down: the one due may
//! have been sent while BEACON was down (user ruling 2026-09-27). But a
//! run of BEACON that listened through the whole time the next one was
//! due turns a missed one Down at its deadline (ruling 2026-11-12).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use beacon_core::api::{test_get, test_router_with};
use beacon_core::checkins::StoreCheckIns;
use beacon_core::config::Config;
use beacon_core::domain::{HealthState, HeartbeatToken, Target};
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::{text, Notifier};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::{CheckInKind, Store};
use beacon_core::supervisor::Supervisor;
use beacon_core::testing::RecordingNotifier;
use beacon_daemon::wiring::{build_supervisor, load_plugins, PluginDeps, CONFIGURED_PLUGIN_IDS};
use http_body_util::BodyExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// The job's secret; well-formed, and only ever in the config and the path.
const TOKEN: &str = "traceHeartbeatToken_0123456789";

/// The target's name, which is also its id.
const NAME: &str = "nightly";

/// Poll attempts at 50 ms apart: ten seconds, far above a 200 ms tick.
const ATTEMPTS: usize = 200;

/// One heartbeat target from TOML, through `Config::into_targets`, with its
/// `checkin` block's extra keys (`period`, `grace`) appended.
fn heartbeat_target(checkin: &str) -> Vec<Target> {
    let config: Config = toml::from_str(&format!(
        r#"
[[target]]
name = "{NAME}"
heartbeat = "{TOKEN}"
failure_threshold = 1

[target.settings.heartbeat.checkin]
interval = "200ms"
{checkin}
"#
    ))
    .unwrap();
    let (targets, errors) = config.into_targets();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(targets.len(), 1);
    targets
}

/// The production wiring over one SQLite store: plugins whose check-in
/// reads go to that store, a running supervisor, and a router over the
/// same store and targets, so a `/ping` lands where the metric reads.
async fn wire(
    dir: &tempfile::TempDir,
    targets: Vec<Target>,
    notifiers: Vec<Arc<dyn Notifier>>,
) -> (Supervisor, axum::Router) {
    wire_started(dir, targets, notifiers, chrono::Utc::now()).await
}

/// `wire`, with the daemon's start time given, so a trace can stand at a
/// chosen distance from a check-in already in the store.
async fn wire_started(
    dir: &tempfile::TempDir,
    targets: Vec<Target>,
    notifiers: Vec<Arc<dyn Notifier>>,
    started: chrono::DateTime<chrono::Utc>,
) -> (Supervisor, axum::Router) {
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("h.db")).unwrap());
    let plugins = load_plugins(
        CONFIGURED_PLUGIN_IDS,
        &PluginDeps {
            checkins: Arc::new(StoreCheckIns::new(Arc::clone(&store), started)),
            proxmox: None,
        },
    )
    .unwrap();
    let supervisor = build_supervisor(
        Arc::clone(&store),
        notifiers,
        plugins.clone(),
        CancellationToken::new(),
    );
    let report = supervisor.apply(targets.clone()).await;
    assert!(report.failed.is_empty(), "{report:?}");
    let app = test_router_with(store, targets, plugins, None);
    (supervisor, app)
}

/// `method path` with an optional plain-text body, as a job's `curl` sends.
async fn send(app: &axum::Router, method: &str, path: &str, body: &str) -> (u16, String) {
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("content-type", "text/plain")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let code = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (code, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn check_in(app: &axum::Router) {
    let (code, body) = send(app, "GET", &format!("/ping/{TOKEN}"), "").await;
    assert_eq!(code, 200, "{body}");
}

/// The heartbeat target's `/api/status` entry.
async fn target_status(app: &axum::Router) -> Value {
    let status: Value = test_get(app, "/api/status").await.json();
    status
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == NAME)
        .unwrap_or_else(|| panic!("no {NAME} in /api/status: {status}"))
        .clone()
}

fn checkin(target: &Value) -> Option<&Value> {
    target["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["plugin"] == "heartbeat" && m["metric"] == "checkin")
}

/// Poll `/api/status` until the heartbeat's `checkin` entry satisfies
/// `done`; the last entry seen either way.
async fn poll(app: &axum::Router, done: impl Fn(&Value) -> bool) -> (bool, Value) {
    let mut target = Value::Null;
    for _ in 0..ATTEMPTS {
        target = target_status(app).await;
        if checkin(&target).is_some_and(&done) {
            return (true, target);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    (false, target)
}

fn is_up(m: &Value) -> bool {
    m["state"] == "up"
}

#[tokio::test]
async fn a_checkin_turns_the_heartbeat_up() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, app) = wire(&dir, heartbeat_target(r#"period = "1h""#), vec![]).await;

    // Before any check-in the job is waiting, which is no one's fault.
    let (waiting, before) = poll(&app, |m| m["last_outcome"] == "skipped").await;
    assert!(waiting, "the heartbeat never read as waiting: {before}");

    check_in(&app).await;
    let (up, after) = poll(&app, |m| {
        is_up(m) && m["samples"]["since_checkin_seconds"].is_number()
    })
    .await;
    supervisor.shutdown().await;

    assert!(up, "a check-in never turned the heartbeat up: {after}");
    assert!(
        after["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["plugin"] == "heartbeat"),
        "a heartbeat target runs no website or network checks: {after}"
    );
    assert_eq!(after["address"], "heartbeat", "{after}");
    assert!(!after.to_string().contains(TOKEN), "{after}");
}

/// The job last checked in 3 h ago, before this run of BEACON, against a
/// 1 h period and 1 h grace. Whatever the job sent since was lost, so the
/// first verdict after the start waits; it is not Down.
#[tokio::test]
async fn a_checkin_stale_before_the_start_waits_for_the_next() {
    let dir = tempfile::tempdir().unwrap();
    {
        let before = SqliteStore::open(&dir.path().join("h.db")).unwrap();
        before
            .record_checkin(
                &HeartbeatToken::parse(TOKEN).unwrap().hash(),
                CheckInKind::Ok,
                None,
                chrono::Utc::now() - chrono::TimeDelta::hours(3),
            )
            .await
            .unwrap();
    }
    let (supervisor, app) = wire(
        &dir,
        heartbeat_target("period = \"1h\"\ngrace = \"1h\""),
        vec![],
    )
    .await;

    // The first verdict, whatever it is.
    let (probed, seen) = poll(&app, |m| m["last_outcome"].is_string()).await;
    supervisor.shutdown().await;

    assert!(probed, "the heartbeat was never probed: {seen}");
    let m = checkin(&seen).unwrap();
    assert_eq!(m["last_outcome"], "skipped", "{seen}");
    assert_eq!(
        m["last_reason"], "BEACON restarted; waiting for the next check-in",
        "{seen}"
    );
    assert_ne!(m["state"], "down", "{seen}");
}

/// One Ok check-in at `at`, written to the store before BEACON is wired.
async fn store_checkin_at(dir: &tempfile::TempDir, at: chrono::DateTime<chrono::Utc>) {
    let before = SqliteStore::open(&dir.path().join("h.db")).unwrap();
    before
        .record_checkin(
            &HeartbeatToken::parse(TOKEN).unwrap().hash(),
            CheckInKind::Ok,
            None,
            at,
        )
        .await
        .unwrap();
}

/// Ruling 2026-11-12, through the production wiring: with period 1h and
/// grace 10m, the check-in after one stored 70 min − 3 s ago was due from
/// 19 min 57 s ago until 3 s from now. A run of BEACON started 30 min ago,
/// 10 min before that time began, listened right through it: the miss is
/// Down at the deadline, not 70 min after the start.
#[tokio::test]
async fn a_checkin_missed_after_a_restart_long_before_it_was_due_turns_it_down() {
    let dir = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    store_checkin_at(&dir, now - chrono::TimeDelta::seconds(70 * 60 - 3)).await;
    let (supervisor, app) = wire_started(
        &dir,
        heartbeat_target("period = \"1h\"\ngrace = \"10m\""),
        vec![],
        now - chrono::TimeDelta::minutes(30),
    )
    .await;

    let (down, seen) = poll(&app, |m| m["state"] == "down").await;
    let history: Value = test_get(
        &app,
        &format!("/api/targets/{NAME}/history?plugin=heartbeat&metric=checkin"),
    )
    .await
    .json();
    supervisor.shutdown().await;

    assert!(
        down,
        "a check-in missed while BEACON listened never turned it down: {seen}"
    );
    assert!(
        history.as_array().unwrap().iter().any(|row| row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("no check-in for 1h 10m"))),
        "history names the missed check-in: {history}"
    );
}

/// The same check-in, with BEACON started 10 min ago, inside the time the
/// next one was due: it may have been sent and lost, so the target waits.
#[tokio::test]
async fn a_checkin_missed_after_a_restart_while_it_was_due_still_waits() {
    let dir = tempfile::tempdir().unwrap();
    let now = chrono::Utc::now();
    store_checkin_at(&dir, now - chrono::TimeDelta::seconds(70 * 60 - 3)).await;
    let (supervisor, app) = wire_started(
        &dir,
        heartbeat_target("period = \"1h\"\ngrace = \"10m\""),
        vec![],
        now - chrono::TimeDelta::minutes(10),
    )
    .await;

    let (waited, seen) = poll(&app, |m| m["last_outcome"] == "skipped").await;
    supervisor.shutdown().await;

    assert!(waited, "the stale check-in never read as waiting: {seen}");
    let m = checkin(&seen).unwrap();
    assert_eq!(
        m["last_reason"], "BEACON restarted; waiting for the next check-in",
        "{seen}"
    );
    assert_ne!(m["state"], "down", "{seen}");
}

#[tokio::test]
async fn a_missed_checkin_turns_it_down() {
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, app) = wire(
        &dir,
        heartbeat_target("period = \"2s\"\ngrace = \"0s\""),
        vec![],
    )
    .await;

    check_in(&app).await;
    let (up, seen) = poll(&app, is_up).await;
    assert!(up, "a check-in never turned the heartbeat up: {seen}");

    // No more check-ins: past the 2 s period it must go down.
    let (down, seen) = poll(&app, |m| m["state"] == "down").await;
    let history: Value = test_get(
        &app,
        &format!("/api/targets/{NAME}/history?plugin=heartbeat&metric=checkin"),
    )
    .await
    .json();
    supervisor.shutdown().await;

    assert!(down, "a missed check-in never turned it down: {seen}");
    assert!(
        history.as_array().unwrap().iter().any(|row| row["reason"]
            .as_str()
            .is_some_and(|r| r.contains("no check-in for"))),
        "history names the missed check-in: {history}"
    );
}

type Received = Arc<Mutex<Vec<Value>>>;

async fn record(State(received): State<Received>, Json(body): Json<Value>) {
    received.lock().unwrap().push(body);
}

/// A local webhook receiver: every `POST /hook` body lands in the returned list.
async fn receiver() -> (url::Url, Received) {
    let received: Received = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route("/hook", post(record))
        .with_state(received.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/hook").parse().unwrap(), received)
}

fn is_checkin_down(body: &Value) -> bool {
    body["kind"] == "state_change" && body["metric"] == "checkin" && body["to"] == "down"
}

#[tokio::test]
async fn a_reported_failure_reaches_the_webhook_headline() {
    let (hook_url, received) = receiver().await;
    // Email renders the same AlertEvent through `notify::text`, so the
    // recorded event rendered there is the email's subject and body.
    let recorded = Arc::new(RecordingNotifier::new());
    let notifiers: Vec<Arc<dyn Notifier>> = vec![
        Arc::new(
            WebhookNotifier::new(WebhookConfig {
                url: hook_url,
                follow_ups: false,
            })
            .unwrap(),
        ),
        recorded.clone(),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (supervisor, app) = wire(&dir, heartbeat_target(r#"period = "1h""#), notifiers).await;

    check_in(&app).await;
    let (up, seen) = poll(&app, is_up).await;
    assert!(up, "a check-in never turned the heartbeat up: {seen}");

    let (code, body) = send(&app, "POST", &format!("/ping/{TOKEN}/fail"), "disk full").await;
    assert_eq!(code, 200, "{body}");

    // The webhook and the recording notifier are delivered to apart, so
    // wait for both.
    let mut down = None;
    let mut event = None;
    for _ in 0..ATTEMPTS {
        down = received
            .lock()
            .unwrap()
            .iter()
            .find(|b| is_checkin_down(b))
            .cloned();
        event = recorded.sent().into_iter().find(|e| {
            e.metric == "checkin" && e.state_change().is_some_and(|c| c.to == HealthState::Down)
        });
        if down.is_some() && event.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    supervisor.shutdown().await;

    let body = down.unwrap_or_else(|| {
        panic!(
            "timed out waiting for a checkin down alert; received: {:?}",
            received.lock().unwrap()
        )
    });
    assert!(
        body["headline"]
            .as_str()
            .is_some_and(|h| h.contains("reported a failure: disk full")),
        "{body}"
    );

    let event = event.unwrap_or_else(|| {
        panic!(
            "timed out waiting for a recorded checkin down alert; recorded: {:?}",
            recorded.sent()
        )
    });
    let email = format!("{}\n{}", text::subject(&event), text::body(&event));
    assert!(email.contains("reported a failure: disk full"), "{email}");
    assert!(email.contains("Address: heartbeat"), "{email}");
    assert!(
        !email.contains(TOKEN),
        "the email carries the token: {email}"
    );
    assert!(
        !body.to_string().contains(TOKEN),
        "the webhook carries the token: {body}"
    );
}
