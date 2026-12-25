//! `POST /api/targets/probe-exporter` detects `node_exporter` on `:9100`
//! and `windows_exporter` on `:9182` without accepting arbitrary URLs.
//!
//! Rationale: the endpoint makes BEACON issue HTTP requests to an operator
//! supplied host, so it must stay behind the admin token, reject anything
//! that is not a bare hostname/IP, probe only two fixed ports with no
//! redirects, and never leak transport errors.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use beacon_core::api::targets::{
    probe_exporter_on_ports, DetectedExporterPlatform, ExporterProbeResponse,
};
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
    method: &str,
    path: &str,
    body: Option<&str>,
    token: Option<&str>,
) -> (StatusCode, String) {
    let mut req = Request::builder().method(method).uri(path);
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

/// Start a one-shot HTTP server on an ephemeral loopback port.
async fn mock_server(status_line: &str, content_type: &str, body: &str) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let response = format!(
        "HTTP/1.1 {status_line}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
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

/// A loopback port with nothing listening on it.
fn unused_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn assert_not_found(response: &ExporterProbeResponse) {
    assert_eq!(
        response,
        &ExporterProbeResponse {
            found: false,
            url: None,
            platform: None,
            has_services: false,
        }
    );
}

#[tokio::test]
async fn rejects_unauthenticated_and_display_tokens() {
    let app = app(Some("admin-secret"));
    let body = r#"{"host":"127.0.0.1"}"#;

    let (status, _) = send(
        &app,
        "POST",
        "/api/targets/probe-exporter",
        Some(body),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, _) = send(
        &app,
        "POST",
        "/api/targets/probe-exporter",
        Some(body),
        Some("wrong-token"),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn rejects_malformed_hosts_with_400() {
    let app = app(Some("admin-secret"));
    for host in [
        "",
        "   ",
        "http://evil/path",
        "foo@bar",
        "a b",
        "host/path",
        "host?query=1",
        "host#fragment",
        "host:9100",
        "[::1]:9100",
        "host\nname",
    ] {
        let body = serde_json::json!({ "host": host }).to_string();
        let (status, message) = send(
            &app,
            "POST",
            "/api/targets/probe-exporter",
            Some(&body),
            Some("admin-secret"),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "host {host:?}: {message}");
    }
}

#[tokio::test]
async fn detects_node_exporter_with_and_without_systemd() {
    let node_port = mock_server(
        "200 OK",
        "text/plain",
        "node_cpu_seconds_total{cpu=\"0\"} 1\nnode_systemd_unit_state{name=\"x\"} 1\n",
    )
    .await;
    let windows_port = unused_port();
    let response = probe_exporter_on_ports("127.0.0.1", node_port, windows_port).await;
    assert_eq!(
        response,
        ExporterProbeResponse {
            found: true,
            url: Some(format!("http://127.0.0.1:{node_port}/metrics")),
            platform: Some(DetectedExporterPlatform::NodeExporter),
            has_services: true,
        }
    );

    let node_port = mock_server("200 OK", "text/plain", "node_memory_MemTotal_bytes 1\n").await;
    let response = probe_exporter_on_ports("127.0.0.1", node_port, unused_port()).await;
    assert_eq!(
        response,
        ExporterProbeResponse {
            found: true,
            url: Some(format!("http://127.0.0.1:{node_port}/metrics")),
            platform: Some(DetectedExporterPlatform::NodeExporter),
            has_services: false,
        }
    );
}

#[tokio::test]
async fn detects_windows_exporter_with_and_without_service_collector() {
    let windows_port = mock_server(
        "200 OK",
        "text/plain",
        "windows_cpu_time_total 1\nwindows_service_state{name=\"x\"} 1\n",
    )
    .await;
    let response = probe_exporter_on_ports("127.0.0.1", unused_port(), windows_port).await;
    assert_eq!(
        response,
        ExporterProbeResponse {
            found: true,
            url: Some(format!("http://127.0.0.1:{windows_port}/metrics")),
            platform: Some(DetectedExporterPlatform::WindowsExporter),
            has_services: true,
        }
    );

    let windows_port = mock_server(
        "200 OK",
        "text/plain",
        "windows_logical_disk_size_bytes 1\n",
    )
    .await;
    let response = probe_exporter_on_ports("127.0.0.1", unused_port(), windows_port).await;
    assert_eq!(
        response,
        ExporterProbeResponse {
            found: true,
            url: Some(format!("http://127.0.0.1:{windows_port}/metrics")),
            platform: Some(DetectedExporterPlatform::WindowsExporter),
            has_services: false,
        }
    );
}

#[tokio::test]
async fn prefers_node_exporter_when_both_answer() {
    let node_port = mock_server("200 OK", "text/plain", "node_cpu_seconds_total 1\n").await;
    let windows_port = mock_server("200 OK", "text/plain", "windows_cpu_time_total 1\n").await;
    let response = probe_exporter_on_ports("127.0.0.1", node_port, windows_port).await;
    assert_eq!(
        response.platform,
        Some(DetectedExporterPlatform::NodeExporter)
    );
    assert_eq!(
        response.url,
        Some(format!("http://127.0.0.1:{node_port}/metrics"))
    );
}

#[tokio::test]
async fn refuses_redirects_and_non_prometheus_html() {
    let redirect_port = mock_server("302 Found", "text/html", "<html>redirect</html>").await;
    let response = probe_exporter_on_ports("127.0.0.1", redirect_port, unused_port()).await;
    assert_not_found(&response);

    let html_port = mock_server(
        "200 OK",
        "text/html",
        "<html><body>node_exporter landing page</body></html>",
    )
    .await;
    let response = probe_exporter_on_ports("127.0.0.1", html_port, unused_port()).await;
    assert_not_found(&response);
}

#[tokio::test]
async fn returns_not_found_quickly_when_nothing_listens() {
    let started = Instant::now();
    let response = probe_exporter_on_ports("127.0.0.1", unused_port(), unused_port()).await;
    assert_not_found(&response);
    assert!(
        started.elapsed() < Duration::from_millis(1500),
        "probe took {:?}",
        started.elapsed()
    );
}
