//! Runs analysts in isolation from the probe pipeline.
//!
//! Rationale: the `Analyst` trait makes returning a verdict impossible, but a
//! panicking or hanging model could still stall probing and delay a real
//! alert — the same customer-visible failure by another route. Every call is
//! therefore bounded by a timeout and isolated from a panic, and a failing
//! analyst is disabled rather than retried forever.
//!
//! ## Isolation mechanism
//!
//! A plan-level ruling replaced `futures::FutureExt::catch_unwind` (which
//! would have added a dependency nothing else in this workspace needs) with
//! `tokio::spawn` + `tokio::time::timeout`. `tokio::spawn` already isolates a
//! panicking async fn: the spawned task's panic is caught by the runtime and
//! surfaces as `Err` from the `JoinHandle`, with `JoinError::is_panic()` true
//! — no `catch_unwind` required. `tokio::time::timeout` bounds a hang.
//!
//! `tokio::spawn` requires `'static`, so the `Box<dyn Analyst>` is moved into
//! the spawned task rather than borrowed, and handed back afterward inside the
//! task's return value so `AnalystRunner` can call `feed` again next time.
//! This is simpler than parking the analyst behind an `Arc<Mutex<..>>` (there
//! is never more than one `observe` in flight at once — `feed` is `&mut self`
//! and fully awaited before returning) and simpler than a bespoke oneshot
//! handshake, while still giving true panic *and* hang isolation from one
//! primitive.
//!
//! `restore` and `checkpoint` run through the same mechanism (`isolate`),
//! with the same timeout and the same rule: a panic or a hang disables the
//! analyst, because the instance went with the failed call.
//!
//! ## Status
//!
//! The runner publishes its analyst's learning status to the
//! `AnalystStatusBoard` after each successful `observe` or `restore`, by
//! calling `Analyst::status` on the instance just handed back. That call is
//! synchronous and cheap by contract, so it gets no task or timeout, but it
//! is third-party code running on the host's own task: it runs inside
//! `std::panic::catch_unwind`, and a panic disables the analyst like a
//! panicking `observe`. Unguarded, one analyst's `status` bug would end the
//! host, stop every analyst of the target and leave their last statuses on
//! the board, looking alive. A disabled analyst is published as `Disabled`
//! with how it failed. Nothing is
//! published at construction: the host publishes each new runner's status
//! right after its restore attempt (`publish_status`), so the first status
//! the board shows already reflects restored state.
//!
//! ## Why an analyst can never reach a verdict
//!
//! `AnalystRunner::feed` takes only `&ProbeResult`, and passes the analyst
//! only `&TargetId`, the aligned sample vector and `dt` — exactly the
//! `Analyst::observe` signature. It never constructs or holds a
//! `&mut TargetState`, `TargetState`, `Outcome` or `HealthState` for the
//! analyst to reach, and never gives it the `Store` handle: the runner itself
//! is the only thing that calls `Store::record_signal`, using the
//! `Vec<Signal>` the analyst returned. There is no channel, callback or
//! context object through which the analyst could influence a verdict —
//! state lives entirely in `scheduler::probe_once`'s branch of the pipeline,
//! which this module never touches.

use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use tracing::warn;

use crate::bus::SampleBus;
use crate::domain::AnalystStatus;
use crate::domain::{ProbeResult, Signal, TargetId};
use crate::plugin::{Analyst, Checkpoint};
use crate::status_board::AnalystStatusBoard;
use crate::store::Store;

/// How long an analyst may take before it is abandoned for this sample.
///
/// Well under the 5s ceiling `analysts_cannot_affect_verdicts.rs` asserts on,
/// so scheduling jitter around the timeout itself cannot flake that test.
const OBSERVE_TIMEOUT: Duration = Duration::from_secs(2);

/// Drives one analyst over one target's samples.
pub struct AnalystRunner {
    /// The plugin that declared this analyst; its signals are recorded
    /// under this id.
    plugin_id: String,
    /// Captured at construction: `analyst` is `None` while a call is in
    /// flight, and the id must still be readable then.
    analyst_id: String,
    /// `None` only while an isolated call (`observe`, `restore` or
    /// `checkpoint`) is in flight, moved into its spawned task, or after
    /// such a call panicked or timed out and the analyst was permanently
    /// disabled.
    analyst: Option<Box<dyn Analyst>>,
    /// The target this runner's analyst observes; its status is published
    /// under this id.
    target: TargetId,
    bus: SampleBus,
    store: Arc<dyn Store>,
    /// Where this analyst's status is published.
    board: AnalystStatusBoard,
    disabled: bool,
}

impl AnalystRunner {
    /// A runner for `analyst` on `target`. Publishes nothing yet; see
    /// `publish_status`.
    pub fn new(
        plugin_id: impl Into<String>,
        target: TargetId,
        analyst: Box<dyn Analyst>,
        store: Arc<dyn Store>,
        board: AnalystStatusBoard,
    ) -> Self {
        let bus = SampleBus::new(analyst.inputs());
        Self {
            plugin_id: plugin_id.into(),
            analyst_id: analyst.id().to_string(),
            analyst: Some(analyst),
            target,
            bus,
            store,
            board,
            disabled: false,
        }
    }

    /// The plugin that declared this analyst.
    pub fn plugin_id(&self) -> &str {
        &self.plugin_id
    }

    /// The analyst's id, captured when the runner was built.
    pub fn analyst_id(&self) -> &str {
        &self.analyst_id
    }

    /// Whether a panicking or hanging call has disabled this analyst for
    /// good.
    pub fn is_disabled(&self) -> bool {
        self.disabled
    }

    /// Publish the analyst's current status to the board.
    ///
    /// A disabled analyst was already published as `Disabled` when it
    /// failed, and is never called again, so this leaves that entry alone.
    ///
    /// A `status` that panics disables the analyst, published as
    /// `Disabled { reason: "panicked" }`; the host carries on.
    pub fn publish_status(&mut self) {
        if self.disabled {
            return;
        }
        let Some(analyst) = &self.analyst else {
            return;
        };
        let target = &self.target;
        match std::panic::catch_unwind(AssertUnwindSafe(|| analyst.status(target))) {
            Ok(status) => self
                .board
                .set(&self.target, &self.plugin_id, &self.analyst_id, status),
            Err(_) => self.disable("status", "panicked"),
        }
    }

    /// Start the analyst's bus afresh, after an exclusion window: nothing
    /// read before it is carried forward, and the next step's `dt` is zero
    /// (see `SampleBus::reset`). The analyst's learned state is untouched.
    pub fn reset_bus(&mut self) {
        self.bus.reset();
    }

    /// Feed one probe result. Never panics, never blocks beyond the timeout,
    /// and never returns a verdict.
    pub async fn feed(&mut self, result: &ProbeResult) {
        if self.disabled {
            return;
        }

        let mut emitted = None;
        for (name, value) in &result.samples {
            if let Some(v) = self.bus.observe(name, *value, result.at) {
                emitted = Some(v);
            }
        }
        let Some((vector, dt)) = emitted else { return };

        let target = result.key.target.clone();
        let signals = self
            .isolate("observe", move |mut analyst| async move {
                let signals = analyst.observe(&target, &vector, dt).await;
                (analyst, signals)
            })
            .await;
        if let Some(signals) = signals {
            self.publish_status();
            let id = self.analyst_id.clone();
            self.record(&id, result, &signals).await;
        }
    }

    /// Restore the analyst from `checkpoint`, isolated like `observe`.
    ///
    /// `Err` carries the analyst's own reason for refusing the checkpoint,
    /// or says the call panicked or hung, in which case the analyst is
    /// disabled exactly as a failed `observe` disables it: the instance was
    /// lost with the failed call.
    pub async fn restore_from(
        &mut self,
        target: &TargetId,
        checkpoint: &Checkpoint,
    ) -> Result<(), String> {
        let target = target.clone();
        let checkpoint = checkpoint.clone();
        let restored = self
            .isolated("restore", move |analyst| {
                analyst.restore(&target, &checkpoint)
            })
            .await
            .unwrap_or_else(
                || Err("restore panicked or timed out; the analyst is disabled".into()),
            );
        if restored.is_ok() {
            self.publish_status();
        }
        restored
    }

    /// The analyst's checkpoint for `target` and its step count, isolated
    /// like `observe`. `None` when the analyst has nothing to save, or is
    /// disabled (a failed call leaves the last saved checkpoint in place).
    pub async fn checkpoint_for(&mut self, target: &TargetId) -> Option<(Checkpoint, u64)> {
        let target = target.clone();
        self.isolated("checkpoint", move |analyst| {
            analyst
                .checkpoint(&target)
                .map(|cp| (cp, analyst.steps(&target)))
        })
        .await
        .flatten()
    }

    /// Run a synchronous call on the analyst with `observe`'s isolation.
    async fn isolated<R: Send + 'static>(
        &mut self,
        what: &'static str,
        f: impl FnOnce(&mut Box<dyn Analyst>) -> R + Send + 'static,
    ) -> Option<R> {
        self.isolate(what, move |mut analyst| async move {
            let r = f(&mut analyst);
            (analyst, r)
        })
        .await
    }

    /// Run `call` on the analyst in its own task, bounded by the timeout and
    /// isolated from a panic, and hand the analyst back when it returns.
    /// `None` when the analyst is disabled, or `call` panicked or timed out,
    /// which disables it.
    ///
    /// Taken, not borrowed: `tokio::spawn` requires `'static`, so the
    /// analyst is moved into the task and returned inside its result.
    async fn isolate<R, Fut>(
        &mut self,
        what: &'static str,
        call: impl FnOnce(Box<dyn Analyst>) -> Fut,
    ) -> Option<R>
    where
        R: Send + 'static,
        Fut: Future<Output = (Box<dyn Analyst>, R)> + Send + 'static,
    {
        if self.disabled {
            return None;
        }
        // `Some` unless a previous call panicked or timed out and the
        // analyst was never handed back, in which case it was disabled and
        // the early return above fired. Never resurrect a lost analyst.
        let Some(analyst) = self.analyst.take() else {
            self.disabled = true;
            return None;
        };

        let task = tokio::spawn(call(analyst));

        match tokio::time::timeout(OBSERVE_TIMEOUT, task).await {
            // Completed in time and did not panic: hand the analyst back.
            Ok(Ok((analyst, r))) => {
                self.analyst = Some(analyst);
                Some(r)
            }
            // Completed in time but panicked. The analyst itself was moved
            // into the dead task and is unrecoverable, so this analyst is
            // disabled outright rather than left `None` to silently stop
            // being fed forever without anyone knowing why.
            Ok(Err(join_err)) => {
                debug_assert!(join_err.is_panic(), "a spawned task can only fail by panic or cancellation, and this task was never cancelled");
                self.disable(what, "panicked");
                None
            }
            // Timed out: the spawned task keeps running in the background,
            // detached, and is abandoned. The analyst instance went with it
            // into that abandoned task, so it cannot be safely reused while
            // it may still be executing — there is no "wait a bit longer and
            // get it back" here. This analyst is therefore disabled
            // immediately and unconditionally, the same as a panic, not
            // after some number of timeouts.
            Err(_) => {
                self.disable(what, "timed out");
                None
            }
        }
    }

    /// Persist every signal the analyst returned. This is the only path by
    /// which an analyst's output reaches storage, and it only ever writes
    /// `Signal`s — never a `TargetState`, `Outcome` or `HealthState`.
    ///
    /// Recorded under the runner's own plugin id, not the probe's: one
    /// target's host feeds every analyst from every metric of that target,
    /// so the probe that completed an analyst's input vector may belong to
    /// another plugin.
    async fn record(&self, id: &str, result: &ProbeResult, signals: &[Signal]) {
        for signal in signals {
            if let Err(e) = self
                .store
                .record_signal(&result.key.target, &self.plugin_id, signal, result.at)
                .await
            {
                warn!(analyst = %id, error = %e, "could not record signal");
            }
        }
    }

    /// Disable this analyst outright after a panic or a timeout.
    ///
    /// There is no retry budget. A panic or timeout inside an isolated call
    /// leaves the instance in a task that is dead or permanently abandoned;
    /// a panic in `status` leaves it here but in an unknown state. Either
    /// way it is never called again (`isolate` and `publish_status` return
    /// early once `disabled`). The log says exactly that, rather than
    /// implying graduated tolerance this runner does not implement.
    ///
    /// Published as `Disabled { reason: how }`, so an operator sees that the
    /// analyst stopped, not an analyst that has gone quiet.
    fn disable(&mut self, what: &str, how: &str) {
        self.disabled = true;
        self.board.set(
            &self.target,
            &self.plugin_id,
            &self.analyst_id,
            AnalystStatus::Disabled { reason: how.into() },
        );
        warn!(
            plugin = %self.plugin_id,
            analyst = %self.analyst_id,
            call = what,
            "analyst {how} in {what}; disabled outright and monitoring is unaffected"
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::domain::{Outcome, TargetId, TargetKey};
    use crate::store::sqlite::SqliteStore;
    use async_trait::async_trait;

    struct CountingAnalyst {
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    #[async_trait]
    impl Analyst for CountingAnalyst {
        fn id(&self) -> &str {
            "counter"
        }
        fn inputs(&self) -> &[&str] {
            &["latency_ms"]
        }
        async fn observe(&mut self, _t: &TargetId, samples: &[f64], _dt: Duration) -> Vec<Signal> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            vec![Signal {
                analyst_id: "counter".into(),
                severity: crate::domain::Severity::Info,
                summary: format!("saw {}", samples[0]),
                detail: None,
            }]
        }
    }

    /// A probe `minutes` after a fixed start. The test spaces its probes
    /// wider than `EPISODE_GAP`, so each signal is its own episode row.
    fn probe(latency: f64, minutes: i64) -> ProbeResult {
        ProbeResult {
            key: TargetKey::new(TargetId("t".into()), "web-vitals", "uptime"),
            at: chrono::Utc::now() - chrono::Duration::hours(2)
                + chrono::Duration::minutes(minutes),
            outcome: Outcome::Up { status: 200 },
            latency: Some(Duration::from_millis(latency as u64)),
            samples: vec![("latency_ms".into(), latency)],
        }
    }

    #[tokio::test]
    async fn a_healthy_analyst_is_fed_repeatedly_and_its_signals_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let store: Arc<dyn Store> = Arc::new(SqliteStore::open(&dir.path().join("b.db")).unwrap());
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut runner = AnalystRunner::new(
            "test",
            TargetId("t".into()),
            Box::new(CountingAnalyst {
                calls: calls.clone(),
            }),
            Arc::clone(&store),
            AnalystStatusBoard::default(),
        );

        runner.feed(&probe(10.0, 0)).await;
        runner.feed(&probe(20.0, 20)).await;
        runner.feed(&probe(30.0, 40)).await;

        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3);

        let id = TargetId("t".into());
        let signals = store.signals(&id, 10).await.unwrap();
        assert_eq!(
            signals.len(),
            3,
            "every observation's signal must be persisted"
        );
    }
}
