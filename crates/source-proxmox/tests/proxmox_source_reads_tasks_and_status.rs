//! The Proxmox source reads a guest's task history and status from a fake
//! Proxmox that answers in the real API's JSON shapes, and turns them into
//! change events and a guest fact.
//!
//! Rationale: the cause rules trust these events to say who stopped a
//! guest and when, and the fact to say whether it is still off and since
//! when it was last up. A wrong mapping here becomes a wrong cause on a
//! real incident (the App02 shutdown of 2026-11-01 is the case replayed
//! below). A refused, broken or unreachable Proxmox must come back as an
//! error with a reason, so the host records missing evidence and the cause
//! is `unknown`, never `crash`. And the token must never leak.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use beacon_core::diagnosis::{ChangeAction, ChangeEvent, Fact, GuestKind, ScopeItem};
use beacon_core::domain::TargetId;
use beacon_core::evidence::{ChangeSource, FactSource, SourceContext};
use beacon_core::proxmox_telemetry::ProxmoxTelemetry;
use beacon_source_proxmox::{ProxmoxConfig, ProxmoxSource, ProxmoxToken, SOURCE_ID};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

const TOKEN: &str = "beacon@pve!diagnosis=6f1c2a9e-s3cr3t-4b7d";
const SECRET: &str = "6f1c2a9e-s3cr3t-4b7d";

/// A throwaway self-signed CA (its key was discarded). Only its being a
/// valid certificate matters: the fake Proxmox speaks plain HTTP, so a TLS
/// handshake against it fails whatever CA is trusted.
const TEST_CA: &str = "-----BEGIN CERTIFICATE-----
MIIBPjCB5KADAgECAgkA2Dh82iKkMEkwCgYIKoZIzj0EAwIwGTEXMBUGA1UEAwwO
QkVBQ09OIHRlc3QgQ0EwIBcNMjYxMTA0MDQwNTU0WhgPMjEyNjEwMTEwNDA1NTRa
MBkxFzAVBgNVBAMMDkJFQUNPTiB0ZXN0IENBMFkwEwYHKoZIzj0CAQYIKoZIzj0D
AQcDQgAEfkmmWaP3FCF78eI/R/9kE9Hu5EmQBC5kJgF2LM9nFoeIbdrWgEr6ggHd
ZIoS53Cew54F7qBdXhUsZixpRTtRRqMTMBEwDwYDVR0TAQH/BAUwAwEB/zAKBggq
hkjOPQQDAgNJADBGAiEAx13RTUkhUjjQkjxNi2RrZsTJgLPuXK4Xmr/m0HELD7AC
IQC5CX0OXL6kJ+Fzfw8aHl64i6i5lf+z8oajUk2vODYIkQ==
-----END CERTIFICATE-----
";

fn t(s: &str) -> DateTime<Utc> {
    s.parse().unwrap()
}

fn epoch(s: &str) -> i64 {
    t(s).timestamp()
}

/// How the fake answers every request.
#[derive(Clone, Copy)]
enum Answer {
    /// The configured JSON.
    Json,
    /// This status with an empty body.
    Status(u16),
    /// 200 with a body that is not JSON.
    NotJson,
}

/// One request the fake saw.
#[derive(Debug, Clone)]
struct Seen {
    path: String,
    query: String,
    authorization: Option<String>,
}

#[derive(Clone)]
struct Fake {
    tasks: Value,
    status: Value,
    node_status: Value,
    answer: Answer,
    /// How long it waits before answering each request.
    delay: Duration,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Fake {
    fn reply(&self, headers: &HeaderMap, body: &Value) -> Response {
        let authorization = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        if authorization.as_deref() != Some(&format!("PVEAPIToken={TOKEN}")) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        match self.answer {
            Answer::Json => axum::Json(body.clone()).into_response(),
            Answer::Status(code) => StatusCode::from_u16(code).unwrap().into_response(),
            Answer::NotJson => (
                [("content-type", "text/html")],
                "<html><body>proxy error</body></html>",
            )
                .into_response(),
        }
    }

    fn record(&self, path: String, query: Option<String>, headers: &HeaderMap) {
        self.seen.lock().unwrap().push(Seen {
            path,
            query: query.unwrap_or_default(),
            authorization: headers
                .get("authorization")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string),
        });
    }
}

async fn tasks(
    State(fake): State<Fake>,
    Path(node): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    fake.record(format!("/api2/json/nodes/{node}/tasks"), query, &headers);
    tokio::time::sleep(fake.delay).await;
    let body = json!({ "data": fake.tasks, "total": fake.tasks.as_array().map_or(0, Vec::len) });
    fake.reply(&headers, &body)
}

async fn status(
    State(fake): State<Fake>,
    Path((node, kind, vmid)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    fake.record(
        format!("/api2/json/nodes/{node}/{kind}/{vmid}/status/current"),
        query,
        &headers,
    );
    tokio::time::sleep(fake.delay).await;
    let body = json!({ "data": fake.status });
    fake.reply(&headers, &body)
}

async fn node_status(
    State(fake): State<Fake>,
    Path(node): Path<String>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Response {
    fake.record(format!("/api2/json/nodes/{node}/status"), query, &headers);
    tokio::time::sleep(fake.delay).await;
    let body = json!({ "data": fake.node_status });
    fake.reply(&headers, &body)
}

/// A fake Proxmox answering `tasks` and `status` as configured. Returns its
/// base URL and what it saw.
async fn fake_proxmox(
    tasks_data: Value,
    status_data: Value,
    answer: Answer,
) -> (url::Url, Arc<Mutex<Vec<Seen>>>) {
    slow_fake_proxmox(tasks_data, status_data, answer, Duration::ZERO).await
}

/// `fake_proxmox`, waiting `delay` before each answer.
async fn slow_fake_proxmox(
    tasks_data: Value,
    status_data: Value,
    answer: Answer,
    delay: Duration,
) -> (url::Url, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake {
        tasks: tasks_data,
        status: status_data,
        node_status: json!({}),
        answer,
        delay,
        seen: seen.clone(),
    };
    let app = Router::new()
        .route("/api2/json/nodes/{node}/tasks", get(tasks))
        .route(
            "/api2/json/nodes/{node}/{kind}/{vmid}/status/current",
            get(status),
        )
        .route("/api2/json/nodes/{node}/status", get(node_status))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}").parse().unwrap(), seen)
}

/// A fake Proxmox with node status configured too.
async fn fake_proxmox_node(
    status_data: Value,
    node_status_data: Value,
    answer: Answer,
) -> (url::Url, Arc<Mutex<Vec<Seen>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let fake = Fake {
        tasks: json!([]),
        status: status_data,
        node_status: node_status_data,
        answer,
        delay: Duration::ZERO,
        seen: seen.clone(),
    };
    let app = Router::new()
        .route("/api2/json/nodes/{node}/tasks", get(tasks))
        .route(
            "/api2/json/nodes/{node}/{kind}/{vmid}/status/current",
            get(status),
        )
        .route("/api2/json/nodes/{node}/status", get(node_status))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}").parse().unwrap(), seen)
}

/// A loopback port nothing listens on: bound, read, then released.
async fn closed_port() -> u16 {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    listener.local_addr().unwrap().port()
}

fn config(url: url::Url) -> ProxmoxConfig {
    ProxmoxConfig {
        url,
        ca_file: None,
        timeout: Duration::from_secs(4),
    }
}

fn source(url: url::Url) -> ProxmoxSource {
    ProxmoxSource::new(config(url), ProxmoxToken::parse(TOKEN).unwrap()).unwrap()
}

fn ct(vmid: u32) -> ScopeItem {
    ScopeItem::Guest {
        node: "pve1".into(),
        kind: GuestKind::Ct,
        vmid,
    }
}

fn vm(vmid: u32) -> ScopeItem {
    ScopeItem::Guest {
        node: "pve1".into(),
        kind: GuestKind::Vm,
        vmid,
    }
}

fn ctx(now: DateTime<Utc>) -> SourceContext<'static> {
    SourceContext {
        exporter: None,
        now,
    }
}

/// One task row as `GET /nodes/{node}/tasks` lists it. `status` and
/// `endtime` are absent while a task is still running.
fn task(kind: &str, vmid: u32, start: &str, end: Option<&str>, status: Option<&str>) -> Value {
    let starttime = epoch(start);
    let upid = format!("UPID:pve1:0001A2B3:0C4D5E6F:{starttime:08X}:{kind}:{vmid}:root@pam:");
    let mut row = json!({
        "upid": upid,
        "node": "pve1",
        "pid": 107_187,
        "pstart": 204_820_335,
        "starttime": starttime,
        "type": kind,
        "id": vmid.to_string(),
        "user": "root@pam",
    });
    if let Some(end) = end {
        row["endtime"] = json!(epoch(end));
    }
    if let Some(status) = status {
        row["status"] = json!(status);
    }
    row
}

fn upid_of(row: &Value) -> String {
    row["upid"].as_str().unwrap().to_string()
}

fn actions(events: &[ChangeEvent]) -> Vec<ChangeAction> {
    let mut sorted = events.to_vec();
    sorted.sort_by_key(|e| e.at);
    sorted.into_iter().map(|e| e.action).collect()
}

#[tokio::test]
async fn the_app02_history_gives_start_and_shutdown_events_and_a_stopped_guest() {
    // Newest first, as Proxmox lists them. The vzstop of the week before is
    // older than both the last start and `since`.
    let shutdown = task(
        "vzshutdown",
        101,
        "2026-11-01T23:16:20Z",
        Some("2026-11-01T23:16:25Z"),
        Some("OK"),
    );
    let start = task(
        "vzstart",
        101,
        "2026-11-01T21:39:51Z",
        Some("2026-11-01T21:40:00Z"),
        Some("OK"),
    );
    let old_stop = task(
        "vzstop",
        101,
        "2026-10-25T10:00:00Z",
        Some("2026-10-25T10:00:04Z"),
        Some("OK"),
    );
    let history = json!([shutdown, start, old_stop]);
    let guest_status = json!({
        "status": "stopped", "vmid": 101, "name": "app02", "uptime": 0,
        "cpus": 2, "maxmem": 2_147_483_648_u64, "type": "lxc", "ha": { "managed": 0 },
    });
    let (url, seen) = fake_proxmox(history, guest_status, Answer::Json).await;
    let source = source(url);
    let app02 = ct(101);
    let now = t("2026-11-02T08:00:00Z");

    assert!(ChangeSource::covers(&source, &app02), "a guest is covered");
    assert!(
        !ChangeSource::covers(
            &source,
            &ScopeItem::Unit {
                exporter: TargetId("host".into()),
                name: "media.service".into()
            }
        ),
        "a unit is not Proxmox's"
    );
    assert!(FactSource::covers(&source, &app02));
    assert_eq!(ChangeSource::id(&source), SOURCE_ID);

    let mut events = source
        .change_events(&app02, &ctx(now), t("2026-11-01T23:07:00Z"))
        .await
        .unwrap();
    events.sort_by_key(|e| e.at);
    assert_eq!(
        events,
        vec![
            ChangeEvent {
                at: t("2026-11-01T21:40:00Z"),
                source: "proxmox".into(),
                action: ChangeAction::Start,
                actor: Some("root@pam".into()),
                summary: "CT 101 started by root@pam".into(),
                link: upid_of(&start),
                scope: "proxmox:pve1/ct/101".into(),
            },
            ChangeEvent {
                at: t("2026-11-01T23:16:25Z"),
                source: "proxmox".into(),
                action: ChangeAction::Shutdown,
                actor: Some("root@pam".into()),
                summary: "CT 101 shut down by root@pam".into(),
                link: upid_of(&shutdown),
                scope: "proxmox:pve1/ct/101".into(),
            },
        ],
        "back to and including the last start, and nothing older"
    );

    let facts = source.facts(&app02, &ctx(now)).await.unwrap();
    assert_eq!(
        facts,
        vec![Fact::Guest {
            scope: "proxmox:pve1/ct/101".into(),
            running: false,
            last_start: Some(t("2026-11-01T21:40:00Z")),
        }],
        "a stopped guest's last start is its latest start task's end"
    );

    let seen = seen.lock().unwrap().clone();
    let task_reads: Vec<&Seen> = seen
        .iter()
        .filter(|s| s.path == "/api2/json/nodes/pve1/tasks")
        .collect();
    assert!(!task_reads.is_empty(), "the task list was read: {seen:?}");
    for read in &task_reads {
        let mut pairs: Vec<&str> = read.query.split('&').collect();
        pairs.sort_unstable();
        assert_eq!(pairs, vec!["limit=500", "source=all", "vmid=101"]);
    }
    assert!(
        seen.iter()
            .any(|s| s.path == "/api2/json/nodes/pve1/lxc/101/status/current"),
        "a CT's status is read under lxc: {seen:?}"
    );
}

#[tokio::test]
async fn a_running_guest_starts_at_now_minus_uptime() {
    // The start task is a month old: the guest has rebooted from inside
    // since, which leaves no Proxmox task. Uptime is the truth.
    let history = json!([task(
        "qmstart",
        100,
        "2026-10-01T09:00:00Z",
        Some("2026-10-01T09:00:03Z"),
        Some("OK")
    )]);
    let guest_status = json!({
        "status": "running", "vmid": 100, "name": "haos", "uptime": 3_600,
        "qmpstatus": "running", "cpus": 4, "pid": 1_234,
    });
    let (url, seen) = fake_proxmox(history, guest_status, Answer::Json).await;
    let source = source(url);
    let now = t("2026-11-02T08:00:00Z");

    let facts = source.facts(&vm(100), &ctx(now)).await.unwrap();
    assert_eq!(
        facts,
        vec![Fact::Guest {
            scope: "proxmox:pve1/vm/100".into(),
            running: true,
            last_start: Some(t("2026-11-02T07:00:00Z")),
        }]
    );
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|s| s.path == "/api2/json/nodes/pve1/qemu/100/status/current"),
        "a VM's status is read under qemu: {seen:?}"
    );
}

#[tokio::test]
async fn failed_tasks_and_other_types_are_ignored() {
    let history = json!([
        task(
            "qmsnapshot",
            100,
            "2026-11-02T07:50:00Z",
            Some("2026-11-02T07:50:09Z"),
            Some("OK")
        ),
        // Still running: no status, no end.
        task("qmshutdown", 100, "2026-11-02T07:45:00Z", None, None),
        task(
            "qmigrate",
            100,
            "2026-11-02T07:30:00Z",
            Some("2026-11-02T07:31:00Z"),
            Some("OK")
        ),
        task(
            "qmstop",
            100,
            "2026-11-02T07:20:00Z",
            Some("2026-11-02T07:20:01Z"),
            Some("VM quit/powerdown failed - got timeout")
        ),
        task(
            "vzdump",
            100,
            "2026-11-02T07:10:00Z",
            Some("2026-11-02T07:15:00Z"),
            Some("OK")
        ),
        task(
            "qmreboot",
            100,
            "2026-11-02T07:05:00Z",
            Some("2026-11-02T07:05:30Z"),
            Some("OK")
        ),
        task(
            "vncproxy",
            100,
            "2026-11-02T07:02:00Z",
            Some("2026-11-02T07:03:00Z"),
            Some("OK")
        ),
        task(
            "qmstart",
            100,
            "2026-11-02T07:00:00Z",
            Some("2026-11-02T07:00:02Z"),
            Some("OK")
        ),
        task(
            "qmshutdown",
            100,
            "2026-11-02T06:55:00Z",
            Some("2026-11-02T06:55:10Z"),
            Some("WARNINGS: 1")
        ),
    ]);
    let (url, _seen) = fake_proxmox(
        history,
        json!({ "status": "running", "uptime": 60 }),
        Answer::Json,
    )
    .await;
    let source = source(url);
    let now = t("2026-11-02T08:00:00Z");

    let events = source
        .change_events(&vm(100), &ctx(now), t("2026-11-02T06:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        actions(&events),
        vec![
            ChangeAction::Start,
            ChangeAction::Reboot,
            ChangeAction::Migrate
        ],
        "only start/stop/shutdown/reboot/migrate tasks that ended OK: {events:?}"
    );
    let reboot = events
        .iter()
        .find(|e| e.action == ChangeAction::Reboot)
        .unwrap();
    assert_eq!(reboot.at, t("2026-11-02T07:05:30Z"), "at is the endtime");
    assert_eq!(reboot.summary, "VM 100 rebooted by root@pam");
    assert_eq!(reboot.scope, "proxmox:pve1/vm/100");
}

/// `change_events` reaches back to the last start, and at least to
/// `since`: a stop between `since` and a later start is still returned.
/// Only what is older than both is dropped.
#[tokio::test]
async fn change_events_reach_back_to_since_when_it_is_before_the_last_start() {
    let history = json!([
        task(
            "vzstart",
            101,
            "2026-11-02T07:40:00Z",
            Some("2026-11-02T07:40:05Z"),
            Some("OK")
        ),
        task(
            "vzstop",
            101,
            "2026-11-02T07:30:00Z",
            Some("2026-11-02T07:30:01Z"),
            Some("OK")
        ),
        task(
            "vzshutdown",
            101,
            "2026-11-02T06:00:00Z",
            Some("2026-11-02T06:00:06Z"),
            Some("OK")
        ),
    ]);
    let (url, _seen) = fake_proxmox(
        history,
        json!({ "status": "running", "uptime": 1_200 }),
        Answer::Json,
    )
    .await;
    let source = source(url);
    let now = t("2026-11-02T08:00:00Z");

    let events = source
        .change_events(&ct(101), &ctx(now), t("2026-11-02T07:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        actions(&events),
        vec![ChangeAction::Stop, ChangeAction::Start],
        "the 07:30 stop is after since, though before the last start; \
         the 06:00 shutdown is before both: {events:?}"
    );
}

#[tokio::test]
async fn history_without_a_start_gives_no_last_start() {
    // The start task has rotated out of the history.
    let history = json!([
        task(
            "vzshutdown",
            102,
            "2026-11-02T07:40:00Z",
            Some("2026-11-02T07:40:06Z"),
            Some("OK")
        ),
        task(
            "vzstop",
            102,
            "2026-11-02T07:30:00Z",
            Some("2026-11-02T07:30:01Z"),
            Some("OK")
        ),
    ]);
    let (url, _seen) = fake_proxmox(
        history,
        json!({ "status": "stopped", "uptime": 0 }),
        Answer::Json,
    )
    .await;
    let source = source(url);
    let now = t("2026-11-02T08:00:00Z");

    let facts = source.facts(&ct(102), &ctx(now)).await.unwrap();
    assert_eq!(
        facts,
        vec![Fact::Guest {
            scope: "proxmox:pve1/ct/102".into(),
            running: false,
            last_start: None,
        }]
    );

    let events = source
        .change_events(&ct(102), &ctx(now), t("2026-11-02T07:00:00Z"))
        .await
        .unwrap();
    assert_eq!(
        actions(&events),
        vec![ChangeAction::Stop, ChangeAction::Shutdown],
        "the stops are still reported: {events:?}"
    );
    let stop = events
        .iter()
        .find(|e| e.action == ChangeAction::Stop)
        .unwrap();
    assert_eq!(stop.summary, "CT 102 stopped by root@pam");
}

/// A stopped guest's facts take two reads: its status, then its task list
/// for the last start. The two share the one timeout, which sits under the
/// diagnosis host's 5 s deadline, so a slow Proxmox ends in this source's
/// own "did not answer" reason. Two full timeouts in a row (8 s by
/// default) would pass the deadline, and the host's blanket line would
/// replace that reason.
#[tokio::test]
async fn a_stopped_guests_two_reads_share_one_timeout() {
    let history = json!([task(
        "vzstart",
        101,
        "2026-11-01T21:39:51Z",
        Some("2026-11-01T21:40:00Z"),
        Some("OK")
    )]);
    let stopped = json!({ "status": "stopped", "uptime": 0 });
    // Each read alone fits the timeout; the two together do not.
    let (url, seen) =
        slow_fake_proxmox(history, stopped, Answer::Json, Duration::from_millis(800)).await;
    let timeout = Duration::from_secs(1);
    let source = ProxmoxSource::new(
        ProxmoxConfig {
            url,
            ca_file: None,
            timeout,
        },
        ProxmoxToken::parse(TOKEN).unwrap(),
    )
    .unwrap();

    let began = std::time::Instant::now();
    let result = source
        .facts(&ct(101), &ctx(t("2026-11-02T08:00:00Z")))
        .await;
    let took = began.elapsed();
    assert!(
        took < timeout + Duration::from_millis(300),
        "facts took {took:?}, past its {timeout:?} timeout: {result:?}"
    );
    let err = result.expect_err("the task list read has 200 ms of the timeout left, not 800 ms");
    assert!(
        err.to_string().contains("did not answer within"),
        "the source's own timeout reason: {err}"
    );
    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|s| s.path == "/api2/json/nodes/pve1/lxc/101/status/current"),
        "the status was read first: {seen:?}"
    );
}

/// Every way a read can fail comes back as an error naming its cause, from
/// both reads, and never carries the token.
#[tokio::test]
async fn a_refused_or_broken_proxmox_answer_is_missing_evidence() {
    let history = json!([task(
        "vzstart",
        101,
        "2026-11-01T21:39:51Z",
        Some("2026-11-01T21:40:00Z"),
        Some("OK")
    )]);
    let stopped = json!({ "status": "stopped", "uptime": 0 });
    let now = t("2026-11-02T08:00:00Z");
    let since = t("2026-11-01T23:00:00Z");

    let mut cases: Vec<(String, ProxmoxSource, &str)> = Vec::new();
    for (answer, label, names) in [
        (Answer::Status(401), "401", "401"),
        (Answer::Status(403), "403", "403"),
        (Answer::Status(500), "500", "500"),
        (Answer::NotJson, "not JSON", "JSON"),
    ] {
        let (url, _seen) = fake_proxmox(history.clone(), stopped.clone(), answer).await;
        cases.push((label.to_string(), source(url), names));
    }
    let refused: url::Url = format!("http://127.0.0.1:{}", closed_port().await)
        .parse()
        .unwrap();
    cases.push(("connect refused".into(), source(refused), "connect"));

    // TLS trusting only `ca_file`, against a server that does not speak TLS.
    let (plain, _seen) = fake_proxmox(history.clone(), stopped.clone(), Answer::Json).await;
    let ca_path =
        std::env::temp_dir().join(format!("beacon-proxmox-test-ca-{}.pem", std::process::id()));
    std::fs::write(&ca_path, TEST_CA).unwrap();
    let https: url::Url = format!("https://{}", plain.authority()).parse().unwrap();
    let tls = ProxmoxSource::new(
        ProxmoxConfig {
            url: https,
            ca_file: Some(ca_path.clone()),
            timeout: Duration::from_secs(4),
        },
        ProxmoxToken::parse(TOKEN).unwrap(),
    )
    .unwrap();
    // Every error here says "proxmox"; only a TLS failure says this.
    cases.push(("TLS failure".into(), tls, "TLS handshake"));

    for (label, source, names) in &cases {
        let events = source.change_events(&ct(101), &ctx(now), since).await;
        let facts = source.facts(&ct(101), &ctx(now)).await;
        for (read, result) in [
            ("change_events", events.map(|_| ())),
            ("facts", facts.map(|_| ())),
        ] {
            let err = result
                .err()
                .unwrap_or_else(|| panic!("{label}: {read} must be an error, not evidence"));
            let text = err.to_string();
            assert!(
                text.contains(names),
                "{label}: {read}'s error names its cause ({names:?}): {text}"
            );
            assert!(
                !text.contains(SECRET) && !text.contains(TOKEN),
                "{label}: {read}'s error carries the token: {text}"
            );
        }
    }
    let _ = std::fs::remove_file(ca_path);
}

#[tokio::test]
async fn the_token_never_appears_in_debug_or_errors() {
    let token = ProxmoxToken::parse(TOKEN).unwrap();
    assert_eq!(format!("{token:?}"), "ProxmoxToken(<redacted>)");

    for bad in [
        "6f1c2a9e-s3cr3t-4b7d",
        "beacon@pve=6f1c2a9e-s3cr3t-4b7d",
        "beacon!diagnosis=6f1c2a9e-s3cr3t-4b7d",
        "beacon@pve!=6f1c2a9e-s3cr3t-4b7d",
        "@pve!diagnosis=6f1c2a9e-s3cr3t-4b7d",
        "beacon@pve!diagnosis=",
    ] {
        let err = ProxmoxToken::parse(bad)
            .err()
            .unwrap_or_else(|| panic!("{bad:?} is not user@realm!tokenid=secret"));
        assert!(
            !err.contains(SECRET),
            "the parse error echoes the secret: {err}"
        );
    }

    let (url, seen) = fake_proxmox(
        json!([]),
        json!({ "status": "running", "uptime": 10 }),
        Answer::Status(403),
    )
    .await;
    let source = source(url);
    let debug = format!("{source:?}");
    assert!(
        !debug.contains(SECRET),
        "the source's Debug prints the secret: {debug}"
    );

    let err = source
        .facts(&ct(101), &ctx(t("2026-11-02T08:00:00Z")))
        .await
        .expect_err("a 403 is an error");
    assert!(!err.to_string().contains(SECRET), "{err}");
    assert!(!format!("{err:?}").contains(SECRET), "{err:?}");

    let seen = seen.lock().unwrap().clone();
    assert!(
        seen.iter()
            .all(|s| s.authorization.as_deref() == Some(&format!("PVEAPIToken={TOKEN}"))),
        "every read authenticates with the token: {seen:?}"
    );
    assert!(!seen.is_empty(), "the source read Proxmox");
}

#[tokio::test]
async fn a_ca_file_without_a_certificate_is_refused() {
    let path = std::env::temp_dir().join(format!(
        "beacon-proxmox-test-not-a-ca-{}.pem",
        std::process::id()
    ));
    std::fs::write(&path, "not a certificate\n").unwrap();
    let result = ProxmoxSource::new(
        ProxmoxConfig {
            url: "https://pve1.example.com:8006".parse().unwrap(),
            ca_file: Some(path.clone()),
            timeout: Duration::from_secs(4),
        },
        ProxmoxToken::parse(TOKEN).unwrap(),
    );
    let _ = std::fs::remove_file(&path);
    let err =
        result.expect_err("a ca_file with no certificate must not fall back to the system CAs");
    assert!(err.contains("ca_file"), "{err}");

    let missing = ProxmoxSource::new(
        ProxmoxConfig {
            url: "https://pve1.example.com:8006".parse().unwrap(),
            ca_file: Some(std::env::temp_dir().join("beacon-proxmox-no-such-ca.pem")),
            timeout: Duration::from_secs(4),
        },
        ProxmoxToken::parse(TOKEN).unwrap(),
    );
    assert!(missing.is_err(), "a missing ca_file is refused");
}

#[tokio::test]
async fn telemetry_reads_running_ct_stopped_ct_and_qemu_without_disk() {
    let running_ct = json!({
        "status": "running", "uptime": 120,
        "cpu": 0.25, "mem": 1_073_741_824_u64, "maxmem": 4_294_967_296_u64,
        "disk": 2_147_483_648_u64, "maxdisk": 8_589_934_592_u64,
    });
    let (url, _seen) = fake_proxmox_node(running_ct, json!({}), Answer::Json).await;
    let src = source(url);
    let snap = src.read_guest("pve1", GuestKind::Ct, 101).await.unwrap();
    assert!(snap.running);
    assert_eq!(snap.label, "CT 101");
    assert_eq!(snap.cpu_pct, Some(25.0));
    assert_eq!(snap.mem_used_bytes, Some(1_073_741_824));
    assert_eq!(snap.mem_total_bytes, Some(4_294_967_296));
    assert_eq!(snap.disk_used_bytes, Some(2_147_483_648));
    assert_eq!(snap.disk_total_bytes, Some(8_589_934_592));

    let stopped_ct = json!({
        "status": "stopped", "uptime": 0,
        "cpu": 0.0, "mem": 0_u64, "maxmem": 4_294_967_296_u64,
        "disk": 0_u64, "maxdisk": 8_589_934_592_u64,
    });
    let (url, _seen) = fake_proxmox_node(stopped_ct, json!({}), Answer::Json).await;
    let src = source(url);
    let snap = src.read_guest("pve1", GuestKind::Ct, 102).await.unwrap();
    assert!(!snap.running);
    assert_eq!(snap.label, "CT 102");

    let qemu_no_disk = json!({
        "status": "running", "uptime": 60,
        "cpu": 0.5, "mem": 2_147_483_648_u64, "maxmem": 8_589_934_592_u64,
        "disk": 0_u64, "maxdisk": 0_u64,
    });
    let (url, _seen) = fake_proxmox_node(qemu_no_disk, json!({}), Answer::Json).await;
    let src = source(url);
    let snap = src.read_guest("pve1", GuestKind::Vm, 100).await.unwrap();
    assert!(snap.running);
    assert_eq!(snap.label, "VM 100");
    assert_eq!(snap.disk_total_bytes, None);
    assert_eq!(snap.disk_used_bytes, None);
}

#[tokio::test]
async fn telemetry_reports_qemu_unavailable_memory_and_disk_honestly() {
    let qemu_no_balloon = json!({
        "status": "running", "uptime": 60,
        "cpu": 0.0, "mem": 8_698_253_312_u64, "maxmem": 8_657_043_456_u64,
        "disk": 0_u64, "maxdisk": 68_719_476_736_u64,
        "balloon": null, "freemem": null,
    });
    let (url, _seen) = fake_proxmox_node(qemu_no_balloon, json!({}), Answer::Json).await;
    let snap = source(url)
        .read_guest("pve1", GuestKind::Vm, 100)
        .await
        .unwrap();
    assert_eq!(snap.cpu_pct, Some(0.0));
    assert_eq!(snap.mem_used_bytes, None);
    assert_eq!(snap.mem_total_bytes, Some(8_657_043_456));
    assert!(snap
        .mem_unavailable
        .as_deref()
        .unwrap()
        .contains("ballooning"));
    assert!(snap
        .mem_unavailable
        .as_deref()
        .unwrap()
        .contains("node_exporter"));
    assert_eq!(snap.disk_used_bytes, None);
    assert_eq!(snap.disk_total_bytes, None);
    assert!(snap.disk_unavailable.as_deref().unwrap().contains("QEMU"));
    assert!(snap
        .disk_unavailable
        .as_deref()
        .unwrap()
        .contains("node_exporter"));

    let qemu_with_freemem = json!({
        "status": "running", "uptime": 60,
        "cpu": 0.1, "mem": 6_442_450_944_u64, "maxmem": 8_589_934_592_u64,
        "disk": 0_u64, "maxdisk": 68_719_476_736_u64,
        "balloon": 4_294_967_296_u64, "freemem": 2_147_483_648_u64,
    });
    let (url, _seen) = fake_proxmox_node(qemu_with_freemem, json!({}), Answer::Json).await;
    let snap = source(url)
        .read_guest("pve1", GuestKind::Vm, 100)
        .await
        .unwrap();
    assert_eq!(snap.mem_used_bytes, Some(6_442_450_944));
    assert_eq!(snap.mem_total_bytes, Some(8_589_934_592));
    assert_eq!(snap.mem_unavailable, None);
    assert!(snap.disk_unavailable.as_deref().unwrap().contains("QEMU"));

    let lxc = json!({
        "status": "running", "uptime": 120,
        "cpu": 0.25, "mem": 1_073_741_824_u64, "maxmem": 4_294_967_296_u64,
        "disk": 2_147_483_648_u64, "maxdisk": 8_589_934_592_u64,
    });
    let (url, _seen) = fake_proxmox_node(lxc, json!({}), Answer::Json).await;
    let snap = source(url)
        .read_guest("pve1", GuestKind::Ct, 101)
        .await
        .unwrap();
    assert_eq!(snap.mem_unavailable, None);
    assert_eq!(snap.disk_unavailable, None);
    assert_eq!(snap.mem_used_bytes, Some(1_073_741_824));
    assert_eq!(snap.disk_total_bytes, Some(8_589_934_592));
}

#[tokio::test]
async fn telemetry_reads_node_status() {
    let node_status = json!({
        "cpu": 0.125,
        "memory": { "used": 4_294_967_296_u64, "total": 17_179_869_184_u64 },
        "rootfs": { "used": 10_737_418_240_u64, "total": 107_374_182_400_u64 },
    });
    let (url, seen) = fake_proxmox_node(json!({}), node_status, Answer::Json).await;
    let src = source(url);
    let snap = src.read_node("pve1").await.unwrap();
    assert!(snap.running);
    assert_eq!(snap.label, "pve1");
    assert_eq!(snap.cpu_pct, Some(12.5));
    assert_eq!(snap.mem_used_bytes, Some(4_294_967_296));
    assert_eq!(snap.mem_total_bytes, Some(17_179_869_184));
    assert_eq!(snap.disk_used_bytes, Some(10_737_418_240));
    assert_eq!(snap.disk_total_bytes, Some(107_374_182_400));
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].path, "/api2/json/nodes/pve1/status");
}

#[tokio::test]
async fn telemetry_shares_one_get_across_concurrent_reads() {
    let running_ct = json!({
        "status": "running", "uptime": 120,
        "cpu": 0.25, "mem": 1_u64, "maxmem": 2_u64,
        "disk": 1_u64, "maxdisk": 2_u64,
    });
    let (url, seen) = fake_proxmox_node(running_ct, json!({}), Answer::Json).await;
    let src = Arc::new(source(url));
    let (a, b, c) = tokio::join!(
        src.read_guest("pve1", GuestKind::Ct, 101),
        src.read_guest("pve1", GuestKind::Ct, 101),
        src.read_guest("pve1", GuestKind::Ct, 101),
    );
    assert!(a.is_ok() && b.is_ok() && c.is_ok());
    let seen = seen.lock().unwrap().clone();
    let reads = seen
        .iter()
        .filter(|s| s.path == "/api2/json/nodes/pve1/lxc/101/status/current")
        .count();
    assert_eq!(reads, 1, "three concurrent reads share one GET: {seen:?}");
}

#[tokio::test]
async fn telemetry_errors_name_the_cause_and_never_leak_the_token() {
    for (answer, names) in [
        (Answer::Status(401), "401"),
        (Answer::Status(403), "403"),
        (Answer::NotJson, "JSON"),
    ] {
        let (url, _seen) = fake_proxmox_node(json!({}), json!({}), answer).await;
        let src = source(url);
        let err = src.read_node("pve1").await.unwrap_err();
        assert!(err.contains(names), "{names}: {err}");
        assert!(!err.contains(SECRET) && !err.contains(TOKEN), "{err}");
    }
}
