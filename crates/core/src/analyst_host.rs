//! One analyst host per target, fed by every metric of that target.
//!
//! Rationale:
//!
//! - **Hosting is per target.** Analysts used to be built per
//!   (target, metric) task, so an analyst whose inputs come from two metrics
//!   (latency from `uptime`, TTFB from `perf`) was fed by neither task in
//!   full: each task's bus waited forever for the channel the other task
//!   owned, and the analyst never ran. One host per target gives each
//!   analyst one instance that sees every metric's samples, which is also
//!   what a learning model needs: one set of learned state per target, not
//!   one per metric.
//! - **Feeding is `try_send`.** A probe hands its result to the host through
//!   `AnalystFeed::offer`, which never awaits. A slow or stuck analyst fills
//!   its bounded queue, and further results are dropped and counted, rather
//!   than the probe waiting on an advisory model and delaying a real alert.
//! - **The host outlives metric-task replacement.** Editing a target
//!   replaces its metric tasks, but the host is kept and reconfigured, and
//!   an analyst that is still wanted keeps its running instance. Rebuilding
//!   it would throw away everything it has learned about the target on
//!   every settings edit.
//!
//! - **Learned state survives restarts.** A model that needs hundreds of
//!   samples to warm up would otherwise relearn from zero, silent for
//!   hours, after every deploy. The host restores each analyst's checkpoint
//!   before it first observes (at start, and when an edit adds it), saves
//!   every `save_every`, saves an analyst an edit removes, and saves
//!   everything on stop within `stop_save_timeout`, so shutdown cannot
//!   hang. A checkpoint the analyst refuses, or a store error, is logged
//!   and the analyst starts fresh: a bad checkpoint never blocks a target.
//!
//! - **Status is published.** The host puts each analyst's status on the
//!   `AnalystStatusBoard`: a runner's own status right after its restore
//!   attempt (restored, refused or no checkpoint), `NotApplicable` with the
//!   missing inputs for each slot that does not apply, at spawn and after
//!   every reconfigure. It removes the entry of an analyst it drops, and
//!   every entry of its target when it stops. The runner keeps the status
//!   current after that (see `intelligence`).
//!
//! - **Outages are kept out of learning (slice 20).** The host keeps one
//!   `ExclusionWindow` for its target and asks it about every result, in
//!   the order results reach the queue: metric tasks offer them as they
//!   complete, so that order differs from `at` order by scheduling jitter
//!   only, and a result the queue dropped is never seen at all. A result
//!   inside the window reaches no analyst and updates no bus. The first
//!   result after one starts every runner's bus afresh, so no value read
//!   before the window is carried across it and the step is not one long
//!   step. Which of the target's metrics are availability metrics comes
//!   from the supervisor, at spawn and on every reconfigure.
//!
//! The host is the only thing that calls `AnalystRunner::feed`; the runner
//! keeps its panic, hang and verdict isolation (see `intelligence`), and
//! applies the same isolation to `restore` and `checkpoint`.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::domain::{AnalystStatus, ProbeResult, TargetId};
use crate::exclusion::{Admit, ExclusionWindow, SETTLE};
use crate::intelligence::AnalystRunner;
use crate::plugin::Analyst;
use crate::status_board::AnalystStatusBoard;
use crate::store::Store;

/// One analyst a factory produced for a target, or why it does not apply.
pub enum AnalystSlot {
    /// Run this analyst, whose signals are recorded under `plugin_id`.
    Run {
        plugin_id: String,
        analyst: Box<dyn Analyst>,
    },
    /// The target's applicable metrics do not emit every input this
    /// analyst declares, so running it would leave its bus waiting forever.
    NotApplicable {
        plugin_id: String,
        analyst_id: String,
        /// The declared inputs nothing emits for this target, in order.
        missing: Vec<String>,
    },
}

/// Tuning for an `AnalystHost`.
#[derive(Clone, Debug)]
pub struct HostConfig {
    /// Probe results the host may hold before `offer` starts dropping.
    pub queue: usize,
    /// How often the host checkpoints its analysts.
    pub save_every: Duration,
    /// How long stopping may spend saving checkpoints.
    pub stop_save_timeout: Duration,
    /// How long after a target's availability metrics recover its probes
    /// stay out of learning (see `exclusion`).
    pub settle: Duration,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            queue: 64,
            save_every: Duration::from_secs(600),
            stop_save_timeout: Duration::from_secs(5),
            settle: SETTLE,
        }
    }
}

/// Hands probe results to one target's host without ever waiting on it.
#[derive(Clone)]
pub struct AnalystFeed {
    tx: mpsc::Sender<ProbeResult>,
    dropped: Arc<AtomicU64>,
}

impl AnalystFeed {
    /// Queue `result` for the host. Never awaits: when the queue is full
    /// the result is dropped and counted, because a probe must never wait
    /// for an advisory analyst.
    pub fn offer(&self, result: &ProbeResult) {
        match self.tx.try_send(result.clone()) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                if n % 100 == 1 {
                    warn!(
                        target = %result.key.target,
                        dropped = n,
                        "analyst queue full; dropping probe results for this target's analysts"
                    );
                }
            }
            // The host is stopping; nothing will read this result.
            Err(TrySendError::Closed(_)) => {}
        }
    }

    /// How many results `offer` has dropped on a full queue.
    ///
    /// Operators see the count in `offer`'s own warning; this accessor is
    /// for tests.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// The `(plugin, metric)` keys of a target's availability metrics.
type Availability = BTreeSet<(String, String)>;

/// A reconfiguration: the new slots and the new availability set.
type Control = (Vec<AnalystSlot>, Availability);

/// One target's analysts, in their own task.
pub struct AnalystHost {
    feed: AnalystFeed,
    control: mpsc::Sender<Control>,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

impl AnalystHost {
    /// Start a host for `target` running every `Run` slot.
    ///
    /// `availability` holds the `(plugin, metric)` keys of the target's
    /// availability metrics, whose failures open its exclusion window.
    ///
    /// Its token is a child of `parent`, so a process-wide shutdown stops
    /// it with everything else. Every analyst's status is published to
    /// `board`.
    pub fn spawn(
        target: TargetId,
        slots: Vec<AnalystSlot>,
        availability: BTreeSet<(String, String)>,
        store: Arc<dyn Store>,
        board: AnalystStatusBoard,
        config: HostConfig,
        parent: &CancellationToken,
    ) -> Self {
        // `mpsc::channel` panics on zero capacity.
        let (tx, rx) = mpsc::channel(config.queue.max(1));
        let (control, control_rx) = mpsc::channel(4);
        let cancel = parent.child_token();
        let handle = tokio::spawn(run_host(
            target,
            slots,
            availability,
            store,
            board,
            config,
            rx,
            control_rx,
            cancel.clone(),
        ));
        Self {
            feed: AnalystFeed {
                tx,
                dropped: Arc::new(AtomicU64::new(0)),
            },
            control,
            cancel,
            handle,
        }
    }

    /// A handle a metric task offers its probe results through.
    pub fn feed(&self) -> AnalystFeed {
        self.feed.clone()
    }

    /// Replace the host's slots and its availability set. An analyst
    /// already running under the same `(plugin_id, analyst id)` keeps its
    /// instance, and the new one is dropped; see `reconfigure_runners`. The
    /// exclusion window is kept, because an edit does not end an outage,
    /// except that a failing metric no longer in `availability` is
    /// forgotten and settles from now (`ExclusionWindow::retain`).
    ///
    /// Awaits the send: it is rare (one per target edit) and small.
    pub async fn reconfigure(
        &self,
        slots: Vec<AnalystSlot>,
        availability: BTreeSet<(String, String)>,
    ) {
        if self.control.send((slots, availability)).await.is_err() {
            warn!("analyst host has stopped; reconfiguration ignored");
        }
    }

    /// Stop the host and wait for it.
    pub async fn stop(self) {
        self.cancel.cancel();
        if let Err(e) = self.handle.await {
            error!(error = %e, "analyst host panicked while stopping");
        }
    }
}

/// The host's loop: feed each queued result to every runner, apply
/// reconfigurations, save checkpoints on a timer, and on stop save them
/// once more and clear the target's statuses.
#[allow(clippy::too_many_arguments)]
async fn run_host(
    target: TargetId,
    slots: Vec<AnalystSlot>,
    mut availability: Availability,
    store: Arc<dyn Store>,
    board: AnalystStatusBoard,
    config: HostConfig,
    mut rx: mpsc::Receiver<ProbeResult>,
    mut control: mpsc::Receiver<Control>,
    cancel: CancellationToken,
) {
    let mut window = ExclusionWindow::new(config.settle);
    let mut runners: Vec<AnalystRunner> = Vec::new();
    let mut not_applicable: Vec<AnalystSlot> = Vec::new();
    reconfigure_runners(
        &target,
        &store,
        &board,
        &mut runners,
        &mut not_applicable,
        slots,
    )
    .await;

    // `interval` panics on a zero period.
    let mut save_timer = tokio::time::interval(config.save_every.max(Duration::from_millis(1)));
    // A save that overran its period is followed by a full period, not a
    // burst of catch-up saves.
    save_timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
    // The first tick completes immediately; nothing has been learned yet.
    save_timer.tick().await;

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            change = control.recv() => match change {
                Some((slots, now_available)) => {
                    availability = now_available;
                    // A failing metric the edit removed would never
                    // recover, holding the window open for good.
                    window.retain(&availability, Utc::now());
                    reconfigure_runners(
                        &target,
                        &store,
                        &board,
                        &mut runners,
                        &mut not_applicable,
                        slots,
                    ).await;
                }
                // The host handle was dropped without `stop`.
                None => break,
            },
            // Ahead of results, so a busy queue cannot starve the save.
            _ = save_timer.tick() => save_all(&target, &store, &mut runners).await,
            result = rx.recv() => match result {
                // Each call is bounded by the runner's own timeout.
                Some(result) => {
                    let key = &result.key;
                    let is_availability = availability
                        .contains(&(key.plugin.clone(), key.metric.clone()));
                    match window.admit(
                        &key.plugin,
                        &key.metric,
                        is_availability,
                        &result.outcome,
                        result.at,
                    ) {
                        Admit::Exclude => {}
                        Admit::LearnAfterGap => {
                            for r in &mut runners {
                                r.reset_bus();
                                r.feed(&result).await;
                            }
                        }
                        Admit::Learn => {
                            for r in &mut runners {
                                r.feed(&result).await;
                            }
                        }
                    }
                }
                None => break,
            },
        }
    }

    let saving = save_all(&target, &store, &mut runners);
    if tokio::time::timeout(config.stop_save_timeout, saving)
        .await
        .is_err()
    {
        warn!(
            target = %target,
            timeout = ?config.stop_save_timeout,
            "analyst checkpoints not all saved before the stop timeout; unsaved learning since the last periodic save is lost"
        );
    }
    // The target's analysts no longer run; a status left behind would
    // claim they do.
    board.remove_target(&target);
}

/// Restore `runner` from its saved checkpoint, if it has one.
///
/// A refused checkpoint or a store error is logged and the analyst starts
/// fresh; neither stops the host. A panicking or hanging `restore` also
/// disables the analyst (see `AnalystRunner::restore_from`).
async fn restore(target: &TargetId, store: &Arc<dyn Store>, runner: &mut AnalystRunner) {
    let plugin = runner.plugin_id().to_string();
    let analyst = runner.analyst_id().to_string();
    let reason = match store.load_analyst_state(target, &plugin, &analyst).await {
        Ok(None) => return,
        Ok(Some(checkpoint)) => match runner.restore_from(target, &checkpoint).await {
            Ok(()) => {
                info!(target = %target, plugin = %plugin, analyst = %analyst, "analyst restored from its checkpoint");
                return;
            }
            Err(reason) => reason,
        },
        Err(e) => e.to_string(),
    };
    if runner.is_disabled() {
        // The runner has already logged the panic or timeout; this says
        // what it cost: the analyst will not run at all, fresh or not.
        warn!(
            target = %target,
            plugin = %plugin,
            analyst = %analyst,
            reason = %reason,
            "analyst checkpoint could not be restored and the analyst is disabled; monitoring is unaffected"
        );
    } else {
        warn!(
            target = %target,
            plugin = %plugin,
            analyst = %analyst,
            reason = %reason,
            "analyst checkpoint could not be restored; starting fresh"
        );
    }
}

/// Save `runner`'s checkpoint, if it has one. A store error is logged and
/// the host carries on: the next save may succeed.
async fn save(target: &TargetId, store: &Arc<dyn Store>, runner: &mut AnalystRunner) {
    let Some((checkpoint, steps)) = runner.checkpoint_for(target).await else {
        return;
    };
    if let Err(e) = store
        .save_analyst_state(
            target,
            runner.plugin_id(),
            runner.analyst_id(),
            &checkpoint,
            steps,
            Utc::now(),
        )
        .await
    {
        warn!(
            target = %target,
            plugin = %runner.plugin_id(),
            analyst = %runner.analyst_id(),
            error = %e,
            "analyst checkpoint could not be saved"
        );
    }
}

/// Save every runner's checkpoint.
async fn save_all(target: &TargetId, store: &Arc<dyn Store>, runners: &mut [AnalystRunner]) {
    for runner in runners {
        save(target, store, runner).await;
    }
}

/// Make `runners` match `slots`.
///
/// - A `Run` slot whose `(plugin_id, analyst id)` matches a running
///   analyst keeps the running instance, with its learned state; the new
///   instance is dropped.
/// - A running analyst with no matching `Run` slot is removed, including
///   one that became `NotApplicable`.
/// - A `Run` slot with no running analyst becomes a new runner, restored
///   from its checkpoint before it observes anything.
/// - `NotApplicable` slots replace `not_applicable`.
///
/// A removed analyst is saved first, so an edit that drops it and a later
/// edit that brings it back resume where it left off.
///
/// On the board: a new runner's status is published after its restore
/// attempt; an analyst in neither `runners` nor `not_applicable` any more
/// loses its entry; and each `NotApplicable` slot is published last, so an
/// analyst the edit made inapplicable shows why.
async fn reconfigure_runners(
    target: &TargetId,
    store: &Arc<dyn Store>,
    board: &AnalystStatusBoard,
    runners: &mut Vec<AnalystRunner>,
    not_applicable: &mut Vec<AnalystSlot>,
    slots: Vec<AnalystSlot>,
) {
    let before = published_keys(runners, not_applicable);
    let mut kept: Vec<AnalystRunner> = Vec::new();
    not_applicable.clear();
    for slot in slots {
        match slot {
            AnalystSlot::Run { plugin_id, analyst } => {
                let existing = runners
                    .iter()
                    .position(|r| r.plugin_id() == plugin_id && r.analyst_id() == analyst.id());
                match existing {
                    Some(i) => kept.push(runners.swap_remove(i)),
                    None => {
                        let mut runner = AnalystRunner::new(
                            plugin_id,
                            target.clone(),
                            analyst,
                            Arc::clone(store),
                            board.clone(),
                        );
                        restore(target, store, &mut runner).await;
                        // Restored, refused or no checkpoint: the first
                        // status shown already reflects restored state.
                        runner.publish_status();
                        kept.push(runner);
                    }
                }
            }
            AnalystSlot::NotApplicable {
                ref plugin_id,
                ref analyst_id,
                ref missing,
            } => {
                debug!(
                    target = %target,
                    plugin = %plugin_id,
                    analyst = %analyst_id,
                    ?missing,
                    "analyst not applicable to this target; not running it"
                );
                not_applicable.push(slot);
            }
        }
    }
    for mut removed in runners.drain(..) {
        save(target, store, &mut removed).await;
        info!(
            target = %target,
            plugin = %removed.plugin_id(),
            analyst = %removed.analyst_id(),
            "analyst removed from this target"
        );
    }
    *runners = kept;

    let after = published_keys(runners, not_applicable);
    for (plugin, analyst) in before.difference(&after) {
        board.remove(target, plugin, analyst);
    }
    for slot in not_applicable.iter() {
        if let AnalystSlot::NotApplicable {
            plugin_id,
            analyst_id,
            missing,
        } = slot
        {
            board.set(
                target,
                plugin_id,
                analyst_id,
                AnalystStatus::NotApplicable {
                    missing: missing.clone(),
                },
            );
        }
    }
}

/// The `(plugin_id, analyst id)` of every analyst the host has a status
/// for: each runner and each `NotApplicable` slot.
fn published_keys(
    runners: &[AnalystRunner],
    not_applicable: &[AnalystSlot],
) -> BTreeSet<(String, String)> {
    let running = runners
        .iter()
        .map(|r| (r.plugin_id().to_string(), r.analyst_id().to_string()));
    let inapplicable = not_applicable.iter().filter_map(|slot| match slot {
        AnalystSlot::NotApplicable {
            plugin_id,
            analyst_id,
            ..
        } => Some((plugin_id.clone(), analyst_id.clone())),
        AnalystSlot::Run { .. } => None,
    });
    running.chain(inapplicable).collect()
}
