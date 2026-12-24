//! RDAP client: finds a host's registration and when it expires.
//!
//! Rationale (spec §3, ruling A1): RDAP (RFC 9082/9083) is WHOIS's
//! structured successor: JSON over HTTPS, with IANA's bootstrap file
//! (RFC 9224) naming each TLD's registry service. To find which name is the
//! registration, the client walks the host name's labels, asking for the
//! full name and then dropping the leftmost label, until a registry
//! answers 200. Registries answer only for names they hold, so the first
//! 200 is the registration, and no compiled-in public suffix list is needed
//! to know that `example.co.uk` is registered but `co.uk` is not. The walk
//! stops at two labels, so a bare TLD is never asked. What it found is
//! cached per target, keyed by the host, so later probes ask one name.
//!
//! What the registry said ([`Lookup`]) is kept apart from what went wrong
//! on BEACON's side or a third party's ([`RdapError`]: no bootstrap, a
//! timeout, a 429 or 5xx, unreadable JSON), so the metric can report only
//! the former as a finding and the latter as unmeasured. No error text
//! carries a URL.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use beacon_core::domain::TargetId;
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::uptime::USER_AGENT;

/// IANA's DNS bootstrap file (RFC 9224).
pub const IANA_BOOTSTRAP: &str = "https://data.iana.org/rdap/dns.json";

/// How long a fetched bootstrap is used before it is fetched again.
const BOOTSTRAP_TTL: Duration = Duration::from_secs(24 * 60 * 60);

/// After a failed refresh, how long the last good copy is used before the
/// next attempt, so a slow IANA delays one lookup, not every one.
const BOOTSTRAP_RETRY: Duration = Duration::from_secs(60 * 60);

/// RDAP's media type (RFC 9083 §1).
const RDAP_JSON: &str = "application/rdap+json";

/// What an expiry lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    /// The registration's expiry instant.
    Expires { domain: String, at: DateTime<Utc> },
    /// The registration exists but publishes no `expiration` event.
    NoExpiry { domain: String },
    /// The bootstrap names no RDAP service for this TLD.
    NoService { tld: String },
    /// `domain` was given and RDAP answered 404 for it.
    NotRegistered { domain: String },
    /// The walk reached two labels without a registration.
    NotFound,
}

/// Why a lookup could not be made: always BEACON's side or a third party's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RdapError(pub String);

/// The bootstrap as last fetched: TLD to base URL (ending in `/`).
struct Bootstrap {
    services: HashMap<String, String>,
    refresh_after: Instant,
}

/// A target's registered domain, and the host it was found for.
struct Found {
    host: String,
    domain: String,
}

/// What a registry said about one name.
enum Answer {
    /// 200, with the body.
    Registered(bytes::Bytes),
    /// 404.
    Unknown,
}

pub struct Rdap {
    /// Built once in `new`; a build failure is reported by every lookup.
    client: Result<reqwest::Client, String>,
    bootstrap_url: url::Url,
    /// An async lock, held across a fetch, so concurrent first lookups
    /// fetch the bootstrap once.
    bootstrap: tokio::sync::Mutex<Option<Bootstrap>>,
    domains: Mutex<HashMap<TargetId, Found>>,
}

impl Rdap {
    pub fn new(bootstrap: url::Url) -> Self {
        let client = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .map_err(|e| format!("the RDAP client could not be built: {}", e.without_url()));
        Self {
            client,
            bootstrap_url: bootstrap,
            bootstrap: tokio::sync::Mutex::new(None),
            domains: Mutex::new(HashMap::new()),
        }
    }

    /// Look up `host`'s registration (or `domain` when given) for `target`.
    /// `host` is lowercased and a trailing dot removed first.
    pub async fn lookup(
        &self,
        target: &TargetId,
        host: &str,
        domain: Option<&str>,
        timeout: Duration,
    ) -> Result<Lookup, RdapError> {
        let client = self.client.as_ref().map_err(|e| RdapError(e.clone()))?;

        if let Some(domain) = domain {
            // The operator named the registration: ask for it alone, and
            // drop any walked name so headlines name the override.
            self.forget(target);
            let domain = normalise(domain);
            let Some(base) = self.base_for(client, &domain, timeout).await? else {
                return Ok(Lookup::NoService { tld: tld(&domain) });
            };
            return match self.ask(client, &base, &domain, timeout).await? {
                Answer::Registered(body) => expiry(domain, read_domain(&body)?),
                Answer::Unknown => Ok(Lookup::NotRegistered { domain }),
            };
        }

        let host = normalise(host);
        let Some(base) = self.base_for(client, &host, timeout).await? else {
            return Ok(Lookup::NoService { tld: tld(&host) });
        };

        if let Some(domain) = self.cached_for(target, &host) {
            return match self.ask(client, &base, &domain, timeout).await? {
                Answer::Registered(body) => expiry(domain, read_domain(&body)?),
                Answer::Unknown => {
                    self.forget(target);
                    Err(RdapError(
                        "the registration moved; looking it up again next time".to_string(),
                    ))
                }
            };
        }

        for name in suffixes(&host).filter(|name| name.contains('.')) {
            match self.ask(client, &base, name, timeout).await? {
                Answer::Registered(body) => {
                    // A readable registration is cached before its date is
                    // judged, so a bad date costs one request next time,
                    // not another walk.
                    let object = read_domain(&body)?;
                    self.domains().insert(
                        target.clone(),
                        Found {
                            host: host.clone(),
                            domain: name.to_string(),
                        },
                    );
                    return expiry(name.to_string(), object);
                }
                Answer::Unknown => {}
            }
        }
        Ok(Lookup::NotFound)
    }

    /// The registered domain cached for `target`, if any.
    pub fn cached_domain(&self, target: &TargetId) -> Option<String> {
        self.domains().get(target).map(|f| f.domain.clone())
    }

    /// Drop `target`'s cached domain.
    pub fn forget(&self, target: &TargetId) {
        self.domains().remove(target);
    }

    fn domains(&self) -> MutexGuard<'_, HashMap<TargetId, Found>> {
        self.domains
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// `target`'s cached domain when it was found for `host`. An entry for
    /// another host (the URL was edited) is dropped, so the walk starts over.
    fn cached_for(&self, target: &TargetId, host: &str) -> Option<String> {
        let mut domains = self.domains();
        match domains.get(target) {
            Some(found) if found.host == host => Some(found.domain.clone()),
            Some(_) => {
                domains.remove(target);
                None
            }
            None => None,
        }
    }

    /// The RDAP base URL serving `name`: the bootstrap's entry for the
    /// longest suffix of `name` it lists, or `None`. Fetches the bootstrap
    /// on first use and once it is due; a failed refresh keeps the last
    /// good copy, and with no copy at all the lookup is an error.
    async fn base_for(
        &self,
        client: &reqwest::Client,
        name: &str,
        timeout: Duration,
    ) -> Result<Option<String>, RdapError> {
        let mut cache = self.bootstrap.lock().await;
        let due = cache
            .as_ref()
            .is_none_or(|b| Instant::now() >= b.refresh_after);
        if due {
            match self.fetch_bootstrap(client, timeout).await {
                Ok(services) => {
                    *cache = Some(Bootstrap {
                        services,
                        refresh_after: Instant::now() + BOOTSTRAP_TTL,
                    });
                }
                Err(e) => match cache.as_mut() {
                    Some(stale) => {
                        tracing::warn!(error = %e.0, "keeping the last good RDAP bootstrap");
                        stale.refresh_after = Instant::now() + BOOTSTRAP_RETRY;
                    }
                    None => return Err(e),
                },
            }
        }
        let services = cache.as_ref().map(|b| &b.services);
        Ok(suffixes(name).find_map(|suffix| services.and_then(|s| s.get(suffix)).cloned()))
    }

    async fn fetch_bootstrap(
        &self,
        client: &reqwest::Client,
        timeout: Duration,
    ) -> Result<HashMap<String, String>, RdapError> {
        let failed =
            |why: String| RdapError(format!("the RDAP bootstrap could not be fetched: {why}"));
        let response = client
            .get(self.bootstrap_url.clone())
            .header(reqwest::header::ACCEPT, "application/json")
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| failed(failure(e)))?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!("status {}", status.as_u16())));
        }
        let body = response.bytes().await.map_err(|e| failed(failure(e)))?;
        parse_bootstrap(&body)
    }

    /// `GET {base}domain/{name}`: 200 and 404 are answers; anything else,
    /// a timeout or a connect error is an error.
    async fn ask(
        &self,
        client: &reqwest::Client,
        base: &str,
        name: &str,
        timeout: Duration,
    ) -> Result<Answer, RdapError> {
        let failed = |why: String| RdapError(format!("asking about {name}: {why}"));
        let response = client
            .get(format!("{base}domain/{name}"))
            .header(reqwest::header::ACCEPT, RDAP_JSON)
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| failed(failure(e)))?;
        match response.status().as_u16() {
            200 => {
                let body = response.bytes().await.map_err(|e| failed(failure(e)))?;
                Ok(Answer::Registered(body))
            }
            404 => Ok(Answer::Unknown),
            status => Err(failed(format!("the registry answered status {status}"))),
        }
    }

    /// Seed the bootstrap cache with `services` (TLD to base URL), already
    /// due for a refresh.
    #[cfg(test)]
    fn seed_stale_bootstrap_for_test(&self, services: HashMap<String, String>) {
        if let Ok(mut cache) = self.bootstrap.try_lock() {
            *cache = Some(Bootstrap {
                services,
                refresh_after: Instant::now(),
            });
        }
    }
}

/// Lowercase, with one trailing dot (a fully qualified spelling) removed.
fn normalise(name: &str) -> String {
    let name = name.to_ascii_lowercase();
    match name.strip_suffix('.') {
        Some(stripped) => stripped.to_string(),
        None => name,
    }
}

/// `name`'s last label.
fn tld(name: &str) -> String {
    name.rsplit('.').next().unwrap_or(name).to_string()
}

/// `name`, then `name` without its leftmost label, and so on down to its
/// last label: `a.b.c`, `b.c`, `c`.
fn suffixes(name: &str) -> impl Iterator<Item = &str> {
    std::iter::once(name).chain(name.match_indices('.').map(move |(i, _)| &name[i + 1..]))
}

/// A reqwest failure in words, never with the URL.
fn failure(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".to_string()
    } else if e.is_connect() {
        "could not connect".to_string()
    } else {
        e.without_url().to_string()
    }
}

/// `Expires` or `NoExpiry` for `domain`, from its RDAP domain object.
fn expiry(domain: String, object: DomainObject) -> Result<Lookup, RdapError> {
    Ok(match expiration(object)? {
        Some(at) => Lookup::Expires { domain, at },
        None => Lookup::NoExpiry { domain },
    })
}

#[derive(Deserialize)]
struct BootstrapFile {
    /// Each entry is `[[tld, ...], [base url, ...]]`.
    services: Vec<Vec<Vec<String>>>,
}

/// The bootstrap file's TLD to base URL map: each TLD (lowercased) to its
/// entry's first base URL, with a `/` appended when it lacks one.
fn parse_bootstrap(json: &[u8]) -> Result<HashMap<String, String>, RdapError> {
    let file: BootstrapFile = serde_json::from_slice(json)
        .map_err(|e| RdapError(format!("the RDAP bootstrap is not readable: {e}")))?;
    let mut services = HashMap::new();
    for entry in file.services {
        let (Some(tlds), Some(base)) = (entry.first(), entry.get(1).and_then(|b| b.first())) else {
            continue;
        };
        let base = if base.ends_with('/') {
            base.clone()
        } else {
            format!("{base}/")
        };
        for tld in tlds {
            services
                .entry(tld.to_ascii_lowercase())
                .or_insert_with(|| base.clone());
        }
    }
    Ok(services)
}

#[derive(Deserialize)]
struct DomainObject {
    #[serde(default)]
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Event {
    #[serde(default)]
    event_action: Option<String>,
    #[serde(default)]
    event_date: Option<String>,
}

/// A registry's 200 body as a domain object.
fn read_domain(json: &[u8]) -> Result<DomainObject, RdapError> {
    serde_json::from_slice(json)
        .map_err(|e| RdapError(format!("the registry's answer is not readable: {e}")))
}

/// The instant in the body's `expiration` event, if there is one.
#[cfg(test)]
fn parse_expiry(json: &[u8]) -> Result<Option<DateTime<Utc>>, RdapError> {
    expiration(read_domain(json)?)
}

/// The `expiration` event's instant, if the registration publishes one.
/// RFC 3339 with any fraction or offset; anything else is an error, never a
/// guess.
fn expiration(object: DomainObject) -> Result<Option<DateTime<Utc>>, RdapError> {
    let Some(event) = object
        .events
        .into_iter()
        .find(|e| e.event_action.as_deref() == Some("expiration"))
    else {
        return Ok(None);
    };
    let Some(date) = event.event_date else {
        return Err(RdapError(
            "the registry's expiration event has no date".to_string(),
        ));
    };
    DateTime::parse_from_rfc3339(&date)
        .map(|at| Some(at.with_timezone(&Utc)))
        .map_err(|_| {
            RdapError(format!(
                "the registry's expiry date {date:?} is not RFC 3339"
            ))
        })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::test_server::{json, TestServer};
    use chrono::TimeZone;

    /// A domain object with a registration event and, when given, an
    /// expiration event dated `expires`.
    fn registration(expires: &str) -> String {
        format!(
            r#"{{"objectClassName":"domain","ldhName":"example.test","events":[{{"eventAction":"registration","eventDate":"2001-01-01T00:00:00Z"}},{{"eventAction":"expiration","eventDate":"{expires}"}}]}}"#
        )
    }

    #[test]
    fn expiry_dates_with_fractions_and_offsets_parse() {
        let at = Utc.with_ymd_and_hms(2027, 8, 13, 4, 0, 0).unwrap();
        assert_eq!(
            parse_expiry(registration("2027-08-13T04:00:00Z").as_bytes()),
            Ok(Some(at))
        );
        assert_eq!(
            parse_expiry(registration("2027-08-13T04:00:00.000+00:00").as_bytes()),
            Ok(Some(at))
        );
        assert_eq!(
            parse_expiry(registration("2027-08-13T04:00:00.5-05:00").as_bytes()),
            Ok(Some(
                Utc.with_ymd_and_hms(2027, 8, 13, 9, 0, 0).unwrap()
                    + chrono::Duration::milliseconds(500)
            ))
        );
        assert!(parse_expiry(registration("13/08/2027").as_bytes()).is_err());
        assert_eq!(parse_expiry(br#"{"events":[]}"#), Ok(None));
        assert_eq!(parse_expiry(br#"{"ldhName":"example.test"}"#), Ok(None));
        assert!(parse_expiry(b"not json").is_err());
    }

    #[test]
    fn the_bootstrap_maps_each_tld_to_its_first_base_with_a_slash() {
        let file = br#"{
            "version": "1.0",
            "services": [
                [["com", "NET"], ["https://rdap.example/com/v1"]],
                [["test"], ["https://a.example/rdap/", "https://b.example/"]]
            ]
        }"#;
        let services = parse_bootstrap(file).unwrap();
        assert_eq!(
            services,
            HashMap::from([
                (
                    "com".to_string(),
                    "https://rdap.example/com/v1/".to_string()
                ),
                (
                    "net".to_string(),
                    "https://rdap.example/com/v1/".to_string()
                ),
                ("test".to_string(), "https://a.example/rdap/".to_string()),
            ])
        );
        assert!(parse_bootstrap(b"not json").is_err());
        assert!(parse_bootstrap(br#"{"version":"1.0"}"#).is_err());
    }

    #[tokio::test]
    async fn a_failed_refresh_keeps_the_last_good_copy() {
        let body = registration("2027-08-13T04:00:00Z");
        let server = TestServer::start(move |path| match path {
            "/rdap/domain/example.test" => json(200, &body),
            _ => json(500, "{}"),
        })
        .await;
        let rdap = Rdap::new(server.url("/dns.json"));
        rdap.seed_stale_bootstrap_for_test(HashMap::from([(
            "test".to_string(),
            server.url("/rdap/").to_string(),
        )]));

        let found = rdap
            .lookup(
                &TargetId("a".to_string()),
                "example.test",
                None,
                Duration::from_secs(5),
            )
            .await;

        assert_eq!(
            found,
            Ok(Lookup::Expires {
                domain: "example.test".to_string(),
                at: Utc.with_ymd_and_hms(2027, 8, 13, 4, 0, 0).unwrap(),
            })
        );
        assert_eq!(
            server.paths(),
            ["/dns.json", "/rdap/domain/example.test"],
            "the stale copy is refreshed first, and kept when that fails"
        );
    }
}
