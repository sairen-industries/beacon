//! Owns the per-target probe tasks and applies configuration reloads.
//!
//! Rationale: v0 spawned every target task once at startup with its `Target`
//! moved in, so no target could be added, changed or removed without
//! restarting the process. A GUI that edits targets is useless if every edit
//! needs a container restart. The supervisor diffs the desired target list
//! against the running one and touches only what changed — editing one target
//! must never restart another, reset its interval, or discard its accumulated
//! failure counters.
//!
//! ## One task per (target, metric) — the fan-out
//!
//! Per the design spec: "scheduler spawns one task per (target × metric)".
//! `MetricFactory` returns every `(TargetKey, Arc<dyn Metric>)` pair one
//! target should be probed by — for `web-vitals` that is `uptime` and `tls`
//! both, since `WebVitalsPlugin::metrics()` returns both. `Supervisor::apply`
//! spawns one `run_target` per pair returned by the factory, and the running
//! map is keyed on the full `TargetKey` so each pair's task is started,
//! diffed and cancelled independently of every other pair for the same
//! target. `target_key`'s old hardcoded `web-vitals`/`uptime` pair is gone —
//! each metric's key now comes from its own `(plugin_id, metric_id)`, built
//! inside the factory closure that constructs it (see
//! `crates/beacon/src/wiring.rs::metric_factory_for`).
//!
//! ## Analysts never see state
//!
//! Each target with at least one running metric task has one
//! `AnalystHost`, built from the `AnalystSlot`s an `AnalystFactory` returns
//! for it, the same way a `Metric` is built by a `MetricFactory`. Every
//! metric task of that target offers its probe results to the host through
//! an `AnalystFeed`, so an analyst whose inputs come from several metrics
//! sees all of them. The host is keyed by `TargetId`, not `TargetKey`: an
//! edit that replaces a target's metric tasks reconfigures its host instead
//! of rebuilding it, so an analyst still wanted keeps its learned state, and
//! one the edit made inapplicable is dropped. A host is stopped once its
//! target has no running task.
//!
//! The supervisor owns one `AnalystStatusBoard`, handed to every host, so
//! the API reads every analyst's learning status through
//! `analyst_statuses` without reaching into a host.
//!
//! The supervisor never constructs a context object that could give an
//! analyst any access to `TargetState`, `Outcome`, `HealthState` or the
//! `Store`'s write side beyond `record_signal`. See `analyst_host` for the
//! host and `intelligence` for the isolation mechanism.
//!
//! Lock order is always `running`, then `hosts`, then `dropped`, then
//! `not_running`.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;

use tokio::sync::Mutex;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::analyst_host::{AnalystHost, AnalystSlot, HostConfig};
use crate::diagnosis_host::DiagnosisFeed;
use crate::domain::{Target, TargetId, TargetKey};
use crate::notify::NotifierSet;
use crate::plugin::Metric;
use crate::scheduler::run_target;
use crate::status_board::{AnalystStatusBoard, AnalystStatusEntry};
use crate::store::Store;

/// Builds every metric prober a target should run, keyed by identity.
///
/// One-to-many: a target with several applicable metrics (e.g. `web-vitals`'s
/// `uptime` and `tls`) yields one `(TargetKey, Arc<dyn Metric>)` pair per
/// metric, and `Supervisor::apply` spawns one task per pair. Injected so
/// tests can supply scripted metrics without a network, and so the plugin
/// registry in `crates/beacon/src/wiring.rs` can build every metric a
/// configured plugin declares via `Plugin::metrics()`.
///
/// Returning `Result` rather than infallibly filtering out failed metrics is
/// deliberate: a metric that cannot be built (e.g. `UptimeMetric`'s HTTP
/// client) is a configuration-shaped failure for the whole target, and must
/// be reported loudly as one `ApplyFailure::MetricBuild`, not silently drop
/// just that one metric while the rest of the target's pairs start anyway —
/// a customer who thinks a target's TLS certificate is monitored because
/// *some* task for it is running, when actually only uptime survived, is the
/// exact silent-failure shape this codebase avoids everywhere else.
/// The third element of each pair is this task's own resolved probe
/// interval -- `Metric::interval()`'s default, overridden by
/// `Target::resolve_metric_interval` when the operator set one under
/// `[target.settings.<plugin>.<metric>].interval` (C2/C3). `run_target`
/// ticks on this `Duration`, not on `target.interval`: `target.interval` is
/// the *default fallback* every metric started with before per-metric
/// settings existed (Task 3), but it must never again be what actually
/// drives a metric's ticker, which is exactly the bug this fixes -- every
/// metric, uptime and tls alike, ticked at `target.interval` regardless of
/// its own declared or configured cadence.
pub type MetricFactory = Arc<
    dyn Fn(&Target) -> Result<Vec<(TargetKey, Arc<dyn Metric>, std::time::Duration)>, String>
        + Send
        + Sync,
>;

/// Builds this target's advisory analysts, one `AnalystSlot` each.
///
/// Called once per target host (and again when an edit replaces the
/// target's metric tasks), not once per metric task. A slot is
/// `AnalystSlot::Run`, or `AnalystSlot::NotApplicable` when the target's
/// metrics do not emit every input the analyst declares. Returns
/// `Vec::new()` for a target whose registered plugins declare no analysts.
/// In production this is wired to every plugin's
/// `Plugin::intelligence()` (see `analyst_factory_for` in
/// `crates/beacon/src/wiring.rs`) — `plugin-web-vitals` registers its
/// `BaselineAnalyst` this way. Injected the same way `MetricFactory` is, so
/// tests can supply scripted analysts without a real plugin.
pub type AnalystFactory = Arc<dyn Fn(&Target) -> Vec<AnalystSlot> + Send + Sync>;

/// Appended to a target's id for `Supervisor::check_build`'s dry run, so
/// what the dry run's `prepare` caches is keyed apart from the running
/// target's. It starts with a control character (unit separator), so no
/// name typed into the form or the file ends in it in practice.
const SAVE_CHECK_SUFFIX: &str = "\u{1f}save-check";

/// An `AnalystFactory` that builds no analysts for any target.
fn no_analysts() -> AnalystFactory {
    Arc::new(|_: &Target| Vec::new())
}

/// Why one target could not be started by `apply`.
///
/// A typed enum rather than a bare `String` so callers can tell a retryable
/// failure from one that is not without parsing prose: matching on a string
/// that happens to describe "shutting down" is a contract a future change to
/// that string's wording can silently break, which is exactly the kind of
/// stringly-typed error this codebase otherwise avoids (see `ConfigError`,
/// `StoreError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyFailure {
    /// The daemon is shutting down; the caller may retry later.
    ShuttingDown,
    /// The target's metric prober could not be built; the configuration is
    /// wrong and retrying the identical request will fail identically.
    MetricBuild(String),
}

impl fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ApplyFailure::ShuttingDown => write!(f, "supervisor is shutting down"),
            ApplyFailure::MetricBuild(msg) => write!(f, "{msg}"),
        }
    }
}

/// What one `apply` did, by target name.
#[derive(Debug, Default, Clone)]
pub struct ApplyReport {
    /// Targets newly spawned.
    pub added: Vec<String>,
    /// Targets cancelled and not respawned.
    pub removed: Vec<String>,
    /// Targets whose definition changed: cancelled and respawned.
    pub replaced: Vec<String>,
    /// Targets left running untouched.
    pub unchanged: Vec<String>,
    /// Targets that could not be started, with why.
    pub failed: Vec<(String, ApplyFailure)>,
}

/// A configured target the last `apply` could not build and that has no
/// task: nothing probes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotRunning {
    pub id: TargetId,
    pub name: String,
    /// The factory's message, as `ApplyFailure::MetricBuild` carries it.
    pub reason: String,
}

/// Probe tasks the supervisor holds: still running, or finished (panicked
/// or exited) and waiting for the next `apply` to respawn them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct TaskCounts {
    pub running: usize,
    pub stopped: usize,
}

/// One running (target, metric) task.
struct Running {
    /// The target definition currently running, used to diff future `apply`
    /// calls without re-reading storage.
    target: Target,
    /// Cancels this task specifically, independent of every other running
    /// (target, metric) pair.
    cancel: CancellationToken,
    /// Awaited on removal or replacement so a cancelled task cannot outlive
    /// its removal and keep probing a target the customer deleted.
    handle: JoinHandle<()>,
    /// The metric this task probes with, told to `forget` the target once
    /// the target has no running task left.
    metric: Arc<dyn Metric>,
}

/// Owns the target tasks.
pub struct Supervisor {
    /// Currently running (target, metric) tasks, keyed by `TargetKey`.
    running: Mutex<HashMap<TargetKey, Running>>,
    /// One analyst host per target with a running task. Locked after
    /// `running`, never before.
    hosts: Mutex<HashMap<TargetId, AnalystHost>>,
    /// Each (target, metric) task stopped while its target still ran other
    /// tasks, keyed by the task's `TargetKey`: its metric is told to
    /// `forget` the target once the target has no running task left. At
    /// most one entry per key, and an entry is dropped when its key runs
    /// again. Locked after `hosts`, never before.
    dropped: Mutex<HashMap<TargetKey, Arc<dyn Metric>>>,
    /// The configured targets the last `apply` could not build and that
    /// have no task, written once at the end of each `apply`. A lock of its
    /// own, locked last, so a reader never waits on a reload.
    not_running: tokio::sync::RwLock<Vec<NotRunning>>,
    /// Tuning for every host this supervisor spawns.
    host_config: HostConfig,
    /// Every analyst's status, written by the hosts this supervisor spawns
    /// and read by the API through `analyst_statuses`.
    board: AnalystStatusBoard,
    /// Shared store handed to every spawned target task.
    store: Arc<dyn Store>,
    /// Shared notifiers handed to every spawned target task. A reload swaps
    /// the list inside; every task snapshots it per probe, so the swap
    /// reaches every running task without restarting one.
    notifiers: NotifierSet,
    /// Builds a metric prober for a target; injected so tests avoid the network.
    build: MetricFactory,
    /// Builds this target's advisory analysts; defaults to none. Injected
    /// the same way `build` is, so tests can supply scripted analysts.
    analysts: AnalystFactory,
    /// The diagnosis host's feed, cloned into every target task; `None`
    /// until `with_diagnosis`, and then nothing is offered.
    diagnosis: Option<DiagnosisFeed>,
    /// Parent cancellation token; every target's token is a child of this one
    /// so a process-wide shutdown cancels every target without the
    /// supervisor tracking them individually for that purpose.
    cancel: CancellationToken,
}

impl Supervisor {
    /// Build a supervisor with nothing running yet and no advisory analysts.
    ///
    /// Use `with_analyst_factory` to attach one before the first `apply`.
    pub fn new(
        store: Arc<dyn Store>,
        notifiers: impl Into<NotifierSet>,
        build: MetricFactory,
        cancel: CancellationToken,
    ) -> Self {
        Self {
            running: Mutex::new(HashMap::new()),
            hosts: Mutex::new(HashMap::new()),
            dropped: Mutex::new(HashMap::new()),
            not_running: tokio::sync::RwLock::new(Vec::new()),
            host_config: HostConfig::default(),
            board: AnalystStatusBoard::default(),
            store,
            notifiers: notifiers.into(),
            build,
            analysts: no_analysts(),
            diagnosis: None,
            cancel,
        }
    }

    /// Attach an `AnalystFactory`, replacing the default of "no analysts".
    ///
    /// A builder method rather than a `new` parameter so every existing
    /// caller — production and the eight regression tests this task must not
    /// disturb — keeps compiling unchanged; only a caller that actually wants
    /// an intelligence layer opts in.
    #[must_use]
    pub fn with_analyst_factory(mut self, analysts: AnalystFactory) -> Self {
        self.analysts = analysts;
        self
    }

    /// Hand every target task this supervisor spawns a clone of `feed`, so
    /// its probes offer confirmed availability outages and delivered Down
    /// alerts to the diagnosis host.
    #[must_use]
    pub fn with_diagnosis(mut self, feed: DiagnosisFeed) -> Self {
        self.diagnosis = Some(feed);
        self
    }

    /// Replace the default `HostConfig` every analyst host is spawned with.
    #[must_use]
    pub fn with_host_config(mut self, config: HostConfig) -> Self {
        self.host_config = config;
        self
    }

    /// The notifiers every target task alerts through; `replace` on it
    /// changes them for every running task at once (see `api::reload`).
    pub fn notifiers(&self) -> &NotifierSet {
        &self.notifiers
    }

    /// Whether `target`'s metrics can be built, asked of the factory `apply`
    /// builds them with. Called under another id, and that id is forgotten
    /// afterwards, so nothing cached for a running target of this name is
    /// read, replaced or dropped. Logs nothing: a refused save is no fault,
    /// and a warning a plugin's `prepare` gives is given again by the
    /// `apply` that follows an accepted save, under the real target.
    pub fn check_build(&self, target: &Target) -> Result<(), String> {
        let mut dry_run = target.clone();
        dry_run.id = TargetId(format!("{}{SAVE_CHECK_SUFFIX}", target.id.0));
        let silent = tracing::subscriber::NoSubscriber::default();
        tracing::subscriber::with_default(silent, || {
            let pairs = (self.build)(&dry_run)?;
            // One metric instance serving several keys is told once, as
            // `apply` tells it. On `Err` the factory has already forgotten
            // what it prepared.
            let mut told: Vec<Arc<dyn Metric>> = Vec::new();
            for (_, metric, _) in pairs {
                if told.iter().any(|m| Arc::ptr_eq(m, &metric)) {
                    continue;
                }
                metric.forget(&dry_run.id);
                told.push(metric);
            }
            Ok(())
        })
    }

    /// Make the running set match `targets`.
    ///
    /// Unchanged targets keep running: their interval does not restart and
    /// their in-memory task is untouched.
    pub async fn apply(&self, targets: Vec<Target>) -> ApplyReport {
        let mut report = ApplyReport::default();

        // A cancelled root token means the daemon is shutting down. A child of
        // a cancelled token is itself already cancelled, so spawning here would
        // produce tasks that exit before their first probe while this report
        // claimed they started.
        if self.cancel.is_cancelled() {
            warn!("ignoring reload; supervisor is shutting down");
            for t in &targets {
                report
                    .failed
                    .push((t.name.clone(), ApplyFailure::ShuttingDown));
            }
            return report;
        }

        let mut running = self.running.lock().await;

        // Build every (key, metric) pair each target should run. One factory
        // call per target, not per metric: a target with several applicable
        // metrics (uptime, tls, ...) gets every pair from a single call, and
        // a failure building any one of them fails the whole target as one
        // `ApplyFailure::MetricBuild` — see the `MetricFactory` doc for why a
        // partial fan-out (some metrics running, one silently missing) is not
        // an acceptable outcome for a monitoring product.
        //
        // A build failure is recorded by target id, not just reported: the
        // key computation itself now happens inside the (fallible) factory
        // call, unlike the old pure `target_key`, so a target whose build
        // starts failing on a *later* reload can no longer be distinguished
        // from "genuinely removed" by its absence from `desired` alone.
        // Without `build_failed_ids`, that target's already-running tasks
        // would be torn down below — silently stopping monitoring for a
        // target still configured, exactly the "customer believes they are
        // monitored and is not" failure this module exists to prevent. A
        // build failure must leave whatever was already running alone.
        //
        // `build_failed_ids` is keyed on `TargetId` alone, not on
        // `(TargetId, plugin_id)` — deliberately target-wide, not
        // per-plugin, even though `MetricFactory` is called once per target
        // and folds every registered plugin's metrics into one `Result`.
        // Today one factory call can only fail as a whole (see the
        // `MetricFactory` doc above), so target-wide is the only
        // distinction this call site could draw anyway; if a future factory
        // ever reported per-plugin failures instead, staying target-wide
        // here would still be the safe direction — it only ever protects
        // more running tasks than a finer-grained key would, never fewer,
        // and over-protecting a task that could safely have been torn down
        // is preferable to under-protecting one that should have survived.
        let mut desired: HashMap<TargetKey, (Target, Arc<dyn Metric>, std::time::Duration)> =
            HashMap::new();
        let mut build_failed_ids: std::collections::HashSet<crate::domain::TargetId> =
            std::collections::HashSet::new();
        // Every build failure of this call, kept below for those of its
        // targets left with no task: configured, and nothing probes them.
        let mut build_failures: Vec<NotRunning> = Vec::new();
        for target in &targets {
            match (self.build)(target) {
                Ok(pairs) => {
                    for (key, metric, interval) in pairs {
                        // A collision means a plugin declared two metrics
                        // that map to the same `TargetKey` (e.g. two metrics
                        // sharing an id within one plugin) — the second
                        // silently overwrites the first's entry in `desired`,
                        // so only one task is ever scheduled for both. That
                        // is a plugin authoring bug, not a runtime condition;
                        // warn loudly rather than let it silently halve a
                        // plugin's declared metrics.
                        if desired.contains_key(&key) {
                            warn!(
                                target = %target.name,
                                key = %key,
                                "duplicate metric key from plugin registry; only one task will be scheduled for it"
                            );
                        }
                        desired.insert(key, (target.clone(), metric, interval));
                    }
                }
                Err(e) => {
                    // Once per start or reload: `apply` runs once for each.
                    // `running` is locked, so whether an older definition
                    // of the target still runs is known here.
                    if running.keys().any(|k| k.target == target.id) {
                        error!(
                            target = %target.name,
                            error = %e,
                            "target keeps running with its previous settings: its saved settings could not be built, and it will not start after a restart"
                        );
                    } else {
                        error!(
                            target = %target.name,
                            error = %e,
                            "target is configured but not running: its metrics could not be built, so nothing probes it"
                        );
                    }
                    build_failures.push(NotRunning {
                        id: target.id.clone(),
                        name: target.name.clone(),
                        reason: e.clone(),
                    });
                    report
                        .failed
                        .push((target.name.clone(), ApplyFailure::MetricBuild(e)));
                    build_failed_ids.insert(target.id.clone());
                }
            }
        }

        // Remove targets no longer desired, and replace those that changed.
        //
        // Tracked by `TargetKey`, not name: under the fan-out a name maps to
        // several tasks (one per metric), so reconciling `added` against
        // `replaced` by name alone would swallow every task after the first
        // for a given target — e.g. a reload that both edits a target and
        // adds a new metric to its plugin spawns two tasks (the edited one
        // replaced, the new one genuinely added), but a name-keyed lookup at
        // the bottom of this function cannot tell those apart, so the new
        // task's own `added` entry never appears. `TargetId` — not `name` —
        // is a target's real identity in any case (names are not unique).
        let mut replaced_keys: std::collections::HashSet<TargetKey> =
            std::collections::HashSet::new();
        // Every entry taken out of `running`, as (key, metric), so a target
        // left with no running task can be forgotten below.
        let mut taken: Vec<(TargetKey, Arc<dyn Metric>)> = Vec::new();
        let existing: Vec<TargetKey> = running.keys().cloned().collect();
        for key in existing {
            match desired.get(&key) {
                None => {
                    // A key absent from `desired` because its target's build
                    // just failed is not the same as a key genuinely removed
                    // from configuration — leave it running (see the comment
                    // above `build_failed_ids`).
                    if build_failed_ids.contains(&key.target) {
                        continue;
                    }
                    if let Some(r) = running.remove(&key) {
                        let name = r.target.name.clone();
                        r.cancel.cancel();
                        if let Err(e) = r.handle.await {
                            error!(target = %name, error = %e, "target task panicked while stopping");
                        }
                        info!(target = %name, "target removed");
                        report.removed.push(name);
                        taken.push((key.clone(), r.metric));
                    }
                }
                Some((want, _, _)) => {
                    // A finished handle means the task already exited — it
                    // panicked, or was spawned under a cancelled token. The
                    // stored Target still compares equal, so without this
                    // check the entry would be reported `unchanged` forever
                    // and the target would never be probed again.
                    let alive = running.get(&key).is_some_and(|r| !r.handle.is_finished());
                    let same = alive
                        && running
                            .get(&key)
                            .is_some_and(|r| targets_equivalent(&r.target, want));
                    if same {
                        if let Some(r) = running.get(&key) {
                            report.unchanged.push(r.target.name.clone());
                        }
                    } else if let Some(r) = running.remove(&key) {
                        let name = r.target.name.clone();
                        let died = r.handle.is_finished();
                        r.cancel.cancel();
                        if let Err(e) = r.handle.await {
                            error!(target = %name, error = %e, "target task panicked; respawning");
                        } else if died {
                            warn!(target = %name, "target task had exited; respawning");
                        }
                        report.replaced.push(name);
                        replaced_keys.insert(key.clone());
                        taken.push((key.clone(), r.metric));
                    }
                }
            }
        }

        // One analyst host per target with at least one desired pair, before
        // its tasks are spawned so each can be handed the host's feed. A
        // target whose build failed has no desired pair and is left alone,
        // like its tasks. An existing host is reconfigured, not rebuilt,
        // when this call replaced any of its target's tasks: an edit keeps
        // every analyst still wanted with its learned state, and drops one
        // the edit made inapplicable.
        let mut hosts = self.hosts.lock().await;
        for target in &targets {
            if !desired.keys().any(|k| k.target == target.id) {
                continue;
            }
            // The target's availability metrics, whose failures keep its
            // outages out of learning (see `exclusion`).
            let availability: BTreeSet<(String, String)> = desired
                .iter()
                .filter(|(k, (_, metric, _))| k.target == target.id && metric.is_availability())
                .map(|(k, _)| (k.plugin.clone(), k.metric.clone()))
                .collect();
            match hosts.get(&target.id) {
                None => {
                    let host = AnalystHost::spawn(
                        target.id.clone(),
                        (self.analysts)(target),
                        availability,
                        Arc::clone(&self.store),
                        self.board.clone(),
                        self.host_config.clone(),
                        &self.cancel,
                    );
                    hosts.insert(target.id.clone(), host);
                }
                Some(host) => {
                    if replaced_keys.iter().any(|k| k.target == target.id) {
                        host.reconfigure((self.analysts)(target), availability)
                            .await;
                    }
                }
            }
        }

        // Spawn anything desired that is not running. The metric for each
        // pair was already built above, alongside every sibling pair for the
        // same target, so a build failure was already reported and skipped
        // there — nothing here can fail to build.
        for (key, (target, metric, interval)) in desired {
            if running.contains_key(&key) {
                continue;
            }
            let name = target.name.clone();

            // The target's host feed: never a context object, never
            // anything that could reach `TargetState` or the store's
            // state-writing methods. See the module doc and `analyst_host`.
            let analysts = hosts.get(&target.id).map(AnalystHost::feed);

            // Keep a copy for the running map before the original moves into
            // the task, so a later `apply` can diff against what is running.
            let stored = target.clone();
            let stored_metric = Arc::clone(&metric);
            let child = self.cancel.child_token();
            let store = Arc::clone(&self.store);
            let notifiers = self.notifiers.clone();
            let diagnosis = self.diagnosis.clone();
            let cancel_for_task = child.clone();
            let key_for_task = key.clone();
            let handle = tokio::spawn(async move {
                run_target(
                    key_for_task,
                    target,
                    metric,
                    interval,
                    store,
                    notifiers,
                    analysts,
                    diagnosis,
                    cancel_for_task,
                )
                .await;
            });

            // A replaced pair was already reported under `replaced`, keyed by
            // its own `TargetKey` (see `replaced_keys` above) rather than by
            // name — a name-keyed check here would falsely match a brand-new
            // pair against an unrelated replaced pair sharing the same
            // target name, swallowing its `added` entry entirely.
            if replaced_keys.contains(&key) {
                info!(target = %name, key = %key, "target replaced");
            } else {
                info!(target = %name, key = %key, "target added");
                report.added.push(name);
            }

            running.insert(
                key,
                Running {
                    target: stored,
                    cancel: child,
                    handle,
                    metric: stored_metric,
                },
            );
        }

        // Stop the host of every target left with no running task: it was
        // removed, or none of its metrics apply any more. A target whose
        // build failed keeps its tasks running, and so keeps its host.
        let orphaned: Vec<TargetId> = hosts
            .keys()
            .filter(|id| !running.keys().any(|k| &k.target == *id))
            .cloned()
            .collect();
        for id in orphaned {
            if let Some(host) = hosts.remove(&id) {
                host.stop().await;
                info!(target = %id, "analyst host stopped");
            }
        }

        // Tell each metric that stopped probing a target, now left with no
        // running task, to drop what it holds for it. Every such task was
        // awaited above, so no probe of the target can run concurrently, and
        // `running` is still locked, so no concurrent `apply` can restart it
        // in between. A replaced key that was re-spawned is running again,
        // so it is not held; a build-failed target's keys were never taken.
        //
        // A key stopped while its target still runs other tasks (its metric
        // stopped applying) is held in `dropped` rather than forgotten now:
        // `perf` and `headers` share one `Fetcher`, and forgetting on one
        // would evict the slot the other still uses. It is forgotten in the
        // `apply` that leaves its target with no running task. One metric
        // instance serving several keys is told once.
        let mut dropped = self.dropped.lock().await;
        for (key, metric) in taken {
            dropped.insert(key, metric);
        }
        dropped.retain(|key, _| !running.contains_key(key));
        let idle: Vec<TargetKey> = dropped
            .keys()
            .filter(|key| !running.keys().any(|k| k.target == key.target))
            .cloned()
            .collect();
        let mut forgotten: Vec<(TargetId, Arc<dyn Metric>)> = Vec::new();
        for key in idle {
            let Some(metric) = dropped.remove(&key) else {
                continue;
            };
            let id = key.target;
            if forgotten
                .iter()
                .any(|(done, m)| *done == id && Arc::ptr_eq(m, &metric))
            {
                continue;
            }
            metric.forget(&id);
            forgotten.push((id, metric));
        }

        // A target whose build failed and that still has a task (an older
        // definition of it, left running above) is probed, so it is not
        // listed. `running` is still locked, so the list matches it.
        build_failures.retain(|f| !running.keys().any(|k| k.target == f.id));
        *self.not_running.write().await = build_failures;

        report
    }

    /// Every analyst's learning status for target `id`, sorted by plugin
    /// then analyst.
    pub fn analyst_statuses(&self, id: &TargetId) -> Vec<AnalystStatusEntry> {
        self.board.for_target(id)
    }

    /// The targets the last `apply` left configured but not running. Reads
    /// its own lock, never `running`, so it does not wait on a reload.
    pub async fn not_running(&self) -> Vec<NotRunning> {
        self.not_running.read().await.clone()
    }

    /// Count held tasks by whether their handle has finished. Locks
    /// `running`, so it waits while an `apply` is in progress; callers that
    /// must not wait wrap it in a timeout.
    pub async fn task_counts(&self) -> TaskCounts {
        let running = self.running.lock().await;
        let stopped = running.values().filter(|r| r.handle.is_finished()).count();
        TaskCounts {
            running: running.len() - stopped,
            stopped,
        }
    }

    /// Cancel every running target and await its task, then stop every
    /// analyst host.
    pub async fn shutdown(&self) {
        let mut running = self.running.lock().await;
        for (_, r) in running.drain() {
            let name = r.target.name.clone();
            r.cancel.cancel();
            if let Err(e) = r.handle.await {
                error!(target = %name, error = %e, "target task panicked during shutdown");
            }
        }
        let mut hosts = self.hosts.lock().await;
        for (_, host) in hosts.drain() {
            host.stop().await;
        }
    }
}

/// Whether two targets describe identical work.
///
/// Compares every field that affects probing or alerting. A change to any of
/// them means the running task must be replaced. `scope` is left out on
/// purpose: it does not change probing or alerting, and its readers (the
/// diagnosis host, `/api/incidents`) take it from the published list, so an
/// edit of it keeps the task and its progress toward its thresholds.
fn targets_equivalent(a: &Target, b: &Target) -> bool {
    a.address == b.address
        && a.interval == b.interval
        && a.timeout == b.timeout
        && a.failure_threshold == b.failure_threshold
        && a.recovery_threshold == b.recovery_threshold
        && a.degraded_threshold == b.degraded_threshold
        && a.alert_cooldown == b.alert_cooldown
        && a.remind_every == b.remind_every
        && a.settings == b.settings
}
