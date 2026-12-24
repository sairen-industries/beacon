//! Page performance: every phase of one fresh fetch, judged against an
//! optional first-byte budget.
//!
//! Rationale (spec §3, row 2.1): "the site is slow" is only actionable when
//! it says which layer got slow, so `perf` samples DNS, connect, TLS, first
//! byte and transfer separately from one measured fetch. It owns slowness
//! verdicts; `uptime` owns reachability, so a site that gives no response is
//! Skipped here, never Down (user ruling).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use super::fetch::{FetchFailure, FetchReport, Fetcher};
use super::uptime::UptimeConfig;
use super::{because, host};

/// Sample names `probe` emits. `tls_ms` appears only when a hop was https.
///
/// The first declared sample is the dashboard's default chart, so
/// `ttfb_ms`, the one `perf` judges, leads; the rest follow the request's
/// phases.
const SAMPLES: &[Sample] = &[
    Sample::new("ttfb_ms", Unit::Ms, "First byte"),
    Sample::new("dns_ms", Unit::Ms, "DNS"),
    Sample::new("connect_ms", Unit::Ms, "Connect"),
    Sample::new("tls_ms", Unit::Ms, "TLS"),
    Sample::new("transfer_ms", Unit::Ms, "Transfer"),
    Sample::new("total_ms", Unit::Ms, "Total"),
    Sample::new("bytes", Unit::Bytes, "Page size"),
    Sample::new("redirects", Unit::Count, "Redirects"),
];

/// Per-target configuration, deserialised from `[target.settings.web-vitals.perf]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PerfConfig {
    /// How often to fetch.
    #[serde(with = "humantime_serde")]
    pub interval: Duration,
    /// Time to first byte above which the target is Degraded. Unset by
    /// default: `perf` measures until the operator gives it a budget.
    #[serde(default, with = "humantime_serde::option")]
    pub ttfb_budget: Option<Duration>,
    /// Time to first byte above which the target is Down. Unset by default.
    #[serde(default, with = "humantime_serde::option")]
    pub ttfb_down: Option<Duration>,
    /// Redirects to follow before measuring the final response.
    pub follow_redirects: u32,
}

impl Default for PerfConfig {
    fn default() -> Self {
        Self {
            interval: Duration::from_secs(60),
            ttfb_budget: None,
            ttfb_down: None,
            follow_redirects: 0,
        }
    }
}

/// This target's `perf` settings, falling back to defaults.
///
/// A malformed settings block warns and falls back rather than failing the
/// probe, as in `tls.rs`: one operator typo must not stop a site being
/// measured. `headers` reads `follow_redirects` from here so it asks for
/// the same fetch `perf` makes.
pub fn perf_settings(target: &Target) -> PerfConfig {
    match target.metric_settings("web-vitals", "perf") {
        Some(value) => match value.clone().try_into() {
            Ok(config) => config,
            Err(e) => {
                tracing::warn!(
                    target = %target.name,
                    error = %e,
                    "invalid [target.settings.web-vitals.perf]; using defaults"
                );
                PerfConfig::default()
            }
        },
        None => PerfConfig::default(),
    }
}

/// `perf`'s resolved interval for `target`: its per-target override, or the
/// 60s default. `headers` reuses a fetch this recent, or as recent as its
/// own interval if that is shorter.
pub fn perf_interval(target: &Target) -> Duration {
    target.resolve_metric_interval("web-vitals", "perf", PerfConfig::default().interval)
}

/// Measures each phase of a fresh fetch through the plugin's shared
/// [`Fetcher`].
///
/// One `PerfMetric` serves every target, so per-target settings are read
/// from the `Target` on each probe, never baked in at construction.
#[derive(Debug)]
pub struct PerfMetric {
    fetcher: Arc<Fetcher>,
}

impl PerfMetric {
    pub fn new(fetcher: Arc<Fetcher>) -> Self {
        Self { fetcher }
    }
}

/// The verdict on one fetch's time to first byte: Down over `ttfb_down`,
/// else Degraded over `ttfb_budget`, else Up. With neither set, a fetch
/// that got a response is always Up. Status codes are `uptime`'s to judge.
fn verdict(ttfb: Duration, config: &PerfConfig) -> Outcome {
    if config.ttfb_down.is_some_and(|down| ttfb > down) {
        Outcome::Down {
            reason: DownReason::ResponseTimeout,
        }
    } else if let Some(budget) = config.ttfb_budget.filter(|budget| ttfb > *budget) {
        Outcome::Degraded {
            status: 0,
            reason: Some(format!(
                "first byte after {} ms, over the {} budget",
                ttfb.as_millis(),
                humantime_serde::re::humantime::format_duration(budget)
            )),
        }
    } else {
        Outcome::Up { status: 0 }
    }
}

/// Milliseconds, fractional, as every `_ms` sample reports them.
fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// One sample per phase of `report`; `tls_ms` only when a hop was https.
fn samples_of(report: &FetchReport) -> Vec<(String, f64)> {
    let mut samples = vec![
        ("dns_ms".to_string(), ms(report.dns)),
        ("connect_ms".to_string(), ms(report.connect)),
    ];
    if let Some(tls) = report.tls {
        samples.push(("tls_ms".to_string(), ms(tls)));
    }
    samples.extend([
        ("ttfb_ms".to_string(), ms(report.ttfb)),
        ("transfer_ms".to_string(), ms(report.transfer)),
        ("total_ms".to_string(), ms(report.total)),
        ("bytes".to_string(), report.bytes as f64),
        ("redirects".to_string(), f64::from(report.redirects)),
    ]);
    samples
}

#[async_trait]
impl Metric for PerfMetric {
    fn id(&self) -> &str {
        "perf"
    }

    /// The default cadence. A per-target `interval` override is applied by
    /// the metric factory through `Target::resolve_metric_interval`, as for
    /// every metric (see [`perf_interval`]).
    fn interval(&self) -> Duration {
        PerfConfig::default().interval
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// Drop this target's slot in the shared [`Fetcher`]. `perf` and
    /// `headers` both call it; the second call finds nothing to drop.
    fn forget(&self, target: &TargetId) {
        self.fetcher.forget(target);
    }

    /// URL targets only: a host has no web page to fetch.
    fn applies_to(&self, target: &Target) -> bool {
        target.url().is_some()
    }

    /// Warns when `perf` and `uptime` would both judge this target's
    /// slowness. Spec §3: `perf` owns slowness, so the operator is told once
    /// per prepare rather than paged twice for one slow response. The
    /// duplication is a policy choice, not a broken target, so it never
    /// fails; only a target with no URL does.
    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        super::url_or_reject(target)?;
        // A malformed uptime block is `uptime`'s to warn about; here it
        // simply sets no `degraded_above`.
        let uptime_degraded_above = target
            .metric_settings("web-vitals", "uptime")
            .and_then(|v| v.clone().try_into::<UptimeConfig>().ok())
            .and_then(|c| c.degraded_above);
        if perf_settings(target).ttfb_budget.is_some() && uptime_degraded_above.is_some() {
            tracing::warn!(
                target = %target.name,
                "perf and uptime both judge slowness for {}; one slow response will alert twice",
                target.name
            );
        }
        Ok(())
    }

    async fn probe(&self, target: &Target) -> Measurement {
        let config = perf_settings(target);
        match self
            .fetcher
            .fetch_fresh(target, config.follow_redirects)
            .await
        {
            Ok(report) => Measurement {
                outcome: verdict(report.ttfb, &config),
                latency: Some(report.total),
                samples: samples_of(&report),
            },
            Err(FetchFailure::NoResponse(r)) => Measurement {
                outcome: Outcome::Skipped {
                    reason: format!("no response: {r}"),
                },
                latency: None,
                samples: Vec::new(),
            },
            Err(FetchFailure::Beacon(r)) => Measurement {
                outcome: Outcome::Unmeasured { reason: r },
                latency: None,
                samples: Vec::new(),
            },
        }
    }

    /// Says the site is slow against its budget, not that it is down.
    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let host = host(target);
        Some(match facts.change {
            AlertChange::Down => because(format!("{host} is too slow"), facts.reason),
            AlertChange::Recovered => format!("{host} is responding in time again"),
            AlertChange::Degraded => format!("{host} is slower than its budget"),
            AlertChange::Improved => format!("{host} is back within its budget"),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn ttfb_is_the_first_declared_sample_so_it_is_the_default_chart() {
        assert_eq!(SAMPLES[0].name, "ttfb_ms");
    }

    #[test]
    fn no_budget_means_up_whatever_the_ttfb() {
        let c = PerfConfig::default();
        assert_eq!(
            verdict(Duration::from_secs(30), &c),
            Outcome::Up { status: 0 }
        );
    }

    #[test]
    fn over_budget_is_degraded_and_over_the_down_line_is_down() {
        let c = PerfConfig {
            ttfb_budget: Some(Duration::from_millis(200)),
            ttfb_down: Some(Duration::from_secs(2)),
            ..PerfConfig::default()
        };
        assert_eq!(
            verdict(Duration::from_millis(100), &c),
            Outcome::Up { status: 0 }
        );
        assert_eq!(
            verdict(Duration::from_millis(300), &c),
            Outcome::Degraded {
                status: 0,
                reason: Some("first byte after 300 ms, over the 200ms budget".to_string())
            }
        );
        assert!(matches!(
            verdict(Duration::from_secs(3), &c),
            Outcome::Down { .. }
        ));
    }
}
