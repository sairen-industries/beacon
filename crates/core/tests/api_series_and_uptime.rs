//! The dashboard reads bucketed series and uptime from the API.
//!
//! Rationale (rows 4.1, 4.2): charts and uptime percentages come from the
//! store's grouped reads, served per target and per applicable metric, with
//! `plugin`, `metric` and `sample` validated the way history validates them.
//! Uptime never shows 0% for a window with nothing measured: it is `null`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{DownReason, Outcome, ProbeResult, Target, TargetId, TargetKey};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, TimeZone, Utc};
use serde_json::{json, Value};

/// A plugin "p" with a metric "m" declaring samples `["x", "y"]` that
/// applies to every target, then a metric "secure" that applies only to
/// https targets.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(
                ScriptedMetric::new(vec![Outcome::Up { status: 200 }])
                    .with_id("m")
                    .with_samples(vec![("x", 1.0), ("y", 2.0)]),
            ),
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

struct Fixture {
    _dir: tempfile::TempDir,
    store: Arc<dyn Store>,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("s.db")).unwrap());
    Fixture { _dir: dir, store }
}

fn app(store: &Arc<dyn Store>, targets: Vec<Target>) -> axum::Router {
    test_router_with(Arc::clone(store), targets, vec![Arc::new(P)], None)
}

async fn record(
    store: &Arc<dyn Store>,
    target: &str,
    metric: &str,
    at: DateTime<Utc>,
    outcome: Outcome,
    x: Option<f64>,
) {
    store
        .record(&ProbeResult {
            key: TargetKey::new(TargetId(target.into()), "p", metric),
            at,
            outcome,
            latency: None,
            samples: x.map(|v| vec![("x".to_string(), v)]).unwrap_or_default(),
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn series_returns_aligned_buckets_for_a_declared_sample() {
    let f = fixture();
    // The start of the 5-minute bucket an hour ago: both probes land in it.
    let hour_ago = (Utc::now() - Duration::hours(1)).timestamp();
    let bucket = Utc.timestamp_opt(hour_ago - hour_ago % 300, 0).unwrap();
    let up = Outcome::Up { status: 200 };
    record(
        &f.store,
        "api",
        "m",
        bucket + Duration::seconds(10),
        up.clone(),
        Some(10.0),
    )
    .await;
    record(
        &f.store,
        "api",
        "m",
        bucket + Duration::seconds(20),
        up,
        Some(30.0),
    )
    .await;

    let res = test_get(
        &app(&f.store, vec![target("api")]),
        "/api/targets/api/series?plugin=p&metric=m&sample=x&range=24h",
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    assert_eq!(body["range"], "24h");
    assert_eq!(body["bucket_secs"], 300);
    let points = body["points"].as_array().unwrap();
    assert_eq!(points.len(), 1, "{body}");
    assert_eq!(points[0]["avg"], 20.0);
    assert_eq!(points[0]["count"], 2);
    let at = DateTime::parse_from_rfc3339(points[0]["at"].as_str().unwrap()).unwrap();
    assert_eq!(at.timestamp() % 300, 0, "bucket start {at} is aligned");
    assert_eq!(at.timestamp(), bucket.timestamp());
}

#[tokio::test]
async fn series_rejects_an_undeclared_sample_a_bad_range_and_missing_params() {
    let f = fixture();
    let app = app(&f.store, vec![target("api")]);

    let res = test_get(
        &app,
        "/api/targets/api/series?plugin=p&metric=m&sample=z&range=24h",
    )
    .await;
    assert_eq!(res.status(), 400, "undeclared sample: {}", res.text());
    let text = res.text();
    assert!(text.contains("x, y"), "names the allowed samples: {text}");

    let res = test_get(
        &app,
        "/api/targets/api/series?plugin=p&metric=m&sample=x&range=1y",
    )
    .await;
    assert_eq!(res.status(), 400, "bad range: {}", res.text());

    let res = test_get(&app, "/api/targets/api/series?sample=x&range=24h").await;
    assert_eq!(res.status(), 400, "no plugin or metric: {}", res.text());
}

#[tokio::test]
async fn series_for_an_inapplicable_metric_is_404() {
    let f = fixture();
    // "secure" is https-only and "api" is plain http: 404, as history does.
    let res = test_get(
        &app(&f.store, vec![target("api")]),
        "/api/targets/api/series?plugin=p&metric=secure&sample=latency_ms&range=24h",
    )
    .await;
    assert_eq!(res.status(), 404, "{}", res.text());
}

#[tokio::test]
async fn uptime_reports_each_window_with_null_when_nothing_was_measured() {
    let f = fixture();
    let now = Utc::now();
    record(
        &f.store,
        "api",
        "m",
        now - Duration::minutes(30),
        Outcome::Up { status: 200 },
        None,
    )
    .await;
    // Degraded counts as up: slow is not an outage.
    record(
        &f.store,
        "api",
        "m",
        now - Duration::minutes(25),
        Outcome::Degraded {
            status: 200,
            reason: None,
        },
        None,
    )
    .await;
    record(
        &f.store,
        "api",
        "m",
        now - Duration::minutes(20),
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        },
        None,
    )
    .await;
    // Neither an unconfigured target nor an inapplicable metric appears.
    record(
        &f.store,
        "ghost",
        "m",
        now - Duration::minutes(10),
        Outcome::Up { status: 200 },
        None,
    )
    .await;
    record(
        &f.store,
        "api",
        "secure",
        now - Duration::minutes(10),
        Outcome::Up { status: 200 },
        None,
    )
    .await;

    let res = test_get(
        &app(&f.store, vec![target("api"), target("idle")]),
        "/api/uptime",
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let body: Value = res.json();
    let entries = body.as_array().unwrap();
    assert_eq!(entries.len(), 2, "one entry per configured target: {body}");

    let api = &entries[0];
    assert_eq!(
        (&api["target"], &api["plugin"], &api["metric"]),
        (&json!("api"), &json!("p"), &json!("m"))
    );
    let two_of_three = json!({"up": 2, "counted": 3, "pct": 200.0 / 3.0});
    for w in ["24h", "7d", "30d"] {
        assert_eq!(api["windows"][w], two_of_three, "api {w}: {body}");
    }

    let idle = &entries[1];
    assert_eq!(
        (&idle["target"], &idle["plugin"], &idle["metric"]),
        (&json!("idle"), &json!("p"), &json!("m"))
    );
    let none = json!({"up": 0, "counted": 0, "pct": null});
    for w in ["24h", "7d", "30d"] {
        assert_eq!(idle["windows"][w], none, "idle {w}: {body}");
    }
}

#[tokio::test]
async fn status_lists_each_metrics_samples_in_declared_order() {
    let f = fixture();
    let body: Value = test_get(&app(&f.store, vec![target("api")]), "/api/status")
        .await
        .json();
    assert_eq!(body[0]["metrics"][0]["metric"], "m");
    assert_eq!(
        body[0]["metrics"][0]["declared_samples"],
        json!([
            {"name": "x", "unit": "count", "label": "x"},
            {"name": "y", "unit": "count", "label": "y"},
        ])
    );
}
