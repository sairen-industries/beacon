//! Built by the real plugin and scheduled by the real wiring, content
//! judges perf's fetch (no request of its own) and domain_expiry reads the
//! registration through the plugin's RDAP bootstrap; both reach
//! /api/status.
//!
//! Rationale: each metric's unit tests build it by hand. The sharing and
//! the bootstrap are only real if the production plugin hands content the
//! shared Fetcher and domain_expiry the bootstrap it was given. A plugin
//! that built content with its own fetcher would pass every unit test and
//! add a request per cycle to a customer's site; one that ignored the
//! bootstrap would ask IANA from every test and every air-gapped install.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use beacon_core::api::{test_get, test_router_with};
use beacon_core::domain::Target;
use beacon_core::plugin::Plugin;
use beacon_core::store::sqlite::SqliteStore;
use beacon_core::store::Store;
use beacon_daemon::wiring::build_supervisor;
use beacon_plugin_web_vitals::test_server::{json, ok, TestServer};
use beacon_plugin_web_vitals::WebVitalsPlugin;
use chrono::{SecondsFormat, Utc};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

/// Applies `target` through the real wiring, polls /api/status (bounded,
/// 20 ms sleeps) until every metric in `wanted` has been probed, and
/// returns the whole /api/status body.
async fn status_json_once_probed(
    plugin: WebVitalsPlugin,
    target: Target,
    wanted: &[&str],
) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("trace.db")).unwrap());
    let plugins: Vec<Arc<dyn Plugin>> = vec![Arc::new(plugin)];
    let supervisor = build_supervisor(
        Arc::clone(&store),
        vec![],
        plugins.clone(),
        CancellationToken::new(),
    );
    assert!(supervisor
        .apply(vec![target.clone()])
        .await
        .failed
        .is_empty());

    let app = test_router_with(Arc::clone(&store), vec![target], plugins, None);
    let mut status = Value::Null;
    for _ in 0..200 {
        status = test_get(&app, "/api/status").await.json();
        let probed = |m: &str| {
            status[0]["metrics"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["metric"] == m && !e["last_probe_at"].is_null())
        };
        if wanted.iter().all(|m| probed(m)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = supervisor.apply(vec![]).await;
    status
}

/// As [`status_json_once_probed`], returning each metric's status entry
/// by id.
async fn status_once_probed(
    plugin: WebVitalsPlugin,
    target: Target,
    wanted: &[&str],
) -> impl Fn(&str) -> Value {
    let status = status_json_once_probed(plugin, target, wanted).await;
    move |m: &str| {
        status[0]["metrics"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["metric"] == m)
            .cloned()
            .unwrap_or_else(|| panic!("no {m} entry in {status}"))
    }
}

/// `target`'s `[target.settings.web-vitals.<metric>]`, parsed from `block`.
fn set(target: &mut Target, metric: &str, block: &str) {
    target
        .settings
        .entry("web-vitals".to_string())
        .or_default()
        .insert(metric.to_string(), toml::from_str(block).unwrap());
}

#[tokio::test]
async fn content_judges_perfs_fetch_and_reaches_status() {
    let server = TestServer::start(|_| ok(&[], "<h1>Welcome</h1>")).await;
    // An http target with an IP host: tls, dns and domain_expiry do not
    // apply, so the only requests are uptime's own (once at spawn) and the
    // one fetch perf, headers and content share. The bootstrap is never
    // asked; it is loopback so a wrong wiring still cannot reach IANA.
    let mut target = beacon_core::testing::sample_target();
    target.address = beacon_core::domain::Address::Url(server.url("/"));
    set(&mut target, "content", r#"expect = "welcome""#);
    let plugin = WebVitalsPlugin::with_rdap_bootstrap(server.url("/unused.json"));

    let entry = status_once_probed(plugin, target, &["uptime", "perf", "headers", "content"]).await;

    let content = entry("content");
    assert_eq!(content["last_outcome"], "up", "{content}");
    assert_eq!(content["samples"]["matched"], 1.0, "{content}");
    assert!(entry("perf")["samples"]["ttfb_ms"].is_number());
    assert_eq!(
        server.requests(),
        2,
        "uptime's own request plus one fetch shared by perf, headers and content"
    );
}

/// One loopback server playing IANA (`/dns.json`, mapping the made-up TLD
/// `rdap-test` to itself) and the registry for example.rdap-test, expiring
/// 200 days (and twelve hours, so a slow test still reads whole days) from
/// now. A made-up TLD resolves nowhere, so no target under it is reached.
async fn fake_registry() -> TestServer {
    let base: Arc<OnceLock<String>> = Arc::default();
    let b = base.clone();
    let expires = (Utc::now() + chrono::Duration::days(200) + chrono::Duration::hours(12))
        .to_rfc3339_opts(SecondsFormat::Secs, true);
    let rdap = TestServer::start(move |path| match path {
        "/dns.json" => json(
            200,
            &format!(
                r#"{{"version":"1.0","services":[[["rdap-test"],["{}"]]]}}"#,
                b.get().unwrap()
            ),
        ),
        "/rdap/domain/example.rdap-test" => json(
            200,
            &format!(
                r#"{{"objectClassName":"domain","ldhName":"example.rdap-test","events":[{{"eventAction":"expiration","eventDate":"{expires}"}}]}}"#
            ),
        ),
        _ => json(404, r#"{"errorCode":404}"#),
    })
    .await;
    base.set(rdap.url("/rdap/").to_string()).unwrap();
    rdap
}

#[tokio::test]
async fn domain_expiry_reaches_status_through_the_fake_bootstrap() {
    let rdap = fake_registry().await;

    // The site itself is unreachable, which is irrelevant to this metric:
    // domain_expiry never contacts the target.
    let mut target = beacon_core::testing::sample_target();
    target.address =
        beacon_core::domain::Address::Url("http://shop.example.rdap-test:1/".parse().unwrap());
    let plugin = WebVitalsPlugin::with_rdap_bootstrap(rdap.url("/dns.json"));

    let entry = status_once_probed(plugin, target, &["domain_expiry"]).await;

    let expiry = entry("domain_expiry");
    assert!(
        rdap.paths().iter().any(|p| p == "/dns.json"),
        "the plugin's bootstrap was never asked: {:?}",
        rdap.paths()
    );
    assert_eq!(expiry["last_outcome"], "up", "{expiry}");
    let days = expiry["samples"]["days_remaining"].as_f64().unwrap();
    assert!((199.0..=200.0).contains(&days), "{expiry}");
}

/// Ruling 1: a name under `.invalid` (RFC 6761: never resolves) has no
/// registration, so domain_expiry is not listed and the bootstrap is never
/// asked.
#[tokio::test]
async fn a_private_name_has_no_domain_expiry_entry() {
    let rdap = fake_registry().await;
    let mut target = beacon_core::testing::sample_target();
    target.address = beacon_core::domain::Address::Url("http://nas.invalid:1/".parse().unwrap());
    let plugin = WebVitalsPlugin::with_rdap_bootstrap(rdap.url("/dns.json"));

    let status = status_json_once_probed(plugin, target, &["uptime"]).await;

    let metrics = status[0]["metrics"].as_array().unwrap();
    assert!(
        metrics.iter().any(|e| e["metric"] == "uptime"),
        "uptime is listed: {status}"
    );
    assert!(
        !metrics.iter().any(|e| e["metric"] == "domain_expiry"),
        "domain_expiry is listed for nas.invalid: {status}"
    );
    assert!(
        rdap.paths().is_empty(),
        "the bootstrap was asked: {:?}",
        rdap.paths()
    );
}

/// Positive control: `domain` turns the check on for a private name.
#[tokio::test]
async fn a_private_name_with_a_named_domain_is_checked() {
    let rdap = fake_registry().await;
    let mut target = beacon_core::testing::sample_target();
    target.address = beacon_core::domain::Address::Url("http://nas.invalid:1/".parse().unwrap());
    set(
        &mut target,
        "domain_expiry",
        r#"domain = "example.rdap-test""#,
    );
    let plugin = WebVitalsPlugin::with_rdap_bootstrap(rdap.url("/dns.json"));

    let entry = status_once_probed(plugin, target, &["domain_expiry"]).await;

    let expiry = entry("domain_expiry");
    assert_eq!(expiry["last_outcome"], "up", "{expiry}");
    let days = expiry["samples"]["days_remaining"].as_f64().unwrap();
    assert!((199.0..=200.0).contains(&days), "{expiry}");
}
