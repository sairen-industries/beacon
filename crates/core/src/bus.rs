//! Aligns independently-scheduled metric samples into one vector per analyst.
//!
//! Rationale: an analyst consumes several metrics at once, but each metric
//! probes on its own schedule — that is the point of separate metrics. The bus
//! holds the latest value of each declared input and emits when any of them
//! updates, carrying forward the rest.
//!
//! Carrying forward is truthful rather than lazy: a certificate's days
//! remaining really is unchanged between hourly checks. The model sees a step
//! function for slow channels and a dense signal for fast ones.
//!
//! Bounded by construction: one f64 per declared input, no history.

use std::collections::HashMap;
use std::time::Duration;

use chrono::{DateTime, Utc};

/// Latest-value-per-channel aligner for one (target, analyst) pair.
pub struct SampleBus {
    /// Declared input order; the emitted vector follows it.
    inputs: Vec<String>,
    latest: HashMap<String, f64>,
    last_emit: Option<DateTime<Utc>>,
}

impl SampleBus {
    /// A bus for the sample names an analyst declared, in its order.
    pub fn new(inputs: &[&str]) -> Self {
        Self {
            inputs: inputs.iter().map(|s| (*s).to_string()).collect(),
            latest: HashMap::new(),
            last_emit: None,
        }
    }

    /// Record one sample. Returns an aligned vector and the elapsed time since
    /// the previous emission, once every declared input has a value.
    ///
    /// Undeclared names are ignored: a metric may emit samples this analyst
    /// does not consume.
    pub fn observe(
        &mut self,
        name: &str,
        value: f64,
        at: DateTime<Utc>,
    ) -> Option<(Vec<f64>, Duration)> {
        if !self.inputs.iter().any(|i| i == name) {
            return None;
        }
        self.latest.insert(name.to_string(), value);

        // Until every channel has been seen once, emitting would feed the model
        // a fabricated zero for a channel it has no reading for.
        let vector: Vec<f64> = self
            .inputs
            .iter()
            .map(|i| self.latest.get(i).copied())
            .collect::<Option<Vec<f64>>>()?;

        // A backwards clock (NTP correction, container clock jump) must never
        // panic a monitoring daemon, so saturate at zero.
        let dt = match self.last_emit {
            Some(prev) => at
                .signed_duration_since(prev)
                .to_std()
                .unwrap_or(Duration::ZERO),
            None => Duration::ZERO,
        };
        self.last_emit = Some(at);
        Some((vector, dt))
    }

    /// Forget every latest value and the last emission, as if new.
    ///
    /// Used after an exclusion window (see `exclusion`): a value read
    /// before the window is not carried across it, and the next emission
    /// waits for every input again and has a `dt` of zero rather than one
    /// step spanning the window.
    pub fn reset(&mut self) {
        self.latest.clear();
        self.last_emit = None;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(secs, 0).unwrap()
    }

    #[test]
    fn emits_only_once_every_declared_input_has_a_value() {
        let mut bus = SampleBus::new(&["latency_ms", "days_remaining"]);
        // One channel alone is not enough: emitting now would feed the model a
        // fabricated zero for the channel it has never seen.
        assert!(bus.observe("latency_ms", 100.0, at(0)).is_none());

        let (vector, dt) = bus.observe("days_remaining", 30.0, at(1)).unwrap();
        assert_eq!(vector, vec![100.0, 30.0]);
        assert_eq!(dt, Duration::from_secs(0), "first emission has no prior");
    }

    #[test]
    fn carries_forward_slow_channels_and_reports_true_dt() {
        let mut bus = SampleBus::new(&["latency_ms", "days_remaining"]);
        bus.observe("latency_ms", 100.0, at(0));
        bus.observe("days_remaining", 30.0, at(0)).unwrap();

        // Only the fast channel moves. The slow one carries forward: a
        // certificate genuinely has the same days remaining between checks.
        let (vector, dt) = bus.observe("latency_ms", 150.0, at(30)).unwrap();
        assert_eq!(vector, vec![150.0, 30.0]);
        assert_eq!(dt, Duration::from_secs(30));
    }

    #[test]
    fn an_undeclared_sample_is_ignored() {
        let mut bus = SampleBus::new(&["latency_ms"]);
        assert!(bus.observe("not_mine", 1.0, at(0)).is_none());
        let (vector, _) = bus.observe("latency_ms", 5.0, at(0)).unwrap();
        assert_eq!(vector, vec![5.0]);
    }

    #[test]
    fn a_clock_that_goes_backwards_yields_zero_not_a_panic() {
        let mut bus = SampleBus::new(&["latency_ms"]);
        bus.observe("latency_ms", 1.0, at(100)).unwrap();
        // NTP correction or a container clock jump must not panic a monitor.
        let (_, dt) = bus.observe("latency_ms", 2.0, at(50)).unwrap();
        assert_eq!(dt, Duration::from_secs(0));
    }
}
