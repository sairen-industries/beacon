//! Example metric: TCP port reachability with a latency threshold.
//!
//! Rationale: this is deliberately the smallest metric that still exercises
//! every seam a real one needs -- a per-target settings block read fresh on
//! each probe (`config_for`), a threshold that turns a slow-but-successful
//! probe into `Degraded`, and failure classification that distinguishes DNS
//! resolution from a refused or timed-out TCP connection. Copy this file's
//! *shape*, not necessarily TCP: an API-polling metric, a queue-depth
//! metric, whatever your plugin measures, all follow the same skeleton.
//!
//! Modelled on `crates/plugin-web-vitals/src/metrics/tls.rs`, which is the
//! simpler of that plugin's two metrics (no per-target client cache). When
//! your metric *does* hold a resource that is expensive or fallible to
//! build, such as an HTTP client, build it in `Metric::prepare`, which the
//! metric factory in `crates/beacon/src/wiring.rs` runs before the target's
//! task starts -- never lazily inside `probe`. `UptimeMetric::prepare` in
//! `uptime.rs` is the worked example.

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use beacon_core::domain::{Address, DownReason, Outcome, Target};
use beacon_core::plugin::{Measurement, Metric, Sample, Unit};
use serde::Deserialize;

/// Per-target configuration, deserialised from
/// `[target.settings.<plugin-id>.example]`.
///
/// `deny_unknown_fields` is deliberate: an operator's typo'd key (`itnerval`
/// for `interval`) must be a loud warning, not a silently-ignored no-op --
/// see `config_for` below, and README.md's "must not" list.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExampleConfig {
    /// TCP port to probe. Rename or repurpose this field for what your
    /// metric actually measures; it exists here only to give `config_for`
    /// something real to read.
    pub port: u16,
    /// Deadline for the whole probe (DNS + connect).
    #[serde(with = "humantime_serde")]
    pub timeout: Duration,
    /// Latency above which a successful connection counts as Degraded.
    #[serde(with = "humantime_serde")]
    pub degraded_above: Duration,
    /// How often to probe.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
}

impl Default for ExampleConfig {
    fn default() -> Self {
        Self {
            port: 443,
            timeout: Duration::from_secs(5),
            degraded_above: Duration::from_secs(1),
            interval: Duration::from_secs(30),
        }
    }
}

/// Probes TCP reachability of `target`'s host on a configured port.
///
/// Holds only the default config: one instance serves every target, so
/// per-target settings are read fresh from the `Target` on each probe via
/// `config_for` rather than baked in at construction. Both metrics in
/// `plugin-web-vitals` share this shape deliberately -- see that crate's
/// `uptime.rs` and `tls.rs` -- so a new plugin's metric should too, or the
/// template stops being a template.
///
/// If your metric needs to hold something expensive to build (an HTTP
/// client, a parsed credentials file), build it eagerly in `Metric::prepare`,
/// never lazily inside `probe` -- see README.md's "must not" list, item 1,
/// and `UptimeMetric`'s `prepare` for the pattern.
#[derive(Debug, Default)]
pub struct ExampleMetric {
    defaults: ExampleConfig,
}

impl ExampleMetric {
    /// This target's config, falling back to defaults.
    ///
    /// A malformed settings block warns and falls back rather than failing
    /// the probe: one operator typo must not stop a target being watched.
    /// Replace `"template"` and `"example"` below with your plugin's and
    /// metric's real ids when you copy this file.
    fn config_for(&self, target: &Target) -> ExampleConfig {
        match target.metric_settings("template", "example") {
            Some(value) => match value.clone().try_into() {
                Ok(config) => config,
                Err(e) => {
                    tracing::warn!(
                        target = %target.name,
                        error = %e,
                        "invalid [target.settings.template.example]; using defaults"
                    );
                    self.defaults.clone()
                }
            },
            None => self.defaults.clone(),
        }
    }
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[Sample::new("connect_ms", Unit::Ms, "Connect time")];

#[async_trait]
impl Metric for ExampleMetric {
    fn id(&self) -> &str {
        "example"
    }

    /// The default cadence. Per-target overrides are applied by the real
    /// `plugin_for`/`MetricFactory` wiring in `crates/beacon/src/wiring.rs`,
    /// via `Target::resolve_metric_interval` reading the `interval` key
    /// under `[target.settings.<plugin-id>.example]` — not by `config_for`,
    /// which this metric's own `probe()` still calls separately for its
    /// other fields.
    fn interval(&self) -> Duration {
        self.defaults.interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A TCP connect measures a website's host and a host target alike, so
    /// both kinds apply. Every kind is matched by name, with no `_ =>` arm,
    /// so a new address kind is a compile error here: decide whether it
    /// applies, then list the kinds that do in `UiManifest.target_kinds`
    /// (`src/ui/manifest.rs`), or the target form hides this metric's
    /// settings for them.
    fn applies_to(&self, target: &Target) -> bool {
        match &target.address {
            Address::Url(_) => true,
            Address::Host { .. } => true,
            // A heartbeat is a job that calls BEACON: there is no port
            // to connect to.
            Address::Heartbeat { .. } => false,
        }
    }

    /// Never returns `Result`: a failed measurement is a successful
    /// measurement of a failing thing, so an unreachable port is
    /// `Outcome::Down`. A failure on BEACON's side (its own client, trust
    /// store or configuration, not the target) is `Outcome::Unmeasured
    /// { reason }`, never `Down` or `Up` -- see README.md's "must not" list,
    /// item 1. This metric's one `Unmeasured` is a target it was never meant
    /// to probe: a heartbeat has no host, and saying `Down(Dns)` for it would
    /// show BEACON's own wiring fault as the customer's DNS outage. The
    /// scheduler adds the key and the time.
    async fn probe(&self, target: &Target) -> Measurement {
        let config = self.config_for(target);
        let Some((host, port)) = endpoint(target, &config) else {
            return Measurement {
                outcome: Outcome::Unmeasured {
                    reason: "example needs a URL or host target; applies_to should have \
                             excluded this target"
                        .to_string(),
                },
                latency: None,
                samples: vec![],
            };
        };

        match probe_port(host, port, &config).await {
            Ok(latency) => {
                let outcome = if latency > config.degraded_above {
                    Outcome::Degraded {
                        status: 0,
                        reason: Some(format!(
                            "answered in {} ms, over the {} limit",
                            latency.as_millis(),
                            humantime_serde::re::humantime::format_duration(config.degraded_above)
                        )),
                    }
                } else {
                    Outcome::Up { status: 0 }
                };
                Measurement {
                    outcome,
                    latency: Some(latency),
                    samples: vec![("connect_ms".into(), latency.as_secs_f64() * 1000.0)],
                }
            }
            Err(reason) => Measurement {
                outcome: Outcome::Down { reason },
                latency: None,
                samples: vec![],
            },
        }
    }

    // `describe` is left to the trait's default here, which returns `None`:
    // every alert this metric raises then gets core's generic headline, such
    // as "shop: example is down: connection refused". That is always correct,
    // so a new metric can ship without one.
    //
    // Write one when your metric can say what failed in the words of whoever
    // is paged, faster than the generic line: name what is judged (usually
    // the target's host) and put the reason's text after it. It is pure and
    // cheap (called once per alert, no I/O), and returns `None` for any
    // change it has nothing better to say about, which falls back to core's
    // line. `AlertFacts` carries the `change` (`Down`, `Recovered`,
    // `Degraded` or `Improved`), the `DownReason`, the triggering probe's
    // samples and, on a recovery from Down, the `outage` with its duration.
    // For this metric it could read:
    //
    //     fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
    //         let (host, port) = match &target.address {
    //             Address::Url(url) => (url.host_str()?.to_string(), self.config_for(target).port),
    //             Address::Host { host, port } => {
    //                 (host.to_string(), port.unwrap_or(self.config_for(target).port))
    //             }
    //             Address::Heartbeat { .. } => return None,
    //         };
    //         match (facts.change, facts.reason) {
    //             (AlertChange::Down, Some(reason)) => {
    //                 Some(format!("port {port} on {host} is unreachable: {reason}"))
    //             }
    //             (AlertChange::Recovered, _) => Some(format!("port {port} on {host} answers again")),
    //             _ => None,
    //         }
    //     }
    //
    // with `AlertChange` and `AlertFacts` imported from `beacon_core::notify`.
    // Pin each headline you write with a unit test, as web-vitals does.
    //
    // Every `DownReason` this metric returns names a layer that failed:
    // `Dns`, `ConnectRefused`, `ConnectTimeout`. When a metric reaches the
    // target and judges what it found -- a value over its limit, a
    // certificate near expiry, a score under its floor -- the reason is
    // `DownReason::Check("...")`, a sentence saying which check failed
    // ("queue depth 5000 is over the limit of 1000"), displayed unchanged. A
    // transport variant there would tell the customer a layer failed that
    // did not.

    // `forget` is left to the trait's default too, which holds nothing: this
    // metric keeps no per-target state, since `config_for` reads settings
    // fresh on every probe. A metric that caches something per target (an
    // HTTP client built in `prepare`, a shared fetch slot) keeps it in a map
    // keyed by `TargetId` and drops the target's entry here:
    //
    //     fn forget(&self, target: &TargetId) {
    //         self.clients
    //             .lock()
    //             .unwrap_or_else(|poisoned| poisoned.into_inner())
    //             .remove(target);
    //     }
    //
    // with `TargetId` imported from `beacon_core::domain`. The supervisor
    // calls it once the target has no running task left (removed, renamed,
    // or none of its metrics apply any more), after every one of its tasks
    // has stopped, so no probe of it runs concurrently; it is never called
    // while the target still runs any metric. Keep it synchronous and cheap,
    // and drop only that target's entry. A target added again later is
    // prepared afresh, so nothing needs keeping. `UptimeMetric::forget` in
    // `uptime.rs` is the worked example; see `docs/adding-a-collector.md`,
    // "Per-target caches: `forget`".

    // `is_availability` is left to the trait's default too, `false`. This
    // example's TCP connect would qualify, but the template keeps the safe
    // default so that a copy opts in on purpose. A metric that says whether the target is there at all (it
    // answers, a port opens, it replies to ping, its services run) returns
    // `true`: its confirmed Down is then diagnosed by the cause verifier,
    // and its outcomes open the window that keeps an outage out of what the
    // analysts learn. A check of how well the target is doing (TLS,
    // latency, disk, content) keeps `false`. `PortMetric` in
    // `plugin-network` is a worked example:
    //
    //     fn is_availability(&self) -> bool {
    //         true
    //     }
}

/// The host and port `target` is probed on (a host target's own port, else
/// `config.port`), or `None` for a kind this metric cannot measure.
///
/// Every address kind is matched by name, with no `_ =>` arm, so a new kind
/// is a compile error here rather than a silent wrong answer. The host is
/// itself an `Option` because a URL can lack one; `probe_port` reports that
/// as `Down(Dns)`, as it always has.
fn endpoint(target: &Target, config: &ExampleConfig) -> Option<(Option<String>, u16)> {
    match &target.address {
        Address::Url(url) => Some((url.host_str().map(str::to_string), config.port)),
        Address::Host { host, port } => Some((Some(host.to_string()), port.unwrap_or(config.port))),
        // `applies_to` excludes a heartbeat, so this is reached only if the
        // wiring is wrong. There is no host, and that is BEACON's fault, not
        // the customer's: `probe` reports it as Unmeasured.
        Address::Heartbeat { .. } => None,
    }
}

/// Resolve `host` and attempt a TCP connect on `port`, returning the
/// connect latency.
///
/// DNS resolution and the TCP connect are two separately classified steps,
/// never collapsed into one generic "connect failed" -- this is the exact
/// lesson `docs/adding-a-collector.md` and this README document: v0's HTTP
/// collector passed every unit test while reporting DNS failures as
/// timeouts, telling customers the wrong layer had failed.
async fn probe_port(
    host: Option<String>,
    port: u16,
    config: &ExampleConfig,
) -> Result<Duration, DownReason> {
    let host = host.ok_or(DownReason::Dns)?;

    let addr = match ip_literal(&host) {
        Some(ip) => SocketAddr::new(ip, port),
        None => resolve(&host, port, config.timeout).await?,
    };

    let started = Instant::now();
    connect(addr, config.timeout).await?;
    Ok(started.elapsed())
}

/// The address an IP-literal host names, or `None` for a domain name.
///
/// An IP literal is connected to by address, never looked up in DNS.
/// `host_str()` keeps an IPv6 literal's brackets (`"[::1]"`), which DNS
/// cannot resolve, so passing it to `resolve` reported a reachable IPv6
/// target as a DNS failure: BEACON's own parsing mistake shown as the
/// customer's outage. `tls.rs::peer` matches on `url.host()` for the same
/// reason; this crate does not depend on `url`, and a domain name never
/// contains brackets, so stripping them here is equivalent.
fn ip_literal(host: &str) -> Option<IpAddr> {
    let bare = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse().ok()
}

/// DNS resolution, isolated so its failure is never confused with a refused
/// or timed-out TCP connection.
async fn resolve(host: &str, port: u16, timeout: Duration) -> Result<SocketAddr, DownReason> {
    let lookup = tokio::time::timeout(timeout, tokio::net::lookup_host((host, port)))
        .await
        .map_err(|_| DownReason::Dns)?
        .map_err(|_| DownReason::Dns)?;

    lookup.into_iter().next().ok_or(DownReason::Dns)
}

/// Open the TCP connection, distinguishing an active refusal from a timeout.
async fn connect(addr: SocketAddr, timeout: Duration) -> Result<(), DownReason> {
    match tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addr)).await {
        Ok(Ok(_stream)) => Ok(()),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            Err(DownReason::ConnectRefused)
        }
        Ok(Err(_)) => Err(DownReason::ConnectTimeout),
        Err(_) => Err(DownReason::ConnectTimeout),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn sample_target() -> Target {
        Target {
            id: beacon_core::domain::TargetId("t".into()),
            name: "t".into(),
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
    fn default_config_has_a_sane_port_and_thresholds() {
        let config = ExampleConfig::default();
        assert_eq!(config.port, 443);
        assert_eq!(config.degraded_above, Duration::from_secs(1));
        assert_eq!(config.interval, Duration::from_secs(30));
    }

    #[test]
    fn config_for_falls_back_to_defaults_on_malformed_settings() {
        use std::collections::BTreeMap;

        let metric = ExampleMetric::default();
        let mut settings = BTreeMap::new();
        let mut metric_settings = BTreeMap::new();
        // `port` should be an integer; a string is malformed.
        metric_settings.insert(
            "example".to_string(),
            toml::Value::try_from(BTreeMap::from([(
                "port".to_string(),
                "not-a-number".to_string(),
            )]))
            .unwrap(),
        );
        settings.insert("template".to_string(), metric_settings);

        let mut target = sample_target();
        target.settings = settings;

        let config = metric.config_for(&target);
        assert_eq!(
            config.port, 443,
            "malformed settings must fall back to defaults"
        );
    }

    #[tokio::test]
    async fn a_closed_local_port_is_refused_not_a_generic_timeout() {
        // A real failure, not a mock: bind a listener, then drop it so the
        // port is guaranteed closed and the OS actively refuses the next
        // connection attempt. This is the class of test README.md's
        // mandatory test 3 requires -- classification proven against a real
        // failure, because a mock cannot reproduce the OS-level distinction
        // between "refused" and "timed out" that a customer needs to see.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);

        let reason = connect(addr, Duration::from_secs(2)).await.unwrap_err();
        assert_eq!(reason, DownReason::ConnectRefused);
    }

    #[tokio::test]
    async fn an_unresolvable_host_is_dns_not_a_timeout() {
        // A real failure: this TLD is reserved by RFC 2606 and guaranteed
        // never to resolve.
        let reason = resolve(
            "definitely-not-a-real-host.invalid",
            443,
            Duration::from_secs(5),
        )
        .await
        .unwrap_err();
        assert_eq!(reason, DownReason::Dns);
    }
}
