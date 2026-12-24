//! `tls` and the measured fetch behind `perf`, `headers` and `content` try
//! every address a name resolves to, not only the first.
//!
//! Rationale: a name that resolves to an address BEACON cannot reach (an
//! IPv6 address in a container with no IPv6 route) before one it can was
//! read as the site being down. `localhost` is the one name every machine
//! resolves, usually to two addresses (`::1` and `127.0.0.1`), so a
//! listener on only the second proves the probe reached it. Where
//! `localhost` gives fewer than two usable addresses, each test says so
//! and passes without asserting.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::IpAddr;
use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::fetch::fetch;
use beacon_plugin_web_vitals::metrics::tls::TlsMetric;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn target(url: &str) -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(60),
        timeout: Duration::from_secs(5),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(300),
        remind_every: None,
        settings: Default::default(),
        scope: Default::default(),
    }
}

/// A listener on `localhost`'s second distinct address, in resolver
/// order, or `None` when there is no second address or it cannot be bound.
async fn listener_on_second_address() -> Option<TcpListener> {
    let mut ips: Vec<IpAddr> = Vec::new();
    for addr in tokio::net::lookup_host(("localhost", 0)).await.ok()? {
        if !ips.contains(&addr.ip()) {
            ips.push(addr.ip());
        }
    }
    let (first, second) = (*ips.first()?, *ips.get(1)?);
    let listener = TcpListener::bind((second, 0)).await.ok()?;
    eprintln!("localhost resolves to {first} then {second}; listening on {second}");
    Some(listener)
}

const SKIPPED: &str = "skipped: localhost has no second usable address";

#[tokio::test]
async fn the_fetch_reaches_a_site_on_its_second_address() {
    let Some(listener) = listener_on_second_address().await else {
        eprintln!("{SKIPPED}");
        return;
    };
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let mut seen = Vec::new();
                while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                    match socket.read(&mut buf).await {
                        Ok(0) | Err(_) => return,
                        Ok(n) => seen.extend_from_slice(&buf[..n]),
                    }
                }
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            });
        }
    });

    let url = format!("http://localhost:{port}/").parse().unwrap();
    let got = fetch(&url, Duration::from_secs(5), 0).await;

    let report = got.expect("the fetch reaches the site on localhost's second address");
    assert_eq!(report.status, 200);
}

#[tokio::test]
async fn tls_reaches_the_handshake_on_the_second_address() {
    let Some(listener) = listener_on_second_address().await else {
        eprintln!("{SKIPPED}");
        return;
    };
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            drop(socket);
        }
    });

    let got = TlsMetric::default()
        .probe(&target(&format!("https://localhost:{port}/")))
        .await;

    // The connect succeeded, so what failed is the handshake.
    match got.outcome {
        Outcome::Down {
            reason: DownReason::Tls(_),
        } => {}
        other => panic!("expected Down(Tls) from the second address, got {other:?}"),
    }
}
