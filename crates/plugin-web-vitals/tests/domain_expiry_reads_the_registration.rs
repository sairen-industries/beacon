//! domain_expiry reads the registration's expiry over RDAP, warns before it
//! lapses, keeps a TLD without RDAP quiet, and reports a third party's
//! failure as unmeasured, never as the customer's outage.
//!
//! The fake plays IANA and the registry on loopback; the metric never
//! contacts the target itself, so the target URLs need not resolve.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};

use beacon_core::domain::{DownReason, Outcome, Target};
use beacon_core::plugin::{Measurement, Metric};
use beacon_plugin_web_vitals::metrics::domain_expiry::DomainExpiryMetric;
use beacon_plugin_web_vitals::test_server::{json, TestServer};
use chrono::{SecondsFormat, Utc};

/// A bootstrap file mapping `test` and `uk` to `base`.
fn bootstrap(base: &str) -> String {
    format!(r#"{{"version":"1.0","services":[[["test","uk"],["{base}"]]]}}"#)
}

/// A domain object for `name`, with an `expiration` event `days` (and
/// twelve hours, so a slow test still reads whole days) from now.
fn registration(name: &str, days: Option<i64>) -> Vec<u8> {
    let expiry = days
        .map(|d| {
            let at = Utc::now() + chrono::Duration::days(d) + chrono::Duration::hours(12);
            format!(
                r#",{{"eventAction":"expiration","eventDate":"{}"}}"#,
                at.to_rfc3339_opts(SecondsFormat::Secs, true)
            )
        })
        .unwrap_or_default();
    json(
        200,
        &format!(
            r#"{{"objectClassName":"domain","ldhName":"{name}","events":[{{"eventAction":"registration","eventDate":"2001-01-01T00:00:00Z"}}{expiry}]}}"#
        ),
    )
}

/// One loopback server playing IANA (`/dns.json`) and a registry
/// (`/rdap/domain/<name>`). Names not answered are 404.
struct Fake {
    server: TestServer,
    routes: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

impl Fake {
    async fn start() -> Self {
        let routes: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
        let base: Arc<OnceLock<String>> = Arc::default();
        let (r, b) = (routes.clone(), base.clone());
        let server = TestServer::start(move |path| {
            if path == "/dns.json" {
                return json(200, &bootstrap(b.get().unwrap()));
            }
            r.lock()
                .unwrap()
                .get(path)
                .cloned()
                .unwrap_or_else(|| json(404, r#"{"errorCode":404}"#))
        })
        .await;
        base.set(server.url("/rdap/").to_string()).unwrap();
        Self { server, routes }
    }

    fn metric(&self) -> DomainExpiryMetric {
        DomainExpiryMetric::new(self.server.url("/dns.json"))
    }

    fn answer(&self, name: &str, response: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .insert(format!("/rdap/domain/{name}"), response);
    }

    /// The registry paths asked so far, bootstrap fetches left out.
    fn asked(&self) -> Vec<String> {
        self.server
            .paths()
            .into_iter()
            .filter(|p| p != "/dns.json")
            .collect()
    }
}

fn asked(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| format!("/rdap/domain/{n}")).collect()
}

/// `sample_target` at `url`, with `[target.settings.web-vitals.domain_expiry]`
/// parsed from `block` (TOML) when given.
fn target(url: &str, block: Option<&str>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.address = beacon_core::domain::Address::Url(url.parse().unwrap());
    if let Some(block) = block {
        t.settings.insert(
            "web-vitals".to_string(),
            BTreeMap::from([("domain_expiry".to_string(), toml::from_str(block).unwrap())]),
        );
    }
    t
}

fn days_remaining(m: &Measurement) -> Option<f64> {
    m.samples
        .iter()
        .find(|(k, _)| k == "days_remaining")
        .map(|(_, v)| *v)
}

fn reason(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Unmeasured { reason } | Outcome::Skipped { reason } => reason.clone(),
        other => panic!("expected Unmeasured or Skipped, got {other:?}"),
    }
}

#[tokio::test]
async fn an_expiry_inside_warn_days_is_degraded_and_far_off_is_up() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(20)));
    fake.answer("far.test", registration("far.test", Some(200)));
    let m = fake.metric();

    let near = m.probe(&target("https://shop.example.test/", None)).await;
    assert_eq!(
        near.outcome,
        Outcome::Degraded {
            status: 0,
            reason: Some("domain example.test expires in 20 days".to_string())
        }
    );
    assert_eq!(days_remaining(&near), Some(20.0));
    assert_eq!(near.latency, None);

    let far = m.probe(&target("https://far.test/", None)).await;
    assert_eq!(far.outcome, Outcome::Up { status: 0 });
    assert_eq!(days_remaining(&far), Some(200.0));
}

/// Spec §3: a TLD with no RDAP service, or a registry that publishes no
/// expiry, has nothing to measure. Skipped, so it never alerts.
#[tokio::test]
async fn no_service_and_no_expiry_event_are_skipped() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", None));
    let m = fake.metric();

    let de = m.probe(&target("https://www.example.de/", None)).await;
    assert_eq!(
        de.outcome,
        Outcome::Skipped {
            reason: "no RDAP service for .de".into()
        }
    );
    assert_eq!(days_remaining(&de), None);

    let silent = m.probe(&target("https://example.test/", None)).await;
    assert_eq!(
        silent.outcome,
        Outcome::Skipped {
            reason: "the registry does not publish an expiry date".into()
        }
    );
}

/// A registry's 500 is a third party's failure, not the customer's outage.
#[tokio::test]
async fn a_registry_failure_is_unmeasured() {
    let fake = Fake::start().await;
    fake.answer("shop.example.test", json(500, r#"{"errorCode":500}"#));
    let m = fake.metric();

    let failed = m.probe(&target("https://shop.example.test/", None)).await;
    let why = reason(&failed.outcome);
    assert!(
        matches!(failed.outcome, Outcome::Unmeasured { .. }),
        "{:?}",
        failed.outcome
    );
    assert!(why.starts_with("RDAP lookup failed"), "{why}");
    assert!(!why.contains("http"), "a reason never carries a URL: {why}");
}

/// A walk that finds nothing is not proof the domain is unregistered.
#[tokio::test]
async fn a_walk_that_finds_nothing_is_unmeasured_with_the_hint() {
    let fake = Fake::start().await;
    let m = fake.metric();

    let lost = m.probe(&target("https://www.nowhere.test/", None)).await;
    assert_eq!(
        lost.outcome,
        Outcome::Unmeasured {
            reason:
                "no RDAP registration found for www.nowhere.test; set domain to the registered name"
                    .into()
        }
    );
}

/// The operator named the domain, so a 404 for it is a real finding.
#[tokio::test]
async fn a_named_domain_the_registry_does_not_know_is_down() {
    let fake = Fake::start().await;
    let m = fake.metric();

    let gone = m
        .probe(&target(
            "https://shop.example.test/",
            Some("domain = \"example.test\""),
        ))
        .await;
    assert_eq!(
        gone.outcome,
        Outcome::Down {
            reason: DownReason::Check("domain example.test has no registration".into())
        }
    );
    assert_eq!(fake.asked(), asked(&["example.test"]));
}

#[tokio::test]
async fn forget_then_probe_walks_again() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(200)));
    let m = fake.metric();
    let t = target("https://shop.example.test/", None);

    assert_eq!(m.probe(&t).await.outcome, Outcome::Up { status: 0 });
    assert_eq!(m.probe(&t).await.outcome, Outcome::Up { status: 0 });
    m.forget(&t.id);
    assert_eq!(m.probe(&t).await.outcome, Outcome::Up { status: 0 });

    assert_eq!(
        fake.asked(),
        asked(&[
            "shop.example.test",
            "example.test",
            "example.test",
            "shop.example.test",
            "example.test",
        ])
    );
}
