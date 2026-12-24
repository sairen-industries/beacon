//! Each web-vitals metric describes its own alerts in plain words.
//!
//! Rationale (row 5.1): core cannot name a certificate or a header; the
//! metric that raised the alert can.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use beacon_core::domain::{DownReason, Target};
use beacon_core::notify::{AlertChange, AlertFacts, Outage};
use beacon_core::plugin::{Metric, Plugin};
use beacon_core::testing::sample_target; // url https://example.com/health → host example.com

fn metric(id: &str) -> std::sync::Arc<dyn Metric> {
    beacon_plugin_web_vitals::WebVitalsPlugin::new()
        .metrics()
        .into_iter()
        .find(|m| m.id() == id)
        .unwrap()
}

fn facts<'a>(
    change: AlertChange,
    reason: Option<&'a DownReason>,
    samples: &'a [(String, f64)],
    outage: Option<Outage>,
) -> AlertFacts<'a> {
    AlertFacts {
        change,
        reason,
        samples,
        outage,
    }
}

/// `metric(id).describe` for `sample_target()` with no samples and no outage.
fn say(id: &str, change: AlertChange, reason: Option<&DownReason>) -> Option<String> {
    metric(id).describe(&sample_target(), &facts(change, reason, &[], None))
}

fn outage_of(secs: i64) -> Outage {
    let t0 = chrono::Utc::now();
    Outage {
        started_at: t0,
        ended_at: t0 + chrono::Duration::seconds(secs),
        duration: std::time::Duration::from_secs(secs as u64),
    }
}

// ---- tls ----

#[test]
fn tls_expiry_reads_as_an_expiring_certificate() {
    let reason = DownReason::Check("certificate expires in 3 days".into());
    let samples = vec![("days_remaining".to_string(), 3.0)];
    let text = metric("tls").describe(
        &sample_target(),
        &facts(AlertChange::Down, Some(&reason), &samples, None),
    );
    assert_eq!(
        text.as_deref(),
        Some("TLS certificate for example.com: certificate expires in 3 days")
    );
}

#[test]
fn tls_handshake_failure_names_the_handshake() {
    let reason = DownReason::Tls("invalid peer certificate: Expired".into());
    assert_eq!(
        say("tls", AlertChange::Down, Some(&reason)).as_deref(),
        Some("TLS handshake with example.com failed: invalid peer certificate: Expired")
    );
}

#[test]
fn tls_other_failure_reads_as_a_failed_check() {
    let reason = DownReason::ConnectRefused;
    assert_eq!(
        say("tls", AlertChange::Down, Some(&reason)).as_deref(),
        Some("TLS check for example.com failed: connection refused")
    );
}

/// A connection that could not be made is a failed check, not a verdict on
/// a certificate nobody saw.
#[test]
fn tls_connect_failure_reads_as_a_failed_check() {
    let reason = DownReason::Check("could not connect: No route to host".into());
    assert_eq!(
        say("tls", AlertChange::Down, Some(&reason)).as_deref(),
        Some("TLS check for example.com failed: could not connect: No route to host")
    );
}

#[test]
fn tls_recovery_says_the_certificate_is_valid_again() {
    assert_eq!(
        say("tls", AlertChange::Recovered, None).as_deref(),
        Some("TLS certificate for example.com is valid again")
    );
}

#[test]
fn tls_degraded_says_how_many_days_remain() {
    let samples = vec![("days_remaining".to_string(), 12.0)];
    let text = metric("tls").describe(
        &sample_target(),
        &facts(AlertChange::Degraded, None, &samples, None),
    );
    assert_eq!(
        text.as_deref(),
        Some("TLS certificate for example.com expires in 12 days")
    );
}

#[test]
fn tls_degraded_without_days_remaining_leaves_it_to_core() {
    assert_eq!(say("tls", AlertChange::Degraded, None), None);
}

#[test]
fn tls_improved_says_no_longer_close_to_expiry() {
    assert_eq!(
        say("tls", AlertChange::Improved, None).as_deref(),
        Some("TLS certificate for example.com is no longer close to expiry")
    );
}

// ---- uptime ----

#[test]
fn uptime_down_says_the_site_is_not_responding() {
    let reason = DownReason::ConnectRefused;
    assert_eq!(
        say("uptime", AlertChange::Down, Some(&reason)).as_deref(),
        Some("example.com is not responding: connection refused")
    );
}

#[test]
fn uptime_recovery_says_how_long() {
    let t0 = chrono::Utc::now();
    let outage = Outage {
        started_at: t0,
        ended_at: t0 + chrono::Duration::seconds(750),
        duration: std::time::Duration::from_secs(750),
    };
    let text = metric("uptime").describe(
        &sample_target(),
        &facts(AlertChange::Recovered, None, &[], Some(outage)),
    );
    assert_eq!(
        text.as_deref(),
        Some("example.com is back up after 12m 30s")
    );
}

#[test]
fn uptime_recovery_without_an_outage_says_back_up() {
    assert_eq!(
        say("uptime", AlertChange::Recovered, None).as_deref(),
        Some("example.com is back up")
    );
}

#[test]
fn uptime_degraded_says_responding_slowly() {
    assert_eq!(
        say("uptime", AlertChange::Degraded, None).as_deref(),
        Some("example.com is responding slowly")
    );
}

#[test]
fn uptime_improved_says_responding_normally_again() {
    assert_eq!(
        say("uptime", AlertChange::Improved, None).as_deref(),
        Some("example.com is responding normally again")
    );
}

// ---- dns ----

#[test]
fn dns_down_names_dns() {
    let reason = DownReason::Dns;
    assert_eq!(
        say("dns", AlertChange::Down, Some(&reason)).as_deref(),
        Some("DNS for example.com failed: dns resolution failed")
    );
}

#[test]
fn dns_recovery_says_it_resolves_again() {
    assert_eq!(
        say("dns", AlertChange::Recovered, None).as_deref(),
        Some("DNS for example.com resolves again")
    );
}

#[test]
fn dns_degraded_and_improved_leave_it_to_core() {
    assert_eq!(say("dns", AlertChange::Degraded, None), None);
    assert_eq!(say("dns", AlertChange::Improved, None), None);
}

// ---- headers ----

#[test]
fn headers_down_names_the_security_headers() {
    let reason = DownReason::Check("missing strict-transport-security".into());
    assert_eq!(
        say("headers", AlertChange::Down, Some(&reason)).as_deref(),
        Some("Security headers for example.com: missing strict-transport-security")
    );
}

#[test]
fn headers_recovery_says_back_above_the_floor() {
    assert_eq!(
        say("headers", AlertChange::Recovered, None).as_deref(),
        Some("Security headers for example.com are back above the floor")
    );
}

#[test]
fn headers_degraded_says_a_required_check_is_missing() {
    assert_eq!(
        say("headers", AlertChange::Degraded, None).as_deref(),
        Some("Security headers for example.com are missing a required check")
    );
}

#[test]
fn headers_improved_says_they_pass_again() {
    assert_eq!(
        say("headers", AlertChange::Improved, None).as_deref(),
        Some("Security headers for example.com pass again")
    );
}

// ---- perf ----

#[test]
fn perf_down_says_too_slow() {
    let reason = DownReason::ResponseTimeout;
    assert_eq!(
        say("perf", AlertChange::Down, Some(&reason)).as_deref(),
        Some("example.com is too slow: response timed out")
    );
}

#[test]
fn perf_recovery_says_responding_in_time_again() {
    assert_eq!(
        say("perf", AlertChange::Recovered, None).as_deref(),
        Some("example.com is responding in time again")
    );
}

#[test]
fn perf_degraded_says_slower_than_its_budget() {
    assert_eq!(
        say("perf", AlertChange::Degraded, None).as_deref(),
        Some("example.com is slower than its budget")
    );
}

#[test]
fn perf_improved_says_back_within_its_budget() {
    assert_eq!(
        say("perf", AlertChange::Improved, None).as_deref(),
        Some("example.com is back within its budget")
    );
}

// ---- host ----

#[test]
fn the_host_comes_from_the_url_not_the_target_name() {
    let mut target: Target = sample_target();
    target.name = "shop".into();
    target.address =
        beacon_core::domain::Address::Url("https://shop.example.com/".parse().unwrap());
    let reason = DownReason::Check("certificate expires in 3 days".into());
    let text = metric("tls").describe(&target, &facts(AlertChange::Down, Some(&reason), &[], None));
    assert_eq!(
        text.as_deref(),
        Some("TLS certificate for shop.example.com: certificate expires in 3 days")
    );
}

#[test]
fn a_url_without_a_host_is_named_by_the_target_name() {
    let mut target: Target = sample_target();
    target.name = "shop".into();
    target.address = beacon_core::domain::Address::Url("data:,x".parse().unwrap());
    assert_eq!(target.url().unwrap().host_str(), None);
    let text = metric("uptime").describe(&target, &facts(AlertChange::Down, None, &[], None));
    assert_eq!(text.as_deref(), Some("shop is not responding"));
}

#[test]
fn multi_service_host_with_port_includes_target_name_and_port() {
    let mut target: Target = sample_target();
    target.name = "demo-app".into();
    target.address =
        beacon_core::domain::Address::Url("http://192.0.2.10:8082/".parse().unwrap());
    let reason = DownReason::ConnectRefused;
    let text =
        metric("uptime").describe(&target, &facts(AlertChange::Down, Some(&reason), &[], None));
    assert_eq!(
        text.as_deref(),
        Some("demo-app (192.0.2.10:8082) is not responding: connection refused")
    );
}

#[test]
fn ip_target_on_default_port_includes_target_name() {
    let mut target: Target = sample_target();
    target.name = "test-web".into();
    target.address = beacon_core::domain::Address::Url("http://192.0.2.10/".parse().unwrap());
    let reason = DownReason::ConnectRefused;
    let text =
        metric("uptime").describe(&target, &facts(AlertChange::Down, Some(&reason), &[], None));
    assert_eq!(
        text.as_deref(),
        Some("test-web (192.0.2.10) is not responding: connection refused")
    );
}

#[test]
fn a_long_outage_reads_in_hours() {
    let text = metric("uptime").describe(
        &sample_target(),
        &facts(AlertChange::Recovered, None, &[], Some(outage_of(3_723))),
    );
    assert_eq!(
        text.as_deref(),
        Some("example.com is back up after 1h 2m 3s")
    );
}

// ---- domain_expiry ----

/// A target at `https://example.test/`, so the headline's domain is its host.
fn example_test() -> Target {
    let mut target: Target = sample_target();
    target.address = beacon_core::domain::Address::Url("https://example.test/".parse().unwrap());
    target
}

#[test]
fn domain_expiry_degraded_says_how_many_days_remain() {
    let samples = vec![("days_remaining".to_string(), 20.0)];
    let text = metric("domain_expiry").describe(
        &example_test(),
        &facts(AlertChange::Degraded, None, &samples, None),
    );
    assert_eq!(
        text.as_deref(),
        Some("Domain example.test expires in 20 days")
    );
}

#[test]
fn domain_expiry_recovery_says_the_registration_is_valid_again() {
    let text = metric("domain_expiry").describe(
        &example_test(),
        &facts(AlertChange::Recovered, None, &[], None),
    );
    assert_eq!(
        text.as_deref(),
        Some("Domain example.test registration is valid again")
    );
}
