//! TLS classification against real endpoints, not mocks.
//!
//! Rationale: v0's HTTP collector passed every unit test while silently
//! reporting DNS failures and refused connections as generic timeouts — it
//! told the customer the wrong layer had failed. Only real failures caught it.
//!
//! These tests need outbound network. They are `#[ignore]` by default so CI
//! without egress stays green; run with `--ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::tls::TlsMetric;

fn target(url: &str) -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(60),
        timeout: Duration::from_secs(10),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(300),
        remind_every: None,
        settings: Default::default(),
        scope: Default::default(),
    }
}

#[tokio::test]
#[ignore = "needs outbound network"]
async fn a_valid_certificate_reports_up_with_days_remaining() {
    let metric = TlsMetric::default();
    let result = metric.probe(&target("https://example.com")).await;

    assert!(
        matches!(result.outcome, Outcome::Up { .. }),
        "got {:?}",
        result.outcome
    );
    let days = result
        .samples
        .iter()
        .find(|(n, _)| n == "days_remaining")
        .map(|(_, v)| *v)
        .expect("days_remaining emitted");
    assert!(
        days > 0.0,
        "a valid cert must have positive days remaining, got {days}"
    );
}

/// How many times the expired-certificate probe is made while the site
/// keeps resetting the connection before it has sent a certificate.
const TRIES_PAST_A_RESET: usize = 6;

/// Whether the server reset the connection during the handshake. No
/// certificate was received, so there was nothing to classify.
fn reset_before_a_certificate(outcome: &Outcome) -> bool {
    matches!(
        outcome,
        Outcome::Down { reason: DownReason::Tls(msg) }
            if msg.to_lowercase().contains("connection reset")
    )
}

/// `expired.badssl.com` sometimes resets the connection straight after the
/// ClientHello, before it sends any certificate. Measured on 2026-11-12: 6
/// of 40 handshakes with rustls' default key exchange (the hybrid
/// X25519MLKEM768 share, which makes the ClientHello span two TCP
/// segments), 0 of 40 interleaved ones with the classical groups only, 0 of
/// 50 with curl; on every reset the certificate verifier was never called.
/// The probe reports that truthfully as a reset. It says nothing about how
/// an expired certificate is classified, so the probe is made again, a few
/// times, until the site sends its certificate. The assertion on what that
/// certificate is classified as is unchanged.
#[tokio::test]
#[ignore = "needs outbound network"]
async fn an_expired_certificate_is_down_for_the_right_reason() {
    let metric = TlsMetric::default();
    let site = target("https://expired.badssl.com");
    let mut result = metric.probe(&site).await;
    for _ in 1..TRIES_PAST_A_RESET {
        if !reset_before_a_certificate(&result.outcome) {
            break;
        }
        result = metric.probe(&site).await;
    }

    match result.outcome {
        Outcome::Down {
            reason: DownReason::Tls(msg),
        } => {
            assert!(
                msg.to_lowercase().contains("expired"),
                "the reason must name expiry so the alert is actionable, got: {msg}"
            );
        }
        other => panic!("expected a TLS down reason, got {other:?}"),
    }
}

#[tokio::test]
#[ignore = "needs outbound network"]
async fn an_unresolvable_host_is_dns_not_a_timeout() {
    let metric = TlsMetric::default();
    let result = metric.probe(&target("https://no-such-host.invalid")).await;

    assert!(
        matches!(
            result.outcome,
            Outcome::Down {
                reason: DownReason::Dns
            }
        ),
        "an unresolvable host must classify as Dns, not a generic timeout; got {:?}",
        result.outcome
    );
}

#[tokio::test]
#[ignore = "needs outbound network"]
async fn a_refused_connection_is_not_a_timeout() {
    // Port 1 on localhost: nothing listens, so the OS refuses immediately.
    let metric = TlsMetric::default();
    let result = metric.probe(&target("https://127.0.0.1:1")).await;

    assert!(
        matches!(
            result.outcome,
            Outcome::Down {
                reason: DownReason::ConnectRefused
            }
        ),
        "a refused connection must not be reported as a timeout; got {:?}",
        result.outcome
    );
}
