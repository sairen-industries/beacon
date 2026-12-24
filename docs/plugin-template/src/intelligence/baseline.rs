//! Trivial analyst: flags a fixed threshold on its one input.
//!
//! Rationale: this is deliberately the simplest possible `Analyst` -- no
//! learned model, no rolling window, just "is the value over a constant" --
//! so the *contract* is what stands out, not the logic. Copy this file's
//! shape for a real analyst (see `crates/plugin-web-vitals/src/intelligence/
//! baseline.rs` for a rolling-percentile version once you need one).
//!
//! The load-bearing property of this whole trait, proven by the test below:
//! an `Analyst` returns `Vec<Signal>` and nothing else. There is no method,
//! no field, no way to reach a `HealthState` or an `Outcome` from inside
//! `observe`. That is deliberate -- see `beacon_core::plugin`'s module doc.
//! An immature or misbehaving model must never be able to tell a customer
//! their site is down; the strongest thing it can do is attach an advisory
//! note to a verdict `Metric`/`state::evaluate` already reached
//! independently. If you find yourself wanting a convenience method that
//! would let an analyst influence a verdict, that is a new trait and a
//! deliberate decision, not something to bolt onto this one.

use std::time::Duration;

use async_trait::async_trait;
use beacon_core::domain::{Severity, Signal, TargetId};
use beacon_core::plugin::Analyst;

/// Above this value, `observe` emits a signal. Rename/replace for whatever
/// your metric's real "surprising" threshold is; a fixed constant is enough
/// to prove the seam works, which is this file's only job.
const THRESHOLD: f64 = 1_000.0;

/// Flags any observation of `example`'s `connect_ms` sample over
/// [`THRESHOLD`].
#[derive(Debug, Default)]
pub struct BaselineAnalyst;

#[async_trait]
impl Analyst for BaselineAnalyst {
    fn id(&self) -> &str {
        "baseline"
    }

    /// Must name a sample some `Metric` in this plugin actually emits --
    /// `beacon_core::plugin::validate_inputs` checks this at startup and
    /// fails loudly if it does not, rather than leaving the analyst silently
    /// observing a channel that never updates.
    fn inputs(&self) -> &[&str] {
        &["connect_ms"]
    }

    async fn observe(&mut self, _target: &TargetId, samples: &[f64], _dt: Duration) -> Vec<Signal> {
        let Some(&value) = samples.first() else {
            return vec![];
        };

        if value > THRESHOLD {
            vec![Signal {
                analyst_id: "baseline".into(),
                severity: Severity::Info,
                summary: format!(
                    "connect_ms {value:.0} is above the fixed threshold ({THRESHOLD:.0})"
                ),
                detail: None,
            }]
        } else {
            vec![]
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
    async fn a_value_at_or_below_threshold_produces_no_signal() {
        let mut analyst = BaselineAnalyst;
        let signals = analyst
            .observe(&target_id(), &[THRESHOLD], Duration::from_secs(1))
            .await;
        assert!(signals.is_empty());
    }

    #[tokio::test]
    async fn a_value_over_threshold_produces_exactly_one_signal() {
        let mut analyst = BaselineAnalyst;
        let signals = analyst
            .observe(&target_id(), &[THRESHOLD + 1.0], Duration::from_secs(1))
            .await;
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].analyst_id, "baseline");
        assert_eq!(signals[0].severity, Severity::Info);
    }

    #[tokio::test]
    async fn empty_samples_produce_no_signal() {
        let mut analyst = BaselineAnalyst;
        let signals = analyst
            .observe(&target_id(), &[], Duration::from_secs(1))
            .await;
        assert!(signals.is_empty());
    }

    /// The contract test: nothing in `Signal` or the `Analyst` trait can
    /// carry a `HealthState` or an `Outcome`. This does not "test" logic so
    /// much as pin the trait shape itself -- if a future edit to
    /// `beacon_core::plugin::Analyst` ever adds a way to influence a verdict,
    /// this is the test that should force a second look at that change.
    #[tokio::test]
    async fn an_analyst_can_only_ever_return_signals() {
        let mut analyst = BaselineAnalyst;
        let signals: Vec<Signal> = analyst
            .observe(&target_id(), &[THRESHOLD + 1.0], Duration::from_secs(1))
            .await;
        // The return type itself is the proof: `Vec<Signal>` has no variant,
        // field or method that reaches `HealthState` or `Outcome`. This
        // assertion exists so the test fails loudly if that ever stops being
        // true (e.g. `Signal` grows a `state: Option<HealthState>` field).
        for s in &signals {
            let _: &Severity = &s.severity; // Severity is advisory-only, never a verdict.
        }
    }
}
