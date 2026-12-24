//! `POST /api/incidents/answer` records the operator's answer to a clean
//! stop's "Planned?".
//!
//! Rationale (cause verifier, plan Task 15): one stop can open several
//! incidents, and they share one follow-up and one question, so an answer
//! applies to every incident of the group, and answering again replaces the
//! earlier answer. Only a `clean_stop` asks: answering a crash, a pending
//! diagnosis or an `unknown` is refused (409), so an answer can never turn a
//! real crash into "planned". An incident with no diagnosis is a 404, and a
//! request that could not be a real answer (a bad time, an answer outside
//! `planned`/`not_planned`, a missing or overlong `answered_by`) is a 400
//! that stores nothing. Like every `/api/*` call it needs the API token.
//!
//! A clean stop with no follow-up group (its grouping failed, and nothing
//! retries it) has nowhere to keep an answer: a 409 that stores nothing and
//! does not promise that trying again will work. A group that is gone by the
//! time the answer is written is a 404 (Task 15 review round 1).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::StatusCode;
use beacon_core::diagnosis::{Cause, IncidentRef, Verdict};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, RecordedChange, Target, TargetId, TargetKey,
};
use beacon_core::plugin::{Analyst, Metric, Plugin, UiManifest};
use beacon_core::store::{GroupChoice, Store};
use beacon_core::testing::{sample_target, FakeStore, ScriptedMetric, StubPlugin};
use chrono::{DateTime, Duration, SecondsFormat, SubsecRound, Utc};
use serde_json::{json, Value};
use tower::ServiceExt;

const CV: &str = "cause-verifier";

/// A plugin "p" with one metric "m" that applies to every target.
struct P;

impl Plugin for P {
    fn id(&self) -> &str {
        "p"
    }
    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(
            ScriptedMetric::new(vec![Outcome::Up { status: 200 }]).with_id("m"),
        )]
    }
    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }
    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

fn target(name: &str) -> Target {
    let mut t = sample_target();
    t.id = TargetId(name.into());
    t.name = name.into();
    t
}

fn incident(target: &str, started_at: DateTime<Utc>) -> IncidentRef {
    IncidentRef {
        key: TargetKey::new(TargetId(target.into()), "p", "m"),
        started_at,
    }
}

fn verdict(cause: Cause) -> Verdict {
    Verdict {
        cause,
        evidence: vec![format!("evidence for a {}", cause.tag())],
        explained_by: None,
        shared_with: Vec::new(),
        planned_until: None,
    }
}

/// The seeded incidents: `app02` and `web` share one clean-stop group, `nas`
/// crashed, `cam` is still being diagnosed and `api` has no diagnosis.
struct Seeded {
    store: Arc<FakeStore>,
    app02: IncidentRef,
    nas: IncidentRef,
    cam: IncidentRef,
    api: IncidentRef,
}

const TARGETS: [&str; 5] = ["app02", "web", "nas", "cam", "api"];

async fn seed() -> Seeded {
    let store = Arc::new(FakeStore::new());
    let start = Utc::now().trunc_subsecs(0) - Duration::minutes(30);
    for name in TARGETS {
        store
            .record_change(
                &incident(name, start).key,
                &RecordedChange::State {
                    from: HealthState::Up,
                    to: HealthState::Down,
                    reason: Some(DownReason::BadStatus(503)),
                    at: start,
                },
            )
            .await
            .unwrap();
    }
    let (app02, web, nas, cam, api) = (
        incident("app02", start),
        incident("web", start),
        incident("nas", start),
        incident("cam", start),
        incident("api", start),
    );
    let detected = start + Duration::seconds(60);
    for i in [&app02, &web, &nas, &cam] {
        store.open_diagnosis(i, CV, detected).await.unwrap();
    }
    store
        .finish_diagnosis(&app02, CV, &verdict(Cause::CleanStop))
        .await
        .unwrap();
    store
        .finish_diagnosis(&web, CV, &verdict(Cause::CleanStop))
        .await
        .unwrap();
    store
        .finish_diagnosis(&nas, CV, &verdict(Cause::Crash))
        .await
        .unwrap();
    let group = store
        .assign_group(
            &app02,
            CV,
            GroupChoice::New {
                target: app02.key.target.clone(),
                cause: Cause::CleanStop,
                explained_by: None,
                opened_at: start,
            },
        )
        .await
        .unwrap();
    store
        .assign_group(&web, CV, GroupChoice::Join(group.id))
        .await
        .unwrap();
    store
        .assign_group(
            &nas,
            CV,
            GroupChoice::New {
                target: nas.key.target.clone(),
                cause: Cause::Crash,
                explained_by: None,
                opened_at: start,
            },
        )
        .await
        .unwrap();
    Seeded {
        store,
        app02,
        nas,
        cam,
        api,
    }
}

fn app(store: &Arc<FakeStore>, token: Option<&str>) -> axum::Router {
    let store: Arc<dyn Store> = store.clone();
    beacon_core::api::test_router_with(
        store,
        TARGETS.iter().map(|n| target(n)).collect(),
        vec![Arc::new(P)],
        token.map(str::to_string),
    )
}

/// The answer endpoint's body for `incident`.
fn body(incident: &IncidentRef, answer: &str, by: &str) -> Value {
    json!({
        "target_id": incident.key.target.0,
        "plugin": incident.key.plugin,
        "metric": incident.key.metric,
        "started_at": incident.started_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        "answer": answer,
        "answered_by": by,
    })
}

/// Send `method` `uri` with an optional JSON body and bearer token; the
/// status and the body text.
async fn send(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<&Value>,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut req = axum::http::Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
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
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn answer(app: &axum::Router, body: &Value) -> (StatusCode, String) {
    send(app, "POST", "/api/incidents/answer", Some(body), None).await
}

/// `GET /api/incidents`, each incident's `cause` by target.
async fn causes(app: &axum::Router) -> std::collections::HashMap<String, Value> {
    let (status, text) = send(app, "GET", "/api/incidents", None, None).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let list: Vec<Value> = serde_json::from_str(&text).unwrap();
    list.into_iter()
        .map(|i| {
            (
                i["target"].as_str().unwrap().to_string(),
                i["cause"].clone(),
            )
        })
        .collect()
}

#[tokio::test]
async fn answering_marks_every_incident_of_the_group() {
    let s = seed().await;
    let app = app(&s.store, None);
    let before = Utc::now().trunc_subsecs(0);

    let (status, text) = answer(&app, &body(&s.app02, "planned", "ops, mobile")).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let view: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(
        view["cause"], "clean_stop",
        "the cause itself is kept: {view}"
    );
    assert_eq!(view["answer"]["answer"], "planned", "{view}");
    assert_eq!(view["answer"]["by"], "ops, mobile", "{view}");
    let at = DateTime::parse_from_rfc3339(view["answer"]["at"].as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    assert!(
        at >= before && at <= Utc::now(),
        "answered now: {at} vs {before}"
    );

    let causes_now = causes(&app).await;
    for name in ["app02", "web"] {
        let cause = &causes_now[name];
        assert_eq!(cause["cause"], "clean_stop", "{name}: {cause}");
        assert_eq!(cause["answer"]["answer"], "planned", "{name}: {cause}");
        assert_eq!(cause["answer"]["by"], "ops, mobile", "{name}: {cause}");
    }
    assert!(
        causes_now["nas"]["answer"].is_null(),
        "another group is untouched: {}",
        causes_now["nas"]
    );

    // Answering again, from the other incident of the group, replaces it.
    let web = incident("web", s.app02.started_at);
    let (status, text) = answer(&app, &body(&web, "not_planned", "BEACON GUI")).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let causes_now = causes(&app).await;
    for name in ["app02", "web"] {
        let cause = &causes_now[name];
        assert_eq!(cause["answer"]["answer"], "not_planned", "{name}: {cause}");
        assert_eq!(cause["answer"]["by"], "BEACON GUI", "{name}: {cause}");
    }
}

#[tokio::test]
async fn answering_a_crash_is_refused() {
    let s = seed().await;
    let app = app(&s.store, None);

    let (status, text) = answer(&app, &body(&s.nas, "planned", "ops")).await;
    assert_eq!(status, StatusCode::CONFLICT, "a crash never asks: {text}");
    let (status, text) = answer(&app, &body(&s.cam, "planned", "ops")).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a pending diagnosis is not a clean stop yet: {text}"
    );
    let (status, text) = answer(&app, &body(&s.api, "planned", "ops")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "no diagnosis: {text}");

    let causes_now = causes(&app).await;
    assert_eq!(causes_now["nas"]["cause"], "crash");
    assert!(
        causes_now["nas"]["answer"].is_null(),
        "{}",
        causes_now["nas"]
    );
    assert!(
        causes_now["cam"]["answer"].is_null(),
        "{}",
        causes_now["cam"]
    );
}

#[tokio::test]
async fn a_bad_answer_is_refused() {
    let s = seed().await;
    let app = app(&s.store, None);

    let mut bad_time = body(&s.app02, "planned", "ops");
    bad_time["started_at"] = json!("yesterday");
    let refused = [
        ("an answer outside the two", body(&s.app02, "maybe", "ops")),
        ("no name", body(&s.app02, "planned", "")),
        ("a blank name", body(&s.app02, "planned", "   ")),
        (
            "a name over 64 characters",
            body(&s.app02, "planned", &"a".repeat(65)),
        ),
        ("a bad time", bad_time),
    ];
    for (why, b) in &refused {
        let (status, text) = answer(&app, b).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{why}: {text}");
    }
    let causes_now = causes(&app).await;
    assert!(
        causes_now["app02"]["answer"].is_null(),
        "a refused answer stores nothing: {}",
        causes_now["app02"]
    );

    // 64 characters, counted as characters, is the longest name taken.
    let longest = "é".repeat(64);
    let (status, text) = answer(&app, &body(&s.app02, "planned", &longest)).await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(causes(&app).await["app02"]["answer"]["by"], json!(longest));
}

#[tokio::test]
async fn answering_needs_the_api_token() {
    let s = seed().await;
    let app = app(&s.store, Some("secret"));
    let b = body(&s.app02, "planned", "ops");

    let (status, _) = send(&app, "POST", "/api/incidents/answer", Some(&b), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no token");
    let (status, _) = send(
        &app,
        "POST",
        "/api/incidents/answer",
        Some(&b),
        Some("wrong"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "a wrong token");
    let (status, text) = send(
        &app,
        "POST",
        "/api/incidents/answer",
        Some(&b),
        Some("secret"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "the API token: {text}");
}

#[tokio::test]
async fn an_ungrouped_clean_stop_is_refused_without_promising_a_retry() {
    let s = seed().await;
    // A clean stop whose grouping never happened: the host logs a failed
    // `assign_group` and moves on, and nothing groups the row later.
    s.store
        .finish_diagnosis(&s.cam, CV, &verdict(Cause::CleanStop))
        .await
        .unwrap();
    let app = app(&s.store, None);

    let (status, text) = answer(&app, &body(&s.cam, "planned", "ops")).await;
    assert_eq!(status, StatusCode::CONFLICT, "{text}");
    assert!(
        !text.to_lowercase().contains("try again"),
        "a retry would meet the same row, so none is promised: {text}"
    );

    let row = s.store.diagnosis(&s.cam, CV).await.unwrap().unwrap();
    assert_eq!(row.group, None, "the refusal makes no group");
    let causes_now = causes(&app).await;
    assert_eq!(causes_now["cam"]["cause"], "clean_stop");
    for name in ["cam", "app02", "web", "nas"] {
        assert!(
            causes_now[name]["answer"].is_null(),
            "{name}: nothing is stored: {}",
            causes_now[name]
        );
    }
}

#[tokio::test]
async fn answering_a_group_that_is_gone_is_a_404() {
    let s = seed().await;
    let group = s
        .store
        .diagnosis(&s.app02, CV)
        .await
        .unwrap()
        .unwrap()
        .group
        .unwrap();
    s.store.forget_group(group);
    let app = app(&s.store, None);

    let (status, text) = answer(&app, &body(&s.app02, "planned", "ops")).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{text}");
    assert!(
        causes(&app).await["nas"]["answer"].is_null(),
        "another group is untouched"
    );
}
