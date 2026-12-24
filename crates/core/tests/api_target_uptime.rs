//! `/api/targets/{id}/uptime` gives a target's time-based uptime over the
//! last 24 hours, 7 days and 30 days, folded as `/api/reports` folds it.
//!
//! Rationale (spec section 5, row 12.5): the target page's header shows the
//! target's uptime, and it must agree with the Reports page for the same
//! window, so both come from one fold (`core::reports`) with one prune
//! horizon. Nothing measured is `null`, never 0 % or 100 % (Review Focus 5);
//! an unknown target is a 404; the route sits behind the API token.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::test_support::test_router_with_tokens;
use beacon_core::api::{test_get, test_router_with, test_router_with_retention};
use beacon_core::domain::{
    Address, DownReason, HealthState, Outcome, RecordedChange, Target, TargetId, TargetKey,
    TargetState,
};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
use serde_json::Value;
use tower::ServiceExt;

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
    t.address = Address::Url("http://example.com/health".parse().unwrap());
    t
}

/// An https target, so both metrics apply.
fn https_target(name: &str) -> Target {
    let mut t = target(name);
    t.address = Address::Url("https://example.com/health".parse().unwrap());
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

fn plugins() -> Vec<Arc<dyn Plugin>> {
    vec![Arc::new(P)]
}

/// Now, in whole seconds, as the handlers read it.
fn now_secs() -> DateTime<Utc> {
    Utc.timestamp_opt(Utc::now().timestamp(), 0)
        .single()
        .unwrap()
}

fn rfc(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

async fn record(
    store: &Arc<dyn Store>,
    target: &str,
    metric: &str,
    from: HealthState,
    to: HealthState,
    when: DateTime<Utc>,
) {
    let reason = (to == HealthState::Down).then_some(DownReason::BadStatus(503));
    store
        .record_change(
            &TargetKey::new(TargetId(target.into()), "p", metric),
            &RecordedChange::State {
                from,
                to,
                reason,
                at: when,
            },
        )
        .await
        .unwrap();
}

/// A spell of `state` on one key from `start` for `secs`, then back to Up.
async fn spell(
    store: &Arc<dyn Store>,
    target: &str,
    metric: &str,
    state: HealthState,
    start: DateTime<Utc>,
    secs: i64,
) {
    record(store, target, metric, HealthState::Up, state, start).await;
    record(
        store,
        target,
        metric,
        state,
        HealthState::Up,
        start + Duration::seconds(secs),
    )
    .await;
}

async fn uptime(app: &axum::Router, name: &str) -> Value {
    let res = test_get(app, &format!("/api/targets/{name}/uptime")).await;
    assert_eq!(res.status(), 200, "{}", res.text());
    res.json()
}

const WINDOWS: [(&str, i64); 3] = [("24h", 1), ("7d", 7), ("30d", 30)];

#[tokio::test]
async fn the_windows_match_reports_for_the_same_range() {
    let f = fixture();
    let n = now_secs();
    // "shop" has both metrics. An hour's outage 20 days ago (30d only), ten
    // minutes 3 days ago (7d and 30d), and within the last day two overlapping
    // outages on its two metrics, which count once, plus a degraded spell,
    // which counts as up.
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        n - Duration::days(20),
        3600,
    )
    .await;
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        n - Duration::days(3),
        600,
    )
    .await;
    spell(
        &f.store,
        "shop",
        "secure",
        HealthState::Down,
        n - Duration::hours(2),
        120,
    )
    .await;
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        n - Duration::hours(2) + Duration::seconds(60),
        240,
    )
    .await;
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Degraded,
        n - Duration::hours(1),
        900,
    )
    .await;
    // Another target's outage must not reach "shop".
    spell(
        &f.store,
        "other",
        "m",
        HealthState::Down,
        n - Duration::hours(3),
        1800,
    )
    .await;

    let app = test_router_with(
        Arc::clone(&f.store),
        vec![https_target("shop"), target("other")],
        plugins(),
        None,
    );

    // Each handler reads now in whole seconds. Compare only when every
    // request ran inside one second, so both folded the same windows.
    for _ in 0..20 {
        let before = now_secs();
        let body = uptime(&app, "shop").await;
        let mut reports = Vec::new();
        for (name, days) in WINDOWS {
            let res = test_get(
                &app,
                &format!(
                    "/api/reports?from={}&to={}",
                    rfc(before - Duration::days(days)),
                    rfc(before)
                ),
            )
            .await;
            assert_eq!(res.status(), 200, "{}", res.text());
            let report: Value = res.json();
            let shop = report["targets"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == "shop")
                .cloned()
                .unwrap_or_else(|| panic!("shop is reported: {report}"));
            reports.push((name, shop));
        }
        if now_secs() != before {
            continue;
        }

        let windows = body["windows"]
            .as_object()
            .unwrap_or_else(|| panic!("windows is an object: {body}"));
        let mut keys: Vec<&str> = windows.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, ["24h", "30d", "7d"], "{body}");

        for (name, shop) in &reports {
            let span = &windows[*name];
            assert_eq!(span["pct"], shop["uptime_pct"], "{name}: {span} vs {shop}");
            assert_eq!(
                span["measured_secs"], shop["measured_secs"],
                "{name}: {span} vs {shop}"
            );
            assert_eq!(
                span["down_secs"], shop["down_secs"],
                "{name}: {span} vs {shop}"
            );
        }
        // Not vacuous: each window saw its own outages, overlaps once.
        assert_eq!(windows["24h"]["down_secs"], 300, "{body}");
        assert_eq!(windows["7d"]["down_secs"], 900, "{body}");
        assert_eq!(windows["30d"]["down_secs"], 4500, "{body}");
        assert_eq!(windows["24h"]["measured_secs"], 86_400, "{body}");
        return;
    }
    panic!("every attempt crossed a second boundary");
}

/// "shop"'s entry in `/api/reports` over `[from, to]`.
async fn reported(app: &axum::Router, from: DateTime<Utc>, to: DateTime<Utc>) -> Value {
    let res = test_get(
        app,
        &format!("/api/reports?from={}&to={}", rfc(from), rfc(to)),
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    let report: Value = res.json();
    report["targets"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "shop")
        .cloned()
        .unwrap_or_else(|| panic!("shop is reported: {report}"))
}

#[tokio::test]
async fn time_older_than_retention_is_unmeasured_as_in_reports() {
    let f = fixture();
    let n = now_secs();
    // `[store] retention = "7d"`: the 30d window reaches 23 days past the
    // prune horizon. Reports counts that time as unmeasured, even before the
    // first prune has run, so the target's uptime must too: an hour's outage
    // 10 days ago is not counted, ten minutes 3 days ago is.
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Unknown,
        HealthState::Up,
        n - Duration::days(29),
    )
    .await;
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        n - Duration::days(10),
        3600,
    )
    .await;
    spell(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        n - Duration::days(3),
        600,
    )
    .await;
    let app = test_router_with_retention(
        Arc::clone(&f.store),
        vec![target("shop")],
        plugins(),
        std::time::Duration::from_secs(7 * 86_400),
    );

    // Compare only when both requests ran inside one second, so both read
    // the same now and the same horizon.
    for _ in 0..20 {
        let before = now_secs();
        let body = uptime(&app, "shop").await;
        let shop = reported(&app, before - Duration::days(30), before).await;
        if now_secs() != before {
            continue;
        }

        let span = &body["windows"]["30d"];
        assert_eq!(span["pct"], shop["uptime_pct"], "{span} vs {shop}");
        assert_eq!(
            span["measured_secs"], shop["measured_secs"],
            "{span} vs {shop}"
        );
        assert_eq!(span["down_secs"], shop["down_secs"], "{span} vs {shop}");
        // Measured time stops at the horizon, and the pruned outage is gone.
        assert_eq!(span["measured_secs"], 7 * 86_400, "{body}");
        assert_eq!(span["down_secs"], 600, "{body}");
        return;
    }
    panic!("every attempt crossed a second boundary");
}

#[tokio::test]
async fn nothing_measured_is_null_not_zero() {
    let f = fixture();
    // "fresh" has never been probed: no row, no stored state. "new" was
    // added a minute ago and has only its first, unknown state.
    let new = TargetState::unknown(now_secs() - Duration::seconds(60));
    for metric in ["m", "secure"] {
        f.store
            .save_state(&TargetKey::new(TargetId("new".into()), "p", metric), &new)
            .await
            .unwrap();
    }
    let app = test_router_with(
        Arc::clone(&f.store),
        vec![https_target("fresh"), https_target("new")],
        plugins(),
        None,
    );

    for name in ["fresh", "new"] {
        let body = uptime(&app, name).await;
        for (window, _) in WINDOWS {
            let span = &body["windows"][window];
            assert!(span.is_object(), "{name} {window}: {body}");
            assert!(span["pct"].is_null(), "{name} {window}: {span}");
            assert_eq!(span["measured_secs"], 0, "{name} {window}: {span}");
            assert_eq!(span["down_secs"], 0, "{name} {window}: {span}");
        }
    }
}

#[tokio::test]
async fn an_unknown_target_is_404() {
    let f = fixture();
    let app = test_router_with(
        Arc::clone(&f.store),
        vec![https_target("shop")],
        plugins(),
        None,
    );
    let res = test_get(&app, "/api/targets/nope/uptime").await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND, "{}", res.text());
    assert_eq!(res.json::<Value>()["error"], "not found");
}

/// `GET path` with `authorization` as the raw header value, if any.
async fn send(app: &axum::Router, path: &str, authorization: Option<&str>) -> StatusCode {
    let mut req = Request::builder().uri(path);
    if let Some(value) = authorization {
        req = req.header("authorization", value);
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn it_needs_the_api_token() {
    let f = fixture();
    let app = test_router_with_tokens(
        Arc::clone(&f.store),
        vec![https_target("shop")],
        plugins(),
        Some("api".into()),
        Some("scrape".into()),
    );
    let path = "/api/targets/shop/uptime";
    assert_eq!(send(&app, path, None).await, StatusCode::UNAUTHORIZED);
    assert_eq!(
        send(&app, path, Some("Bearer nope")).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        send(&app, path, Some("Bearer scrape")).await,
        StatusCode::UNAUTHORIZED,
        "the metrics token unlocks /metrics only"
    );
    assert_eq!(send(&app, path, Some("Bearer api")).await, StatusCode::OK);
}
