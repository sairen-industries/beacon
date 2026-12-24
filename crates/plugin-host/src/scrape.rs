//! One scrape of an exporter, shared by every metric that reads it.
//!
//! Rationale (spec §2): five metrics read one exporter, and asking it five
//! times a tick would be rude to the server being watched and would give
//! five slightly different pictures of it. So a [`Scraper`] keeps one slot
//! per (target, URL), shaped like web-vitals' `Fetcher`: an async lock per
//! slot that a scrape holds for its whole run, so a caller arriving
//! mid-scrape waits for it and shares its result. `exporter` (and
//! `traffic`, on its own URL) call [`Scraper::scrape_fresh`]; the readers
//! call [`Scraper::scrape_recent`] with half their interval and so read
//! the exporter's scrape of this tick. A failure is stored and shared like
//! a success, so a dead exporter is asked once per tick, not five times.
//!
//! Redirects are refused, not followed: an exporter never redirects, so a
//! 3xx means the URL points somewhere else (a login page, a proxy), and
//! following it would scrape something the operator did not name. The
//! status is reported instead, which says what to fix.
//!
//! The body is read chunk by chunk and refused past [`MAX_BODY`]: a real
//! node_exporter reply is tens to hundreds of KiB, so 8 MiB is room for a
//! busy app's metrics while a wrong URL (a file download, an endless
//! stream) cannot make BEACON hold an unbounded reply in memory.
//!
//! The connect is bounded apart from the whole request, at half the
//! target's timeout, as web-vitals' uptime bounds it (5 s of 10 s): a port
//! that drops SYNs (a firewalled 9100) must be reported as a connect
//! timeout, since BEACON never reached the exporter, and only a client
//! with its own `connect_timeout` turns a hung connect into a connect
//! error. `connect_timeout` is per client, so the [`Scraper`] keeps one
//! client per request timeout, each built on first use.
//!
//! Reasons never carry the URL as given, which can hold credentials: the
//! transport classifier reads only the error's inner layers, and the one
//! reason that names a URL shows it through `redacted_url`.

use std::collections::HashMap;
use std::error::Error;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beacon_core::domain::{redacted_url, DownReason, TargetId};
use chrono::{DateTime, Utc};
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use url::Url;

use crate::parse::Families;

/// The most a reply may be.
pub const MAX_BODY: usize = 8 * 1024 * 1024;

/// What BEACON calls itself on a scrape.
const USER_AGENT: &str = concat!("beacon/", env!("CARGO_PKG_VERSION"));

/// One completed scrape.
#[derive(Debug, Clone)]
pub struct Scrape {
    /// BEACON's clock when the reply had been read. Rates use the
    /// difference between two scrapes' `at`, never an exporter's timestamp.
    pub at: DateTime<Utc>,
    /// From sending the request to reading the whole reply.
    pub took: Duration,
    pub families: Arc<Families>,
}

/// Why a scrape produced no families.
#[derive(Debug, Clone, PartialEq)]
pub enum ScrapeFailure {
    /// The endpoint gave no response: DNS, refused, connect or response timeout.
    NoResponse(DownReason),
    /// It answered, but not with usable Prometheus text; the message says how.
    BadResponse(String),
    /// BEACON's own failure (the HTTP client could not be built).
    Beacon(String),
}

/// One slot per (target, url); shaped like web-vitals' Fetcher (spec §2).
///
/// The outer map's lock is held only to find or insert a slot, never
/// across an `.await`. The map holds only running targets: the metrics'
/// `Metric::forget` calls [`Scraper::forget`] once a target stops. Keying
/// by URL as well as target means an edited URL is scraped afresh, never
/// answered with the old URL's reply.
#[derive(Debug)]
pub struct Scraper {
    /// One client per request timeout, built on first use. A build failure
    /// is kept, and every scrape with that timeout reports it as BEACON's
    /// own failure.
    clients: Mutex<HashMap<Duration, Result<reqwest::Client, String>>>,
    slots: Mutex<HashMap<(TargetId, Url), Slot>>,
}

type Slot = Arc<tokio::sync::Mutex<Option<Latest>>>;

/// A slot's latest completed scrape.
#[derive(Debug)]
struct Latest {
    completed: Instant,
    result: Result<Scrape, ScrapeFailure>,
}

impl Default for Scraper {
    fn default() -> Self {
        Self::new()
    }
}

impl Scraper {
    /// A scraper whose clients follow no redirects. A client build
    /// failure is kept and every scrape using that client returns `Beacon`.
    pub fn new() -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            slots: Mutex::new(HashMap::new()),
        }
    }

    /// The client for requests bounded by `timeout`, built on first use
    /// with a connect timeout of half of it.
    fn client(&self, timeout: Duration) -> Result<reqwest::Client, ScrapeFailure> {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(timeout)
            .or_insert_with(|| {
                reqwest::Client::builder()
                    .connect_timeout(timeout / 2)
                    .redirect(reqwest::redirect::Policy::none())
                    .user_agent(USER_AGENT)
                    .build()
                    .map_err(|e| format!("could not build the HTTP client: {e}"))
            })
            .clone()
            .map_err(ScrapeFailure::Beacon)
    }

    /// Always scrape; a caller arriving mid-scrape shares that scrape.
    pub async fn scrape_fresh(
        &self,
        target: &TargetId,
        url: &Url,
        timeout: Duration,
    ) -> Result<Scrape, ScrapeFailure> {
        let asked = Instant::now();
        let slot = self.slot(target, url);
        let mut latest = slot.lock().await;
        if let Some(l) = latest.as_ref() {
            // Completed at or after `asked`: it finished while this caller
            // waited for the lock, so it is as fresh as a new scrape.
            if l.completed >= asked {
                return l.result.clone();
            }
        }
        self.scrape_into(&mut latest, url, timeout).await
    }

    /// Reuse this slot's latest result if it completed within `max_age`.
    pub async fn scrape_recent(
        &self,
        target: &TargetId,
        url: &Url,
        timeout: Duration,
        max_age: Duration,
    ) -> Result<Scrape, ScrapeFailure> {
        let slot = self.slot(target, url);
        let mut latest = slot.lock().await;
        if let Some(l) = latest.as_ref() {
            if l.completed.elapsed() <= max_age {
                return l.result.clone();
            }
        }
        self.scrape_into(&mut latest, url, timeout).await
    }

    /// Drop every slot of `target`.
    ///
    /// Called once the target has no running task, so no scrape of it is
    /// in flight; were one to be, it would finish on the dropped slot and
    /// its result would simply not be kept.
    pub fn forget(&self, target: &TargetId) {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .retain(|(t, _), _| t != target);
    }

    /// This (target, url)'s slot, inserted empty on first use.
    fn slot(&self, target: &TargetId, url: &Url) -> Slot {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry((target.clone(), url.clone()))
            .or_default()
            .clone()
    }

    /// Scrape `url` and store the result, success or failure, in the
    /// locked slot.
    async fn scrape_into(
        &self,
        latest: &mut Option<Latest>,
        url: &Url,
        timeout: Duration,
    ) -> Result<Scrape, ScrapeFailure> {
        let result = self.scrape_once(url, timeout).await;
        *latest = Some(Latest {
            completed: Instant::now(),
            result: result.clone(),
        });
        result
    }

    /// One `GET`, bounded by `timeout` as a whole, judged in order: the
    /// status, the content type, the size, then whether any sample parsed.
    async fn scrape_once(&self, url: &Url, timeout: Duration) -> Result<Scrape, ScrapeFailure> {
        let client = self.client(timeout)?;
        let started = Instant::now();
        let mut response = client
            .get(url.clone())
            .header(ACCEPT, "text/plain;version=0.0.4")
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| ScrapeFailure::NoResponse(classify(&e)))?;

        let status = response.status();
        if !status.is_success() {
            return Err(ScrapeFailure::BadResponse(format!(
                "the exporter answered {}",
                status.as_u16()
            )));
        }
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .map(|v| String::from_utf8_lossy(v.as_bytes()).into_owned());
        check_content_type(url, content_type.as_deref())?;

        let body = read_capped(&mut response).await?;
        let took = started.elapsed();
        let at = Utc::now();

        let families = Families::parse(&String::from_utf8_lossy(&body));
        if families.skipped > 0 {
            tracing::debug!(
                url = %redacted_url(url),
                skipped = families.skipped,
                "skipped reply lines that are not Prometheus text"
            );
        }
        if families.sample_count() == 0 {
            return Err(ScrapeFailure::BadResponse(
                "the reply has no Prometheus samples".into(),
            ));
        }
        Ok(Scrape {
            at,
            took,
            families: Arc::new(families),
        })
    }
}

/// Refuse anything but `text/plain`. HTML at the root is almost always
/// node_exporter's landing page, so that reason says where the metrics are.
fn check_content_type(url: &Url, content_type: Option<&str>) -> Result<(), ScrapeFailure> {
    let Some(ct) = content_type else {
        return Err(ScrapeFailure::BadResponse(
            "the reply is not Prometheus text (no content-type)".into(),
        ));
    };
    let lower = ct.trim().to_ascii_lowercase();
    if lower.starts_with("text/plain") {
        return Ok(());
    }
    let mut message = format!("the reply is not Prometheus text (content-type {ct})");
    if lower.starts_with("text/html") && matches!(url.path(), "" | "/") {
        message.push_str(&format!("; did you mean {}metrics?", redacted_url(url)));
    }
    Err(ScrapeFailure::BadResponse(message))
}

/// Read the body chunk by chunk, refusing it once it passes [`MAX_BODY`].
async fn read_capped(response: &mut reqwest::Response) -> Result<Vec<u8>, ScrapeFailure> {
    let too_large = || ScrapeFailure::BadResponse("the reply is larger than 8 MiB".into());
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| ScrapeFailure::NoResponse(classify(&e)))?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Map a transport failure to the layer that failed. Follows web-vitals'
/// `classify_error`, but reads only the error's inner layers: reqwest's
/// outermost layer names the URL, which can hold credentials and whose
/// host name ("dns.internal", "tls-proxy") must not steer the verdict.
fn classify(err: &reqwest::Error) -> DownReason {
    let mut chain = String::new();
    let mut detail = None;
    let mut source = err.source();
    while let Some(inner) = source {
        let text = inner.to_string();
        if !chain.is_empty() {
            chain.push_str(" | ");
        }
        chain.push_str(&text);
        detail = Some(text);
        source = inner.source();
    }
    let chain = chain.to_lowercase();
    let detail = detail.unwrap_or_else(|| "no further detail".into());
    classify_facts(&ErrorFacts {
        timeout: err.is_timeout(),
        connect: err.is_connect(),
        dns: err.is_dns(),
        chain: &chain,
        detail: &detail,
    })
}

/// What reqwest says about a transport error: its predicates, the whole
/// source chain (lowercased, for matching) and the innermost message (the
/// only part shown, since outer layers carry the URL).
#[derive(Debug, Clone, Copy)]
struct ErrorFacts<'a> {
    timeout: bool,
    connect: bool,
    dns: bool,
    chain: &'a str,
    detail: &'a str,
}

/// The pure half of [`classify`], so every branch is testable without
/// building a `reqwest::Error`. Only the four transport kinds become their
/// `DownReason`; anything else is a `Check` naming it (the slice's "no new
/// `DownReason`" rule).
fn classify_facts(f: &ErrorFacts<'_>) -> DownReason {
    // Timeout before connect: connected and then waited too long is not
    // the same failure as never connecting.
    if f.timeout && !f.connect {
        return DownReason::ResponseTimeout;
    }
    if f.dns {
        return DownReason::Dns;
    }
    if f.connect {
        // TLS first: its evidence is specific.
        return if f.chain.contains("tls")
            || f.chain.contains("certificate")
            || f.chain.contains("handshake")
        {
            DownReason::Check(format!("tls handshake failed: {}", f.detail))
        } else if f.chain.contains("refused") {
            DownReason::ConnectRefused
        } else if f.chain.contains("dns")
            || f.chain.contains("resolving")
            || f.chain.contains("lookup address")
        {
            // A text fallback for where the typed predicate is unavailable.
            DownReason::Dns
        } else if f.timeout || f.chain.contains("timed out") {
            DownReason::ConnectTimeout
        } else {
            DownReason::Check(format!("could not connect: {}", f.detail))
        };
    }
    DownReason::Check(format!("the request failed: {}", f.detail))
}

#[cfg(test)]
mod tests {
    use super::{classify_facts, DownReason, ErrorFacts};

    fn facts<'a>(timeout: bool, connect: bool, dns: bool, chain: &'a str) -> ErrorFacts<'a> {
        ErrorFacts {
            timeout,
            connect,
            dns,
            chain,
            detail: "the innermost message",
        }
    }

    #[test]
    fn a_timeout_after_connecting_is_a_response_timeout() {
        let f = facts(
            true,
            false,
            false,
            "error sending request | operation timed out",
        );
        assert_eq!(classify_facts(&f), DownReason::ResponseTimeout);
    }

    #[test]
    fn a_timeout_while_connecting_is_a_connect_timeout() {
        let f = facts(
            true,
            true,
            false,
            "error sending request | operation timed out",
        );
        assert_eq!(classify_facts(&f), DownReason::ConnectTimeout);
    }

    #[test]
    fn a_failed_lookup_is_dns() {
        let typed = facts(
            false,
            true,
            true,
            "error sending request | failed to lookup",
        );
        assert_eq!(classify_facts(&typed), DownReason::Dns);
        // The text fallback, for when the typed predicate is unavailable.
        let text = facts(
            false,
            true,
            false,
            "client error (connect) | dns error | failed to lookup address information",
        );
        assert_eq!(classify_facts(&text), DownReason::Dns);
    }

    #[test]
    fn a_refused_connection_is_connect_refused_even_on_a_dns_named_host() {
        let f = facts(
            false,
            true,
            false,
            "error sending request for url (http://dns.internal:9100/metrics) | connection refused",
        );
        assert_eq!(classify_facts(&f), DownReason::ConnectRefused);
    }

    #[test]
    fn a_tls_failure_is_a_check_naming_it() {
        let f = facts(
            false,
            true,
            false,
            "client error (connect) | invalid peer certificate: expired",
        );
        assert_eq!(
            classify_facts(&f),
            DownReason::Check("tls handshake failed: the innermost message".into())
        );
    }

    #[test]
    fn another_connect_failure_is_a_check_not_a_timeout() {
        let f = facts(
            false,
            true,
            false,
            "client error (connect) | no route to host",
        );
        assert_eq!(
            classify_facts(&f),
            DownReason::Check("could not connect: the innermost message".into())
        );
    }

    #[test]
    fn a_failure_after_connecting_is_a_check() {
        let f = facts(
            false,
            false,
            false,
            "error decoding response body | connection reset",
        );
        assert_eq!(
            classify_facts(&f),
            DownReason::Check("the request failed: the innermost message".into())
        );
    }
}
