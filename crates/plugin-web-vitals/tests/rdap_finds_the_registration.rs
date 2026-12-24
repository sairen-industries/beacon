//! The RDAP client walks a host name's labels to its registration, caches
//! what it found per target, and keeps what the registry said apart from
//! what went wrong on BEACON's side or a third party's.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use beacon_core::domain::TargetId;
use beacon_plugin_web_vitals::metrics::rdap::{Lookup, Rdap, RdapError};
use beacon_plugin_web_vitals::test_server::{json, TestServer};
use chrono::{DateTime, TimeZone, Utc};

const TIMEOUT: Duration = Duration::from_secs(5);

/// A bootstrap file mapping `test` and `uk` to `base`.
fn bootstrap(base: &str) -> String {
    format!(r#"{{"version":"1.0","services":[[["test","uk"],["{base}"]]]}}"#)
}

/// A domain object for `name`, with an `expiration` event when `expires`.
fn registration(name: &str, expires: Option<&str>) -> Vec<u8> {
    let expiry = expires
        .map(|at| format!(r#",{{"eventAction":"expiration","eventDate":"{at}"}}"#))
        .unwrap_or_default();
    json(
        200,
        &format!(
            r#"{{"objectClassName":"domain","ldhName":"{name}","events":[{{"eventAction":"registration","eventDate":"2001-01-01T00:00:00Z"}}{expiry}]}}"#
        ),
    )
}

const EXPIRES: &str = "2027-08-13T04:00:00Z";

fn expires_at() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 8, 13, 4, 0, 0).unwrap()
}

fn expires(domain: &str) -> Lookup {
    Lookup::Expires {
        domain: domain.to_string(),
        at: expires_at(),
    }
}

fn id(name: &str) -> TargetId {
    TargetId(name.to_string())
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

    fn rdap(&self) -> Rdap {
        Rdap::new(self.server.url("/dns.json"))
    }

    fn answer(&self, name: &str, response: Vec<u8>) {
        self.routes
            .lock()
            .unwrap()
            .insert(format!("/rdap/domain/{name}"), response);
    }

    fn unregister(&self, name: &str) {
        self.routes
            .lock()
            .unwrap()
            .remove(&format!("/rdap/domain/{name}"));
    }

    /// The registry paths asked so far, bootstrap fetches left out.
    fn asked(&self) -> Vec<String> {
        self.server
            .paths()
            .into_iter()
            .filter(|p| p != "/dns.json")
            .collect()
    }

    fn bootstrap_fetches(&self) -> usize {
        self.server
            .paths()
            .iter()
            .filter(|p| *p == "/dns.json")
            .count()
    }
}

fn asked(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| format!("/rdap/domain/{n}")).collect()
}

#[tokio::test]
async fn the_walk_finds_the_registration_and_caches_it() {
    let fake = Fake::start().await;
    fake.answer(
        "example.co.uk",
        registration("example.co.uk", Some(EXPIRES)),
    );
    let rdap = fake.rdap();

    let found = rdap
        .lookup(&id("a"), "www.shop.example.co.uk", None, TIMEOUT)
        .await;
    assert_eq!(found, Ok(expires("example.co.uk")));
    assert_eq!(
        fake.asked(),
        asked(&[
            "www.shop.example.co.uk",
            "shop.example.co.uk",
            "example.co.uk"
        ])
    );
    assert_eq!(
        rdap.cached_domain(&id("a")),
        Some("example.co.uk".to_string())
    );

    let before = fake.asked().len();
    let again = rdap
        .lookup(&id("a"), "www.shop.example.co.uk", None, TIMEOUT)
        .await;
    assert_eq!(again, Ok(expires("example.co.uk")));
    assert_eq!(
        fake.asked()[before..],
        asked(&["example.co.uk"]),
        "a cached target asks for its registered name only"
    );
    assert_eq!(rdap.cached_domain(&id("b")), None);
}

#[tokio::test]
async fn a_404_on_the_cached_name_walks_again_next_time() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let found = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(found, Ok(expires("example.test")));

    // The registration moves: the cached name now 404s, the host answers.
    fake.unregister("example.test");
    let moved = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(
        moved,
        Err(RdapError(
            "the registration moved; looking it up again next time".to_string()
        ))
    );
    assert_eq!(rdap.cached_domain(&id("a")), None);

    fake.answer(
        "www.example.test",
        registration("www.example.test", Some(EXPIRES)),
    );
    let before = fake.asked().len();
    let walked = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(walked, Ok(expires("www.example.test")));
    assert_eq!(fake.asked()[before..], asked(&["www.example.test"]));
    assert_eq!(
        rdap.cached_domain(&id("a")),
        Some("www.example.test".to_string())
    );
}

#[tokio::test]
async fn the_override_skips_the_walk_and_a_404_is_not_registered() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let found = rdap
        .lookup(
            &id("a"),
            "www.shop.example.test",
            Some("Example.TEST."),
            TIMEOUT,
        )
        .await;
    assert_eq!(found, Ok(expires("example.test")));
    assert_eq!(fake.asked(), asked(&["example.test"]));
    assert_eq!(
        rdap.cached_domain(&id("a")),
        None,
        "an override is not cached"
    );

    let gone = rdap
        .lookup(
            &id("a"),
            "www.shop.example.test",
            Some("gone.test"),
            TIMEOUT,
        )
        .await;
    assert_eq!(
        gone,
        Ok(Lookup::NotRegistered {
            domain: "gone.test".to_string()
        })
    );
    assert_eq!(fake.asked(), asked(&["example.test", "gone.test"]));
}

#[tokio::test]
async fn no_service_for_the_tld_and_no_expiry_event() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", None));
    let rdap = fake.rdap();

    let de = rdap.lookup(&id("a"), "example.de", None, TIMEOUT).await;
    assert_eq!(
        de,
        Ok(Lookup::NoService {
            tld: "de".to_string()
        })
    );
    assert_eq!(fake.asked(), Vec::<String>::new());

    let quiet = rdap.lookup(&id("b"), "example.test", None, TIMEOUT).await;
    assert_eq!(
        quiet,
        Ok(Lookup::NoExpiry {
            domain: "example.test".to_string()
        })
    );
}

#[tokio::test]
async fn rdap_failures_are_errors() {
    let fake = Fake::start().await;
    let rdap = fake.rdap();

    for (name, response) in [
        ("limited.test", json(429, "{}")),
        ("broken.test", json(500, "{}")),
        ("garbled.test", json(200, "not json")),
    ] {
        fake.answer(name, response);
        let failed = rdap.lookup(&id(name), name, None, TIMEOUT).await;
        let Err(RdapError(reason)) = failed else {
            panic!("{name}: expected Err, got {failed:?}");
        };
        assert!(
            !reason.contains("127.0.0.1") && !reason.contains("http"),
            "{name}: a reason never carries a URL: {reason}"
        );
        assert_eq!(rdap.cached_domain(&id(name)), None);
    }

    // A registry that accepts the connection and never answers.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_base = format!("http://{}/rdap/", silent.local_addr().unwrap());
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            held.push(socket);
        }
    });
    let iana = TestServer::start(move |_| json(200, &bootstrap(&silent_base))).await;
    let rdap = Rdap::new(iana.url("/dns.json"));
    let started = Instant::now();
    let hung = rdap
        .lookup(&id("a"), "example.test", None, Duration::from_millis(200))
        .await;
    assert!(hung.is_err(), "expected Err, got {hung:?}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the timeout bounds the lookup: {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn with_no_bootstrap_copy_the_lookup_is_an_error() {
    let iana = TestServer::start(|_| json(503, "{}")).await;
    let rdap = Rdap::new(iana.url("/dns.json"));

    let failed = rdap.lookup(&id("a"), "example.test", None, TIMEOUT).await;
    let Err(RdapError(reason)) = failed else {
        panic!("expected Err, got {failed:?}");
    };
    assert!(!reason.contains("http"), "no URL in {reason}");
    assert_eq!(iana.paths(), ["/dns.json"]);
}

#[tokio::test]
async fn the_walk_stops_at_two_labels() {
    let fake = Fake::start().await;
    let rdap = fake.rdap();

    let found = rdap
        .lookup(&id("a"), "a.b.example.co.uk", None, TIMEOUT)
        .await;
    assert_eq!(found, Ok(Lookup::NotFound));
    assert_eq!(
        fake.asked(),
        asked(&[
            "a.b.example.co.uk",
            "b.example.co.uk",
            "example.co.uk",
            "co.uk"
        ]),
        "the walk never asks for the bare TLD"
    );
    assert_eq!(rdap.cached_domain(&id("a")), None);
}

#[tokio::test]
async fn the_bootstrap_is_fetched_once() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    fake.answer("other.test", registration("other.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let a = rdap.lookup(&id("a"), "example.test", None, TIMEOUT).await;
    let b = rdap.lookup(&id("b"), "other.test", None, TIMEOUT).await;

    assert_eq!(a, Ok(expires("example.test")));
    assert_eq!(b, Ok(expires("other.test")));
    assert_eq!(fake.bootstrap_fetches(), 1);
}

#[tokio::test]
async fn a_trailing_dot_and_upper_case_host_find_the_same_domain() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let found = rdap
        .lookup(&id("a"), "WWW.Example.TEST.", None, TIMEOUT)
        .await;
    assert_eq!(found, Ok(expires("example.test")));
    assert_eq!(fake.asked(), asked(&["www.example.test", "example.test"]));

    // The cache is keyed by the normalised host, so the plain spelling hits it.
    let before = fake.asked().len();
    let plain = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(plain, Ok(expires("example.test")));
    assert_eq!(fake.asked()[before..], asked(&["example.test"]));
}

#[tokio::test]
async fn forget_drops_the_cached_domain() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let found = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(found, Ok(expires("example.test")));
    assert_eq!(
        rdap.cached_domain(&id("a")),
        Some("example.test".to_string())
    );

    rdap.forget(&id("a"));
    assert_eq!(rdap.cached_domain(&id("a")), None);

    let before = fake.asked().len();
    let again = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(again, Ok(expires("example.test")));
    assert_eq!(
        fake.asked()[before..],
        asked(&["www.example.test", "example.test"]),
        "a forgotten target walks again"
    );
}

#[tokio::test]
async fn an_edited_host_walks_again() {
    let fake = Fake::start().await;
    fake.answer("example.test", registration("example.test", Some(EXPIRES)));
    fake.answer("other.test", registration("other.test", Some(EXPIRES)));
    let rdap = fake.rdap();

    let first = rdap
        .lookup(&id("a"), "www.example.test", None, TIMEOUT)
        .await;
    assert_eq!(first, Ok(expires("example.test")));

    let before = fake.asked().len();
    let edited = rdap.lookup(&id("a"), "www.other.test", None, TIMEOUT).await;
    assert_eq!(edited, Ok(expires("other.test")));
    assert_eq!(
        fake.asked()[before..],
        asked(&["www.other.test", "other.test"])
    );
    assert_eq!(rdap.cached_domain(&id("a")), Some("other.test".to_string()));
}

#[tokio::test]
async fn a_registration_with_an_unreadable_date_is_still_cached() {
    let fake = Fake::start().await;
    fake.answer(
        "example.co.uk",
        registration("example.co.uk", Some("13/08/2027")),
    );
    fake.answer(
        "example.test",
        json(
            200,
            r#"{"objectClassName":"domain","ldhName":"example.test","events":[{"eventAction":"expiration"}]}"#,
        ),
    );
    let rdap = fake.rdap();

    for (target, host, domain, walk) in [
        (
            "a",
            "www.shop.example.co.uk",
            "example.co.uk",
            &[
                "www.shop.example.co.uk",
                "shop.example.co.uk",
                "example.co.uk",
            ][..],
        ),
        (
            "b",
            "www.example.test",
            "example.test",
            &["www.example.test", "example.test"][..],
        ),
    ] {
        let before = fake.asked().len();
        let found = rdap.lookup(&id(target), host, None, TIMEOUT).await;
        assert!(found.is_err(), "{host}: expected Err, got {found:?}");
        assert_eq!(fake.asked()[before..], asked(walk));
        assert_eq!(
            rdap.cached_domain(&id(target)),
            Some(domain.to_string()),
            "{host}: a 200 ends the walk and is cached, whatever its date says"
        );

        let before = fake.asked().len();
        let again = rdap.lookup(&id(target), host, None, TIMEOUT).await;
        assert!(again.is_err(), "{host}: expected Err, got {again:?}");
        assert_eq!(
            fake.asked()[before..],
            asked(&[domain]),
            "{host}: the next probe asks for the registered name only"
        );
    }
}
