//! The plugin seam: what a plugin is, and what it may do.
//!
//! Rationale: a plugin is the unit of installation and owns several metrics,
//! an advisory intelligence layer, and its own UI. The core knows only these
//! traits — never a specific metric — so adding a plugin needs no core change.
//!
//! `Analyst::observe` returns `Vec<Signal>` and cannot return a `HealthState`
//! or an `Outcome`. That is deliberate and load-bearing: an immature model
//! must never be able to tell a customer their site is down. Promoting a model
//! to authoritative is a new trait, never an accident.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;

use crate::domain::{Outcome, Target, TargetId};
use crate::notify::AlertFacts;

/// The unit of installation. One plugin, many metrics.
pub trait Plugin: Send + Sync {
    /// Stable id, e.g. `"web-vitals"`. Used as a storage key and a UI route.
    fn id(&self) -> &str;

    /// Every metric this plugin provides.
    ///
    /// Called at startup to build the scheduled probes, and again on every
    /// `/api/status` and history request to learn which (plugin, metric)
    /// pairs exist. It must therefore be cheap and side-effect free: build
    /// metrics or hand out ones the plugin already holds, never connect,
    /// load or allocate anything expensive here — do that eagerly in the
    /// factory path instead. A plugin whose metrics cache per target should
    /// build them once and return the same instances on every call, as
    /// `web-vitals` does, so `Metric::forget` reaches the instances that
    /// hold the caches.
    fn metrics(&self) -> Vec<Arc<dyn Metric>>;

    /// Advisory analysts. May be empty.
    fn intelligence(&self) -> Vec<Box<dyn Analyst>>;

    /// What this plugin contributes to the dashboard.
    fn ui(&self) -> UiManifest;
}

/// What one probe observed, before the scheduler adds identity and time.
///
/// Rationale: identity belongs to the scheduler, which knows which
/// (target, plugin, metric) it scheduled. A metric that stamped its own key
/// could drift from it silently; with no key to stamp, that bug cannot be
/// written.
#[derive(Debug, Clone, PartialEq)]
pub struct Measurement {
    /// What was observed.
    pub outcome: Outcome,
    /// Round-trip latency, absent when nothing completed.
    pub latency: Option<Duration>,
    /// Named numeric measurements, e.g. `[("days_remaining", 11.0)]`.
    pub samples: Vec<(String, f64)>,
}

/// What a sample's number measures, so the dashboard can print it with its
/// unit instead of guessing from the sample's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum Unit {
    /// Milliseconds.
    Ms,
    /// Seconds, shown as a duration.
    Seconds,
    /// Hours, shown as a duration.
    Hours,
    /// Bytes, shown in binary units (KiB, MiB, ...).
    Bytes,
    /// A percentage, 0-100.
    Percent,
    /// A rate per second.
    PerSecond,
    /// Whole days.
    Days,
    /// A plain count.
    Count,
    /// A pass/fail check: 1 passes, 0 fails.
    Check,
}

/// One sample a metric emits: its stored name, its unit and the name a
/// person reads.
///
/// Rationale: the plugin knows what its numbers mean, so it declares it
/// once here; the dashboard formats and labels every sample from this
/// declaration rather than guessing from a name's suffix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sample {
    /// Stored name, e.g. `"free_bytes"`. Never changes once shipped:
    /// stored rows and analyst inputs are keyed by it.
    pub name: &'static str,
    /// What the number measures.
    pub unit: Unit,
    /// The name a person reads, e.g. `"Disk free"`.
    pub label: &'static str,
}

impl Sample {
    /// A sample named `name`, measured in `unit`, read as `label`.
    pub const fn new(name: &'static str, unit: Unit, label: &'static str) -> Self {
        Self { name, unit, label }
    }

    /// A test fake's sample: `Count`, labelled with its own name.
    pub const fn count(name: &'static str) -> Self {
        Self::new(name, Unit::Count, name)
    }
}

/// A metric's per-target setup failed; the message says why.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct PrepareError(pub String);

/// One measurement inside a plugin.
#[async_trait]
pub trait Metric: Send + Sync {
    /// Stable id, unique within the plugin, e.g. `"tls"`.
    fn id(&self) -> &str;

    /// How often this metric wants to run by default.
    ///
    /// This is the *default* cadence: `MetricFactory` (see
    /// `crates/core/src/supervisor.rs`) resolves each task's actual interval
    /// from this value, overridden per target by an `interval` key under
    /// `[target.settings.<plugin>.<metric>]` if the operator set one (see
    /// `crate::domain::Target::resolve_metric_interval`), and
    /// `scheduler::run_target` ticks on that resolved value, never on this
    /// method's return value directly and never on `Target::interval`
    /// (which is a different, target-wide fallback -- see
    /// `resolve_metric_interval`'s doc for how the two relate).
    fn interval(&self) -> Duration;

    /// Every sample this metric emits, in the order the dashboard shows
    /// them, each with its unit and label. The names are checked against
    /// analyst inputs at startup so a rename is a loud error.
    fn samples(&self) -> &[Sample];

    /// Whether this metric measures anything for `target`. Default: every
    /// target. Consulted through `applicable`, the single predicate the
    /// scheduler and the API share, so a metric that does not apply is
    /// neither probed nor shown.
    fn applies_to(&self, _target: &Target) -> bool {
        true
    }

    /// Fallible per-target setup, run by the metric factory before the
    /// target's task is spawned (building a client, validating a hostname).
    /// At start or on a reload, a failure fails the whole target loudly as
    /// `ApplyFailure::MetricBuild`, rather than surfacing inside `probe`,
    /// where a setup failure could only be misreported.
    ///
    /// It also runs on every target save from the dashboard or the API, as
    /// a dry run before anything is written (`Supervisor::check_build`):
    /// for a target that may never start, under a scratch id (the target's
    /// id with a suffix, its name unchanged), with its log lines muted, and
    /// then undone by `forget` on that scratch id. A failure there refuses
    /// the save with a 400 and leaves `beacon.toml` as it was. So `prepare`
    /// keys anything it caches by `target.id` only, never by name; does no
    /// network or disk I/O that has an effect (no request, no connection, no
    /// file written); and whatever it sets up, `forget` removes.
    /// Default: nothing to do.
    fn prepare(&self, _target: &Target) -> Result<(), PrepareError> {
        Ok(())
    }

    /// Measure the target. Never fails: a BEACON-side failure is
    /// `Outcome::Unmeasured`, never `Down`. Inability to reach the service
    /// is `Down` for the metric that owns reachability, and
    /// `Outcome::Skipped` for a metric that only judges a response when
    /// there is none to judge: another metric already reports that outage,
    /// and one cause pages once. The scheduler adds the key and the time.
    async fn probe(&self, target: &Target) -> Measurement;

    /// A one-line, human headline for an alert this metric raised, or `None`
    /// for core's generic line. Pure and cheap: called once per alert.
    fn describe(&self, _target: &Target, _facts: &AlertFacts<'_>) -> Option<String> {
        None
    }

    /// This target no longer runs on this metric: drop anything held for it
    /// (a cached client, a shared fetch slot). The supervisor calls it once
    /// the target has no running task left, after its tasks have stopped.
    /// The metric factory also calls it when a target's build fails, on the
    /// metrics it prepared, so a target that never starts keeps nothing; if
    /// that target was already running (an edit that failed to build), its
    /// old tasks keep probing, so anything forgotten must be rebuilt on the
    /// next probe rather than assumed from `prepare`. The default holds
    /// nothing.
    fn forget(&self, _target: &TargetId) {}

    /// Whether this metric is an availability check: it says whether the
    /// target is there at all (it answers, its port opens, it replies to
    /// ping, its services run), not how well it is doing. A Down from an
    /// availability metric is what starts a diagnosis, and availability
    /// outcomes alone open and close the window that keeps an outage out of
    /// what the analysts learn. Default: `false`.
    fn is_availability(&self) -> bool {
        false
    }
}

/// Advisory only. Observes its plugin's samples, emits signals.
///
/// Streaming, not windowed: one observation at a time, with temporal context
/// held in the analyst's own state. `dt` is elapsed time since this analyst
/// last observed this target, which lets a time-aware analyst cope with
/// BEACON's deliberately irregular sampling.
#[async_trait]
pub trait Analyst: Send + Sync {
    /// Stable id, unique within the plugin.
    fn id(&self) -> &str;

    /// Sample names this analyst consumes, in the order `observe` expects
    /// them. Validated at startup against what the plugin's metrics emit.
    fn inputs(&self) -> &[&str];

    /// Observe one aligned sample vector.
    ///
    /// `&mut self` because a model carries recurrent state and learns online.
    /// `samples` is exactly as long as `inputs()` and in the same order.
    async fn observe(
        &mut self,
        target: &crate::domain::TargetId,
        samples: &[f64],
        dt: Duration,
    ) -> Vec<crate::domain::Signal>;

    /// This analyst's learned state for `target`, for its host to save.
    /// Default: `None`, nothing to save.
    fn checkpoint(&self, _target: &crate::domain::TargetId) -> Option<Checkpoint> {
        None
    }

    /// Resume from a checkpoint this analyst saved earlier for `target`.
    ///
    /// Return `Err` naming why for a checkpoint it cannot use (a format it
    /// does not know, bytes that do not decode, a shape that no longer
    /// matches its config), leaving its state unchanged: the host then
    /// logs the reason and the analyst starts fresh. Default: `Ok(())`,
    /// ignoring the checkpoint.
    fn restore(
        &mut self,
        _target: &crate::domain::TargetId,
        _checkpoint: &Checkpoint,
    ) -> Result<(), String> {
        Ok(())
    }

    /// How many samples this analyst has learned from for `target`, stored
    /// with its checkpoint. Default: `0`.
    fn steps(&self, _target: &crate::domain::TargetId) -> u64 {
        0
    }

    /// This analyst's learning status for `target`, shown to operators.
    ///
    /// Called by its runner after each successful `observe` or `restore`,
    /// so it must be cheap. Default: `Ready`, for an analyst with no
    /// warm-up.
    fn status(&self, _target: &crate::domain::TargetId) -> crate::domain::AnalystStatus {
        crate::domain::AnalystStatus::Ready
    }
}

/// An analyst's saved state for one target, opaque to the core.
///
/// `format` versions the analyst's own encoding of `bytes`, so an analyst
/// can refuse a checkpoint written by an incompatible build rather than
/// misread it.
#[derive(Debug, Clone, PartialEq)]
pub struct Checkpoint {
    /// The analyst's own version number for `bytes`.
    pub format: u32,
    /// The analyst's encoded state.
    pub bytes: Vec<u8>,
}

/// What a plugin contributes to the dashboard: its nav label, its settings
/// form and the address kinds that form applies to. Its metrics are drawn
/// on the target page by the UI's metric views (`METRIC_VIEWS`), not by
/// panels declared here.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct UiManifest {
    pub plugin_id: String,
    /// Label for the plugin's nav entry.
    pub nav_label: String,
    pub settings_schema: Vec<SettingsField>,
    /// The address kinds (`Address::kind`) this plugin's metrics can apply
    /// to. The target form shows a plugin's settings only for these kinds.
    pub target_kinds: Vec<String>,
}

/// One configurable field, rendered and validated by the shell.
///
/// `metric_id` names which metric's `[target.settings.<plugin>.<metric>]`
/// block this field writes into. Without it the shell would have to guess
/// which of a plugin's several metrics a given key belongs to -- and a wrong
/// guess writes the operator's value to a TOML table the metric never reads,
/// which is a silent no-op, not a loud error. Added alongside the
/// schema-driven settings form (Task 9) that is this field's only consumer.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct SettingsField {
    pub key: String,
    pub label: String,
    pub kind: FieldKind,
    pub help: Option<String>,
    pub metric_id: String,
    /// The default as a person would type it (`"30s"`, `"90"`, `"true"`);
    /// None when the setting has none. The target form shows it as the
    /// placeholder of a blank field, since a blank field uses it.
    pub default: Option<String>,
}

/// Whether `field.default` parses as `field.kind`: a duration by
/// `humantime`, an integer as an `i64` within the kind's bounds, a bool as
/// `true` or `false`, and any text. A field with no default passes.
///
/// Rationale: the form offers the default as the value a blank field
/// takes, so one that could not be typed back in would show a person a
/// value the setting cannot hold. Each plugin's manifest test asserts it
/// over every field.
pub fn default_parses(field: &SettingsField) -> bool {
    let Some(default) = field.default.as_deref() else {
        return true;
    };
    match &field.kind {
        FieldKind::Duration => humantime::parse_duration(default).is_ok(),
        FieldKind::Integer { min, max } => default
            .parse::<i64>()
            .is_ok_and(|n| (*min..=*max).contains(&n)),
        FieldKind::Bool => matches!(default, "true" | "false"),
        FieldKind::Text => true,
    }
}

/// What kind of input a settings field needs.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub enum FieldKind {
    Duration,
    Integer { min: i64, max: i64 },
    Text,
    Bool,
}

/// Verify every analyst's declared inputs are emitted by some metric in the
/// same plugin.
///
/// Rationale: a renamed sample would otherwise leave an analyst observing a
/// channel that never updates, which looks like a quiet model rather than a
/// bug. Fail at startup instead.
pub fn validate_inputs(plugin: &dyn Plugin) -> Result<(), String> {
    // Owned `String`s, not `&str`: `plugin.metrics()` returns an owned
    // `Vec<Arc<dyn Metric>>` (its instances may be fresh or shared) that
    // does not outlive this function, so a borrowed `&str` into it cannot be
    // held past the `.collect()` below.
    let emitted: Vec<String> = plugin
        .metrics()
        .iter()
        .flat_map(|m| {
            m.samples()
                .iter()
                .map(|s| s.name.to_string())
                .collect::<Vec<_>>()
        })
        .collect();

    for analyst in plugin.intelligence() {
        for input in analyst.inputs() {
            if !emitted.iter().any(|e| e == input) {
                return Err(format!(
                    "plugin {} analyst {} declares input {:?}, which no metric emits (available: {:?})",
                    plugin.id(),
                    analyst.id(),
                    input,
                    emitted
                ));
            }
        }
    }
    Ok(())
}

/// The declared `inputs` no `emitted` sample covers, in declared order.
///
/// `validate_inputs` checks an analyst against every metric its plugin
/// declares; this checks it against the metrics that apply to one target.
/// An analyst with a missing input would sit behind a bus that never fills,
/// so the wiring reports it as not applicable instead of running it.
pub fn missing_inputs(inputs: &[&str], emitted: &[&str]) -> Vec<String> {
    inputs
        .iter()
        .filter(|input| !emitted.contains(input))
        .map(|input| (*input).to_string())
        .collect()
}

/// Every plugin's metrics, each built once, by plugin id in registration order.
///
/// Built once and reused, because `Plugin::metrics()` may build fresh
/// instances and a metric may cache per-target resources (e.g. an HTTP
/// client) that a fresh instance would silently lose. A plugin that holds
/// its metrics (`web-vitals` does) hands out the same instances each call.
pub type MetricRegistry = Vec<(String, Vec<Arc<dyn Metric>>)>;

/// Build every registered plugin's metrics once.
pub fn build_registry(plugins: &[Arc<dyn Plugin>]) -> MetricRegistry {
    plugins
        .iter()
        .map(|p| (p.id().to_string(), p.metrics()))
        .collect()
}

/// The (plugin id, metric) pairs that apply to `target`, in registry order.
///
/// The single applicability predicate: the metric factory and the status and
/// history endpoints all call this, so what is probed and what is shown
/// cannot disagree.
pub fn applicable(registry: &MetricRegistry, target: &Target) -> Vec<(String, Arc<dyn Metric>)> {
    registry
        .iter()
        .flat_map(|(plugin_id, metrics)| {
            metrics
                .iter()
                .filter(|m| m.applies_to(target))
                .map(move |m| (plugin_id.clone(), Arc::clone(m)))
        })
        .collect()
}

/// `applicable` over a registry built from `Plugin::metrics` on this call
/// (fresh or shared instances, as each plugin chooses), for callers that
/// hold only the plugin list (the API). Cheap by `Plugin::metrics`'s
/// contract.
pub fn applicable_metrics(
    plugins: &[Arc<dyn Plugin>],
    target: &Target,
) -> Vec<(String, Arc<dyn Metric>)> {
    applicable(&build_registry(plugins), target)
}

/// Every (plugin, metric) pair the registry declares, in plugin registration
/// order, then each plugin's declaration order.
///
/// Not per-target: a settings block for a metric that does not apply to that
/// target is still a valid key. Which pairs a given target actually runs is
/// `applicable`, which `crates/beacon/src/wiring.rs::metric_factory_for`
/// schedules from.
///
/// The pairs `build_registry` holds, as ids: `validate_settings_keys` below
/// derives its expectation from this, and the API's per-metric reads
/// (`crate::api::status::resolve_metric`) search that same registry, so
/// neither re-enumerates plugins and metrics on its own. `/api/status` lists
/// `applicable_metrics` instead, the pairs a given target runs. Derived per
/// call instead of stored on `AppState`, so there is no startup wiring that
/// could be left unconnected; `Plugin::metrics` is cheap by contract.
pub fn registered_metrics(plugins: &[std::sync::Arc<dyn Plugin>]) -> Vec<(String, String)> {
    plugins
        .iter()
        .flat_map(|p| {
            let plugin_id = p.id().to_string();
            p.metrics()
                .into_iter()
                .map(move |m| (plugin_id.clone(), m.id().to_string()))
        })
        .collect()
}

/// Warn on every `[target.settings.<plugin>.<metric>]` key that does not
/// name a registered plugin or one of its declared metrics.
///
/// C5: nothing validated `settings` keys against the registered
/// `(plugin_id, metric_id)` set before this existed. `[target.settings.
/// web-vitals.tsl]` (a transposed "tls") parsed, wrote back through the API,
/// round-tripped through `ConfigWriter` — and the operator's
/// `critical_days = 5` silently never applied, because `TlsMetric::config_for`
/// only ever looks up `target.metric_settings("web-vitals", "tls")`, which is
/// `None` for a target whose only block is spelled `tsl`. The spec's
/// mandatory test 2 ("an unknown plugin or metric id is skipped with a clear
/// error, never a silent drop") was previously proven only against a copy of
/// `plugin_for` inside `docs/plugin-template`'s own tests -- never against
/// this crate's real config path, which is what this function (and the test
/// that exercises it against `Config::into_targets`) closes.
///
/// Called at startup (`crates/beacon/src/main.rs`, right after
/// `into_targets`) and on every reload (`crate::api::reload`) — the same two
/// places `into_targets`'s own per-target errors are already logged, so an
/// operator sees this warning in the same place and at the same time they
/// would see any other config problem.
///
/// Warns rather than fails the target: a typo'd settings key means that one
/// metric silently uses its defaults, which is a real problem worth a loud
/// warning naming exactly what is wrong and what is available — but the
/// target itself, and every other correctly-spelled metric on it, must keep
/// being probed. Failing the whole target over one mis-typed settings block
/// would be a worse outcome for a monitoring product than probing it with
/// defaults for that one metric.
pub fn validate_settings_keys(
    targets: &[crate::domain::Target],
    plugins: &[std::sync::Arc<dyn Plugin>],
) {
    // (plugin_id, metric_id) pairs every registered plugin actually
    // declares, built once rather than per target.
    let known: std::collections::HashSet<(String, String)> =
        registered_metrics(plugins).into_iter().collect();

    let known_plugin_ids: std::collections::HashSet<&str> = known
        .iter()
        .map(|(plugin_id, _)| plugin_id.as_str())
        .collect();

    for target in targets {
        for (plugin_id, metrics) in &target.settings {
            if !known_plugin_ids.contains(plugin_id.as_str()) {
                let mut available: Vec<&str> = known_plugin_ids.iter().copied().collect();
                available.sort_unstable();
                tracing::warn!(
                    target = %target.name,
                    plugin = %plugin_id,
                    "[target.settings.{plugin_id}] names an unregistered plugin id; \
                     every setting in this block is ignored (registered plugins: {available:?})"
                );
                continue;
            }
            for metric_id in metrics.keys() {
                if !known.contains(&(plugin_id.clone(), metric_id.clone())) {
                    let mut available: Vec<&str> = known
                        .iter()
                        .filter(|(p, _)| p == plugin_id)
                        .map(|(_, m)| m.as_str())
                        .collect();
                    available.sort_unstable();
                    tracing::warn!(
                        target = %target.name,
                        plugin = %plugin_id,
                        metric = %metric_id,
                        "[target.settings.{plugin_id}.{metric_id}] does not match any metric \
                         {plugin_id} declares; every setting in this block is ignored \
                         (available metrics for {plugin_id}: {available:?})"
                    );
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    use crate::domain::{Severity, Signal, TargetId};
    use async_trait::async_trait;
    use std::time::Duration;

    struct RogueAnalyst;

    #[async_trait]
    impl Analyst for RogueAnalyst {
        fn id(&self) -> &str {
            "rogue"
        }
        fn inputs(&self) -> &[&str] {
            &["latency_ms"]
        }
        async fn observe(
            &mut self,
            _target: &TargetId,
            _samples: &[f64],
            _dt: Duration,
        ) -> Vec<Signal> {
            vec![Signal {
                analyst_id: "rogue".into(),
                severity: Severity::Critical,
                summary: "everything is on fire".into(),
                detail: None,
            }]
        }
    }

    #[tokio::test]
    async fn an_analyst_emits_signals_and_nothing_else() {
        let mut rogue = RogueAnalyst;
        let signals = rogue
            .observe(&TargetId("t".into()), &[1.0], Duration::from_secs(1))
            .await;

        // The strongest thing an analyst can say is a Critical signal. There is
        // no field here that could carry a HealthState or an Outcome, so a
        // model cannot declare a site down however wrong it is.
        assert_eq!(signals.len(), 1);
        assert_eq!(signals[0].severity, Severity::Critical);
    }

    struct StubMetric {
        id: &'static str,
        samples: Vec<Sample>,
    }

    #[async_trait]
    impl Metric for StubMetric {
        fn id(&self) -> &str {
            self.id
        }
        fn interval(&self) -> Duration {
            Duration::from_secs(30)
        }
        fn samples(&self) -> &[Sample] {
            &self.samples
        }
        async fn probe(&self, _target: &crate::domain::Target) -> Measurement {
            Measurement {
                outcome: crate::domain::Outcome::Up { status: 200 },
                latency: None,
                samples: Vec::new(),
            }
        }
    }

    struct StubPlugin {
        metric_samples: Vec<&'static str>,
        analyst_inputs: Vec<&'static str>,
    }

    impl Plugin for StubPlugin {
        fn id(&self) -> &str {
            "stub"
        }
        fn metrics(&self) -> Vec<Arc<dyn Metric>> {
            vec![Arc::new(StubMetric {
                id: "m",
                samples: self
                    .metric_samples
                    .iter()
                    .copied()
                    .map(Sample::count)
                    .collect(),
            })]
        }
        fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
            vec![Box::new(RogueAnalystWithInputs {
                inputs: self.analyst_inputs.clone(),
            })]
        }
        fn ui(&self) -> UiManifest {
            UiManifest {
                plugin_id: "stub".into(),
                nav_label: "Stub".into(),
                settings_schema: Vec::new(),
                target_kinds: Vec::new(),
            }
        }
    }

    struct RogueAnalystWithInputs {
        inputs: Vec<&'static str>,
    }

    #[async_trait]
    impl Analyst for RogueAnalystWithInputs {
        fn id(&self) -> &str {
            "rogue"
        }
        fn inputs(&self) -> &[&str] {
            &self.inputs
        }
        async fn observe(
            &mut self,
            _target: &TargetId,
            _samples: &[f64],
            _dt: Duration,
        ) -> Vec<Signal> {
            vec![]
        }
    }

    #[test]
    fn validate_inputs_accepts_a_plugin_whose_analyst_inputs_are_all_emitted() {
        let plugin = StubPlugin {
            metric_samples: vec!["latency_ms"],
            analyst_inputs: vec!["latency_ms"],
        };
        assert!(validate_inputs(&plugin).is_ok());
    }

    #[test]
    fn validate_inputs_rejects_an_analyst_input_no_metric_emits() {
        let plugin = StubPlugin {
            metric_samples: vec!["latency_ms"],
            analyst_inputs: vec!["renamed_sample"],
        };
        let err = validate_inputs(&plugin).expect_err("a nonexistent input must be rejected");

        assert!(
            err.contains("renamed_sample"),
            "error must name the offending sample: {err}"
        );
        assert!(
            err.contains("latency_ms"),
            "error must list what is available: {err}"
        );
        assert!(
            err.contains("rogue"),
            "error must name the offending analyst: {err}"
        );
    }

    #[test]
    fn missing_inputs_names_each_uncovered_input_in_declared_order() {
        assert_eq!(
            missing_inputs(&["a", "b", "c"], &["c", "a"]),
            vec!["b".to_string()]
        );
        assert!(missing_inputs(&["a"], &["a", "z"]).is_empty());
    }

    fn field(kind: FieldKind, default: Option<&str>) -> SettingsField {
        SettingsField {
            key: "k".into(),
            label: "K".into(),
            kind,
            help: None,
            metric_id: "m".into(),
            default: default.map(str::to_string),
        }
    }

    /// A default the form offers must be one the setting can hold: a
    /// duration humantime reads, an integer within the field's bounds, a
    /// bool, or any text. No default has nothing to check.
    #[test]
    fn every_default_parses_as_its_kind() {
        let pct = || FieldKind::Integer { min: 1, max: 100 };
        for (kind, default, parses) in [
            (FieldKind::Duration, Some("30s"), true),
            (FieldKind::Duration, Some("1day"), true),
            (FieldKind::Duration, Some("1h 30m"), true),
            (FieldKind::Duration, Some("30"), false),
            (FieldKind::Duration, Some("soon"), false),
            (FieldKind::Duration, None, true),
            (pct(), Some("90"), true),
            (pct(), Some("1"), true),
            (pct(), Some("100"), true),
            (pct(), Some("0"), false),
            (pct(), Some("101"), false),
            (pct(), Some("9.5"), false),
            (pct(), Some("ninety"), false),
            (pct(), None, true),
            (FieldKind::Bool, Some("true"), true),
            (FieldKind::Bool, Some("false"), true),
            (FieldKind::Bool, Some("yes"), false),
            (FieldKind::Bool, None, true),
            (FieldKind::Text, Some("http_requests_total"), true),
            (FieldKind::Text, Some(""), true),
            (FieldKind::Text, None, true),
        ] {
            let f = field(kind.clone(), default);
            assert_eq!(default_parses(&f), parses, "{kind:?} {default:?}");
        }
    }
}
