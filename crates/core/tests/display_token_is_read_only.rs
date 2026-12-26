//! `BEACON_DISPLAY_TOKEN` unlocks strictly the read-only GET endpoints used by
//! the `#/display` wall screen and denies settings, target configs (which
//! carry heartbeat tokens/URLs), `/metrics`, unmatched paths, and all writes.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::test_support::test_router_with_display_token;
use beacon_core::testing::{sample_target, FakeStore, StubPlugin};
use tower::ServiceExt;

fn app(api_token: &str, display_token: Option<&str>) -> axum::Router {
    test_router_with_display_token(
        Arc::new(FakeStore::new()),
        vec![sample_target()],
        vec![Arc::new(StubPlugin)],
        Some(api_token.to_owned()),
        display_token.map(str::to_owned),
    )
}

async fn send(app: &axum::Router, method: &str, path: &str, token: Option<&str>) -> StatusCode {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    if matches!(method, "POST" | "PUT") {
        req = req.header("content-type", "application/json");
    }
    let body = if matches!(method, "POST" | "PUT") {
        Body::from("{}")
    } else {
        Body::empty()
    };
    app.clone()
        .oneshot(req.body(body).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn display_token_unlocks_every_allowed_read_path() {
    let target = sample_target();
    let id = target.id.0.as_str();
    let app = app("admin-secret", Some("display-secret"));

    for path in [
        "/api/status",
        "/api/incidents",
        "/api/incidents?range=7d",
        "/api/timeline",
        "/api/timeline?range=24h",
        "/api/uptime",
        "/api/silences",
        &format!(
            "/api/targets/{id}/series?plugin=web-vitals&metric=uptime&sample=latency_ms&range=24h"
        ),
        &format!("/api/targets/{id}/uptime"),
    ] {
        let status = send(&app, "GET", path, Some("display-secret")).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "GET {path} with BEACON_DISPLAY_TOKEN should return 200"
        );
    }
}

#[tokio::test]
async fn display_token_is_denied_on_sensitive_reads_metrics_and_writes() {
    let target = sample_target();
    let id = target.id.0.as_str();
    let app = app("admin-secret", Some("display-secret"));

    let denied = [
        ("GET", "/api/settings".to_owned()),
        ("PUT", "/api/settings".to_owned()),
        ("GET", format!("/api/targets/{id}/config")),
        ("GET", "/metrics".to_owned()),
        ("POST", "/api/targets".to_owned()),
        ("POST", "/api/targets/probe-exporter".to_owned()),
        ("POST", "/api/targets/probe-url".to_owned()),
        ("PUT", format!("/api/targets/{id}")),
        ("DELETE", format!("/api/targets/{id}")),
        ("POST", "/api/incidents/answer".to_owned()),
        ("POST", "/api/silences".to_owned()),
        ("DELETE", "/api/silences/1".to_owned()),
        ("POST", "/api/notifiers/test".to_owned()),
        ("GET", "/api/reports".to_owned()),
        ("GET", "/api/nope".to_owned()),
        ("GET", format!("/api/targets/{id}/series/extra")),
        ("GET", "/api/targets//series".to_owned()),
    ];

    for (method, path) in &denied {
        let status = send(&app, method, path, Some("display-secret")).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "{method} {path} must be 401 for BEACON_DISPLAY_TOKEN"
        );
    }
}

#[tokio::test]
async fn empty_display_token_unlocks_nothing() {
    let app = app("admin-secret", Some("   "));
    let status = send(&app, "GET", "/api/status", Some("   ")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let status = send(&app, "GET", "/api/status", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
