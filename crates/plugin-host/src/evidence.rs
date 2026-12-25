//! Unit and container evidence for the cause verifier, read from the host
//! target's own exporter.
//!
//! Rationale: BEACON already scrapes node_exporter on a host target, and
//! that scrape carries what the cause verifier needs about the things on
//! the host. A systemd unit's state comes from `node_systemd_unit_state`,
//! raw, since only `failed` is crash evidence and `inactive` says nothing
//! about who asked (spec, systemd). A Docker container's last run and its
//! stop requests (the latest of each signal since its last start, none
//! after its exit) come from the textfile metrics
//! `contrib/docker-facts/beacon-docker-facts.py` writes on that host, so
//! BEACON never holds the Docker socket. Reading through the plugin's
//! shared [`Scraper`] slot for the host target, with a 60 s reuse window,
//! means a diagnosis never asks the exporter again when the host's own
//! check scraped it moments ago.
//!
//! Anything that cannot be read is an error naming what is missing: no
//! host target, no exporter url, a failed scrape, or a series that is not
//! there. The diagnosis records that as missing evidence, never as a fact.
//! A container's series without the script's write time, or without its
//! OOM flag, is missing too: facts of unknown age are no evidence, and an
//! absent OOM flag must not read as "not OOM-killed". So is a stopped
//! container whose exit the script did not see in `docker events`
//! (dockerd restarted, its history wrapped between runs, or the script's
//! state was lost): its having no request then says nothing, and reading
//! it as "no stop requested" would call BEACON's blind spot a crash.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::diagnosis::{ChangeAction, ChangeEvent, Fact, ScopeItem};
use beacon_core::domain::{Target, TargetId};
use beacon_core::evidence::{ChangeSource, FactSource, SourceContext, SourceError};
use chrono::{DateTime, Utc};

use crate::metrics::common::{exporter_url, Platform};
use crate::metrics::service::{states, ServiceHealth};
use crate::parse::{Families, Sample};
use crate::scrape::{ScrapeFailure, Scraper};

/// The id this source's evidence lines carry.
pub const SOURCE_ID: &str = "host";

/// The `source` of the change events read from the script's metrics.
const DOCKER: &str = "docker";

/// How old a scrape of the host target a diagnosis may reuse: two of the
/// exporter check's default 30 s ticks, so the host's own latest scrape
/// is nearly always the one read.
const MAX_AGE: Duration = Duration::from_secs(60);

/// The script's metric names (`contrib/docker-facts/README.md`).
const WRITTEN: &str = "beacon_docker_facts_written_seconds";
const RUNNING: &str = "beacon_docker_container_running";
const STARTED: &str = "beacon_docker_container_started_seconds";
const FINISHED: &str = "beacon_docker_container_finished_seconds";
const EXIT_CODE: &str = "beacon_docker_container_exit_code";
const OOM_KILLED: &str = "beacon_docker_container_oom_killed";
const STOP_REQUESTED: &str = "beacon_docker_stop_requested_seconds";
const EXIT_SEEN: &str = "beacon_docker_container_exit_seen";

/// Units and containers on hosts whose exporter BEACON scrapes.
pub struct HostEvidence {
    scraper: Arc<Scraper>,
}

impl HostEvidence {
    /// Evidence read through `scraper`, which should be the host plugin's
    /// own so that the host target's scrape is reused.
    pub fn new(scraper: Arc<Scraper>) -> Self {
        Self { scraper }
    }

    /// The host target's latest scrape, at most [`MAX_AGE`] old.
    async fn families(
        &self,
        exporter: &TargetId,
        ctx: &SourceContext<'_>,
    ) -> Result<(Arc<Families>, TargetId), SourceError> {
        let target = host_target(exporter, ctx)?;
        let url = exporter_url(target).ok_or_else(|| {
            SourceError(format!(
                "host target {} has no valid exporter url in [target.settings.host.exporter]",
                target.id.0
            ))
        })?;
        let scrape = self
            .scraper
            .scrape_recent(&target.id, &url, target.timeout, MAX_AGE)
            .await
            .map_err(|f| {
                SourceError(format!(
                    "could not scrape {}'s exporter: {}",
                    target.id.0,
                    failure_text(&f)
                ))
            })?;
        Ok((scrape.families, target.id.clone()))
    }
}

impl std::fmt::Debug for HostEvidence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostEvidence").finish_non_exhaustive()
    }
}

/// The host target `ctx` carries, which must be the one `exporter` names.
fn host_target<'a>(
    exporter: &TargetId,
    ctx: &SourceContext<'a>,
) -> Result<&'a Target, SourceError> {
    match ctx.exporter {
        Some(target) if &target.id == exporter => Ok(target),
        Some(target) => Err(SourceError(format!(
            "asked about host target {} but given {}",
            exporter.0, target.id.0
        ))),
        None => Err(SourceError(format!(
            "no host target {}: the [target.scope] exporter names no target",
            exporter.0
        ))),
    }
}

/// A scrape failure as one line for a person to read.
fn failure_text(failure: &ScrapeFailure) -> String {
    match failure {
        ScrapeFailure::NoResponse(reason) => reason.to_string(),
        ScrapeFailure::BadResponse(why) | ScrapeFailure::Beacon(why) => why.clone(),
    }
}

/// A unit's raw state, from `node_systemd_unit_state`.
fn unit_fact(
    families: &Families,
    host: &TargetId,
    name: &str,
    scope: String,
) -> Result<Fact, SourceError> {
    let read = states(families, Platform::NodeLinux, &[name.to_string()])
        .map_err(|why| SourceError(format!("{}'s exporter: {why}", host.0)))?;
    match read.into_iter().next() {
        Some((_, state, health)) if health != ServiceHealth::Unlisted => {
            Ok(Fact::Unit { scope, state })
        }
        _ => Err(SourceError(format!(
            "{}'s exporter lists no unit {name} in node_systemd_unit_state",
            host.0
        ))),
    }
}

/// The samples of `family` about container `name`.
fn of<'a>(families: &'a Families, family: &str, name: &str) -> Vec<&'a Sample> {
    families
        .get(family)
        .iter()
        .filter(|s| s.labels.get("name").is_some_and(|n| n == name))
        .collect()
}

/// Why `family` cannot be read for `name` on `host`.
fn absent(host: &TargetId, family: &str, name: &str) -> SourceError {
    SourceError(format!(
        "{}'s exporter has no {family} for container {name}: is beacon-docker-facts \
         running there, with node_exporter's textfile collector reading its directory?",
        host.0
    ))
}

/// Epoch seconds as a time, in whole seconds; `None` when not a time.
fn epoch(value: f64) -> Option<DateTime<Utc>> {
    if !value.is_finite() || value <= 0.0 {
        return None;
    }
    DateTime::from_timestamp(value.floor() as i64, 0)
}

/// When the script last wrote its file, which every container fact needs.
fn written_at(families: &Families, host: &TargetId) -> Result<DateTime<Utc>, SourceError> {
    families
        .get(WRITTEN)
        .first()
        .and_then(|s| epoch(s.value))
        .ok_or_else(|| {
            SourceError(format!(
                "{}'s exporter has no {WRITTEN}: is beacon-docker-facts running there?",
                host.0
            ))
        })
}

/// One sample's value for container `name`, if the script wrote it.
fn value(families: &Families, family: &str, name: &str) -> Option<f64> {
    of(families, family, name).first().map(|s| s.value)
}

/// Whether container `name` is running. A stopped one must have had its
/// exit seen by the script, or neither its facts nor its requests are
/// evidence.
fn running(families: &Families, host: &TargetId, name: &str) -> Result<bool, SourceError> {
    let running = value(families, RUNNING, name).ok_or_else(|| absent(host, RUNNING, name))?;
    if running == 1.0 {
        return Ok(true);
    }
    let seen = value(families, EXIT_SEEN, name).ok_or_else(|| absent(host, EXIT_SEEN, name))?;
    if seen == 1.0 {
        return Ok(false);
    }
    Err(SourceError(format!(
        "{}'s beacon-docker-facts saw no exit of container {name} since its last start \
         (dockerd restarted, its event history wrapped between runs, or the script's state \
         was lost), so whether a stop was requested is not known",
        host.0
    )))
}

/// A container's last run, as the script wrote it.
fn container_fact(
    families: &Families,
    host: &TargetId,
    name: &str,
    scope: String,
) -> Result<Fact, SourceError> {
    let running = running(families, host, name)?;
    let oom = value(families, OOM_KILLED, name).ok_or_else(|| absent(host, OOM_KILLED, name))?;
    let written_at = written_at(families, host)?;
    Ok(Fact::Container {
        scope,
        running,
        started_at: value(families, STARTED, name).and_then(epoch),
        finished_at: value(families, FINISHED, name).and_then(epoch),
        exit_code: value(families, EXIT_CODE, name)
            .filter(|v| v.is_finite())
            .map(|v| v as i64),
        oom_killed: oom == 1.0,
        written_at,
    })
}

/// The container's stop requests as change events, oldest first: the
/// latest request of each signal since its last start, not after its exit.
/// An empty list when the script reports the container with no request.
fn stop_requests(
    families: &Families,
    host: &TargetId,
    name: &str,
    scope: &str,
) -> Result<Vec<ChangeEvent>, SourceError> {
    // The request series alone cannot tell "no request" from "the script
    // is not running" or "the script missed the exit": the container's own
    // series, its seen exit when stopped, and the write time must be there
    // for an absent request to mean none.
    running(families, host, name)?;
    written_at(families, host)?;
    let mut events: Vec<ChangeEvent> = of(families, STOP_REQUESTED, name)
        .into_iter()
        .filter_map(|s| {
            let at = epoch(s.value)?;
            let signal = s.labels.get("signal").cloned().unwrap_or_default();
            let (action, summary) = if signal.is_empty() {
                (
                    ChangeAction::Stop,
                    format!("docker stop requested for {name}"),
                )
            } else {
                (
                    ChangeAction::Kill {
                        signal: signal.clone(),
                    },
                    format!("docker kill (signal {signal}) requested for {name}"),
                )
            };
            Some(ChangeEvent {
                at,
                source: DOCKER.to_string(),
                action,
                actor: None,
                summary,
                link: format!("docker:{}/{name}@{}:{signal}", host.0, at.timestamp()),
                scope: scope.to_string(),
            })
        })
        .collect();
    events.sort_by_key(|e| e.at);
    Ok(events)
}

#[async_trait]
impl ChangeSource for HostEvidence {
    fn id(&self) -> &str {
        SOURCE_ID
    }

    /// Containers only: node_exporter says a unit's state, never who asked
    /// for it.
    fn covers(&self, scope: &ScopeItem) -> bool {
        matches!(scope, ScopeItem::Container { .. })
    }

    /// The script keeps only the latest request of each signal since the
    /// container's last start, not after its exit, which is all the rules
    /// ask of it, so `since` reads no further.
    async fn change_events(
        &self,
        scope: &ScopeItem,
        ctx: &SourceContext<'_>,
        _since: DateTime<Utc>,
    ) -> Result<Vec<ChangeEvent>, SourceError> {
        let ScopeItem::Container { exporter, name } = scope else {
            return Err(SourceError(format!(
                "{} is not a container: the host source reads Docker requests only",
                scope.key()
            )));
        };
        let (families, host) = self.families(exporter, ctx).await?;
        stop_requests(&families, &host, name, &scope.key())
    }
}

#[async_trait]
impl FactSource for HostEvidence {
    fn id(&self) -> &str {
        SOURCE_ID
    }

    fn covers(&self, scope: &ScopeItem) -> bool {
        matches!(scope, ScopeItem::Unit { .. } | ScopeItem::Container { .. })
    }

    async fn facts(
        &self,
        scope: &ScopeItem,
        ctx: &SourceContext<'_>,
    ) -> Result<Vec<Fact>, SourceError> {
        match scope {
            ScopeItem::Unit { exporter, name } => {
                let (families, host) = self.families(exporter, ctx).await?;
                Ok(vec![unit_fact(&families, &host, name, scope.key())?])
            }
            ScopeItem::Container { exporter, name } => {
                let (families, host) = self.families(exporter, ctx).await?;
                Ok(vec![container_fact(&families, &host, name, scope.key())?])
            }
            ScopeItem::Guest { .. } | ScopeItem::Node { .. } => Err(SourceError(format!(
                "{} is a Proxmox scope item: the host source reads units and containers only",
                scope.key()
            ))),
        }
    }
}
