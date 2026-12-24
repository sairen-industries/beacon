//! One measured HTTP fetch, every phase timed by BEACON itself.
//!
//! Rationale (spec §2, row 2.1): `perf` must say which layer got slow, and
//! reqwest cannot, since it hides DNS, connect and TLS inside one request.
//! So each fetch opens a fresh connection and times DNS, TCP connect, the
//! TLS handshake, the first byte and the body transfer separately: it
//! measures what a new visitor experiences. This is deliberately distinct
//! from `uptime`'s warm reqwest client, whose latency keeps its
//! steady-state meaning.
//!
//! A failure is either the site giving no usable response
//! ([`FetchFailure::NoResponse`]) or BEACON's own fault
//! ([`FetchFailure::Beacon`]), never confused: the first says something
//! about the site, the second says nothing about it.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use beacon_core::domain::{Target, TargetId};
use bytes::{Bytes, BytesMut};
use http_body_util::{BodyExt, Empty};
use hyper_util::rt::TokioIo;
use rustls_platform_verifier::ConfigVerifierExt;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;

use super::net::{connect_tcp_any, deadline_after, peer, Peer};
use super::uptime::USER_AGENT;

/// Body bytes read per hop, at most. A huge or never-ending body stops here.
pub const BODY_CAP: u64 = 5 * 1024 * 1024;

/// One completed fetch.
#[derive(Debug, Clone)]
pub struct FetchReport {
    /// Name lookup, summed across hops; zero for an IP-literal host.
    pub dns: Duration,
    /// TCP connect, summed across hops.
    pub connect: Duration,
    /// TLS handshake, summed across hops; `None` when no hop was https.
    pub tls: Option<Duration>,
    /// Request sent until the response head arrived, summed across hops.
    pub ttfb: Duration,
    /// Response head until the body was read (or the cap reached), summed
    /// across hops.
    pub transfer: Duration,
    /// Sum of every phase of every hop.
    pub total: Duration,
    /// The final hop's body bytes read, at most [`BODY_CAP`]; always
    /// `body.len()`.
    pub bytes: u64,
    /// The final hop's body as read: at most [`BODY_CAP`] bytes, so
    /// `body.len() as u64 == bytes`. Kept so `content` can judge the page
    /// perf already fetched (spec §1).
    pub body: Bytes,
    /// Redirect hops followed.
    pub redirects: u32,
    /// The final response's status.
    pub status: u16,
    /// The final response's headers.
    pub headers: http::HeaderMap,
    /// The URL the final response answered: the target's, or the last
    /// redirect followed. Never put in a reason: it can carry credentials.
    pub url: url::Url,
}

/// Why a fetch produced no report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchFailure {
    /// The site gave no usable response: DNS, connect, TLS handshake
    /// (including a certificate that fails verification), reset or timeout.
    NoResponse(String),
    /// BEACON's own failure: the trust store, or a URL prepare() should have
    /// rejected.
    Beacon(String),
}

/// Fetch `url`, following up to `follow_redirects` hops, the whole fetch
/// (every hop) bounded by `timeout`.
pub async fn fetch(
    url: &url::Url,
    timeout: Duration,
    follow_redirects: u32,
) -> Result<FetchReport, FetchFailure> {
    match tokio::time::timeout(timeout, fetch_hops(url, timeout, follow_redirects)).await {
        Ok(result) => result,
        Err(_) => Err(FetchFailure::NoResponse("timed out".into())),
    }
}

/// One per plugin instance, shared by perf and headers through an Arc.
///
/// Rationale (spec §2, row 2.5): five metrics must not mean five requests
/// per cycle. `perf` calls [`Fetcher::fetch_fresh`] each cycle and
/// `headers` calls [`Fetcher::fetch_recent`], so while `perf` runs at
/// least as often as `headers` (the default), `headers` reads `perf`'s
/// fetch and asks the site for nothing.
///
/// Each target has one slot: the latest completed fetch and its completion
/// time, behind an async lock that a fetch holds for its whole run, so a
/// caller arriving mid-fetch waits for that fetch instead of starting
/// another. The outer map's lock is held only to find or insert a slot,
/// never across an `.await`. A [`FetchFailure::NoResponse`] is kept and
/// shared like a success, so a site that is down is not asked twice.
///
/// The map is keyed per [`TargetId`], one slot per target, and holds only
/// running targets, like `UptimeMetric`'s client cache: [`Fetcher::forget`]
/// (called through `perf`'s and `headers`' `Metric::forget` once the target
/// stops running) drops a removed target's slot. Like that cache, the
/// `Fetcher` outlives a target's restart, so an edited target arrives under
/// the same id. The slot therefore also records what was fetched (URL,
/// timeout, redirect limit) and is reused only for that same request: an
/// edit is fetched afresh, never answered with the old URL's response
/// (slice 1's I7).
#[derive(Debug, Default)]
pub struct Fetcher {
    slots: Mutex<HashMap<TargetId, Arc<tokio::sync::Mutex<Option<Latest>>>>>,
}

/// What a slot's fetch asked for; a stored result answers only this.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    url: url::Url,
    timeout: Duration,
    follow_redirects: u32,
}

impl Request {
    /// The request for `target`, or BEACON's own failure for a target with
    /// no URL (which `prepare` should have rejected).
    fn of(target: &Target, follow_redirects: u32) -> Result<Self, FetchFailure> {
        let url = target
            .url()
            .ok_or_else(|| FetchFailure::Beacon(super::NO_URL.into()))?;
        Ok(Self {
            url: url.clone(),
            timeout: target.timeout,
            follow_redirects,
        })
    }
}

/// A target's latest completed fetch.
#[derive(Debug)]
struct Latest {
    completed: Instant,
    request: Request,
    result: Result<FetchReport, FetchFailure>,
}

impl Fetcher {
    /// Always fetch, but a caller that arrives while a fetch is in flight
    /// waits for it and shares its result.
    pub async fn fetch_fresh(
        &self,
        target: &Target,
        follow_redirects: u32,
    ) -> Result<FetchReport, FetchFailure> {
        let asked = Instant::now();
        let request = Request::of(target, follow_redirects)?;
        let slot = self.slot(&target.id);
        let mut latest = slot.lock().await;
        if let Some(l) = latest.as_ref() {
            // Completed at or after `asked`: it finished while this caller
            // waited for the lock, so it is as fresh as a new fetch.
            if l.request == request && l.completed >= asked {
                return l.result.clone();
            }
        }
        Self::fetch_into(&mut latest, request).await
    }

    /// Reuse the latest fetch if it completed within `max_age`; otherwise
    /// fetch.
    pub async fn fetch_recent(
        &self,
        target: &Target,
        follow_redirects: u32,
        max_age: Duration,
    ) -> Result<FetchReport, FetchFailure> {
        let request = Request::of(target, follow_redirects)?;
        let slot = self.slot(&target.id);
        let mut latest = slot.lock().await;
        if let Some(l) = latest.as_ref() {
            if l.request == request && l.completed.elapsed() <= max_age {
                return l.result.clone();
            }
        }
        Self::fetch_into(&mut latest, request).await
    }

    /// Drop this target's slot. A later fetch recreates it.
    ///
    /// Called only once the target has no running task, so no fetch of it
    /// is in flight; were one to be, it would finish on the dropped slot and
    /// its result would simply not be kept.
    pub fn forget(&self, id: &TargetId) {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(id);
    }

    /// Every target that has a slot.
    #[cfg(any(test, feature = "test-util"))]
    pub fn slot_targets_for_test(&self) -> Vec<TargetId> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    /// This target's slot, inserted empty on first use.
    fn slot(&self, id: &TargetId) -> Arc<tokio::sync::Mutex<Option<Latest>>> {
        self.slots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(id.clone())
            .or_default()
            .clone()
    }

    /// Fetch `request` and store the result in the locked slot.
    async fn fetch_into(
        latest: &mut Option<Latest>,
        request: Request,
    ) -> Result<FetchReport, FetchFailure> {
        let result = fetch(&request.url, request.timeout, request.follow_redirects).await;
        *latest = Some(Latest {
            completed: Instant::now(),
            request,
            result: result.clone(),
        });
        result
    }
}

/// Follow redirects hop by hop, summing each phase across hops.
///
/// A 3xx is followed only while `redirects < follow_redirects` and only when
/// its `Location` resolves to an http or https URL with a host. Otherwise the
/// 3xx is the answer and is judged as it stands: past the limit that ends a
/// redirect loop, and a `Location` BEACON cannot follow stays the site's
/// response rather than becoming BEACON's fault.
async fn fetch_hops(
    url: &url::Url,
    timeout: Duration,
    follow_redirects: u32,
) -> Result<FetchReport, FetchFailure> {
    // Loaded on the first https hop and reused by every later one.
    let mut tls_config = None;
    let mut current = url.clone();
    let mut redirects = 0;
    let (mut dns, mut connect, mut ttfb, mut transfer) = (
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
        Duration::ZERO,
    );
    let mut tls: Option<Duration> = None;
    loop {
        let hop = fetch_once(&current, timeout, &mut tls_config).await?;
        dns += hop.dns;
        connect += hop.connect;
        ttfb += hop.ttfb;
        transfer += hop.transfer;
        if let Some(t) = hop.tls {
            tls = Some(tls.unwrap_or_default() + t);
        }

        let next = if redirects < follow_redirects {
            next_hop(&current, hop.status, &hop.headers)
        } else {
            None
        };
        match next {
            Some(next) => {
                current = next;
                redirects += 1;
            }
            None => {
                return Ok(FetchReport {
                    dns,
                    connect,
                    tls,
                    ttfb,
                    transfer,
                    total: dns + connect + tls.unwrap_or_default() + ttfb + transfer,
                    bytes: hop.body.len() as u64,
                    body: hop.body,
                    redirects,
                    status: hop.status,
                    headers: hop.headers,
                    url: current,
                });
            }
        }
    }
}

/// Where a 3xx response points, if BEACON can follow it: its `Location`
/// resolved against `current`, with an http or https scheme and a host.
fn next_hop(current: &url::Url, status: u16, headers: &http::HeaderMap) -> Option<url::Url> {
    if !(300..400).contains(&status) {
        return None;
    }
    let location = headers.get(http::header::LOCATION)?.to_str().ok()?;
    let next = current.join(location).ok()?;
    let followable = matches!(next.scheme(), "http" | "https") && peer(&next).is_ok();
    followable.then_some(next)
}

/// What one hop observed.
struct Hop {
    dns: Duration,
    connect: Duration,
    tls: Option<Duration>,
    ttfb: Duration,
    transfer: Duration,
    body: Bytes,
    status: u16,
    headers: http::HeaderMap,
}

/// One hop over a fresh connection: DNS, connect, TLS (https only), then the
/// request/response exchange, each timed separately. A name's addresses are
/// tried in the resolver's order, sharing one `timeout`, until one
/// connects; `connect` is that attempt's time alone, so time spent on an
/// address that failed is in no phase.
///
/// Every `NoResponse` reason is built from BEACON's own classification,
/// from hyper and rustls error text, or from the operating system's connect
/// error (which names no address or URL), never from the URL, which can
/// carry credentials.
async fn fetch_once(
    url: &url::Url,
    timeout: Duration,
    tls_config: &mut Option<Arc<rustls::ClientConfig>>,
) -> Result<Hop, FetchFailure> {
    let (peer, server_name) = peer(url).map_err(FetchFailure::Beacon)?;
    let https = match url.scheme() {
        "http" => false,
        "https" => true,
        _ => return Err(FetchFailure::Beacon("unsupported scheme".into())),
    };
    let port = url
        .port_or_known_default()
        .ok_or_else(|| FetchFailure::Beacon("unsupported scheme".into()))?;

    let started = Instant::now();
    let (addrs, dns) = match peer {
        Peer::Name(host) => {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), port))
                .await
                .map(Iterator::collect)
                .unwrap_or_default();
            if addrs.is_empty() {
                return Err(FetchFailure::NoResponse("dns lookup failed".into()));
            }
            (addrs, started.elapsed())
        }
        Peer::Addr(ip) => (vec![SocketAddr::new(ip, port)], Duration::ZERO),
    };

    let (tcp, connect) = connect_tcp_any(&addrs, deadline_after(timeout))
        .await
        .map_err(|reason| FetchFailure::NoResponse(reason.to_string()))?;

    let (exchange, tls) = if https {
        let config = match tls_config {
            Some(config) => config.clone(),
            None => {
                // Loading the trust store is BEACON's own step, not the site's.
                let config =
                    Arc::new(rustls::ClientConfig::with_platform_verifier().map_err(|e| {
                        FetchFailure::Beacon(format!(
                            "could not load the platform trust store: {e}"
                        ))
                    })?);
                *tls_config = Some(config.clone());
                config
            }
        };
        let started = Instant::now();
        // A certificate that fails verification fails here: a response the
        // site gave, never BEACON's fault (Review Focus 1).
        let stream = TlsConnector::from(config)
            .connect(server_name, tcp)
            .await
            .map_err(|e| classify_handshake_error(&e))?;
        let tls = started.elapsed();
        (exchange(stream, url).await?, Some(tls))
    } else {
        (exchange(tcp, url).await?, None)
    };

    Ok(Hop {
        dns,
        connect,
        tls,
        ttfb: exchange.ttfb,
        transfer: exchange.transfer,
        body: exchange.body,
        status: exchange.status,
        headers: exchange.headers,
    })
}

/// Classify a failed TLS handshake: always the site giving no usable
/// response, never BEACON's fault.
///
/// A certificate that fails verification (expired, wrong name, untrusted)
/// surfaces here as an `io::Error`. `uptime` and `tls` already report it as
/// Down, so a metric reading this fetch must see `NoResponse` and skip,
/// neither paging twice nor claiming a BEACON fault (Review Focus 1). The
/// text comes from rustls, which is never given the URL.
pub(crate) fn classify_handshake_error(e: &std::io::Error) -> FetchFailure {
    FetchFailure::NoResponse(format!("tls handshake failed: {e}"))
}

/// What one request/response exchange observed.
struct Exchange {
    ttfb: Duration,
    transfer: Duration,
    /// The body as read, at most [`BODY_CAP`] bytes.
    body: Bytes,
    status: u16,
    headers: http::HeaderMap,
}

/// Aborts the spawned connection task when the exchange ends or is dropped
/// by the fetch's timeout, so a stalled or endless response never outlives
/// the fetch.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Send `GET` for `url`'s path and query over `stream` and read the response,
/// keeping the body up to [`BODY_CAP`] bytes, exactly.
async fn exchange<S>(stream: S, url: &url::Url) -> Result<Exchange, FetchFailure>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|e| FetchFailure::NoResponse(format!("request failed: {e}")))?;
    let _connection = AbortOnDrop(tokio::spawn(async move {
        let _ = connection.await;
    }));

    // hyper is given only the path and query, so its errors never carry the
    // URL; the host goes in the `Host` header.
    let host = url.host_str().unwrap_or_default();
    let host = match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    };
    let request = http::Request::get(&url[url::Position::BeforePath..url::Position::AfterQuery])
        .header(http::header::HOST, host)
        .header(http::header::USER_AGENT, USER_AGENT)
        .header(http::header::ACCEPT, "*/*")
        .header(http::header::CONNECTION, "close")
        .body(Empty::<Bytes>::new())
        .map_err(|e| FetchFailure::Beacon(format!("could not build the request: {e}")))?;

    let started = Instant::now();
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| FetchFailure::NoResponse(format!("request failed: {e}")))?;
    let ttfb = started.elapsed();

    let status = response.status().as_u16();
    let (parts, mut body) = response.into_parts();
    let started = Instant::now();
    let cap = usize::try_from(BODY_CAP).unwrap_or(usize::MAX);
    let mut kept = BytesMut::new();
    while kept.len() < cap {
        let Some(frame) = body.frame().await else {
            break;
        };
        let frame = frame.map_err(|e| FetchFailure::NoResponse(format!("request failed: {e}")))?;
        if let Some(data) = frame.data_ref() {
            // Kept up to the cap, never past it, whatever a frame holds.
            let room = cap - kept.len();
            kept.extend_from_slice(&data[..data.len().min(room)]);
        }
    }
    let transfer = started.elapsed();

    Ok(Exchange {
        ttfb,
        transfer,
        body: kept.freeze(),
        status,
        headers: parts.headers,
    })
}

#[cfg(test)]
mod tests {
    use super::{classify_handshake_error, FetchFailure};

    #[test]
    fn a_failed_handshake_is_no_response_never_a_beacon_fault() {
        let e = std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid peer certificate: Expired",
        );
        let f = classify_handshake_error(&e);
        assert!(
            matches!(&f, FetchFailure::NoResponse(m) if m.contains("invalid peer certificate")),
            "{f:?}"
        );
    }
}
