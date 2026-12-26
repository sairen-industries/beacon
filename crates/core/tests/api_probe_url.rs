//! `POST /api/targets/probe-url` discovers first-hop redirects without
//! following them or reading response bodies.
//!
//! Rationale: setup-time redirect discovery must stay behind the admin token,
//! reject non-http(s) URLs with `400`, resolve relative Locations, redact
//! credentials, and never leak transport errors.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::targets::UrlProbeResponse;
use beacon_core::api::test_support::test_router_with;
use beacon_core::testing::FakeStore;
use http_body_util::BodyExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tower::ServiceExt;

fn app(token: Option<&str>) -> axum::Router {
    test_router_with(
        Arc::new(FakeStore::new()),
        vec![],
        vec![],
        token.map(str::to_owned),
    )
}

async fn send(
    app: &axum::Router,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method("POST").uri(path);
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(body) => {
            req = req.header("content-type", "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

#[derive(serde::Deserialize)]
struct ProbeJson {
    status: Option<u16>,
    redirected: bool,
    location: Option<String>,
    scheme_upgrade: bool,
}

async fn probe(app: &axum::Router, url: &str) -> UrlProbeResponse {
    let body = serde_json::json!({ "url": url }).to_string();
    let (status, text) = send(
        app,
        "/api/targets/probe-url",
        Some(&body),
        Some("admin-secret"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{url}: {text}");
    let parsed: ProbeJson = serde_json::from_str(&text).unwrap();
    UrlProbeResponse {
        status: parsed.status,
        redirected: parsed.redirected,
        location: parsed.location,
        scheme_upgrade: parsed.scheme_upgrade,
    }
}

/// Start a one-shot HTTP server on an ephemeral loopback port.
async fn mock_server(status_line: &str, location: Option<&str>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let location_line = location
        .map(|loc| format!("Location: {loc}\r\n"))
        .unwrap_or_default();
    let response = format!(
        "HTTP/1.1 {status_line}\r\n{location_line}Content-Length: 0\r\nConnection: close\r\n\r\n"
    );
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 1024];
            let _ = socket.read(&mut buf).await;
            let _ = socket.write_all(response.as_bytes()).await;
            let _ = socket.shutdown().await;
        }
    });
    port
}

fn unused_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

#[tokio::test]
async fn redirects_to_absolute_and_relative_locations() {
    let app = app(Some("admin-secret"));

    let port = mock_server("301 Moved Permanently", Some("https://www.example.com/")).await;
    let response = probe(&app, &format!("http://127.0.0.1:{port}/")).await;
    assert_eq!(
        response,
        UrlProbeResponse {
            status: Some(301),
            redirected: true,
            location: Some("https://www.example.com/".into()),
            scheme_upgrade: true,
        }
    );

    let port = mock_server("302 Found", Some("/app/")).await;
    let response = probe(&app, &format!("http://127.0.0.1:{port}/")).await;
    assert_eq!(
        response,
        UrlProbeResponse {
            status: Some(302),
            redirected: true,
            location: Some(format!("http://127.0.0.1:{port}/app/")),
            scheme_upgrade: false,
        }
    );
}

#[tokio::test]
async fn redirect_to_https_sets_scheme_upgrade_and_redacts_userinfo() {
    let app = app(Some("admin-secret"));
    let port = mock_server(
        "308 Permanent Redirect",
        Some("https://user:secret@example.com/login?next=/"),
    )
    .await;
    let response = probe(&app, &format!("http://127.0.0.1:{port}/")).await;
    assert_eq!(response.status, Some(308));
    assert!(response.redirected);
    assert!(response.scheme_upgrade);
    assert_eq!(
        response.location.as_deref(),
        Some("https://example.com/login?next=/")
    );
}

#[tokio::test]
async fn ok_response_is_not_a_redirect() {
    let app = app(Some("admin-secret"));
    let port = mock_server("200 OK", None).await;
    let response = probe(&app, &format!("http://127.0.0.1:{port}/")).await;
    assert_eq!(
        response,
        UrlProbeResponse {
            status: Some(200),
            redirected: false,
            location: None,
            scheme_upgrade: false,
        }
    );
}

#[tokio::test]
async fn unreachable_port_is_a_200_with_no_status() {
    let app = app(Some("admin-secret"));
    let response = probe(&app, &format!("http://127.0.0.1:{}/", unused_port())).await;
    assert_eq!(
        response,
        UrlProbeResponse {
            status: None,
            redirected: false,
            location: None,
            scheme_upgrade: false,
        }
    );
}

#[tokio::test]
async fn rejects_invalid_urls_with_400() {
    let app = app(Some("admin-secret"));
    for url in [
        "",
        "   ",
        "not a url",
        "file:///etc/passwd",
        "ftp://example.com/file",
        "http://",
        "https://example.com/\n",
    ] {
        let body = serde_json::json!({ "url": url }).to_string();
        let (status, message) = send(
            &app,
            "/api/targets/probe-url",
            Some(&body),
            Some("admin-secret"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "url {url:?}: {message}");
    }
}

#[tokio::test]
async fn rejects_unauthenticated_and_display_tokens() {
    let app = app(Some("admin-secret"));
    let body = r#"{"url":"https://example.com/"}"#;
    let (status, _) = send(&app, "/api/targets/probe-url", Some(body), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = send(&app, "/api/targets/probe-url", Some(body), Some("wrong")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}
