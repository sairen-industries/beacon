//! A follow-up reaches a real webhook receiver as its own `kind`, carrying
//! its incidents, cause and evidence; a clean stop's also carries the two
//! answers and the path to send one to, and never a credential. The Down
//! alert it follows keeps every field it had and gains only `incident`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::post;
use axum::Router;
use beacon_core::diagnosis::{Cause, IncidentRef};
use beacon_core::domain::{DownReason, HealthState, TargetId, TargetKey};
use beacon_core::notify::webhook::{WebhookConfig, WebhookNotifier};
use beacon_core::notify::{followup, AlertEvent, AlertKind, FollowUp, Notifier};
use beacon_core::state::StateChange;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};

type Received = Arc<Mutex<Vec<String>>>;

async fn record(State(received): State<Received>, body: String) {
    received.lock().unwrap().push(body);
}

/// A local webhook receiver whose URL carries a token in its query, as a
/// customer's might: every `POST /hook` body lands in the list, raw.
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
    (
        format!("http://{addr}/hook?token=hook-s3cret")
            .parse()
            .unwrap(),
        received,
    )
}

/// POST `event` through a real `WebhookNotifier` and return the one body
/// the receiver got, raw and parsed.
async fn deliver(event: &AlertEvent) -> (String, Value) {
    let (url, received) = receiver().await;
    let notifier = WebhookNotifier::new(WebhookConfig {
        url,
        follow_ups: true,
    })
    .unwrap();
    notifier.send(event).await.unwrap();
    let bodies = received.lock().unwrap().clone();
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let parsed = serde_json::from_str(&bodies[0]).unwrap();
    (bodies[0].clone(), parsed)
}

fn t(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
}

fn incident(target: &str, metric: &str, started: &str) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(TargetId(target.into()), "web-vitals", metric),
        started_at: t(started),
    }
}

fn incident_json(target: &str, metric: &str, started: &str) -> Value {
    json!({
        "target_id": target,
        "plugin": "web-vitals",
        "metric": metric,
        "started_at": t(started).to_rfc3339(),
    })
}

/// A follow-up event for the App02, addressed the way a Down alert is.
fn follow_up_event(f: FollowUp) -> AlertEvent {
    AlertEvent {
        target_name: "App02".into(),
        target_address: "https://app02.example.com/".into(),
        plugin: "web-vitals".into(),
        metric: "uptime".into(),
        headline: followup::headline("App02", &f),
        incident: f.incidents.first().cloned(),
        kind: AlertKind::FollowUp(f),
        samples: vec![],
        outage: None,
    }
}

const APP02_STOP: &str =
    "proxmox: shutdown of pve1/ct/101 requested at 2026-11-01 23:16:25 UTC by root@pam";

#[tokio::test]
async fn a_clean_stop_follow_up_carries_answers_and_no_token() {
    let event = follow_up_event(FollowUp {
        incidents: vec![
            incident("app02", "uptime", "2026-11-03T09:00:00Z"),
            incident("app02", "tls", "2026-11-03T09:00:05Z"),
        ],
        cause: Cause::CleanStop,
        evidence: vec![APP02_STOP.into()],
        also_down: vec!["HA".into()],
        recovered: false,
        actor: Some("root@pam".into()),
        stopped_at: Some(t("2026-11-01T23:16:25Z")),
        planned_until: None,
        ask: true,
    });

    let (raw, body) = deliver(&event).await;

    assert_eq!(
        body,
        json!({
            "kind": "follow_up",
            "target": "App02",
            "address": "https://app02.example.com/",
            "plugin": "web-vitals",
            "metric": "uptime",
            "headline": "App02 was stopped cleanly at 23:16 by root@pam. Planned? Also down: HA.",
            "incident": incident_json("app02", "uptime", "2026-11-03T09:00:00Z"),
            "incidents": [
                incident_json("app02", "uptime", "2026-11-03T09:00:00Z"),
                incident_json("app02", "tls", "2026-11-03T09:00:05Z"),
            ],
            "cause": "clean_stop",
            "evidence": [APP02_STOP],
            "also_down": ["HA"],
            "recovered": false,
            "answers": {
                "path": "/api/incidents/answer",
                "choices": [
                    {"value": "planned", "label": "Planned"},
                    {"value": "not_planned", "label": "Not planned"},
                ],
            },
        })
    );
    assert!(
        !raw.contains("hook-s3cret"),
        "the hook's token leaked: {raw}"
    );
    for word in ["token", "bearer", "Bearer", "authorization"] {
        assert!(!raw.contains(word), "no credential of any kind: {raw}");
    }
}

#[tokio::test]
async fn a_crash_follow_up_carries_no_answers() {
    let crash = "docker: container app01/media exited 139 at 2026-11-03 07:12:51 UTC, \
                 no stop requested";
    let event = follow_up_event(FollowUp {
        incidents: vec![incident("media", "uptime", "2026-11-03T07:13:00Z")],
        cause: Cause::Crash,
        evidence: vec![crash.into()],
        also_down: vec![],
        recovered: true,
        actor: None,
        stopped_at: None,
        planned_until: None,
        ask: false,
    });

    let (_, body) = deliver(&event).await;

    assert_eq!(body["kind"], "follow_up", "{body}");
    assert_eq!(body["cause"], "crash", "{body}");
    assert_eq!(body["evidence"], json!([crash]), "{body}");
    assert_eq!(body["recovered"], true, "{body}");
    assert_eq!(
        body["incident"],
        incident_json("media", "uptime", "2026-11-03T07:13:00Z"),
        "{body}"
    );
    assert!(body.get("answers").is_none(), "nothing to answer: {body}");
}

#[tokio::test]
async fn a_down_alert_carries_its_incident_and_is_otherwise_unchanged() {
    let at = t("2026-11-03T09:01:00Z");
    let mut event = AlertEvent {
        target_name: "App02".into(),
        target_address: "https://app02.example.com/".into(),
        plugin: "web-vitals".into(),
        metric: "uptime".into(),
        kind: AlertKind::StateChange(StateChange {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::ConnectRefused),
            at,
        }),
        headline: "app02.example.com is not responding: connection refused".into(),
        samples: vec![("response_ms".into(), 12.0)],
        outage: None,
        incident: None,
    };
    // The Down alert's JSON as it was before this slice.
    let before = json!({
        "kind": "state_change",
        "target": "App02",
        "address": "https://app02.example.com/",
        "plugin": "web-vitals",
        "metric": "uptime",
        "from": "up",
        "to": "down",
        "reason": DownReason::ConnectRefused.to_string(),
        "at": at.to_rfc3339(),
        "headline": "app02.example.com is not responding: connection refused",
        "samples": {"response_ms": 12.0},
    });
    let (_, without) = deliver(&event).await;
    assert_eq!(without, before, "no incident, no change");

    event.incident = Some(incident("app02", "uptime", "2026-11-03T09:00:00Z"));
    let (_, with) = deliver(&event).await;
    let mut expected = before;
    expected["incident"] = incident_json("app02", "uptime", "2026-11-03T09:00:00Z");
    assert_eq!(with, expected);
}
