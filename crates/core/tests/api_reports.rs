//! The API serves per-target and per-metric reports over any window.
//!
//! Rationale (spec section 6): `/api/reports?from&to` folds the same
//! recorded changes as `/api/incidents` into uptime, downtime, incidents,
//! mean time to recover and the longest incident, for configured targets and
//! their applicable metrics only, in `/api/status` order. A window it cannot
//! honestly serve (missing, unparseable, in the future, empty or over 366
//! days) is a 400 that names the problem, and nothing measured is `null`,
//! never 0 % or 100 %.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with, test_router_with_retention};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, RecordedChange, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, SecondsFormat, TimeZone, Utc};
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

/// A whole second 20 days ago: every window here ends well before now, so
/// clipping `to` never changes it.
fn base() -> DateTime<Utc> {
    let then = Utc::now() - Duration::days(20);
    Utc.timestamp_opt(then.timestamp(), 0).single().unwrap()
}

fn at(base: DateTime<Utc>, secs: i64) -> DateTime<Utc> {
    base + Duration::seconds(secs)
}

/// RFC 3339 in UTC with a `Z`, so it needs no URL encoding.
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

async fn report(app: &axum::Router, from: DateTime<Utc>, to: DateTime<Utc>) -> Value {
    let res = test_get(
        app,
        &format!("/api/reports?from={}&to={}", rfc(from), rfc(to)),
    )
    .await;
    assert_eq!(res.status(), 200, "{}", res.text());
    res.json()
}

fn pct_2dp(v: &Value) -> f64 {
    let pct = v.as_f64().unwrap_or_else(|| panic!("{v} is a percentage"));
    (pct * 100.0).round() / 100.0
}

#[tokio::test]
async fn a_month_with_an_outage_reports_its_numbers() {
    let f = fixture();
    let b = base();
    // Up from the window's start (the first row's `from`), down 300 s, then
    // a degraded spell of 600 s: one incident, the outage. Degraded is a
    // warning and counts as up.
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Down,
        at(b, 1000),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        HealthState::Up,
        at(b, 1300),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Degraded,
        at(b, 5000),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Degraded,
        HealthState::Up,
        at(b, 5600),
    )
    .await;

    let body = report(&app(&f.store, vec![target("shop")]), b, at(b, 7000)).await;
    assert_eq!(body["from"], rfc(b));
    assert_eq!(body["to"], rfc(at(b, 7000)));
    let targets = body["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1, "{body}");
    let shop = &targets[0];
    assert_eq!(shop["name"], "shop");
    let metrics = shop["metrics"].as_array().unwrap();
    assert_eq!(metrics.len(), 1, "{shop}");
    assert_eq!(metrics[0]["plugin"], "p");
    assert_eq!(metrics[0]["metric"], "m");

    for (line, what) in [(shop, "target"), (&metrics[0], "metric")] {
        assert_eq!(line["measured_secs"], 7000, "{what}: {line}");
        assert_eq!(line["down_secs"], 300, "{what}: {line}");
        assert_eq!(line["incidents"], 1, "{what}: {line}");
        assert_eq!(line["down_incidents"], 1, "{what}: {line}");
        assert_eq!(line["mttr_secs"], 300, "{what}: {line}");
        assert_eq!(line["longest_secs"], 300, "{what}: {line}");
        // (7000 - 300) / 7000 = 95.714…%
        assert_eq!(pct_2dp(&line["uptime_pct"]), 95.71, "{what}: {line}");
    }
}

#[tokio::test]
async fn a_degraded_only_run_is_no_incident() {
    let f = fixture();
    let b = base();
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Degraded,
        at(b, 1000),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Degraded,
        HealthState::Up,
        at(b, 1600),
    )
    .await;

    let body = report(&app(&f.store, vec![target("shop")]), b, at(b, 7000)).await;
    let shop = &body["targets"][0];
    for (line, what) in [(shop, "target"), (&shop["metrics"][0], "metric")] {
        assert_eq!(line["measured_secs"], 7000, "{what}: {line}");
        assert_eq!(line["down_secs"], 0, "{what}: {line}");
        assert_eq!(line["incidents"], 0, "{what}: {line}");
        assert_eq!(line["down_incidents"], 0, "{what}: {line}");
        assert!(line["mttr_secs"].is_null(), "{what}: {line}");
        assert!(line["longest_secs"].is_null(), "{what}: {line}");
        assert_eq!(pct_2dp(&line["uptime_pct"]), 100.0, "{what}: {line}");
    }
}

#[tokio::test]
async fn bad_windows_are_400() {
    let f = fixture();
    let app = app(&f.store, vec![target("shop")]);
    let b = base();
    let future = Utc::now() + Duration::days(2);

    let cases = [
        (format!("/api/reports?from={}", rfc(b)), "`to` is missing"),
        (
            format!("/api/reports?from=not-a-date&to={}", rfc(b)),
            "not-a-date",
        ),
        (
            format!(
                "/api/reports?from={}&to={}",
                rfc(future),
                rfc(future + Duration::days(1))
            ),
            "future",
        ),
        (
            format!("/api/reports?from={}&to={}", rfc(b), rfc(b)),
            "before",
        ),
        (
            format!(
                "/api/reports?from={}&to={}",
                rfc(b - Duration::days(400)),
                rfc(b)
            ),
            "366",
        ),
    ];
    for (path, names) in cases {
        let res = test_get(&app, &path).await;
        assert_eq!(res.status(), 400, "{path}: {}", res.text());
        let text = res.text();
        assert!(
            text.contains(names),
            "{path}: the body {text:?} names the problem ({names:?})"
        );
    }
}

#[tokio::test]
async fn to_is_clipped_to_now() {
    let f = fixture();
    let app = app(&f.store, vec![target("shop")]);
    let b = base();

    let body = report(&app, b, Utc::now() + Duration::days(365)).await;
    let to = DateTime::parse_from_rfc3339(body["to"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let off = (Utc::now() - to).num_seconds().abs();
    assert!(off <= 5, "to {to} is within 5 s of now (off by {off} s)");
    assert_eq!(body["from"], rfc(b));
}

#[tokio::test]
async fn only_configured_targets_in_status_order() {
    let f = fixture();
    let b = base();
    record(
        &f.store,
        "gone",
        "m",
        HealthState::Up,
        HealthState::Down,
        at(b, 100),
    )
    .await;
    record(
        &f.store,
        "zeta",
        "m",
        HealthState::Up,
        HealthState::Down,
        at(b, 100),
    )
    .await;
    record(
        &f.store,
        "alpha",
        "secure",
        HealthState::Up,
        HealthState::Down,
        at(b, 200),
    )
    .await;

    // Config order, not alphabetical: zeta first.
    let app = app(&f.store, vec![target("zeta"), https_target("alpha")]);
    let body = report(&app, b, at(b, 1000)).await;

    let targets = body["targets"].as_array().unwrap();
    let names: Vec<&str> = targets
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["zeta", "alpha"], "{body}");

    let pairs = |t: &Value| -> Vec<(String, String)> {
        t["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| {
                (
                    m["plugin"].as_str().unwrap().to_string(),
                    m["metric"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    };
    assert_eq!(pairs(&targets[0]), [("p".into(), "m".into())]);
    assert_eq!(
        pairs(&targets[1]),
        [("p".into(), "m".into()), ("p".into(), "secure".into())]
    );
    assert_eq!(targets[0]["down_secs"], 900, "{}", targets[0]);
    assert_eq!(targets[1]["down_secs"], 800, "{}", targets[1]);
}

#[tokio::test]
async fn nothing_measured_is_null() {
    let f = fixture();
    let b = base();
    let body = report(&app(&f.store, vec![target("quiet")]), b, at(b, 1000)).await;

    let targets = body["targets"].as_array().unwrap();
    assert_eq!(targets.len(), 1, "{body}");
    let quiet = &targets[0];
    assert_eq!(quiet["name"], "quiet");
    assert_eq!(quiet["measured_secs"], 0, "{quiet}");
    assert!(quiet["uptime_pct"].is_null(), "{quiet}");
    assert!(quiet["mttr_secs"].is_null(), "{quiet}");
    assert!(quiet["longest_secs"].is_null(), "{quiet}");
    let m = &quiet["metrics"][0];
    assert_eq!(m["metric"], "m", "{quiet}");
    assert!(m["uptime_pct"].is_null(), "{m}");
    assert!(m["mttr_secs"].is_null(), "{m}");
}

#[tokio::test]
async fn a_month_older_than_retention_reads_no_data() {
    let f = fixture();
    let now = Utc
        .timestamp_opt(Utc::now().timestamp(), 0)
        .single()
        .unwrap();
    let day = |d: i64| now - Duration::days(d);
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Unknown,
        HealthState::Up,
        day(200),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Down,
        day(150),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        HealthState::Up,
        day(150) + Duration::hours(1),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Down,
        day(10),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        HealthState::Up,
        day(10) + Duration::hours(1),
    )
    .await;
    // The hourly prune at the default 90-day retention deletes the old
    // outage, so the first kept row (Up -> Down, 10 days ago) is all that
    // is left to say about the month of the outage.
    f.store
        .prune(std::time::Duration::from_secs(90 * 86_400))
        .await
        .unwrap();
    let app = app(&f.store, vec![target("shop")]);

    let old = report(&app, day(160), day(130)).await;
    let shop = &old["targets"][0];
    assert_eq!(shop["name"], "shop", "{old}");
    assert_eq!(
        shop["measured_secs"], 0,
        "a pruned month is not measured: {shop}"
    );
    assert!(shop["uptime_pct"].is_null(), "{shop}");
    assert_eq!(shop["down_secs"], 0, "{shop}");
    let m = &shop["metrics"][0];
    assert_eq!(m["measured_secs"], 0, "{m}");
    assert!(m["uptime_pct"].is_null(), "{m}");

    // Control: a window inside retention still reads its figures.
    let recent = report(&app, day(30), day(5)).await;
    let shop = &recent["targets"][0];
    assert_eq!(shop["measured_secs"], 25 * 86_400, "{shop}");
    assert_eq!(shop["down_secs"], 3600, "{shop}");
    assert_eq!(shop["incidents"], 1, "{shop}");
}

/// Days as a `std::time::Duration`, for a configured `[store] retention`.
fn days(n: u64) -> std::time::Duration {
    std::time::Duration::from_secs(n * 86_400)
}

/// A whole second now, and the whole second `d` days before it.
fn now_and_day() -> (DateTime<Utc>, impl Fn(i64) -> DateTime<Utc>) {
    let now = Utc
        .timestamp_opt(Utc::now().timestamp(), 0)
        .single()
        .unwrap();
    (now, move |d: i64| now - Duration::days(d))
}

#[tokio::test]
async fn the_configured_retention_sets_the_horizon() {
    let f = fixture();
    let (_, day) = now_and_day();
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Unknown,
        HealthState::Up,
        day(60),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Up,
        HealthState::Down,
        day(10),
    )
    .await;
    record(
        &f.store,
        "shop",
        "m",
        HealthState::Down,
        HealthState::Up,
        day(10) + Duration::hours(1),
    )
    .await;
    // `[store] retention = "30d"`, not the 90-day default: 40 to 35 days
    // ago is older than retention, so it is not measured even before the
    // first prune has run.
    let app = test_router_with_retention(
        Arc::clone(&f.store),
        vec![target("shop")],
        vec![Arc::new(P)],
        days(30),
    );

    let old = report(&app, day(40), day(35)).await;
    let shop = &old["targets"][0];
    assert_eq!(
        shop["measured_secs"], 0,
        "time older than the configured retention is not measured: {shop}"
    );
    assert!(shop["uptime_pct"].is_null(), "{shop}");
    assert!(shop["metrics"][0]["uptime_pct"].is_null(), "{shop}");

    // Control: inside the configured retention the figures stand.
    let recent = report(&app, day(20), day(5)).await;
    let shop = &recent["targets"][0];
    assert_eq!(shop["measured_secs"], 15 * 86_400, "{shop}");
    assert_eq!(shop["down_secs"], 3600, "{shop}");
}

/// A probe of shop's "m" at `at`, so the store keeps a probe row there.
async fn probe(store: &Arc<dyn Store>, at: DateTime<Utc>) {
    store
        .record(&ProbeResult {
            key: TargetKey::new(TargetId("shop".into()), "p", "m"),
            at,
            outcome: Outcome::Up { status: 200 },
            latency: None,
            samples: vec![],
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn history_pruned_before_retention_was_raised_reads_no_data() {
    let f = fixture();
    let (_, day) = now_and_day();
    for (from, to, at) in [
        (HealthState::Unknown, HealthState::Up, day(200)),
        (HealthState::Up, HealthState::Down, day(150)),
        (
            HealthState::Down,
            HealthState::Up,
            day(150) + Duration::hours(1),
        ),
        (HealthState::Up, HealthState::Down, day(10)),
        (
            HealthState::Down,
            HealthState::Up,
            day(10) + Duration::hours(1),
        ),
    ] {
        record(&f.store, "shop", "m", from, to, at).await;
    }
    for d in [200, 150, 29, 10, 1] {
        probe(&f.store, day(d)).await;
    }
    // The prune ran under `[store] retention = "30d"`, deleting the outage
    // 150 days ago. Then the operator raised it to 365 days: the setting now
    // covers that month, but its history is gone.
    f.store
        .prune(std::time::Duration::from_secs(30 * 86_400))
        .await
        .unwrap();
    let app = test_router_with_retention(
        Arc::clone(&f.store),
        vec![target("shop")],
        vec![Arc::new(P)],
        days(365),
    );

    let old = report(&app, day(160), day(130)).await;
    let shop = &old["targets"][0];
    assert_eq!(
        shop["measured_secs"], 0,
        "history an earlier prune deleted is not measured: {shop}"
    );
    assert!(shop["uptime_pct"].is_null(), "{shop}");
    assert_eq!(shop["down_secs"], 0, "{shop}");
    assert!(shop["metrics"][0]["uptime_pct"].is_null(), "{shop}");

    // Control: what the prune kept still reads its figures.
    let recent = report(&app, day(28), day(5)).await;
    let shop = &recent["targets"][0];
    assert_eq!(shop["measured_secs"], 23 * 86_400, "{shop}");
    assert_eq!(shop["down_secs"], 3600, "{shop}");
    assert_eq!(shop["incidents"], 1, "{shop}");
}
