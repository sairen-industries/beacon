//! A loopback HTTP server for tests: canned raw responses, counted requests.
//!
//! Rationale: the scraper's sharing, its body cap and its reading of bad
//! replies must be tested against real sockets, never the network. Gated
//! behind `test-util`, like `beacon_core::testing`, so it never ships.
//!
//! `respond` runs on a blocking thread, so a test may sleep inside it to
//! stand for a slow exporter without stalling the runtime.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub struct TestServer {
    addr: SocketAddr,
    requests: Arc<AtomicUsize>,
    accept: Mutex<Option<JoinHandle<()>>>,
}

impl TestServer {
    /// Serve `respond(path)` (a complete raw HTTP/1.1 response) to every
    /// request on 127.0.0.1, on an OS-chosen port.
    pub async fn start(respond: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(AtomicUsize::new(0));
        let respond = Arc::new(respond);
        let counter = requests.clone();
        let accept = tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let respond = respond.clone();
                let counter = counter.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    let mut buf = [0u8; 1024];
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") && head.len() < 16 * 1024 {
                        match socket.read(&mut buf).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => head.extend_from_slice(&buf[..n]),
                        }
                    }
                    counter.fetch_add(1, Ordering::SeqCst);
                    let text = String::from_utf8_lossy(&head);
                    let path = text.split_whitespace().nth(1).unwrap_or("/").to_string();
                    let Ok(reply) = tokio::task::spawn_blocking(move || respond(&path)).await
                    else {
                        return;
                    };
                    let _ = socket.write_all(&reply).await;
                    let _ = socket.shutdown().await;
                });
            }
        });
        Self {
            addr,
            requests,
            accept: Mutex::new(Some(accept)),
        }
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> url::Url {
        format!("http://{}{}", self.addr, path).parse().unwrap()
    }

    /// Requests served so far.
    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    /// Stop listening: once this returns, the port refuses connections.
    pub async fn stop(&self) {
        let accept = self.accept.lock().unwrap().take();
        if let Some(accept) = accept {
            accept.abort();
            // Awaited so the listener is closed before the caller goes on.
            let _ = accept.await;
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(accept) = self.accept.lock().unwrap().take() {
            accept.abort();
        }
    }
}

/// The reason phrase for the statuses tests use.
fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

/// A complete response: `status`, extra `headers` (each "Name: value"), `body`.
pub fn response(status: u16, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        reason(status),
        body.len()
    );
    for h in headers {
        head.push_str(h);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    let mut r = head.into_bytes();
    r.extend_from_slice(body);
    r
}

/// `200 OK` with Prometheus text: `text/plain; version=0.0.4; charset=utf-8`.
pub fn prom(body: &str) -> Vec<u8> {
    response(
        200,
        &["Content-Type: text/plain; version=0.0.4; charset=utf-8"],
        body.as_bytes(),
    )
}

/// `200 OK` with an HTML page, as node_exporter answers `/`.
pub fn html(body: &str) -> Vec<u8> {
    response(
        200,
        &["Content-Type: text/html; charset=utf-8"],
        body.as_bytes(),
    )
}

/// A response with `code` and an empty plain-text body.
pub fn status(code: u16) -> Vec<u8> {
    response(code, &["Content-Type: text/plain; charset=utf-8"], b"")
}
