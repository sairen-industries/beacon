//! A heartbeat handed to the example metric is Unmeasured, never Down(Dns).
//!
//! Rationale: `applies_to` excludes a heartbeat, so the scheduler never
//! probes one with this metric. If the wiring were ever wrong, though, a
//! heartbeat has no host to resolve, and reporting that as `Down(Dns)` would
//! show BEACON's own fault as the customer's DNS outage. The network plugin
//! reports the same miswire as Unmeasured (`ping.rs`, `port.rs`), and the
//! template is what new plugins copy, so it must model the same pattern.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{Address, HeartbeatToken, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_template::metrics::example::ExampleMetric;

fn heartbeat_target() -> Target {
    Target {
        id: TargetId("t".into()),
        name: "t".into(),
        address: Address::Heartbeat {
            token: HeartbeatToken::mint().unwrap(),
        },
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
async fn a_heartbeat_probed_by_the_example_metric_is_unmeasured_not_down() {
    let metric = ExampleMetric::default();
    let target = heartbeat_target();
    assert!(
        !metric.applies_to(&target),
        "applies_to must exclude a heartbeat"
    );

    let measurement = metric.probe(&target).await;
    match &measurement.outcome {
        Outcome::Unmeasured { reason } => assert!(
            reason.contains("applies_to should have excluded this target"),
            "the reason must name the miswire: {reason}"
        ),
        other => panic!("a miswired heartbeat must be Unmeasured, got {other:?}"),
    }
    assert_eq!(measurement.latency, None);
    assert!(measurement.samples.is_empty());
}
