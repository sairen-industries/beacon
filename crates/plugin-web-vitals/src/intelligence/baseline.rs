//! Rolling-percentile surprise detector.
//!
//! Rationale: ships a working analyst without a learned model, so the whole
//! seam — inputs, bus, observe, signal persistence, UI — is proven end to end.
//!
//! Thresholds against rolling percentiles of its own recent history rather
//! than a fixed cutoff, so a fast site and a slow site each get their own
//! notion of normal.
//!
//! ## History is keyed per target, internally
//!
//! One `BaselineAnalyst` is shared across every target an `AnalystFactory`
//! builds it for (see `crates/beacon/src/wiring.rs::analyst_factory_for`) —
//! the same reasoning `UptimeMetric` applies to its client cache applies
//! here: whether that factory calls `Plugin::intelligence()` once per
//! process or once per target is an implementation detail this analyst must
//! not have to trust. Round 1 of this review found the un-keyed `VecDeque`
//! here safe only *because* the factory happened to build one instance per
//! target — an assumption recorded in a comment, not enforced. Keying
//! `history` by `TargetId` internally removes the assumption instead of
//! documenting it: this analyst is now correct whether one instance serves
//! one target or every target, matching `Analyst::observe`'s own signature,
//! which already hands it a `&TargetId` on every call precisely so an
//! implementation can do this.
//!
//! ## What is shown
//!
//! A latency above the 90th percentile is shown only when it clears the
//! floor in `super::floor`: at least 50 ms and 50% above that percentile,
//! on two observations in a row. The floor and its evidence live there, not
//! here.
//! It decides what is shown only: every observation is pushed into the
//! window before the decision, whether or not it signals.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{AnalystStatus, Severity, Signal, TargetId};
use beacon_core::plugin::Analyst;

use super::floor::{is_real_jump, Persistence};

/// How many observations the percentile window holds, per target.
const BUFFER: usize = 500;

/// Observations required before the detector will speak, per target.
const WARMUP: usize = 50;

/// Percentile above which an observation is surprising.
const HIGH_PCT: f64 = 90.0;

/// Flags latency observations that are extreme against recent history.
///
/// `history` is keyed by `TargetId` so one shared `BaselineAnalyst` instance
/// never blends two targets' latency distributions into a single window —
/// see the module doc.
#[derive(Default)]
pub struct BaselineAnalyst {
    history: HashMap<TargetId, VecDeque<f64>>,
    /// Each target's run of observations over the floor. Not history: it
    /// decides what is shown, never what the window holds.
    persistence: Persistence,
}

impl BaselineAnalyst {
    /// The value at `pct` of `target`'s current window, or `None` before
    /// that target has reached warmup.
    fn percentile(&self, target: &TargetId, pct: f64) -> Option<f64> {
        let window = self.history.get(target)?;
        if window.len() < WARMUP {
            return None;
        }
        let mut sorted: Vec<f64> = window.iter().copied().collect();
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        let idx = ((pct / 100.0) * (sorted.len() - 1) as f64).round() as usize;
        sorted.get(idx).copied()
    }
}

#[async_trait]
impl Analyst for BaselineAnalyst {
    fn id(&self) -> &str {
        "baseline"
    }

    fn inputs(&self) -> &[&str] {
        &["latency_ms"]
    }

    async fn observe(&mut self, target: &TargetId, samples: &[f64], _dt: Duration) -> Vec<Signal> {
        let Some(&latency) = samples.first() else {
            return vec![];
        };

        let threshold = self.percentile(target, HIGH_PCT);

        let window = self
            .history
            .entry(target.clone())
            .or_insert_with(|| VecDeque::with_capacity(BUFFER));
        if window.len() == BUFFER {
            window.pop_front();
        }
        window.push_back(latency);

        // The push above comes first: the floor gates the signal, not what
        // is learned. Before warm-up there is no threshold and nothing
        // qualifies.
        let qualifies = threshold.is_some_and(|t| is_real_jump(latency, t));
        let shown = self.persistence.admit(target, qualifies);
        match threshold {
            Some(t) if shown => vec![Signal {
                analyst_id: "baseline".into(),
                severity: Severity::Info,
                summary: format!(
                    "latency {latency:.0}ms is above the 90th percentile of recent history ({t:.0}ms)"
                ),
                detail: None,
            }],
            _ => vec![],
        }
    }

    /// Learning until `target` has `WARMUP` observations, the point at
    /// which it can first signal; then ready.
    fn status(&self, target: &TargetId) -> AnalystStatus {
        let seen = self.history.get(target).map_or(0, VecDeque::len);
        if seen < WARMUP {
            AnalystStatus::Learning {
                seen: seen as u64,
                needed: WARMUP as u64,
            }
        } else {
            AnalystStatus::Ready
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn target_id() -> TargetId {
        TargetId("t".into())
    }

    #[tokio::test]
    async fn silent_before_warmup() {
        let mut analyst = BaselineAnalyst::default();
        for i in 0..WARMUP - 1 {
            let signals = analyst
                .observe(&target_id(), &[i as f64], Duration::from_secs(1))
                .await;
            assert!(
                signals.is_empty(),
                "must stay silent before warmup, got signals at sample {i}"
            );
        }
    }

    #[tokio::test]
    async fn signals_once_an_extreme_value_repeats_after_warmup() {
        let mut analyst = BaselineAnalyst::default();

        // Feed WARMUP+ normal, low-variance observations.
        for _ in 0..WARMUP {
            let signals = analyst
                .observe(&target_id(), &[100.0], Duration::from_secs(1))
                .await;
            assert!(signals.is_empty());
        }

        // A wildly high value is shown only once it repeats.
        let signals = analyst
            .observe(&target_id(), &[100_000.0], Duration::from_secs(1))
            .await;
        assert!(
            signals.is_empty(),
            "one extreme value alone must not signal: {signals:?}"
        );
        let signals = analyst
            .observe(&target_id(), &[100_000.0], Duration::from_secs(1))
            .await;
        assert_eq!(
            signals.len(),
            1,
            "an extreme value twice in a row after warmup must produce exactly one signal"
        );
        assert_eq!(signals[0].analyst_id, "baseline");
        assert_eq!(signals[0].severity, Severity::Info);
    }

    /// An analyst that has seen `n` observations of `ms`, none of which
    /// signalled.
    async fn warmed(n: usize, ms: f64) -> BaselineAnalyst {
        let mut analyst = BaselineAnalyst::default();
        for _ in 0..n {
            let signals = analyst
                .observe(&target_id(), &[ms], Duration::from_secs(30))
                .await;
            assert!(signals.is_empty(), "a steady {ms} ms must not signal");
        }
        analyst
    }

    /// How many signals each of `observations` raised, in order.
    async fn raised(analyst: &mut BaselineAnalyst, observations: &[f64]) -> Vec<usize> {
        let mut counts = Vec::with_capacity(observations.len());
        for ms in observations {
            counts.push(
                analyst
                    .observe(&target_id(), &[*ms], Duration::from_secs(30))
                    .await
                    .len(),
            );
        }
        counts
    }

    #[tokio::test]
    async fn a_lone_spike_is_quiet() {
        let mut analyst = warmed(WARMUP, 3.0).await;
        assert_eq!(
            raised(&mut analyst, &[152.0, 3.0]).await,
            [0, 0],
            "one 152 ms response among 3 ms ones is not a slowdown"
        );
    }

    #[tokio::test]
    async fn isolated_spikes_minutes_apart_are_quiet() {
        let mut analyst = warmed(WARMUP, 3.0).await;
        let mut observations = vec![152.0];
        observations.extend([3.0; 13]);
        observations.push(152.0);
        let total: usize = raised(&mut analyst, &observations).await.iter().sum();
        assert_eq!(
            total, 0,
            "two spikes seven minutes apart are two lone spikes, not a run"
        );
    }

    #[tokio::test]
    async fn a_slowdown_of_two_samples_signals_at_the_second() {
        let mut analyst = warmed(WARMUP, 3.0).await;
        assert_eq!(
            raised(&mut analyst, &[152.0, 152.0]).await,
            [0, 1],
            "a slowdown is first shown at its second sample"
        );
    }

    #[tokio::test]
    async fn a_slowdown_of_three_samples_signals_twice() {
        let mut analyst = warmed(WARMUP, 3.0).await;
        assert_eq!(
            raised(&mut analyst, &[152.0, 152.0, 152.0]).await,
            [0, 1, 1],
            "a run of three shows two"
        );
    }

    #[tokio::test]
    async fn a_slowdown_of_ten_samples_signals_nine_times() {
        // A full window, so ten slow samples stay under a tenth of it and
        // the 90th percentile stays at 3 ms throughout.
        let mut analyst = warmed(BUFFER, 3.0).await;
        assert_eq!(
            raised(&mut analyst, &[152.0; 10]).await,
            [0, 1, 1, 1, 1, 1, 1, 1, 1, 1],
            "a run of ten shows nine"
        );
    }

    #[tokio::test]
    async fn a_normal_sample_between_two_slow_ones_starts_the_run_over() {
        let mut analyst = warmed(WARMUP, 3.0).await;
        assert_eq!(
            raised(&mut analyst, &[152.0, 3.0, 152.0, 152.0]).await,
            [0, 0, 0, 1],
            "the normal sample must start the run over"
        );
    }

    /// Review Focus 4: the floor decides what is shown, never what is
    /// learned. Seven lone spikes among 57 samples are more than a tenth of
    /// the window, so the 90th percentile is 152 ms and a 200 ms response
    /// is only 48 ms over it. Had the spikes that were not shown been kept
    /// out of the window, the percentile would still be 3 ms and the second
    /// 200 would signal.
    #[tokio::test]
    async fn a_spike_that_is_not_shown_is_still_learned() {
        let mut analyst = warmed(43, 3.0).await;
        let mut rounds = Vec::new();
        for _ in 0..7 {
            rounds.extend(raised(&mut analyst, &[152.0, 3.0]).await);
        }
        assert_eq!(
            raised(&mut analyst, &[200.0, 200.0]).await,
            [0, 0],
            "the seven lone spikes must have been learned: 200 ms is 48 ms over a 152 ms 90th percentile"
        );
        assert_eq!(
            rounds.iter().sum::<usize>(),
            0,
            "no lone spike may be shown: {rounds:?}"
        );
    }

    /// Warms `analyst` up on `WARMUP` observations of `ms`, so its 90th
    /// percentile is `ms`, then returns the signals for one observation of
    /// `next`.
    async fn after_a_steady(ms: f64, next: f64) -> Vec<Signal> {
        let mut analyst = BaselineAnalyst::default();
        for _ in 0..WARMUP {
            let signals = analyst
                .observe(&target_id(), &[ms], Duration::from_secs(1))
                .await;
            assert!(signals.is_empty());
        }
        analyst
            .observe(&target_id(), &[next], Duration::from_secs(1))
            .await
    }

    #[tokio::test]
    async fn a_one_ms_wobble_is_quiet() {
        let signals = after_a_steady(6.0, 7.0).await;
        assert!(
            signals.is_empty(),
            "7 ms over a 6 ms 90th percentile is a wobble, not news: {signals:?}"
        );
    }

    #[tokio::test]
    async fn a_small_relative_jump_is_quiet() {
        let signals = after_a_steady(200.0, 260.0).await;
        assert!(
            signals.is_empty(),
            "260 ms over 200 ms is +60 ms but only 30%: {signals:?}"
        );
    }

    #[tokio::test]
    async fn a_small_absolute_jump_is_quiet() {
        let signals = after_a_steady(12.0, 30.0).await;
        assert!(
            signals.is_empty(),
            "30 ms over 12 ms is 150% but only +18 ms: {signals:?}"
        );
    }

    #[tokio::test]
    async fn a_real_jump_signals() {
        let mut analyst = warmed(WARMUP, 120.0).await;
        assert_eq!(
            raised(&mut analyst, &[400.0, 400.0]).await,
            [0, 1],
            "400 ms over 120 ms is +280 ms and 233%: twice in a row it must signal"
        );
    }

    #[tokio::test]
    async fn reports_learning_progress_until_warm_up_then_ready() {
        let mut analyst = BaselineAnalyst::default();
        assert_eq!(
            analyst.status(&target_id()),
            AnalystStatus::Learning {
                seen: 0,
                needed: WARMUP as u64
            }
        );
        for _ in 0..10 {
            analyst
                .observe(&target_id(), &[100.0], Duration::from_secs(1))
                .await;
        }
        assert_eq!(
            analyst.status(&target_id()),
            AnalystStatus::Learning {
                seen: 10,
                needed: WARMUP as u64
            }
        );
        for _ in 10..WARMUP {
            analyst
                .observe(&target_id(), &[100.0], Duration::from_secs(1))
                .await;
        }
        assert_eq!(analyst.status(&target_id()), AnalystStatus::Ready);
    }

    #[tokio::test]
    async fn empty_samples_produce_no_signal() {
        let mut analyst = BaselineAnalyst::default();
        let signals = analyst
            .observe(&target_id(), &[], Duration::from_secs(1))
            .await;
        assert!(signals.is_empty());
    }

    /// I10: one shared `BaselineAnalyst` instance must keep each target's
    /// history independent. Before this fix, `history` was one un-keyed
    /// `VecDeque` shared by every target passed to `observe`: warming up
    /// target `a` on a high, stable baseline (1000ms) would, with shared
    /// history, also satisfy target `b`'s WARMUP gate for free (the shared
    /// deque already has >= WARMUP entries the moment `b` is first
    /// observed), and `b`'s own low, stable baseline (10ms) would be judged
    /// against a 90th-percentile threshold pulled up by `a`'s 1000ms
    /// samples -- so a genuinely surprising value for `b` (e.g. 500ms, 50x
    /// its own normal) would sit *below* that borrowed threshold and never
    /// signal. Keyed per target, `b` must instead still be silent before its
    /// own warmup, and once warmed up on its own low baseline, must flag a
    /// value that is extreme for `b` even though it is unremarkable for `a`.
    #[tokio::test]
    async fn two_targets_sharing_one_analyst_instance_keep_independent_history() {
        let mut analyst = BaselineAnalyst::default();
        let a = TargetId("a".into());
        let b = TargetId("b".into());

        // Warm up `a` on a high, stable baseline (1000ms) -- more than
        // enough samples that, under shared history, `b`'s own WARMUP gate
        // would already be satisfied by the time `b` is first observed.
        for _ in 0..WARMUP {
            analyst.observe(&a, &[1000.0], Duration::from_secs(1)).await;
        }

        // `b` has never been observed. With keyed history it has zero
        // samples and must stay silent (below its own WARMUP) even for a
        // value that would be unremarkable either way.
        let signals = analyst.observe(&b, &[10.0], Duration::from_secs(1)).await;
        assert!(
            signals.is_empty(),
            "b has not reached its own warmup yet and must stay silent, regardless of a's history \
             (under shared history this could already be judged against a's 1000ms baseline)"
        );

        // Warm `b` up on its own low, stable baseline (10ms).
        for _ in 0..WARMUP {
            let signals = analyst.observe(&b, &[10.0], Duration::from_secs(1)).await;
            assert!(
                signals.is_empty(),
                "b must stay silent while warming up on its own baseline"
            );
        }

        // 500ms is 50x b's own normal (10ms) and must be flagged as
        // surprising for b -- but it is well *below* a's 1000ms baseline, so
        // under shared history the 90th-percentile threshold would be
        // dominated by a's samples and this value would never signal.
        //
        // Each target also keeps its own run of two: the first 500ms for b
        // is not shown, an unremarkable sample for `a` in between must not
        // end b's run, and b's second 500ms is the one shown.
        let signals = analyst.observe(&b, &[500.0], Duration::from_secs(1)).await;
        assert!(
            signals.is_empty(),
            "b's first 500ms alone must not signal: {signals:?}"
        );
        let signals = analyst.observe(&a, &[1000.0], Duration::from_secs(1)).await;
        assert!(
            signals.is_empty(),
            "1000ms is normal for a and must not signal: {signals:?}"
        );
        let signals = analyst.observe(&b, &[500.0], Duration::from_secs(1)).await;
        assert_eq!(
            signals.len(),
            1,
            "500ms twice in a row is extreme for b's own 10ms baseline and must be flagged, \
             independent of a's history and of a's sample in between"
        );
    }
}
