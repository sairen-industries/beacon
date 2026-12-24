//! The `exporter` metric: owns the scrape, and reports whether it worked.
//!
//! Rationale (spec §4, ruling A1): five metrics read one exporter, and an
//! exporter that stops answering must page once, not five times. So this
//! metric alone scrapes afresh each tick (`scrape_fresh`) and reports the
//! outcome: Up with how long the scrape took and how many series it
//! carried, Down with the transport kind or with what was wrong with the
//! reply, and Unmeasured only for BEACON's own failure. The readers share
//! its scrape and are Skipped when it failed.
//!
//! Its `url` setting is the host checks' opt-in: a host target without it
//! runs only network's `ping` and `port`, as before this plugin existed.
//!
//! It is Degraded only when the operator sets `degraded_above` and a
//! scrape takes longer: a scrape's time mostly measures the exporter's own
//! collectors, so there is no default a slow disk or a busy Windows box
//! would not trip.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Address, DownReason, Outcome, Target, TargetId};
use beacon_core::notify::{AlertChange, AlertFacts};
use beacon_core::plugin::{Measurement, Metric, PrepareError, Sample, Unit};
use serde::Deserialize;

use crate::metrics::common::{
    check_url, has_exporter, not_prepared, outcome_only, settings, unmeasured,
};
use crate::scrape::{ScrapeFailure, Scraper};

/// How often the exporter is scraped unless the target says otherwise.
pub(crate) const DEFAULT_INTERVAL: Duration = Duration::from_secs(30);

/// `[target.settings.host.exporter]`.
///
/// `deny_unknown_fields`: a typo'd `degraded_abve` must fail `prepare`
/// loudly, not leave the operator's limit unset.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExporterConfig {
    /// The exporter's metrics URL; setting it turns on the host checks.
    pub url: Option<String>,
    /// How often the `exporter` check scrapes; 30s when unset. The
    /// readers keep their own intervals, and scrape again when the latest
    /// scrape is older than half of theirs.
    #[serde(with = "humantime_serde::option")]
    pub interval: Option<Duration>,
    /// Degraded when a scrape takes longer than this; unset by default.
    #[serde(with = "humantime_serde::option")]
    pub degraded_above: Option<Duration>,
}

/// Scrapes a host's exporter once a tick and reports the scrape.
///
/// Holds the plugin's shared [`Scraper`], whose slots the readers share;
/// `forget` drops a stopped target's slots from it.
pub struct ExporterMetric {
    scraper: Arc<Scraper>,
}

impl ExporterMetric {
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self { scraper }
    }
}

/// By hand, to name the metric without printing the scraper's slots.
impl std::fmt::Debug for ExporterMetric {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExporterMetric").finish_non_exhaustive()
    }
}

/// The settings and URL `prepare` accepts, or why not.
fn config_and_url(target: &Target) -> Result<(ExporterConfig, url::Url), String> {
    match &target.address {
        Address::Host { .. } => {}
        Address::Url(_) | Address::Heartbeat { .. } => {
            return Err("exporter needs a host target".to_string())
        }
    }
    let config: ExporterConfig = settings(target, "exporter")?;
    let raw = config
        .url
        .as_deref()
        .ok_or("[target.settings.host.exporter] sets no url")?;
    let url = check_url(raw)?;
    Ok((config, url))
}

/// Every sample this metric emits, with its unit and the name a person
/// reads. The first is the dashboard's default chart.
const SAMPLES: &[Sample] = &[
    Sample::new("scrape_ms", Unit::Ms, "Scrape time"),
    Sample::new("series", Unit::Count, "Series"),
];

#[async_trait]
impl Metric for ExporterMetric {
    fn id(&self) -> &str {
        "exporter"
    }

    fn interval(&self) -> Duration {
        DEFAULT_INTERVAL
    }

    fn samples(&self) -> &[Sample] {
        SAMPLES
    }

    /// A host target whose `[host.exporter]` sets a url: the opt-in.
    fn applies_to(&self, target: &Target) -> bool {
        has_exporter(target)
    }

    fn prepare(&self, target: &Target) -> Result<(), PrepareError> {
        config_and_url(target).map(|_| ()).map_err(PrepareError)
    }

    /// Scrape afresh and report it. A settings or URL problem here is
    /// `prepare`'s to catch, so it is Unmeasured, never the host's fault.
    async fn probe(&self, target: &Target) -> Measurement {
        let (config, url) = match config_and_url(target) {
            Ok(accepted) => accepted,
            Err(e) => return not_prepared(&e),
        };
        match self
            .scraper
            .scrape_fresh(&target.id, &url, target.timeout)
            .await
        {
            Ok(scrape) => {
                let slow = config
                    .degraded_above
                    .is_some_and(|limit| scrape.took > limit);
                let outcome = if slow {
                    Outcome::Degraded {
                        status: 0,
                        reason: Some(format!("the exporter took {} ms", scrape.took.as_millis())),
                    }
                } else {
                    Outcome::Up { status: 0 }
                };
                Measurement {
                    outcome,
                    latency: Some(scrape.took),
                    samples: vec![
                        ("scrape_ms".to_string(), scrape.took.as_secs_f64() * 1000.0),
                        ("series".to_string(), scrape.families.sample_count() as f64),
                    ],
                }
            }
            Err(ScrapeFailure::NoResponse(reason)) => outcome_only(Outcome::Down { reason }),
            Err(ScrapeFailure::BadResponse(message)) => outcome_only(Outcome::Down {
                reason: DownReason::Check(message),
            }),
            Err(ScrapeFailure::Beacon(message)) => {
                tracing::debug!(target_name = %target.name, error = %message, "could not scrape");
                unmeasured(message)
            }
        }
    }

    fn describe(&self, target: &Target, facts: &AlertFacts<'_>) -> Option<String> {
        let name = &target.name;
        Some(match facts.change {
            AlertChange::Down => match facts.reason {
                Some(reason) => format!("{name}: the exporter is not answering ({reason})"),
                None => format!("{name}: the exporter is not answering"),
            },
            AlertChange::Recovered => format!("{name}: the exporter answers again"),
            AlertChange::Degraded => match facts.samples.iter().find(|(n, _)| n == "scrape_ms") {
                Some((_, ms)) => format!("{name}: the exporter is slow ({ms:.0} ms)"),
                None => format!("{name}: the exporter is slow"),
            },
            AlertChange::Improved => format!("{name}: the exporter is quick again"),
        })
    }

    /// Drop the target's scrape slots, which the readers share too.
    fn forget(&self, target: &TargetId) {
        self.scraper.forget(target);
    }
}
