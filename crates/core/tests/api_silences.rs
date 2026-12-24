//! `/api/silences` creates, lists and ends silences. A silence names a
//! configured target, or none for every target; it starts now or at a given
//! time and ends at a given time or after a duration. Timestamps come back
//! in UTC whatever offset they were sent with. Anything that could not be a
//! real silence (an unknown target, an end in the past, no end or two, more
//! than seven days) is refused with a 400 before anything is stored.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::StatusCode;
use beacon_core::api::{test_delete, test_get, test_router_with};
use beacon_core::testing::{sample_target, FakeStore};
use chrono::{DateTime, Duration, FixedOffset, SecondsFormat, Utc};
use serde_json::{json, Value};
use tower::ServiceExt;

/// A router over an empty `FakeStore` with one target, `api`.
fn app() -> axum::Router {
    test_router_with(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        vec![],
        None,
    )
}

/// POST `body` as JSON to `/api/silences`; the status and the body text.
async fn post(app: &axum::Router, body: Value) -> (StatusCode, String) {
    let res = app
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/api/silences")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// `GET /api/silences`, decoded.
async fn list(app: &axum::Router) -> Vec<Value> {
    let res = test_get(app, "/api/silences").await;
    assert_eq!(res.status(), StatusCode::OK);
    res.json()
}

fn rfc3339(t: DateTime<Utc>) -> String {
    t.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse(v: &Value) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(v.as_str().unwrap())
        .unwrap()
        .with_timezone(&Utc)
}

/// Whether `a` and `b` are within five seconds of each other.
fn close(a: DateTime<Utc>, b: DateTime<Utc>) -> bool {
    (a - b).num_seconds().abs() <= 5
}

#[tokio::test]
async fn a_silence_for_one_hour_is_created_and_listed() {
    let app = app();
    let now = Utc::now();

    let (status, body) = post(
        &app,
        json!({"target": "api", "duration": "1h", "reason": "deploy"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(created["status"], "active");
    assert_eq!(created["target"], "api");
    assert_eq!(created["reason"], "deploy");
    assert!(close(parse(&created["starts_at"]), now), "{created}");
    assert!(
        close(parse(&created["ends_at"]), now + Duration::hours(1)),
        "ends an hour from now: {created}"
    );

    let listed = list(&app).await;
    assert_eq!(listed, vec![created], "the list shows the new silence");
}

#[tokio::test]
async fn a_silence_for_every_target_has_a_null_target() {
    let app = app();

    let (status, body) = post(&app, json!({"duration": "30m"})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    assert!(created["target"].is_null(), "{created}");

    let (status, body) = post(&app, json!({"target": null, "duration": "30m"})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    assert!(created["target"].is_null(), "{created}");
}

#[tokio::test]
async fn a_scheduled_silence_is_upcoming() {
    let app = app();
    let now = Utc::now();

    let (status, body) = post(
        &app,
        json!({
            "target": "api",
            "starts_at": rfc3339(now + Duration::hours(1)),
            "ends_at": rfc3339(now + Duration::hours(2)),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(created["status"], "upcoming", "{created}");

    let listed = list(&app).await;
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0]["status"], "upcoming");
}

#[tokio::test]
async fn an_offset_timestamp_is_stored_in_utc() {
    let app = app();
    let plus_one = FixedOffset::east_opt(3600).unwrap();
    let start = Utc::now() + Duration::hours(1);
    let end = start + Duration::hours(1);

    let (status, body) = post(
        &app,
        json!({
            "starts_at": start.with_timezone(&plus_one).to_rfc3339_opts(SecondsFormat::Secs, false),
            "ends_at": end.with_timezone(&plus_one).to_rfc3339_opts(SecondsFormat::Secs, false),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let created: Value = serde_json::from_str(&body).unwrap();
    let starts_at = created["starts_at"].as_str().unwrap();
    assert!(starts_at.ends_with("+00:00"), "{starts_at}");
    // The same instant, so its wall-clock hour is one earlier than sent.
    assert_eq!(
        starts_at,
        start.to_rfc3339_opts(SecondsFormat::Secs, false),
        "one hour earlier on the clock than the +01:00 time sent"
    );
}

#[tokio::test]
async fn an_unknown_target_is_refused() {
    let app = app();

    let (status, body) = post(&app, json!({"target": "nope", "duration": "1h"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body.contains("nope"),
        "the message names the target: {body}"
    );
    assert!(list(&app).await.is_empty(), "nothing was stored");
}

#[tokio::test]
async fn more_than_seven_days_is_refused() {
    let app = app();

    let (status, body) = post(&app, json!({"target": "api", "duration": "8d"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body.contains("7 days"), "the message gives the cap: {body}");
    assert!(list(&app).await.is_empty(), "nothing was stored");
}

#[tokio::test]
async fn an_end_in_the_past_is_refused() {
    let app = app();
    let now = Utc::now();

    // The end is after the start, so only "the end has passed" refuses it.
    let (status, body) = post(
        &app,
        json!({
            "starts_at": rfc3339(now - Duration::hours(2)),
            "ends_at": rfc3339(now - Duration::hours(1)),
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(list(&app).await.is_empty(), "nothing was stored");
}

#[tokio::test]
async fn both_or_neither_end_is_refused() {
    let app = app();
    let end = rfc3339(Utc::now() + Duration::hours(1));

    let (status, body) = post(&app, json!({"ends_at": end, "duration": "1h"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "both: {body}");

    let (status, body) = post(&app, json!({"target": "api"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "neither: {body}");

    assert!(list(&app).await.is_empty(), "nothing was stored");
}

#[tokio::test]
async fn malformed_or_backwards_input_is_refused() {
    let app = app();
    let now = Utc::now();

    let cases = [
        json!({"starts_at": "tomorrow", "duration": "1h"}),
        json!({"ends_at": "2026-13-40T00:00:00Z"}),
        json!({"duration": "a while"}),
        json!({
            "starts_at": rfc3339(now + Duration::hours(2)),
            "ends_at": rfc3339(now + Duration::hours(1)),
        }),
        json!({"duration": "1h", "reason": "x".repeat(201)}),
    ];
    for case in cases {
        let (status, body) = post(&app, case.clone()).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{case}: {body}");
    }
    assert!(list(&app).await.is_empty(), "nothing was stored");

    let (status, body) = post(&app, json!({"duration": "1h", "reason": "x".repeat(200)})).await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "200 characters is allowed: {body}"
    );
}

#[tokio::test]
async fn delete_ends_an_active_and_cancels_an_upcoming_silence() {
    let app = app();
    let now = Utc::now();

    let (_, body) = post(&app, json!({"target": "api", "duration": "1h"})).await;
    let active: Value = serde_json::from_str(&body).unwrap();
    let (_, body) = post(
        &app,
        json!({
            "starts_at": rfc3339(now + Duration::hours(1)),
            "duration": "1h",
        }),
    )
    .await;
    let upcoming: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        list(&app).await.len(),
        2,
        "both are listed before the delete"
    );

    for silence in [&active, &upcoming] {
        let res = test_delete(&app, &format!("/api/silences/{}", silence["id"])).await;
        assert_eq!(res.status(), StatusCode::NO_CONTENT, "{silence}");
    }
    assert!(list(&app).await.is_empty(), "neither is listed after");

    let res = test_delete(&app, &format!("/api/silences/{}", active["id"])).await;
    assert_eq!(
        res.status(),
        StatusCode::NOT_FOUND,
        "an ended silence cannot be ended again"
    );
    let res = test_delete(&app, "/api/silences/999").await;
    assert_eq!(
        res.status(),
        StatusCode::NOT_FOUND,
        "nor can an unknown one"
    );
}
