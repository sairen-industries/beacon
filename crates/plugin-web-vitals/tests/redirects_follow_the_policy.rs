//! Redirects are followed up to the configured limit and no further.
//!
//! Rationale (row 2.4): a site that redirects reads as down because it
//! returns a 301. A limit, not "follow everything", keeps a redirect loop
//! from hanging a probe.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::plugin::Metric;
use beacon_plugin_web_vitals::metrics::fetch::fetch;
use beacon_plugin_web_vitals::metrics::uptime::UptimeMetric;
use beacon_plugin_web_vitals::test_server::{ok, TestServer};

fn redirect(to: &str) -> Vec<u8> {
    format!("HTTP/1.1 301 Moved Permanently\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").into_bytes()
}

async fn server() -> TestServer {
    TestServer::start(|path| match path {
        "/a" => redirect("/b"),
        "/b" => redirect("/c"),
        "/loop" => redirect("/loop"),
        "/ftp" => redirect("ftp://example.invalid/x"),
        _ => ok(&[], "final"),
    })
    .await
}

fn target(url: url::Url, follow: Option<u32>) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("r".into());
    t.address = beacon_core::domain::Address::Url(url);
    if let Some(n) = follow {
        let mut m = std::collections::BTreeMap::new();
        m.insert(
            "uptime".to_string(),
            toml::Value::try_from(std::collections::BTreeMap::from([(
                "follow_redirects".to_string(),
                i64::from(n),
            )]))
            .unwrap(),
        );
        t.settings.insert("web-vitals".to_string(), m);
    }
    t
}

#[tokio::test]
async fn the_fetch_follows_up_to_the_limit_and_sums_hops() {
    let s = server().await;
    let r = fetch(&s.url("/a"), Duration::from_secs(5), 2)
        .await
        .unwrap();
    assert_eq!((r.status, r.redirects), (200, 2));
    assert_eq!(s.requests(), 3);
    assert_eq!(
        r.total,
        r.dns + r.connect + r.ttfb + r.transfer,
        "phases are summed across hops"
    );
}

/// `headers` judges HSTS and `Secure` by the scheme of the response it
/// reads, so the report must name the URL that response came from.
#[tokio::test]
async fn the_report_names_the_url_the_final_response_came_from() {
    let s = server().await;
    let r = fetch(&s.url("/a"), Duration::from_secs(5), 2)
        .await
        .unwrap();
    assert_eq!(r.url, s.url("/c"), "the last redirect followed");
    let r = fetch(&s.url("/a"), Duration::from_secs(5), 0)
        .await
        .unwrap();
    assert_eq!(r.url, s.url("/a"), "no redirect followed: the target's");
}

#[tokio::test]
async fn past_the_limit_the_last_redirect_is_the_answer_and_a_loop_ends() {
    let s = server().await;
    let r = fetch(&s.url("/a"), Duration::from_secs(5), 1)
        .await
        .unwrap();
    assert_eq!((r.status, r.redirects), (301, 1));
    let r = fetch(&s.url("/loop"), Duration::from_secs(5), 3)
        .await
        .unwrap();
    assert_eq!(
        (r.status, r.redirects),
        (301, 3),
        "a loop stops at the limit"
    );
}

#[tokio::test]
async fn uptime_reads_a_redirect_as_down_by_default_and_follows_when_told() {
    let s = server().await;
    let metric = UptimeMetric::default();
    let plain = target(s.url("/a"), None);
    metric.prepare(&plain).unwrap();
    assert!(matches!(
        metric.probe(&plain).await.outcome,
        Outcome::Down {
            reason: DownReason::BadStatus(301)
        }
    ));

    let follow = target(s.url("/a"), Some(2));
    metric.prepare(&follow).unwrap();
    assert!(matches!(
        metric.probe(&follow).await.outcome,
        Outcome::Up { status: 200 }
    ));
}

/// A target whose `[settings.web-vitals.uptime]` holds exactly `settings`.
fn target_with(url: url::Url, settings: &[(&str, i64)]) -> Target {
    let mut t = beacon_core::testing::sample_target();
    t.id = TargetId("r".into());
    t.address = beacon_core::domain::Address::Url(url);
    let uptime: std::collections::BTreeMap<String, i64> = settings
        .iter()
        .map(|(k, v)| ((*k).to_string(), *v))
        .collect();
    let mut m = std::collections::BTreeMap::new();
    m.insert("uptime".to_string(), toml::Value::try_from(uptime).unwrap());
    t.settings.insert("web-vitals".to_string(), m);
    t
}

#[tokio::test]
async fn uptime_past_the_limit_judges_the_last_redirect_as_it_stands() {
    let s = server().await;
    let metric = UptimeMetric::default();
    for (path, limit) in [("/a", 1), ("/loop", 3)] {
        let plain = target_with(s.url(path), &[("follow_redirects", limit)]);
        metric.prepare(&plain).unwrap();
        let outcome = metric.probe(&plain).await.outcome;
        assert_eq!(
            outcome,
            Outcome::Down {
                reason: DownReason::BadStatus(301)
            },
            "{path} with follow_redirects = {limit}: the last 3xx is judged, not an error"
        );

        let expected = target_with(
            s.url(path),
            &[("follow_redirects", limit), ("expect_status", 301)],
        );
        metric.prepare(&expected).unwrap();
        let outcome = metric.probe(&expected).await.outcome;
        assert_eq!(
            outcome,
            Outcome::Up { status: 301 },
            "{path} with follow_redirects = {limit} and expect_status = 301"
        );
    }
}

#[tokio::test]
async fn uptime_judges_a_redirect_it_cannot_follow_as_it_stands() {
    let s = server().await;
    let metric = UptimeMetric::default();
    let plain = target_with(s.url("/ftp"), &[("follow_redirects", 1)]);
    metric.prepare(&plain).unwrap();
    assert_eq!(
        metric.probe(&plain).await.outcome,
        Outcome::Down {
            reason: DownReason::BadStatus(301)
        },
        "a 3xx to a non-http(s) Location is judged, not an error"
    );

    let expected = target_with(
        s.url("/ftp"),
        &[("follow_redirects", 1), ("expect_status", 301)],
    );
    metric.prepare(&expected).unwrap();
    assert_eq!(
        metric.probe(&expected).await.outcome,
        Outcome::Up { status: 301 },
        "expect_status = 301 accepts the unfollowable 3xx"
    );
}
