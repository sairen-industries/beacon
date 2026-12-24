//! Mandatory test 3: failure classification driven against **real**
//! failures -- a closed port, an unresolvable host -- not mocks.
//!
//! Rationale: v0's HTTP collector passed every unit test while reporting DNS
//! failures as timeouts, telling customers the wrong layer had failed (see
//! `docs/adding-a-collector.md`). Both cases below need no outbound network
//! egress, so unlike `crates/plugin-web-vitals/tests/tls_classifies_real_certificates.rs`
//! (which needs a real TLS endpoint and is `#[ignore]`d) these run in every
//! `cargo test` -- a closed local port and an RFC 2606 reserved TLD are both
//! deterministic without leaving the machine. If your real plugin's
//! classification needs actual network egress to prove (an expired cert, a
//! specific upstream error), mark that test `#[ignore]` and see
//! `docs/adding-a-collector.md`'s note: it must still be run, in CI, not
//! skipped because it needs egress -- that is exactly the coverage that
//! caught the v0 bug.
//!
//! This file re-proves, at the integration-test layer, what
//! `src/metrics/example.rs`'s unit tests already cover for `resolve`/
//! `connect` directly -- kept here too because the checklist in `README.md`
//! asks for this as one of the five tests every copied plugin must have in
//! `tests/`, not buried in `src/`.

#![allow(clippy::unwrap_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::plugin::Metric;
use beacon_plugin_template::metrics::example::ExampleMetric;

fn target_with_url(url: &str) -> Target {
    Target {
        id: beacon_core::domain::TargetId("t".into()),
        name: "t".into(),
        address: beacon_core::domain::Address::Url(url.parse().unwrap()),
        interval: Duration::from_secs(30),
        timeout: Duration::from_secs(2),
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
async fn a_closed_port_is_reported_as_refused_not_a_generic_down() {
    // Bind then immediately drop a listener so the OS actively refuses the
    // next connection -- a real failure, not a simulated one.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let port = addr.port();
    drop(listener);

    let mut target = target_with_url("https://127.0.0.1/");
    let mut settings = std::collections::BTreeMap::new();
    let mut metric_settings = std::collections::BTreeMap::new();
    metric_settings.insert(
        "example".to_string(),
        toml::Value::try_from(std::collections::BTreeMap::from([(
            "port".to_string(),
            port as i64,
        )]))
        .unwrap(),
    );
    settings.insert("template".to_string(), metric_settings);
    target.settings = settings;

    let metric = ExampleMetric::default();
    let result = metric.probe(&target).await;

    match result.outcome {
        Outcome::Down {
            reason: DownReason::ConnectRefused,
        } => {}
        other => panic!("expected DownReason::ConnectRefused for a closed port, got {other:?}"),
    }
}

#[tokio::test]
async fn an_unresolvable_host_is_reported_as_dns_not_a_generic_down() {
    // A TLD reserved by RFC 2606, guaranteed never to resolve -- a real DNS
    // failure without needing outbound network egress.
    let target = target_with_url("https://definitely-not-a-real-host.invalid/");

    let metric = ExampleMetric::default();
    let result = metric.probe(&target).await;

    match result.outcome {
        Outcome::Down {
            reason: DownReason::Dns,
        } => {}
        other => panic!("expected DownReason::Dns for an unresolvable host, got {other:?}"),
    }
}
