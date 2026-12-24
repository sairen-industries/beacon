//! HTTP uptime metric.
//!
//! Rationale: `connect_timeout` is separate from the total `timeout` because an
//! endpoint that accepts the TCP connection but never responds is a different
//! failure than DNS or a refused connection — and `DownReason` must tell the
//! customer which one happened.
//!
//! Ported from `crates/core/src/collector/http.rs`'s pre-plugin `HttpCollector`
//! against the `Metric` trait. `expect_status` and `degraded_above` are no
//! longer `Target` fields (Task 3 moved them into per-metric `settings`); they
//! are read per probe through `config_for`, following `TlsMetric`'s pattern
//! exactly — a plugin with two metrics using two different config patterns
//! stops being a usable template for the next one.
//!
//! ## Clients are cached per target, not built per probe
//!
//! v0 built its `reqwest::Client` once, in `HttpCollector::new()`, and reused
//! it for every probe of that collector's one target — "Build one client,
//! reused for its connection pool." An earlier version of this port built a
//! fresh client inside `probe()` on every tick instead, which was wrong in
//! two ways review caught: `pool_idle_timeout` became dead configuration
//! (the pool is dropped at the end of every single probe, so nothing is ever
//! reused), and `started` was captured after the client build but before
//! `.send()`, so every probe's TCP + TLS handshake fell inside the measured
//! window — silently turning `latency_ms` from a steady-state warm-connection
//! number into a cold-handshake number every time. That sample is this
//! product's headline metric and the exact input `BaselineAnalyst` learns
//! "normal" from, so a quiet change to its meaning is the kind of failure
//! this product exists to prevent in *other* systems.
//!
//! `clients` therefore caches one `reqwest::Client` per `TargetId`. A
//! per-target cache rather than one global client because `connect_timeout`
//! is per-target config read via `config_for`, which a single shared client
//! cannot express.
//!
//! ## Client construction is eager, not lazy
//!
//! Review round 2 caught a second-order problem in this cache: the first
//! version filled it lazily, from inside `probe()`, on whichever probe
//! happened to be first. That meant a `reqwest::Client::builder().build()`
//! failure — configuration-shaped, and therefore something that would fail
//! identically on every attempt — could only be discovered deep inside the
//! probe loop, where `Metric::probe` returns `Measurement` unconditionally
//! and cannot propagate a `Result`.
//!
//! `Metric::prepare` builds and caches the client before a target's task is
//! ever spawned. The metric factory (`crates/beacon/src/wiring.rs`) calls it
//! for every applicable metric, and a failure becomes
//! `ApplyFailure::MetricBuild`: a save from the dashboard or the API is
//! refused with a 400 before anything is written (the save's dry run asks
//! the same factory under another target id), and a target written by hand
//! is reported as configured but not running. `probe()` still keeps a
//! fallback for the cache-miss case. It runs during an edit: the factory's
//! `prepare` replaces the target's entry with a client for the new config
//! before `apply` cancels the old task, so the old task's last probe can
//! miss and rebuild the old client, and the new task's first probe then
//! rebuilds the new one. Otherwise it runs only because of a bug that
//! skipped `prepare`. A build failure there reports `Outcome::Unmeasured`:
//! BEACON's own failure is never the target's.

use std::collections::HashMap;
use std::error::Error;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, StatusMatcher, Target, TargetId};
use beacon_core::notify::headline::format_duration;
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use super::{because, host};

/// Per-target configuration, deserialised from `[target.settings.web-vitals.uptime]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UptimeConfig {
    /// Deadline for establishing the TCP connection.
    #[serde(with = "humantime_serde")]
    pub connect_timeout: Duration,
    /// Exact status expected. `None` means "any 2xx."
    pub expect_status: Option<u16>,
    /// Latency above which an otherwise-successful response is Degraded.
    ///
    /// Defaults to `None` (no ceiling). Per the spec this should default to
    /// `None` when `perf` is enabled on the same target so uptime and perf do
    /// not double-alert on latency; with only uptime and tls in this slice
    /// there is no `perf` metric yet, so this keeps v0's default of no
    /// ceiling. If both `degraded_above` here and a future `perf` threshold
    /// are ever configured on the same target, that is logged as a warning
    /// rather than silently double-alerting.
    #[serde(default, with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
    /// How often to probe.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Redirects to follow before judging the response. 0 (the default)
    /// judges the first response, so a 301 is Down unless `expect_status`
    /// names it.
    #[serde(default)]
    pub follow_redirects: u32,
}

impl Default for UptimeConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(5),
            expect_status: None,
            degraded_above: None,
            interval: Duration::from_secs(30),
            follow_redirects: 0,
        }
    }
}

/// Failure building a `reqwest::Client`.
///
/// This is BEACON's own fault, not the target's — a probe that cannot even
/// build its HTTP client has not measured anything about the target's
/// health. It is a startup-class, configuration-shaped failure (it would
/// fail identically on every subsequent attempt for the same target), so
/// `Metric::prepare` surfaces it as a `PrepareError` before a target's task
/// is ever spawned, matching v0's `HttpCollector::new()`. If it is still
/// somehow reached from inside a probe, `client_failure` reports it as
/// Unmeasured.
#[derive(Debug, thiserror::Error)]
#[error("could not build the HTTP client: {0}")]
pub struct ClientBuildError(String);

/// Probes HTTP endpoints for uptime and latency.
///
/// Holds only the default config: one `UptimeMetric` serves every target, so
/// per-target settings are read from the `Target` on each probe rather than
/// baked in at construction (see `config_for`).
///
/// Caches one `reqwest::Client` per target, built for that target's timeouts
/// and redirect limit, normally built eagerly by `Metric::prepare` before the
/// target is ever probed (see the module doc for why this is not a fresh
/// client per probe, and not one shared client for every target).
/// `client_for` will still build-and-cache lazily on a miss as a fallback.
/// In production that path runs only during an edit, when the old task's
/// last probe finds the entry already replaced for the new config (see the
/// module doc), or after a bug that skipped `prepare` — see `probe`'s
/// defensive arm. `Mutex`, not `RwLock`: the cache is only ever momentarily
/// locked to look up or replace one entry, never held across an `.await`, so
/// there is no contention this would meaningfully reduce.
///
/// ## I7: one client per target, rebuilt when its `ClientKey` changes
///
/// `UptimeMetric` is one process-wide instance (`WebVitalsPlugin` builds it
/// once and `metric_factory_for` in `crates/beacon/src/wiring.rs` shares it),
/// so it outlives every `Supervisor::apply` restart of any target's task. A
/// cache that returned a target's client whatever it was built for would
/// therefore outlive the very restart that is supposed to pick up a config
/// change: restarting the *task* respawns `run_target` with a fresh
/// `Target`, but `probe()` still calls back into this same long-lived
/// `UptimeMetric`, and an operator who edits `connect_timeout` in the GUI
/// would get a 200, see "target replaced" in the logs, and silently still be
/// probed with the old value until the whole container restarts.
///
/// Each entry therefore records the [`ClientKey`] it was built for
/// (`connect_timeout`, `timeout`, `follow_redirects`: the client's redirect
/// policy is fixed when it is built). A target whose key no longer matches
/// gets a fresh client that **replaces** the old one, so an edit never
/// leaves a stale client behind, and `Metric::forget` drops a removed
/// target's entry. `metric_factory_for` also forgets a target whose build
/// fails after this prepare cached its client, so the cache holds at most
/// one client per running target. A running target forgotten that way (an
/// edit that failed to build) gets its client rebuilt on its next probe.
#[derive(Debug, Default)]
pub struct UptimeMetric {
    defaults: UptimeConfig,
    clients: Mutex<HashMap<TargetId, (ClientKey, reqwest::Client)>>,
}

/// What a cached client was built for; a mismatch rebuilds it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClientKey {
    connect_timeout: Duration,
    timeout: Duration,
    follow_redirects: u32,
}

impl UptimeMetric {
    /// This target's config, falling back to defaults.
    ///
    /// A malformed settings block warns and falls back rather than failing the
    /// probe: one operator typo must not stop a target being watched.
    fn config_for(&self, target: &Target) -> UptimeConfig {
        match target.metric_settings("web-vitals", "uptime") {
            Some(value) => match value.clone().try_into() {
                Ok(config) => config,
                Err(e) => {
                    tracing::warn!(
                        target = %target.name,
                        error = %e,
                        "invalid [target.settings.web-vitals.uptime]; using defaults"
                    );
                    self.defaults.clone()
                }
            },
            None => self.defaults.clone(),
        }
    }

    /// This target's cached client, building and caching one on first use.
    ///
    /// The client is built once per target and reused after — see the module
    /// doc for why that matters for both the connection pool and the accuracy
    /// of `latency_ms`. It is rebuilt, replacing the cached one, whenever the
    /// target's `(connect_timeout, timeout, follow_redirects)` no longer
    /// matches what it was built for: see I7's doc above for why an edit must
    /// not keep the old client. "First probe of this target" and "this
    /// target's timeout was just changed" need no distinction between them.
    fn client_for(
        &self,
        target: &Target,
        config: &UptimeConfig,
    ) -> Result<reqwest::Client, ClientBuildError> {
        let key = ClientKey {
            connect_timeout: config.connect_timeout,
            timeout: target.timeout,
            follow_redirects: config.follow_redirects,
        };
        let mut clients = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        if let Some((built_for, client)) = clients.get(&target.id) {
            if *built_for == key {
                return Ok(client.clone());
            }
        }

        let client = build_client(
            key.connect_timeout,
            key.timeout,
            key.follow_redirects,
            USER_AGENT,
        )?;

        clients.insert(target.id.clone(), (key, client.clone()));
        Ok(client)
    }
}

#[cfg(any(test, feature = "test-util"))]
impl UptimeMetric {
    /// The target of every cached client, one entry per client.
    pub fn cached_targets_for_test(&self) -> Vec<TargetId> {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .keys()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
impl UptimeMetric {
    /// What `id`'s cached client was built for, as
    /// `(connect_timeout, timeout, follow_redirects)`: one entry, or none.
    fn cached_keys_for_test(&self, id: &TargetId) -> Vec<(Duration, Duration, u32)> {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(id)
            .map(|(k, _)| (k.connect_timeout, k.timeout, k.follow_redirects))
            .into_iter()
            .collect()
    }
}

/// A client that could not be built inside `probe`: BEACON's own failure,
/// reported as Unmeasured so it can neither page anyone about a healthy site
/// nor reset a real outage's failure streak.
fn client_failure(e: ClientBuildError) -> Measurement {
    Measurement {
        outcome: Outcome::Unmeasured {
            reason: e.to_string(),
        },
        latency: None,
        samples: Vec::new(),
    }
}

/// This binary's fixed User-Agent header, shared with `fetch` so every probe
/// identifies itself the same way.
pub(crate) const USER_AGENT: &str = concat!("beacon/", env!("CARGO_PKG_VERSION"));

/// Build one `reqwest::Client` with BEACON's fixed policy (a bounded idle
/// pool) plus this target's timeouts and redirect limit: none followed when
/// `follow_redirects` is 0, else up to that many. Past the limit the policy
/// stops rather than errors, so reqwest returns the last 3xx as the response
/// and it is judged as it stands (see `redirect_policy`).
///
/// Free function, parameterised on `user_agent`, so the one realistic way a
/// `ClientBuilder::build()` call can fail in this codebase — an invalid
/// `user_agent` header value, which `reqwest` validates eagerly and surfaces
/// from `build()` — is exercised directly by a test, without needing to
/// fake a TLS backend or resolver failure.
fn build_client(
    connect_timeout: Duration,
    timeout: Duration,
    follow_redirects: u32,
    user_agent: &str,
) -> Result<reqwest::Client, ClientBuildError> {
    reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .timeout(timeout)
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(redirect_policy(follow_redirects))
        .user_agent(user_agent)
        .build()
        .map_err(|e| ClientBuildError(e.to_string()))
}

/// The redirect policy for a `follow_redirects` limit.
///
/// Not `Policy::limited(n)`: at its limit that returns an `Error` ("too many
/// redirects"), not the response, which `classify_error` would report as a
/// failed request, and which would page even when `expect_status` names
/// that 3xx. Spec section 5 judges the last 3xx as it stands, so this policy
/// stops instead. The bound matches `limited`'s: reqwest's `previous()`
/// holds the initial URL plus every URL already followed, so it is `n` long
/// on the `n`th redirect, which is still followed, and longer on the next.
///
/// A 3xx whose `Location` is not http or https also stops rather than
/// follows: reqwest would error on the scheme, which `classify_error` would
/// again report as a failed request. This matches `fetch`'s `next_hop`,
/// which judges an unfollowable 3xx as it stands.
fn redirect_policy(follow_redirects: u32) -> reqwest::redirect::Policy {
    match follow_redirects {
        0 => reqwest::redirect::Policy::none(),
        n => {
            let limit = n as usize;
            reqwest::redirect::Policy::custom(move |attempt| {
                let followable = matches!(attempt.url().scheme(), "http" | "https");
                if !followable || attempt.previous().len() > limit {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            })
        }
    }
}

/// Decide Up vs Degraded for an accepted response.
///
/// Free function so the latency policy is testable without a network.
fn classify_success(status: u16, latency: Duration, degraded_above: Option<Duration>) -> Outcome {
    match degraded_above {
        Some(limit) if latency > limit => Outcome::Degraded {
            status,
            reason: Some(format!(
                "responded in {} ms, over the {} limit",
                latency.as_millis(),
                humantime_serde::re::humantime::format_duration(limit)
            )),
        },
        _ => Outcome::Up { status },
    }
}

/// Which status matcher a resolved `expect_status` implies.
fn status_matcher(expect_status: Option<u16>) -> StatusMatcher {
    match expect_status {
        Some(status) => StatusMatcher::Exact(status),
        None => StatusMatcher::Success,
    }
}

/// Flatten an error and its `source()` chain into one lowercase string.
///
/// reqwest's own `Display` is always the generic "error sending request for
/// url (...)" wrapper; the layer that actually failed is named several levels
/// down the chain, so classification has to look there.
fn error_chain_text(err: &(dyn Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(inner) = source {
        text.push_str(" | ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text.to_lowercase()
}

/// The innermost source of `err`, or "no further detail" when it has none.
///
/// Never the error's own text: that is reqwest's generic wrapper, which
/// embeds the target URL, and a URL may carry basic-auth credentials. Only
/// the innermost source names the actual failure, so it is the only part
/// safe to surface.
fn innermost_source_text(err: &(dyn Error + 'static)) -> String {
    let mut deepest = None;
    let mut source = err.source();
    while let Some(inner) = source {
        deepest = Some(inner.to_string());
        source = inner.source();
    }
    deepest.unwrap_or_else(|| "no further detail".to_string())
}

/// Map flattened chain text to the layer that failed.
///
/// Free function taking `&str` so every branch is unit-testable without
/// constructing a `reqwest::Error`, which is impractical in a test.
///
/// `chain` is the full error chain used for pattern matching.
/// `detail` is the innermost error message used in payloads, never the full chain which may
/// contain credentials from the target URL. `timed_out` is reqwest's
/// `is_timeout()`.
///
/// A connect error none of the patterns recognise is ConnectTimeout only
/// when `timed_out` or the chain says "timed out". Anything else ("no route
/// to host", "network is unreachable", which fail at once) is
/// `Check("could not connect: {detail}")`, never the nearest timeout. It is
/// built by `net::could_not_connect`, the one wording `tls` and the measured
/// fetch use too, and the host plugin's.
fn classify_connect_failure(chain: &str, detail: &str, timed_out: bool) -> DownReason {
    // TLS first: its evidence is specific, whereas "dns" can appear in the
    // chain merely because the target's hostname contains it.
    if chain.contains("tls") || chain.contains("certificate") || chain.contains("handshake") {
        DownReason::Tls(detail.to_string())
    } else if chain.contains("refused") {
        DownReason::ConnectRefused
    } else if chain.contains("dns")
        || chain.contains("resolving")
        || chain.contains("lookup address")
    {
        // Fallback DNS matcher: is_dns() in classify_error handles the typed
        // predicate on platforms that support it, so this text-matching is now
        // a backup for wasm targets where is_dns() is cfg-gated off.
        DownReason::Dns
    } else if timed_out || chain.contains("timed out") {
        DownReason::ConnectTimeout
    } else {
        super::net::could_not_connect(&detail)
    }
}

/// Map a transport failure to the layer that failed.
///
/// Free function so the mapping is testable without HTTP mocking. A
/// failure that is none of a timeout, DNS or a connect error (a connection
/// reset, or closed without an answer) is
/// `Check("the request failed: {detail}")`, the host plugin's wording: it
/// is still Down, but it is not called a timeout.
fn classify_error(err: &reqwest::Error) -> DownReason {
    // Check timeout BEFORE connect: a request that connected and then timed out
    // waiting for a response is a different failure than never connecting.
    if err.is_timeout() && !err.is_connect() {
        return DownReason::ResponseTimeout;
    }

    // Typed predicate first: it downcasts to reqwest's own DnsError rather than
    // matching text, so a target whose hostname contains "dns" cannot be
    // misclassified.
    if err.is_dns() {
        return DownReason::Dns;
    }

    if err.is_connect() {
        return classify_connect_failure(
            &error_chain_text(err),
            &innermost_source_text(err),
            err.is_timeout(),
        );
    }
    DownReason::Check(format!(
        "the request failed: {}",
        innermost_source_text(err)
    ))
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new("latency_ms", Unit::Ms, "Response time")];

#[async_trait]
impl Metric for UptimeMetric {
    fn id(&self) -> &str {
        "uptime"
    }

    /// Whether the site answers at all: a Down here is the site being gone.
    fn is_availability(&self) -> bool {
        true
    }

    /// The default cadence. Per-target overrides are applied by
    /// `crates/beacon/src/wiring.rs::metric_factory_for`, via
    /// `Target::resolve_metric_interval` reading the `interval` key under
    /// `[target.settings.web-vitals.uptime]` — not by `config_for`, which
    /// this metric's own `probe()` still calls separately for its other
    /// fields (`connect_timeout`, `expect_status`, `degraded_above`).
    fn interval(&self) -> Duration {
        self.defaults.interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// URL targets only: a host has no web page to fetch.
    fn applies_to(&self, target: &Target) -> bool {
        target.url().is_some()
    }

    /// Build and cache this target's HTTP client before its task starts. A
    /// build failure is configuration-shaped (it would fail identically on
    /// every probe), so it fails the target loudly here instead, as does a
    /// target with no URL.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        let config = self.config_for(target);
        self.client_for(target, &config)
            .map(|_| ())
            .map_err(|e| PrepareError(e.to_string()))
    }

    /// Drop this target's client: it no longer runs, and a re-added target
    /// is prepared afresh.
    fn forget(&self, target: &TargetId) {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(target);
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let config = self.config_for(target);

        // Defensive: `prepare` built and cached this client before the task
        // started. A miss means an edit replaced the entry before this
        // (old) task was cancelled, an edit that failed to build had it
        // forgotten, or a caller skipped `prepare`; a build
        // failure either way is BEACON's fault, never the target's:
        // Unmeasured.
        let client = match self.client_for(target, &config) {
            Ok(c) => c,
            Err(e) => {
                tracing::error!(target = %target.name, error = %e, "could not build HTTP client inside probe(); prepare() should have built it");
                return client_failure(e);
            }
        };

        let Some(url) = target.url() else {
            return Measurement {
                outcome: Outcome::Unmeasured {
                    reason: super::NO_URL.into(),
                },
                latency: None,
                samples: Vec::new(),
            };
        };
        let started = Instant::now();
        let response = client.get(url.clone()).timeout(target.timeout).send().await;
        let latency = started.elapsed();

        let matcher = status_matcher(config.expect_status);
        let outcome = match response {
            Ok(resp) => {
                let status = resp.status().as_u16();
                if matcher.matches(status) {
                    classify_success(status, latency, config.degraded_above)
                } else {
                    Outcome::Down {
                        reason: DownReason::BadStatus(status),
                    }
                }
            }
            Err(err) => Outcome::Down {
                reason: classify_error(&err),
            },
        };

        Measurement {
            outcome,
            latency: Some(latency),
            samples: vec![("latency_ms".into(), latency.as_secs_f64() * 1000.0)],
        }
    }

    /// Says whether the site answers, and on recovery for how long it did not.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        Some(match facts.change {
            AlertChange::Down => because(format!("{host} is not responding"), facts.reason),
            AlertChange::Recovered => match facts.outage {
                Some(outage) => format!(
                    "{host} is back up after {}",
                    format_duration(outage.duration)
                ),
                None => format!("{host} is back up"),
            },
            AlertChange::Degraded => format!("{host} is responding slowly"),
            AlertChange::Improved => format!("{host} is responding normally again"),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use beacon_core::domain::{DownReason, Outcome, StatusMatcher};
    use beacon_core::plugin::Metric;

    use super::{
        build_client, classify_connect_failure, classify_success, status_matcher, UptimeConfig,
    };

    #[test]
    fn status_matcher_accepts_any_2xx_by_default() {
        let matcher = status_matcher(None);
        assert!(matcher.matches(200));
        assert!(matcher.matches(204));
        assert!(!matcher.matches(301));
        assert!(!matcher.matches(500));
    }

    #[test]
    fn exact_matcher_accepts_only_that_status() {
        let matcher = status_matcher(Some(418));
        assert!(matcher.matches(418));
        assert!(!matcher.matches(200));
    }

    #[test]
    fn redirect_is_down_not_up() {
        // A 301 to a parked domain is a real outage the customer must see.
        assert!(!StatusMatcher::Success.matches(301));
    }

    #[test]
    fn slow_success_is_degraded_when_over_threshold() {
        let outcome = classify_success(200, Duration::from_secs(3), Some(Duration::from_secs(2)));
        assert_eq!(
            outcome,
            Outcome::Degraded {
                status: 200,
                reason: Some("responded in 3000 ms, over the 2s limit".to_string())
            }
        );
    }

    #[test]
    fn fast_success_is_up() {
        let outcome =
            classify_success(200, Duration::from_millis(50), Some(Duration::from_secs(2)));
        assert_eq!(outcome, Outcome::Up { status: 200 });
    }

    #[test]
    fn success_is_up_when_no_degraded_threshold_configured() {
        let outcome = classify_success(200, Duration::from_secs(30), None);
        assert_eq!(outcome, Outcome::Up { status: 200 });
    }

    #[test]
    fn dns_failure_is_classified_as_dns() {
        let chain = "error sending request for url (http://x.invalid/) | client error (connect) \
                     | dns error | error resolving dns | failed to lookup address information";
        let detail = "failed to lookup address information";
        assert_eq!(
            classify_connect_failure(chain, detail, false),
            DownReason::Dns
        );
    }

    #[test]
    fn refused_connection_is_classified_as_refused() {
        let chain =
            "error sending request for url (http://127.0.0.1:65530/) | client error (connect) \
                     | tcp connect error | connection refused (os error 61)";
        let detail = "connection refused (os error 61)";
        assert_eq!(
            classify_connect_failure(chain, detail, false),
            DownReason::ConnectRefused
        );
    }

    /// Ruling 5: a connect failure that is not a timeout ("no route to
    /// host" fails at once) names itself instead of reading as one.
    #[test]
    fn an_unrecognised_connect_failure_names_itself() {
        assert_eq!(
            classify_connect_failure(
                "client error (connect) | no route to host (os error 113)",
                "no route to host (os error 113)",
                false
            ),
            DownReason::Check("could not connect: no route to host (os error 113)".into())
        );
    }

    #[test]
    fn a_connect_timeout_is_still_a_connect_timeout() {
        assert_eq!(
            classify_connect_failure(
                "client error (connect) | something unfamiliar",
                "something unfamiliar",
                true
            ),
            DownReason::ConnectTimeout
        );
        assert_eq!(
            classify_connect_failure(
                "client error (connect) | tcp connect error | operation timed out",
                "operation timed out",
                false
            ),
            DownReason::ConnectTimeout
        );
    }

    #[test]
    fn tls_failure_is_classified_as_tls() {
        let chain = "error sending request for url (http://x.test/) | client error (connect) | \
                     tls error | tls handshake failed";
        let detail = "tls handshake failed";
        let reason = classify_connect_failure(chain, detail, false);
        match reason {
            DownReason::Tls(_) => (),
            _ => panic!("expected Tls variant, got {:?}", reason),
        }
    }

    #[test]
    fn tls_payload_never_contains_the_target_url() {
        let chain = "error sending request for url (https://admin:hunter2@example.com/health) | \
                     client error (connect) | tls handshake failed: certificate expired";
        let detail = "tls handshake failed: certificate expired";

        let reason = classify_connect_failure(chain, detail, false);

        match reason {
            DownReason::Tls(payload) => {
                assert!(
                    !payload.contains("hunter2"),
                    "credentials leaked into the payload: {payload}"
                );
                assert!(
                    !payload.contains("admin"),
                    "credentials leaked into the payload: {payload}"
                );
                assert!(
                    !payload.contains("example.com"),
                    "target url leaked into the payload: {payload}"
                );
            }
            other => panic!("expected Tls, got {other:?}"),
        }
    }

    #[test]
    fn a_hostname_containing_dns_does_not_force_a_dns_verdict() {
        // A TLS failure on a host literally named "dns1.corp.example.com". The
        // chain contains "dns" only because of the hostname, so the fallback
        // matcher must not let that outvote the TLS evidence.
        let chain = "error sending request for url (https://dns1.corp.example.com/health) | \
                     client error (connect) | invalid peer certificate: notvalidforname";
        let detail = "invalid peer certificate: notvalidforname";

        let reason = classify_connect_failure(chain, detail, false);

        assert!(
            matches!(reason, DownReason::Tls(_)),
            "a certificate failure on a dns-named host must report Tls, got {reason:?}"
        );
    }

    #[test]
    fn default_config_matches_v0_behaviour() {
        let config = UptimeConfig::default();
        assert_eq!(config.connect_timeout, Duration::from_secs(5));
        assert_eq!(config.expect_status, None);
        assert_eq!(config.degraded_above, None);
        assert_eq!(config.interval, Duration::from_secs(30));
    }

    fn sample_target(name: &str) -> beacon_core::domain::Target {
        beacon_core::domain::Target {
            id: beacon_core::domain::TargetId(name.into()),
            name: name.into(),
            address: beacon_core::domain::Address::Url("https://example.com".parse().unwrap()),
            interval: Duration::from_secs(30),
            timeout: Duration::from_secs(10),
            failure_threshold: 3,
            recovery_threshold: 2,
            degraded_threshold: 2,
            alert_cooldown: Duration::from_secs(300),
            remind_every: None,
            settings: Default::default(),
            scope: Default::default(),
        }
    }

    #[test]
    fn two_probes_of_the_same_target_reuse_one_cached_client() {
        let metric = super::UptimeMetric::default();
        let target = sample_target("t");
        let config = UptimeConfig::default();

        let first = metric.client_for(&target, &config).unwrap();
        let second = metric.client_for(&target, &config).unwrap();

        // reqwest::Client is a cheap Arc-backed handle; two calls for the same
        // target must return clones of the one cached entry, not two
        // independently built clients each with their own dead connection
        // pool. `Arc::ptr_eq`-style identity isn't exposed by reqwest, so the
        // cache's own size is the observable proxy: it must still hold
        // exactly one entry after a second probe of the same target.
        drop(first);
        drop(second);
        let clients = metric.clients.lock().unwrap();
        assert_eq!(
            clients.len(),
            1,
            "one target must cache exactly one client, however many times it is probed"
        );
    }

    #[test]
    fn two_different_targets_each_get_their_own_cached_client() {
        let metric = super::UptimeMetric::default();
        let config = UptimeConfig::default();

        metric.client_for(&sample_target("a"), &config).unwrap();
        metric.client_for(&sample_target("b"), &config).unwrap();

        let clients = metric.clients.lock().unwrap();
        assert_eq!(
            clients.len(),
            2,
            "each target must get its own cached client"
        );
    }

    /// I7: a `connect_timeout` change for the *same* target must not reuse
    /// the old cached client. `UptimeMetric` is process-wide (see
    /// `metric_factory_for` in `crates/beacon/src/wiring.rs`) and outlives any
    /// single target task's restart, so a cache that ignored the timeout
    /// would keep serving the stale client forever after a
    /// `Supervisor::apply` restart — silently defeating a config change this
    /// metric's own doc claimed *was* picked up on restart. This proves the
    /// target's one cached client is rebuilt for the new timeout, and that
    /// the old one is replaced rather than left behind (row 6.5).
    #[test]
    fn a_changed_connect_timeout_for_the_same_target_gets_a_fresh_client_not_the_stale_one() {
        let metric = super::UptimeMetric::default();
        let target = sample_target("t");

        let original = UptimeConfig {
            connect_timeout: Duration::from_secs(5),
            ..UptimeConfig::default()
        };
        metric.client_for(&target, &original).unwrap();
        assert_eq!(metric.clients.lock().unwrap().len(), 1);

        // Same TargetId, same Target.timeout, but a different connect_timeout
        // -- exactly what an operator editing this field in the GUI produces
        // on the next `Supervisor::apply` restart of this target's task.
        let edited = UptimeConfig {
            connect_timeout: Duration::from_secs(30),
            ..UptimeConfig::default()
        };
        metric.client_for(&target, &edited).unwrap();

        assert_eq!(
            metric.cached_keys_for_test(&target.id),
            vec![(Duration::from_secs(30), target.timeout, 0)],
            "a changed connect_timeout must replace the client built under the old timeout with \
             one built under the new, not reuse it or keep both"
        );
    }

    #[test]
    fn a_client_failure_inside_probe_is_unmeasured_never_down() {
        let measurement = super::client_failure(super::ClientBuildError("boom".into()));
        assert!(
            matches!(&measurement.outcome, Outcome::Unmeasured { reason } if reason.contains("could not build the HTTP client")),
            "BEACON's own failure must not be reported as the target's: {:?}",
            measurement.outcome
        );
    }

    #[test]
    fn prepare_populates_the_cache_before_any_probe() {
        let metric = super::UptimeMetric::default();
        let target = sample_target("eager");

        // Nothing cached yet.
        assert_eq!(metric.clients.lock().unwrap().len(), 0);

        metric.prepare(&target).unwrap();

        // Eager construction must have populated the cache, proving a
        // subsequent probe of this target will hit `client_for`'s cache-hit
        // branch rather than building (and risking failing to build) inside
        // the probe path.
        assert_eq!(metric.clients.lock().unwrap().len(), 1);
        let expected_key = (
            UptimeConfig::default().connect_timeout,
            target.timeout,
            UptimeConfig::default().follow_redirects,
        );
        assert_eq!(metric.cached_keys_for_test(&target.id), vec![expected_key]);
    }

    #[test]
    fn a_client_that_cannot_be_built_is_rejected_before_any_probe() {
        // The one realistic way `reqwest::ClientBuilder::build()` fails in
        // this codebase: `.user_agent()` validates its argument eagerly and
        // stores the error for `build()` to return, so a header value
        // containing a byte that is not valid in an HTTP header (a raw
        // newline) reproduces a genuine `build()` failure deterministically,
        // without needing to fake a TLS backend or resolver failure.
        let result = build_client(
            Duration::from_secs(5),
            Duration::from_secs(10),
            0,
            "not\na-valid-header",
        );

        assert!(
            result.is_err(),
            "an invalid user-agent header must fail client construction"
        );
    }

    #[test]
    fn prepare_leaves_exactly_one_cached_client() {
        // The contract the metric factory in crates/beacon/src/wiring.rs
        // relies on: `prepare` returns `Ok` only after building and caching
        // this target's client, so `probe()` hits the cache. `build_client`'s
        // failure path is proven directly by
        // `a_client_that_cannot_be_built_is_rejected_before_any_probe`:
        // `UptimeConfig` has no field that can express an invalid
        // user-agent, which is fixed at compile time in production.
        let metric = super::UptimeMetric::default();
        let target = sample_target("eager-ok");

        assert!(metric.prepare(&target).is_ok());
        assert_eq!(metric.clients.lock().unwrap().len(), 1);
    }
}
