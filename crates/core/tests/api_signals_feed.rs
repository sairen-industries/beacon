//! Every configured target's advisory signals reach one feed.
//!
//! Rationale (row 4.6, spec section 4): signals were visible only inside
//! each target's page, so a pattern an analyst spotted went unseen unless
//! someone opened that page. `GET /api/signals` lists episodes across every
//! configured target, newest `last_at` first, each naming its `target`. A
//! removed target's rows stay stored until pruned but are never listed, and
//! they must not use up the page either. Every scenario runs against
//! `SqliteStore` and `FakeStore`, so the fake keeps the same selection rule.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::{Severity, Signal, Target, TargetId};
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_core::testing::{sample_target, FakeStore, TwoMetricPlugin};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use tempfile::TempDir;

/// `minutes` minutes after a fixed base time. Calls for one target in one
/// test are spaced wider than `EPISODE_GAP` (15 min), so each signal is its
/// own episode row.
fn t(minutes: i64) -> DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + minutes * 60, 0).unwrap()
}

struct Subject {
    name: &'static str,
    store: Arc<dyn Store>,
    _dir: Option<TempDir>,
}

fn subjects() -> Vec<Subject> {
    let dir = tempfile::tempdir().unwrap();
    let sqlite = SqliteStore::open(&dir.path().join("signals.db")).unwrap();
    vec![
        Subject {
            name: "sqlite",
            store: Arc::new(sqlite),
            _dir: Some(dir),
        },
        Subject {
            name: "fake",
            store: Arc::new(FakeStore::new()),
            _dir: None,
        },
    ]
}

fn target(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t
}

/// A router whose configured targets are `a` and `b`.
fn app(store: &Arc<dyn Store>) -> axum::Router {
    test_router_with(
        store.clone(),
        vec![target("a"), target("b")],
        vec![Arc::new(TwoMetricPlugin)],
        None,
    )
}

async fn signal(store: &Arc<dyn Store>, target: &str, summary: &str, at: DateTime<Utc>) {
    store
        .record_signal(
            &TargetId(target.into()),
            "web-vitals",
            &Signal {
                analyst_id: "baseline".into(),
                severity: Severity::Warning,
                summary: summary.into(),
                detail: None,
            },
            at,
        )
        .await
        .unwrap();
}

async fn feed(app: &axum::Router, uri: &str) -> Vec<Value> {
    let res = test_get(app, uri).await;
    assert_eq!(res.status(), 200, "{uri}");
    let body: Value = res.json();
    body.as_array().unwrap().clone()
}

fn pairs(rows: &[Value]) -> Vec<(String, String)> {
    rows.iter()
        .map(|r| {
            (
                r["target"].as_str().unwrap_or("<missing>").to_string(),
                r["summary"].as_str().unwrap_or("<missing>").to_string(),
            )
        })
        .collect()
}

fn owned(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(t, s)| (t.to_string(), s.to_string()))
        .collect()
}

#[tokio::test]
async fn signals_from_every_target_are_listed_newest_first() {
    for s in subjects() {
        signal(&s.store, "a", "a-old", t(0)).await;
        signal(&s.store, "b", "b-mid", t(30)).await;
        signal(&s.store, "a", "a-new", t(60)).await;
        // Same second: the later recorded comes first.
        signal(&s.store, "a", "a-tie", t(90)).await;
        signal(&s.store, "b", "b-tie", t(90)).await;

        let rows = feed(&app(&s.store), "/api/signals").await;
        assert_eq!(
            pairs(&rows),
            owned(&[
                ("b", "b-tie"),
                ("a", "a-tie"),
                ("a", "a-new"),
                ("b", "b-mid"),
                ("a", "a-old"),
            ]),
            "{}",
            s.name
        );
        assert_eq!(rows[0]["plugin"], "web-vitals", "{}", s.name);
        assert_eq!(rows[0]["analyst"], "baseline", "{}", s.name);
        assert_eq!(rows[0]["severity"], "warning", "{}", s.name);
        assert_eq!(rows[0]["count"], 1, "{}", s.name);
    }
}

#[tokio::test]
async fn the_limit_is_honoured() {
    for s in subjects() {
        for i in 0..5 {
            let who = if i % 2 == 0 { "a" } else { "b" };
            signal(&s.store, who, &format!("s{i}"), t(i * 30)).await;
        }
        let app = app(&s.store);

        let two = feed(&app, "/api/signals?limit=2").await;
        assert_eq!(
            pairs(&two),
            owned(&[("a", "s4"), ("b", "s3")]),
            "{}",
            s.name
        );

        // Clamped to at least one, as the per-target read clamps it.
        let one = feed(&app, "/api/signals?limit=0").await;
        assert_eq!(pairs(&one), owned(&[("a", "s4")]), "{}", s.name);

        let all = feed(&app, "/api/signals").await;
        assert_eq!(all.len(), 5, "{}", s.name);
    }
}

#[tokio::test]
async fn signals_of_a_removed_target_are_not_listed() {
    for s in subjects() {
        signal(&s.store, "a", "a-1", t(0)).await;
        signal(&s.store, "b", "b-1", t(30)).await;
        // "gone" is stored but no longer configured, and newest: it must
        // neither show nor use up the page.
        signal(&s.store, "gone", "gone-1", t(60)).await;
        signal(&s.store, "gone", "gone-2", t(90)).await;

        let app = app(&s.store);
        let rows = feed(&app, "/api/signals?limit=2").await;
        assert_eq!(
            pairs(&rows),
            owned(&[("b", "b-1"), ("a", "a-1")]),
            "{}",
            s.name
        );
    }
}

#[tokio::test]
async fn per_target_signals_carry_their_target() {
    for s in subjects() {
        signal(&s.store, "a", "a-1", t(0)).await;
        signal(&s.store, "b", "b-1", t(30)).await;

        let rows = feed(&app(&s.store), "/api/targets/a/signals").await;
        assert_eq!(pairs(&rows), owned(&[("a", "a-1")]), "{}", s.name);
    }
}
