//! The API lists incidents and per-metric timelines from recorded changes.
//!
//! Rationale (spec section 4): the home page reads incidents and a timeline
//! the server derives from `state_changes`, for configured targets and their
//! applicable metrics only, in `/api/status` order. A BEACON fault is its own
//! entry, never a customer incident, and a removed target is never shown
//! although its rows stay stored until pruned.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, Utc};
use serde_json::Value;

/// A plugin "p" with a metric "m" that applies to every target, then a
/// metric "secure" that applies only to https targets.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }]).with_id("m")),
            Arc::new(
                ScriptedMetric::new(vec![Outcome::Up { status: 200 }])
                    .with_id("secure")
                    .https_only(),
            ),
        ]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// A plain-http target, so "secure" does not apply to it.
fn target(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t.address = beacon_core::domain::Address::Url("http://example.com/health".parse().unwrap());
    t
}

/// An https target, so both metrics apply.
fn https_target(name: &str) -> Target {
    let mut t = target(name);
    t.address = beacon_core::domain::Address::Url("https://example.com/health".parse().unwrap());
    t
}

fn app(store: &Arc<FakeStore>, targets: Vec<Target>) -> axum::Router {
    let store: Arc<dyn Store> = store.clone();
    test_router_with(store, targets, vec![Arc::new(P)], None)
}

fn ago(minutes: i64) -> DateTime<Utc> {
    Utc::now() - Duration::minutes(minutes)
}

async fn record(store: &FakeStore, target: &str, metric: &str, change: RecordedChange) {
    store
        .record_change(
            &TargetKey::new(TargetId(target.into()), "p", metric),
            &change,
        )
        .await
        .unwrap();
}

fn state(from: HealthState, to: HealthState, at: DateTime<Utc>) -> RecordedChange {
    RecordedChange::State {
        from,
        to,
        reason: None,
        at,
    }
}

/// Whole Unix seconds of an RFC 3339 JSON string.
fn secs(v: &Value) -> i64 {
    DateTime::parse_from_rfc3339(v.as_str().unwrap_or_else(|| panic!("{v} is a time")))
        .unwrap()
        .timestamp()
}

async fn incidents(app: &axum::Router, query: &str) -> Vec<Value> {
    let res = test_get(app, &format!("/api/incidents{query}")).await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    body.as_array().unwrap().clone()
}

#[tokio::test]
async fn an_outage_is_listed_with_start_end_worst_and_reason() {
    let store = Arc::new(FakeStore::new());
    let (start, end) = (ago(180), ago(120));
    record(
        &store,
        "api",
        "m",
        RecordedChange::State {
            from: HealthState::Up,
            to: HealthState::Down,
            reason: Some(DownReason::BadStatus(503)),
            at: start,
        },
    )
    .await;
    record(
        &store,
        "api",
        "m",
        state(HealthState::Down, HealthState::Up, end),
    )
    .await;

    let list = incidents(&app(&store, vec![target("api")]), "").await;
    assert_eq!(list.len(), 1, "{list:?}");
    let i = &list[0];
    assert_eq!(i["kind"], "incident");
    assert_eq!(i["target"], "api");
    assert_eq!(i["plugin"], "p");
    assert_eq!(i["metric"], "m");
    assert_eq!(secs(&i["started_at"]), start.timestamp());
    assert_eq!(secs(&i["ended_at"]), end.timestamp());
    assert_eq!(i["worst"], "down");
    assert_eq!(
        i["reason"], "unexpected status 503",
        "the reason reads through DownReason's Display, not as JSON"
    );
}

#[tokio::test]
async fn an_ongoing_incident_has_a_null_end() {
    let store = Arc::new(FakeStore::new());
    record(
        &store,
        "api",
        "m",
        state(HealthState::Up, HealthState::Down, ago(60)),
    )
    .await;

    let list = incidents(&app(&store, vec![target("api")]), "").await;
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(list[0]["kind"], "incident");
    assert_eq!(list[0]["worst"], "down");
    assert!(list[0]["ended_at"].is_null(), "{list:?}");
    assert!(list[0]["reason"].is_null(), "{list:?}");
}

#[tokio::test]
async fn a_degraded_run_is_no_incident_but_stays_on_the_timeline() {
    let store = Arc::new(FakeStore::new());
    let (start, end) = (ago(120), ago(60));
    record(
        &store,
        "api",
        "m",
        state(HealthState::Up, HealthState::Degraded, start),
    )
    .await;
    record(
        &store,
        "api",
        "m",
        state(HealthState::Degraded, HealthState::Up, end),
    )
    .await;
    let app = app(&store, vec![target("api")]);

    let list = incidents(&app, "").await;
    assert!(
        list.is_empty(),
        "degraded is a warning, not an incident: {list:?}"
    );

    let res = test_get(&app, "/api/timeline").await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let m = &body["targets"][0]["metrics"][0];
    let segments = m["segments"].as_array().unwrap();
    let states: Vec<&str> = segments
        .iter()
        .map(|s| s["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["up", "degraded", "up"], "{m}");
    assert_eq!(secs(&segments[1]["from"]), start.timestamp(), "{m}");
    assert_eq!(secs(&segments[1]["to"]), end.timestamp(), "{m}");
}

#[tokio::test]
async fn a_beacon_fault_is_its_own_entry() {
    let store = Arc::new(FakeStore::new());
    record(
        &store,
        "api",
        "m",
        RecordedChange::FaultOpened {
            reason: "probe could not run".into(),
            at: ago(120),
        },
    )
    .await;
    record(
        &store,
        "api",
        "m",
        RecordedChange::FaultResolved { at: ago(60) },
    )
    .await;

    let list = incidents(&app(&store, vec![target("api")]), "").await;
    assert_eq!(list.len(), 1, "a fault opens no incident: {list:?}");
    let f = &list[0];
    assert_eq!(f["kind"], "beacon_fault");
    assert_eq!(f["target"], "api");
    assert!(f["worst"].is_null(), "{f}");
    assert_eq!(f["reason"], "probe could not run");
    assert!(!f["ended_at"].is_null(), "{f}");
}

#[tokio::test]
async fn incidents_are_newest_first() {
    let store = Arc::new(FakeStore::new());
    let tie = ago(240);
    for (target, minutes) in [("a", 300), ("a", 60), ("b", 180)] {
        record(
            &store,
            target,
            "m",
            state(HealthState::Up, HealthState::Down, ago(minutes)),
        )
        .await;
        record(
            &store,
            target,
            "m",
            state(HealthState::Down, HealthState::Up, ago(minutes - 10)),
        )
        .await;
    }
    // Two incidents starting in the same second: ties list by target.
    for target in ["b", "a"] {
        record(
            &store,
            target,
            "secure",
            state(HealthState::Up, HealthState::Down, tie),
        )
        .await;
    }

    let list = incidents(&app(&store, vec![https_target("b"), https_target("a")]), "").await;
    let order: Vec<(String, String, i64)> = list
        .iter()
        .map(|i| {
            (
                i["target"].as_str().unwrap().to_string(),
                i["metric"].as_str().unwrap().to_string(),
                secs(&i["started_at"]),
            )
        })
        .collect();
    let at = |m: i64| ago(m).timestamp();
    let expected = vec![
        ("a".to_string(), "m".to_string(), at(60)),
        ("b".to_string(), "m".to_string(), at(180)),
        ("a".to_string(), "secure".to_string(), tie.timestamp()),
        ("b".to_string(), "secure".to_string(), tie.timestamp()),
        ("a".to_string(), "m".to_string(), at(300)),
    ];
    // `ago` is read again above, so allow the clock a second of drift.
    assert_eq!(order.len(), expected.len(), "{order:?}");
    for (got, want) in order.iter().zip(&expected) {
        assert_eq!((&got.0, &got.1), (&want.0, &want.1), "{order:?}");
        assert!((got.2 - want.2).abs() <= 1, "{order:?}");
    }
}

#[tokio::test]
async fn the_default_incident_range_is_seven_days() {
    let store = Arc::new(FakeStore::new());
    for (target, days) in [("recent", 3), ("old", 10)] {
        let start = Utc::now() - Duration::days(days);
        record(
            &store,
            target,
            "m",
            state(HealthState::Up, HealthState::Down, start),
        )
        .await;
        record(
            &store,
            target,
            "m",
            state(
                HealthState::Down,
                HealthState::Up,
                start + Duration::hours(1),
            ),
        )
        .await;
    }
    let app = app(&store, vec![target("recent"), target("old")]);

    let list = incidents(&app, "").await;
    let targets: Vec<&str> = list.iter().map(|i| i["target"].as_str().unwrap()).collect();
    assert_eq!(targets, ["recent"], "{list:?}");

    let list = incidents(&app, "?range=30d").await;
    let targets: Vec<&str> = list.iter().map(|i| i["target"].as_str().unwrap()).collect();
    assert_eq!(targets, ["recent", "old"], "{list:?}");
}

#[tokio::test]
async fn an_unknown_range_is_a_400() {
    let store = Arc::new(FakeStore::new());
    let app = app(&store, vec![target("api")]);
    for path in ["/api/incidents?range=1y", "/api/timeline?range=1y"] {
        let res = test_get(&app, path).await;
        assert_eq!(res.status(), 400, "{path}: {}", res.text());
        let text = res.text();
        for allowed in ["24h", "7d", "30d"] {
            assert!(text.contains(allowed), "{path}: {text}");
        }
    }
}

#[tokio::test]
async fn the_timeline_covers_each_configured_metric() {
    let store = Arc::new(FakeStore::new());
    let down_at = ago(120);
    record(
        &store,
        "a-http",
        "m",
        state(HealthState::Up, HealthState::Down, down_at),
    )
    .await;
    let app = app(&store, vec![https_target("b-https"), target("a-http")]);

    let res = test_get(&app, "/api/timeline").await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    assert_eq!(body["range"], "24h", "the timeline defaults to 24h");
    let (from, to) = (secs(&body["from"]), secs(&body["to"]));
    assert!((to - from - 24 * 3600).abs() <= 1, "{body}");
    assert!((to - Utc::now().timestamp()).abs() <= 2, "{body}");

    // The same targets and metrics, in the same order, as `/api/status`.
    let status: Value = test_get(&app, "/api/status").await.json();
    let status_order: Vec<(String, Vec<String>)> = status
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let metrics = t["metrics"].as_array().unwrap();
            let metrics = metrics
                .iter()
                .map(|m| {
                    format!(
                        "{}/{}",
                        m["plugin"].as_str().unwrap(),
                        m["metric"].as_str().unwrap()
                    )
                })
                .collect();
            (t["name"].as_str().unwrap().to_string(), metrics)
        })
        .collect();
    let timeline_order: Vec<(String, Vec<String>)> = body["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            let metrics = t["metrics"].as_array().unwrap();
            let metrics = metrics
                .iter()
                .map(|m| {
                    format!(
                        "{}/{}",
                        m["plugin"].as_str().unwrap(),
                        m["metric"].as_str().unwrap()
                    )
                })
                .collect();
            (t["name"].as_str().unwrap().to_string(), metrics)
        })
        .collect();
    assert_eq!(
        timeline_order,
        vec![
            (
                "b-https".to_string(),
                vec!["p/m".to_string(), "p/secure".to_string()]
            ),
            ("a-http".to_string(), vec!["p/m".to_string()]),
        ]
    );
    assert_eq!(timeline_order, status_order);

    // Every metric's segments span exactly `from`..`to`, with no gap.
    for t in body["targets"].as_array().unwrap() {
        for m in t["metrics"].as_array().unwrap() {
            let segments = m["segments"].as_array().unwrap();
            assert!(!segments.is_empty(), "{m}");
            assert_eq!(segments[0]["from"], body["from"], "{m}");
            assert_eq!(segments[segments.len() - 1]["to"], body["to"], "{m}");
            for pair in segments.windows(2) {
                assert_eq!(pair[0]["to"], pair[1]["from"], "{m}");
            }
        }
    }

    let a = &body["targets"][1]["metrics"][0];
    let states: Vec<&str> = a["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["state"].as_str().unwrap())
        .collect();
    assert_eq!(states, ["up", "down"], "{a}");
    assert_eq!(secs(&a["segments"][1]["from"]), down_at.timestamp(), "{a}");
    let b = &body["targets"][0]["metrics"][0];
    assert_eq!(b["segments"].as_array().unwrap().len(), 1, "{b}");
    assert_eq!(b["segments"][0]["state"], "unknown", "{b}");
    assert!(b["faults"].as_array().unwrap().is_empty(), "{b}");
}

#[tokio::test]
async fn a_removed_target_is_never_shown() {
    let store = Arc::new(FakeStore::new());
    for target in ["api", "gone"] {
        record(
            &store,
            target,
            "m",
            state(HealthState::Up, HealthState::Down, ago(90)),
        )
        .await;
        record(
            &store,
            target,
            "m",
            RecordedChange::FaultOpened {
                reason: "probe could not run".into(),
                at: ago(30),
            },
        )
        .await;
    }
    let app = app(&store, vec![target("api")]);

    let list = incidents(&app, "?range=30d").await;
    let targets: Vec<&str> = list.iter().map(|i| i["target"].as_str().unwrap()).collect();
    assert_eq!(targets, ["api", "api"], "{list:?}");

    let res = test_get(&app, "/api/timeline?range=30d").await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let names: Vec<&str> = body["targets"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["api"], "{body}");
}
