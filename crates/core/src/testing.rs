//! Hand-rolled test doubles for the three seams.
//!
//! Rationale: these make the scheduler and alert logic testable with no network
//! and no database. Gated behind the `test-util` feature so no fake ships in a
//! release build, while integration tests in `tests/` can still reach them —
//! unlike the earlier `simulate` flag, which shipped its fakes in the binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::config::{EmailSection, Security};
use crate::diagnosis::{
    AnswerRecord, Cause, ChangeEvent, Fact, IncidentRef, Scope, ScopeItem, StoredChangeEvent,
    Verdict,
};
use crate::domain::{
    Address, Outcome, ProbeResult, RecordedChange, Signal, Target, TargetId, TargetKey, TargetState,
};
use crate::episode::{extend_or_open, Episode, EpisodeWrite};
use crate::evidence::{ChangeSource, FactSource, SourceContext, SourceError};
use crate::notify::{AlertEvent, AlertFacts, Notifier, NotifyError};
use crate::plugin::{
    Analyst, Checkpoint, Measurement, Metric, Plugin, PrepareError, Sample, UiManifest,
};
use crate::store::{
    ChangeRow, CheckInKind, CheckInRow, DiagnosisRow, GroupChoice, GroupRow, HistoryRow,
    NewSilence, OutcomeCounts, PingError, SeriesPoint, SignalRow, Silence, StatusRow, Store,
    StoreError, UptimeRow,
};
use crate::supervisor::MetricFactory;
use std::sync::Arc;

/// Plugin/metric ids the fakes report, matching the real
/// `web-vitals`/`uptime` pair so fakes and the real metric agree on identity.
const PLUGIN_ID: &str = "web-vitals";
const METRIC_ID: &str = "uptime";

/// A target with the documented default thresholds, for tests.
pub fn sample_target() -> Target {
    Target {
        id: TargetId("api".into()),
        name: "api".into(),
        address: Address::Url(
            "https://example.com/health"
                .parse()
                .expect("static url parses"),
        ),
        interval: Duration::from_secs(30),
        timeout: Duration::from_secs(10),
        failure_threshold: 3,
        recovery_threshold: 2,
        degraded_threshold: 2,
        alert_cooldown: Duration::from_secs(900),
        remind_every: None,
        settings: BTreeMap::new(),
        scope: Scope::default(),
    }
}

/// Returns a fixed sequence of outcomes, repeating the last one forever.
///
/// Reports the id `uptime`, emits no samples and leaves headlines to core
/// unless `with_id` / `with_samples` / `with_headline` say otherwise.
pub struct ScriptedMetric {
    script: Vec<Outcome>,
    calls: Mutex<usize>,
    metric_id: &'static str,
    samples: Vec<(&'static str, f64)>,
    sample_names: Vec<Sample>,
    applies: fn(&Target) -> bool,
    prepare_error: Option<&'static str>,
    headline: Option<&'static str>,
    forgotten: Mutex<Vec<(TargetId, usize)>>,
    availability: bool,
}

impl ScriptedMetric {
    /// Build a metric that returns `script` in order, repeating the last
    /// outcome once exhausted.
    ///
    /// # Panics
    ///
    /// Panics if `script` is empty — a metric with nothing to return is
    /// always a test-authoring mistake, and failing here gives a clear message
    /// instead of an out-of-bounds panic inside `probe()`.
    pub fn new(script: Vec<Outcome>) -> Self {
        assert!(
            !script.is_empty(),
            "ScriptedMetric requires at least one scripted outcome"
        );
        Self {
            script,
            calls: Mutex::new(0),
            metric_id: METRIC_ID,
            samples: Vec::new(),
            sample_names: vec![Sample::count("latency_ms")],
            applies: |_| true,
            prepare_error: None,
            headline: None,
            forgotten: Mutex::new(Vec::new()),
            availability: false,
        }
    }

    /// How many probes have been requested.
    pub fn call_count(&self) -> usize {
        *self.calls.lock().expect("test mutex")
    }

    /// Every target `forget` was called for, in order, with the probe count at
    /// the time of each call.
    pub fn forgotten(&self) -> Vec<(TargetId, usize)> {
        self.forgotten.lock().expect("test mutex").clone()
    }

    /// Report `metric_id` as this metric's id instead of `uptime`.
    #[must_use]
    pub fn with_id(mut self, metric_id: &'static str) -> Self {
        self.metric_id = metric_id;
        self
    }

    /// Attach `samples` to every probe result, and declare their names.
    #[must_use]
    pub fn with_samples(mut self, samples: Vec<(&'static str, f64)>) -> Self {
        self.sample_names = samples
            .iter()
            .map(|(name, _)| Sample::count(name))
            .collect();
        self.samples = samples;
        self
    }

    /// Have `describe` return `headline` for every change.
    #[must_use]
    pub fn with_headline(mut self, headline: &'static str) -> Self {
        self.headline = Some(headline);
        self
    }

    /// Apply only to `https://` targets, like a TLS metric.
    #[must_use]
    pub fn https_only(mut self) -> Self {
        self.applies = |t| t.url().is_some_and(|u| u.scheme() == "https");
        self
    }

    /// Declare this metric an availability check
    /// (`Metric::is_availability`), as the real uptime metric is. Off by
    /// default, so a test opts in to diagnosis and outage exclusion.
    #[must_use]
    pub fn availability(mut self) -> Self {
        self.availability = true;
        self
    }

    /// Fail `prepare` with `message`.
    #[must_use]
    pub fn failing_prepare(mut self, message: &'static str) -> Self {
        self.prepare_error = Some(message);
        self
    }
}

#[async_trait]
impl Metric for ScriptedMetric {
    fn id(&self) -> &str {
        self.metric_id
    }

    fn interval(&self) -> Duration {
        Duration::from_secs(30)
    }

    fn samples(&self) -> &[Sample] {
        &self.sample_names
    }

    fn applies_to(&self, target: &Target) -> bool {
        (self.applies)(target)
    }

    fn prepare(&self, _target: &Target) -> Result<(), PrepareError> {
        self.prepare_error
            .map_or(Ok(()), |m| Err(PrepareError(m.into())))
    }

    fn describe(&self, _target: &Target, _facts: &AlertFacts<'_>) -> Option<String> {
        self.headline.map(str::to_string)
    }

    fn is_availability(&self) -> bool {
        self.availability
    }

    fn forget(&self, target: &TargetId) {
        let calls = self.call_count();
        self.forgotten
            .lock()
            .expect("test mutex")
            .push((target.clone(), calls));
    }

    async fn probe(&self, _target: &Target) -> Measurement {
        let mut calls = self.calls.lock().expect("test mutex");
        let index = (*calls).min(self.script.len().saturating_sub(1));
        *calls += 1;
        Measurement {
            outcome: self.script[index].clone(),
            latency: Some(Duration::from_millis(10)),
            samples: self
                .samples
                .iter()
                .map(|(n, v)| ((*n).to_string(), *v))
                .collect(),
        }
    }
}

/// A metric whose every probe panics, id `panicking`, interval 10 ms, for
/// tests of how a dead task is noticed.
pub struct PanickingMetric;

#[async_trait]
impl Metric for PanickingMetric {
    fn id(&self) -> &str {
        "panicking"
    }

    fn interval(&self) -> Duration {
        Duration::from_millis(10)
    }

    fn samples(&self) -> &[Sample] {
        &[]
    }

    async fn probe(&self, _target: &Target) -> Measurement {
        panic!("PanickingMetric panics on every probe")
    }
}

/// A `MetricFactory` that gives every target one `ScriptedMetric` yielding
/// `outcome` forever, under the `web-vitals`/`uptime` key.
///
/// Most API-layer tests only need one metric running so a target shows up as
/// probed; they are not testing the fan-out itself (see
/// `supervisor_applies_target_changes.rs` and
/// `supervisor_fans_out_one_task_per_metric.rs` for that). This is the
/// one-pair-per-target shape those tests want, built on top of the
/// one-to-many `MetricFactory` the real supervisor now uses everywhere.
pub fn scripted_metric_factory(outcome: Outcome) -> MetricFactory {
    Arc::new(move |t: &Target| {
        let key = TargetKey::new(t.id.clone(), PLUGIN_ID, METRIC_ID);
        let metric: Arc<dyn Metric> = Arc::new(ScriptedMetric::new(vec![outcome.clone()]));
        let interval = metric.interval();
        Ok(vec![(key, metric, interval)])
    })
}

/// A minimal `Plugin` for API-layer tests, so the `/api/plugins` route can be
/// exercised without `beacon-core` depending on any real plugin crate — a
/// dependency this crate must not have (see the module doc for `plugin.rs`:
/// the core knows only the `Plugin`/`Metric`/`Analyst` traits, never a
/// concrete plugin).
pub struct StubPlugin;

impl Plugin for StubPlugin {
    fn id(&self) -> &str {
        "web-vitals"
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![Arc::new(ScriptedMetric::new(vec![Outcome::Up {
            status: 200,
        }]))]
    }

    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }

    fn ui(&self) -> UiManifest {
        UiManifest {
            plugin_id: "web-vitals".into(),
            nav_label: "Web Vitals".into(),
            settings_schema: Vec::new(),
            target_kinds: vec!["url".into()],
        }
    }
}

/// A `web-vitals`-shaped plugin declaring two metrics, `uptime` then `tls`,
/// for tests of routes that enumerate every registered metric. TLS applies
/// only to https targets, like the real one.
///
/// Separate from `StubPlugin` rather than a change to it:
/// `settings_keys_are_validated_against_registered_plugins.rs` relies on
/// `StubPlugin` declaring `uptime` only.
pub struct TwoMetricPlugin;

impl Plugin for TwoMetricPlugin {
    fn id(&self) -> &str {
        PLUGIN_ID
    }

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        vec![
            Arc::new(ScriptedMetric::new(vec![Outcome::Up { status: 200 }])),
            Arc::new(
                ScriptedMetric::new(vec![Outcome::Up { status: 200 }])
                    .with_id("tls")
                    .https_only()
                    .with_samples(vec![("days_remaining", 11.0)]),
            ),
        ]
    }

    fn intelligence(&self) -> Vec<Box<dyn Analyst>> {
        Vec::new()
    }

    fn ui(&self) -> UiManifest {
        StubPlugin.ui()
    }
}

/// The reason column as `SqliteStore::record` writes it: a `DownReason` as
/// JSON, an unmeasured or skipped reason as its text, nothing for a success.
fn stored_reason(outcome: &Outcome) -> Option<String> {
    match outcome {
        Outcome::Down { reason } => {
            Some(serde_json::to_string(reason).unwrap_or_else(|_| reason.to_string()))
        }
        Outcome::Unmeasured { reason } => Some(reason.clone()),
        Outcome::Skipped { reason } => Some(reason.clone()),
        Outcome::Degraded { reason, .. } => reason.clone(),
        Outcome::Up { .. } => None,
    }
}

/// In-memory store.
#[derive(Default)]
pub struct FakeStore {
    recorded: Mutex<Vec<ProbeResult>>,
    states: Mutex<Vec<(TargetKey, TargetState)>>,
    /// `(target, plugin, analyst, episode)`, oldest inserted first.
    signals: Mutex<Vec<(TargetId, String, String, Episode)>>,
    /// `(target, plugin, analyst)` to `(checkpoint, steps, saved_at)`.
    analyst_states: Mutex<AnalystStates>,
    /// Stored silences, in id order, and the last id handed out.
    silences: Mutex<(Vec<Silence>, i64)>,
    /// The side every `ping` fails on, if `fail_ping` set one.
    ping_fails: Mutex<Option<PingSide>>,
    /// How many times `ping` has been called.
    pings: Mutex<usize>,
    /// Recorded state changes, in insertion (id) order.
    changes: Mutex<Vec<ChangeRow>>,
    /// Whether every `record_change` fails, once `fail_record_change` is set.
    record_change_fails: Mutex<bool>,
    /// Check-in rows by token hash.
    checkins: Mutex<HashMap<String, CheckInRow>>,
    /// Whether every `checkin` fails, once `fail_checkin` is set.
    checkin_fails: Mutex<bool>,
    /// Whether every `record_checkin` fails, once `fail_record_checkin` is set.
    record_checkin_fails: Mutex<bool>,
    /// Stored change events, in id order (ids from 1, never reused).
    change_events: Mutex<Vec<StoredChangeEvent>>,
    /// Stored diagnoses, in insertion order.
    diagnoses: Mutex<Vec<DiagnosisRow>>,
    /// Stored diagnosis groups, in id order (ids from 1, never reused).
    groups: Mutex<Vec<GroupRow>>,
    /// Whether every `group_members` fails, once `fail_group_members` is set.
    group_members_fails: Mutex<bool>,
    /// Whether every `change_events_in` fails, once `fail_change_events_in`
    /// is set.
    change_events_in_fails: Mutex<bool>,
    /// Whether every `save_state` fails, once `fail_save_state` is set.
    save_state_fails: Mutex<bool>,
}

/// Which half of `FakeStore::ping` to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingSide {
    Read,
    Write,
}

/// `FakeStore`'s checkpoints, keyed as `analyst_state`'s primary key.
type AnalystStates = HashMap<(TargetId, String, String), (Checkpoint, u64, DateTime<Utc>)>;

impl FakeStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every result recorded so far.
    pub fn recorded(&self) -> Vec<ProbeResult> {
        self.recorded.lock().expect("test mutex").clone()
    }

    /// Make every later `ping` fail on `side`.
    pub fn fail_ping(&self, side: PingSide) {
        *self.ping_fails.lock().expect("test mutex") = Some(side);
    }

    /// How many times `ping` has been called.
    pub fn ping_count(&self) -> usize {
        *self.pings.lock().expect("test mutex")
    }

    /// Every state change recorded so far, in insertion order.
    pub fn recorded_changes(&self) -> Vec<ChangeRow> {
        self.changes.lock().expect("test mutex").clone()
    }

    /// Apply `f` to one diagnosis row, `StoreError::NotFound` when there is
    /// none, as `SqliteStore` reports an update that matched no row.
    fn with_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        f: impl FnOnce(&mut DiagnosisRow),
    ) -> Result<(), StoreError> {
        let incident = whole_incident(incident);
        let mut rows = self.diagnoses.lock().expect("test mutex");
        match rows
            .iter_mut()
            .find(|r| r.incident == incident && r.diagnoser == diagnoser)
        {
            Some(row) => {
                f(row);
                Ok(())
            }
            None => Err(StoreError::NotFound(format!(
                "diagnosis of {} by {diagnoser}",
                incident.key
            ))),
        }
    }

    /// The diagnosis rows `keep` admits, in `Store::diagnoses_since`'s order.
    fn diagnoses_where(&self, keep: impl Fn(&DiagnosisRow) -> bool) -> Vec<DiagnosisRow> {
        let mut rows: Vec<DiagnosisRow> = self
            .diagnoses
            .lock()
            .expect("test mutex")
            .iter()
            .filter(|r| keep(r))
            .cloned()
            .collect();
        rows.sort_by(|a, b| {
            (a.incident.started_at, &a.incident.key, &a.diagnoser).cmp(&(
                b.incident.started_at,
                &b.incident.key,
                &b.diagnoser,
            ))
        });
        rows
    }

    /// Make every later `record_change` fail with `StoreError::Query`.
    pub fn fail_record_change(&self) {
        *self.record_change_fails.lock().expect("test mutex") = true;
    }

    /// Make every later `checkin` fail with `StoreError::Query`.
    pub fn fail_checkin(&self) {
        *self.checkin_fails.lock().expect("test mutex") = true;
    }

    /// Make every later `record_checkin` fail with `StoreError::Query`.
    pub fn fail_record_checkin(&self) {
        *self.record_checkin_fails.lock().expect("test mutex") = true;
    }

    /// Make every later `group_members` fail with `StoreError::Query`.
    pub fn fail_group_members(&self) {
        *self.group_members_fails.lock().expect("test mutex") = true;
    }

    /// Make every later `save_state` fail with `StoreError::Query`, as a
    /// database that can be read but not written does (a full disk, a
    /// read-only mount). What is already stored stays readable.
    pub fn fail_save_state(&self) {
        *self.save_state_fails.lock().expect("test mutex") = true;
    }

    /// Make every later `change_events_in` fail with `StoreError::Query`.
    pub fn fail_change_events_in(&self) {
        *self.change_events_in_fails.lock().expect("test mutex") = true;
    }

    /// Remove diagnosis group `id` while its diagnoses still name it: what a
    /// prune racing an answer between its two reads could leave.
    pub fn forget_group(&self, id: i64) {
        self.groups
            .lock()
            .expect("test mutex")
            .retain(|g| g.id != id);
    }

    /// How many tokens have a check-in row, by a check-in or a first-seen note.
    pub fn checkin_rows(&self) -> usize {
        self.checkins.lock().expect("test mutex").len()
    }

    /// Episodes of the targets `keep` accepts, newest `last_at` first,
    /// clamped to 1..=1000 like SqliteStore. Same reasoning as `history`:
    /// iterate newest-inserted-first before the stable sort, so same-second
    /// ties come out newest-recorded-first, matching SqliteStore's
    /// `ORDER BY last_at DESC, id DESC`.
    fn newest_signals(&self, keep: impl Fn(&TargetId) -> bool, limit: i64) -> Vec<SignalRow> {
        let signals = self.signals.lock().expect("test mutex");
        let mut rows: Vec<SignalRow> = signals
            .iter()
            .rev()
            .filter(|(target, _, _, _)| keep(target))
            .map(|(target, plugin, analyst, e)| SignalRow {
                target_id: target.clone(),
                first_at: e.first_at,
                last_at: e.last_at,
                count: e.count,
                plugin_id: plugin.clone(),
                analyst_id: analyst.clone(),
                severity: e.severity.tag().to_string(),
                summary: e.summary.clone(),
                detail: e.detail.clone(),
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.last_at));
        let limit = limit.clamp(1, 1000);
        rows.truncate(limit as usize);
        rows
    }
}

#[async_trait]
impl Store for FakeStore {
    async fn record(&self, result: &ProbeResult) -> Result<i64, StoreError> {
        let mut recorded = self.recorded.lock().expect("test mutex");
        recorded.push(result.clone());
        Ok(recorded.len() as i64)
    }

    async fn load_state(&self, key: &TargetKey) -> Result<TargetState, StoreError> {
        let states = self.states.lock().expect("test mutex");
        Ok(states
            .iter()
            .find(|(skey, _)| skey == key)
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| TargetState::unknown(Utc::now())))
    }

    async fn save_state(&self, key: &TargetKey, state: &TargetState) -> Result<(), StoreError> {
        if *self.save_state_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                key.to_string(),
                "scripted failure".into(),
            ));
        }
        let mut states = self.states.lock().expect("test mutex");
        states.retain(|(skey, _)| skey != key);
        states.push((key.clone(), state.clone()));
        Ok(())
    }

    async fn status(&self) -> Result<Vec<StatusRow>, StoreError> {
        let states = self.states.lock().expect("test mutex");
        let recorded = self.recorded.lock().expect("test mutex");
        let mut out: Vec<StatusRow> = states
            .iter()
            .map(|(key, state)| {
                let latest = recorded
                    .iter()
                    .filter(|r| &r.key == key)
                    .max_by_key(|r| r.at);
                StatusRow {
                    target_id: key.target.clone(),
                    plugin_id: key.plugin.clone(),
                    metric_id: key.metric.clone(),
                    state: state.state,
                    since: state.since,
                    last_probe_at: latest.map(|r| r.at),
                    last_outcome: latest.map(|r| r.outcome.tag().to_string()),
                    last_latency_ms: latest.and_then(|r| r.latency).map(|d| d.as_millis() as i64),
                    // `max_by_key` returns the LAST maximum, i.e. the most
                    // recently inserted of equal timestamps — the same
                    // tiebreak as SqliteStore's `ORDER BY at DESC, id DESC`.
                    last_samples: latest
                        .map(|r| {
                            let mut s = r.samples.clone();
                            s.sort_by(|a, b| a.0.cmp(&b.0));
                            s
                        })
                        .unwrap_or_default(),
                    last_reason: latest.and_then(|r| stored_reason(&r.outcome)),
                    fault_since: state.fault_since,
                    outage_since: state.outage_since,
                }
            })
            .collect();
        // Defined order so the dashboard does not reshuffle between polls, and
        // so the fake matches SqliteStore's ORDER BY.
        out.sort_by(|a, b| {
            (&a.target_id.0, &a.plugin_id, &a.metric_id).cmp(&(
                &b.target_id.0,
                &b.plugin_id,
                &b.metric_id,
            ))
        });
        Ok(out)
    }

    async fn history(
        &self,
        key: &TargetKey,
        limit: i64,
        before: Option<DateTime<Utc>>,
    ) -> Result<Vec<HistoryRow>, StoreError> {
        let recorded = self.recorded.lock().expect("test mutex");
        // Iterate newest-inserted-first (`.rev()`) before the stable sort
        // below, so that rows sharing the same `at` (whole seconds) come out
        // newest-recorded-first, matching SqliteStore's `ORDER BY at DESC,
        // id DESC` (a higher `id` is a later insert). A stable sort over
        // insertion order alone would instead put same-second ties
        // oldest-first.
        let mut rows: Vec<HistoryRow> = recorded
            .iter()
            .rev()
            .filter(|r| &r.key == key)
            .filter(|r| before.is_none_or(|b| r.at < b))
            .map(|r| HistoryRow {
                at: r.at,
                outcome: r.outcome.tag().to_string(),
                status: match &r.outcome {
                    Outcome::Up { status } | Outcome::Degraded { status, .. } => {
                        Some(i64::from(*status))
                    }
                    _ => None,
                },
                reason: stored_reason(&r.outcome),
                latency_ms: r.latency.map(|d| d.as_millis() as i64),
                samples: r.samples.clone(),
            })
            .collect();
        rows.sort_by_key(|b| std::cmp::Reverse(b.at));
        // Same clamp as SqliteStore: the fake must answer identically or the
        // API tests that run against it prove nothing about production.
        let limit = limit.clamp(1, 1000);
        rows.truncate(limit as usize);
        Ok(rows)
    }

    async fn series(
        &self,
        key: &TargetKey,
        sample: &str,
        since: DateTime<Utc>,
        bucket_secs: i64,
    ) -> Result<Vec<SeriesPoint>, StoreError> {
        if bucket_secs <= 0 {
            return Err(StoreError::Query(
                key.to_string(),
                format!("bucket width must be positive, got {bucket_secs}"),
            ));
        }
        let recorded = self.recorded.lock().expect("test mutex");
        // bucket start -> (min, sum, max, count), oldest bucket first. `/`
        // truncates toward zero, as SQLite's integer division does.
        let mut buckets: BTreeMap<i64, (f64, f64, f64, u64)> = BTreeMap::new();
        for r in recorded.iter().filter(|r| &r.key == key && r.at >= since) {
            let bucket = (r.at.timestamp() / bucket_secs) * bucket_secs;
            for (_, v) in r.samples.iter().filter(|(name, _)| name == sample) {
                let b = buckets.entry(bucket).or_insert((*v, 0.0, *v, 0));
                b.0 = b.0.min(*v);
                b.1 += *v;
                b.2 = b.2.max(*v);
                b.3 += 1;
            }
        }
        Ok(buckets
            .into_iter()
            .map(|(at, (min, sum, max, count))| SeriesPoint {
                at: DateTime::from_timestamp(at, 0).expect("bucket start is a valid time"),
                min,
                avg: sum / count as f64,
                max,
                count,
            })
            .collect())
    }

    async fn uptime(&self, now: DateTime<Utc>) -> Result<Vec<UptimeRow>, StoreError> {
        let recorded = self.recorded.lock().expect("test mutex");
        let day = now - chrono::Duration::hours(24);
        let week = now - chrono::Duration::days(7);
        let month = now - chrono::Duration::days(30);
        // Keyed as SqliteStore's `ORDER BY target_id, plugin_id, metric_id`.
        let mut rows: BTreeMap<(String, String, String), UptimeRow> = BTreeMap::new();
        for r in recorded.iter().filter(|r| r.at >= month) {
            let row = rows
                .entry((
                    r.key.target.0.clone(),
                    r.key.plugin.clone(),
                    r.key.metric.clone(),
                ))
                .or_insert_with(|| UptimeRow {
                    key: r.key.clone(),
                    day: OutcomeCounts::default(),
                    week: OutcomeCounts::default(),
                    month: OutcomeCounts::default(),
                });
            // Unmeasured and skipped are never counted, but still make the
            // key appear (all zeros), as they do in SqliteStore.
            let bump = |c: &mut OutcomeCounts| match &r.outcome {
                Outcome::Up { .. } => c.up += 1,
                Outcome::Degraded { .. } => c.degraded += 1,
                Outcome::Down { .. } => c.down += 1,
                Outcome::Unmeasured { .. } | Outcome::Skipped { .. } => {}
            };
            bump(&mut row.month);
            if r.at >= week {
                bump(&mut row.week);
            }
            if r.at >= day {
                bump(&mut row.day);
            }
        }
        Ok(rows.into_values().collect())
    }

    async fn latest_down_reason(
        &self,
        key: &TargetKey,
    ) -> Result<Option<crate::domain::DownReason>, StoreError> {
        let recorded = self.recorded.lock().expect("test mutex");
        // `max_by_key` returns the LAST maximum, i.e. the most recently
        // inserted of equal timestamps: SqliteStore's `ORDER BY at DESC,
        // id DESC`.
        Ok(recorded
            .iter()
            .filter(|r| &r.key == key)
            .filter_map(|r| match &r.outcome {
                Outcome::Down { reason } => Some((r.at, reason)),
                _ => None,
            })
            .max_by_key(|(at, _)| *at)
            .map(|(_, reason)| reason.clone()))
    }

    async fn open_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        detected_at: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        let incident = whole_incident(incident);
        let mut rows = self.diagnoses.lock().expect("test mutex");
        if rows
            .iter()
            .any(|r| r.incident == incident && r.diagnoser == diagnoser)
        {
            return Ok(false);
        }
        rows.push(DiagnosisRow {
            incident,
            diagnoser: diagnoser.to_string(),
            pending: true,
            verdict: None,
            group: None,
            delivered_to: Vec::new(),
            detected_at: whole_seconds(detected_at),
        });
        Ok(true)
    }

    async fn finish_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        verdict: &Verdict,
    ) -> Result<(), StoreError> {
        self.with_diagnosis(incident, diagnoser, |row| {
            row.pending = false;
            row.verdict = Some(verdict.clone());
        })
    }

    async fn diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
    ) -> Result<Option<DiagnosisRow>, StoreError> {
        let incident = whole_incident(incident);
        Ok(self
            .diagnoses
            .lock()
            .expect("test mutex")
            .iter()
            .find(|r| r.incident == incident && r.diagnoser == diagnoser)
            .cloned())
    }

    async fn diagnoses_since(&self, from: DateTime<Utc>) -> Result<Vec<DiagnosisRow>, StoreError> {
        let from = whole_seconds(from);
        Ok(self.diagnoses_where(|r| r.incident.started_at >= from))
    }

    async fn pending_diagnoses(&self) -> Result<Vec<DiagnosisRow>, StoreError> {
        Ok(self.diagnoses_where(|r| r.pending))
    }

    async fn note_delivered(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        notifiers: &[(String, Option<String>)],
    ) -> Result<(), StoreError> {
        self.with_diagnosis(incident, diagnoser, |row| {
            for notifier in notifiers {
                if !row.delivered_to.contains(notifier) {
                    row.delivered_to.push(notifier.clone());
                }
            }
        })
    }

    async fn find_group(
        &self,
        target: &TargetId,
        cause: Cause,
        explained_by: Option<i64>,
        opened_since: DateTime<Utc>,
    ) -> Result<Option<GroupRow>, StoreError> {
        let opened_since = whole_seconds(opened_since);
        let by_event = |g: &GroupRow| explained_by.is_some() && g.explained_by == explained_by;
        Ok(self
            .groups
            .lock()
            .expect("test mutex")
            .iter()
            .filter(|g| g.cause == cause)
            .filter(|g| by_event(g) || (&g.target == target && g.opened_at >= opened_since))
            // As SqliteStore: the explaining event first, then the newest id.
            .max_by_key(|g| (by_event(g), g.id))
            .cloned())
    }

    async fn assign_group(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        choice: GroupChoice,
    ) -> Result<GroupRow, StoreError> {
        let incident = whole_incident(incident);
        let mut rows = self.diagnoses.lock().expect("test mutex");
        let Some(row) = rows
            .iter_mut()
            .find(|r| r.incident == incident && r.diagnoser == diagnoser)
        else {
            return Err(StoreError::NotFound(format!(
                "diagnosis of {} by {diagnoser}",
                incident.key
            )));
        };
        let mut groups = self.groups.lock().expect("test mutex");
        let group = match choice {
            GroupChoice::New {
                target,
                cause,
                explained_by,
                opened_at,
            } => {
                // Past the largest id, as SQLite's rowid: prune leaves gaps.
                let id = groups.iter().map(|g| g.id).max().unwrap_or(0) + 1;
                let group = GroupRow {
                    id,
                    target,
                    cause,
                    explained_by,
                    opened_at: whole_seconds(opened_at),
                    followup_sent_at: None,
                    answer: None,
                };
                groups.push(group.clone());
                group
            }
            GroupChoice::Join(id) => groups
                .iter()
                .find(|g| g.id == id)
                .cloned()
                .ok_or_else(|| StoreError::NotFound(format!("diagnosis group {id}")))?,
        };
        row.group = Some(group.id);
        Ok(group)
    }

    async fn group(&self, id: i64) -> Result<Option<GroupRow>, StoreError> {
        Ok(self
            .groups
            .lock()
            .expect("test mutex")
            .iter()
            .find(|g| g.id == id)
            .cloned())
    }

    async fn group_members(&self, id: i64) -> Result<Vec<IncidentRef>, StoreError> {
        if *self.group_members_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                format!("group {id}"),
                "scripted failure".into(),
            ));
        }
        let mut members: Vec<IncidentRef> = self
            .diagnoses_where(|r| r.group == Some(id))
            .into_iter()
            .map(|r| r.incident)
            .collect();
        members.dedup();
        Ok(members)
    }

    async fn mark_followup_sent(&self, id: i64, at: DateTime<Utc>) -> Result<bool, StoreError> {
        let mut groups = self.groups.lock().expect("test mutex");
        match groups.iter_mut().find(|g| g.id == id) {
            Some(group) if group.followup_sent_at.is_none() => {
                group.followup_sent_at = Some(whole_seconds(at));
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn answer_group(&self, id: i64, answer: &AnswerRecord) -> Result<(), StoreError> {
        let mut groups = self.groups.lock().expect("test mutex");
        let group = groups
            .iter_mut()
            .find(|g| g.id == id)
            .ok_or_else(|| StoreError::NotFound(format!("diagnosis group {id}")))?;
        group.answer = Some(AnswerRecord {
            at: whole_seconds(answer.at),
            ..answer.clone()
        });
        Ok(())
    }

    async fn record_signal(
        &self,
        target: &TargetId,
        plugin_id: &str,
        signal: &Signal,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        let mut signals = self.signals.lock().expect("test mutex");
        // The analyst's latest episode for this target, as SqliteStore finds
        // it: greatest `last_at`, ties to the latest inserted (`max_by_key`
        // returns the last maximum).
        let open = signals
            .iter()
            .enumerate()
            .filter(|(_, (t, p, a, _))| t == target && p == plugin_id && *a == signal.analyst_id)
            .max_by_key(|(_, (_, _, _, e))| e.last_at)
            .map(|(i, _)| i);
        match (
            extend_or_open(open.map(|i| &signals[i].3), signal, at),
            open,
        ) {
            (EpisodeWrite::Extend(e), Some(i)) => signals[i].3 = e,
            (EpisodeWrite::Open(e), _) | (EpisodeWrite::Extend(e), None) => signals.push((
                target.clone(),
                plugin_id.to_string(),
                signal.analyst_id.clone(),
                e,
            )),
        }
        Ok(())
    }

    async fn signals(&self, id: &TargetId, limit: i64) -> Result<Vec<SignalRow>, StoreError> {
        Ok(self.newest_signals(|t| t == id, limit))
    }

    async fn recent_signals(
        &self,
        targets: &[TargetId],
        limit: i64,
    ) -> Result<Vec<SignalRow>, StoreError> {
        Ok(self.newest_signals(|t| targets.contains(t), limit))
    }

    async fn save_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
        checkpoint: &Checkpoint,
        steps: u64,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.analyst_states.lock().expect("test mutex").insert(
            (
                target.clone(),
                plugin_id.to_string(),
                analyst_id.to_string(),
            ),
            (checkpoint.clone(), steps, at),
        );
        Ok(())
    }

    async fn load_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
    ) -> Result<Option<Checkpoint>, StoreError> {
        Ok(self
            .analyst_states
            .lock()
            .expect("test mutex")
            .get(&(
                target.clone(),
                plugin_id.to_string(),
                analyst_id.to_string(),
            ))
            .map(|(cp, _, _)| cp.clone()))
    }

    async fn add_silence(&self, silence: &NewSilence) -> Result<Silence, StoreError> {
        let mut guard = self.silences.lock().expect("test mutex");
        let (silences, last_id) = &mut *guard;
        *last_id += 1;
        let stored = Silence {
            id: *last_id,
            target: silence.target.clone(),
            starts_at: whole_seconds(silence.starts_at),
            ends_at: whole_seconds(silence.ends_at),
            reason: silence.reason.clone(),
            created_at: whole_seconds(silence.created_at),
        };
        silences.push(stored.clone());
        Ok(stored)
    }

    async fn silences(&self, now: DateTime<Utc>) -> Result<Vec<Silence>, StoreError> {
        let now = whole_seconds(now);
        let guard = self.silences.lock().expect("test mutex");
        let mut out: Vec<Silence> = guard
            .0
            .iter()
            .filter(|s| (s.starts_at <= now && now < s.ends_at) || s.starts_at > now)
            .cloned()
            .collect();
        out.sort_by_key(|s| (s.starts_at, s.id));
        Ok(out)
    }

    async fn end_silence(&self, id: i64, now: DateTime<Utc>) -> Result<(), StoreError> {
        let now = whole_seconds(now);
        let mut guard = self.silences.lock().expect("test mutex");
        let silences = &mut guard.0;
        let Some(i) = silences.iter().position(|s| s.id == id) else {
            return Err(StoreError::NotFound(format!("silence {id}")));
        };
        if silences[i].starts_at > now {
            silences.remove(i);
        } else if silences[i].ends_at > now {
            silences[i].ends_at = now;
        } else {
            return Err(StoreError::NotFound(format!("silence {id}")));
        }
        Ok(())
    }

    async fn active_silence(
        &self,
        target: &TargetId,
        at: DateTime<Utc>,
    ) -> Result<Option<Silence>, StoreError> {
        let at = whole_seconds(at);
        let guard = self.silences.lock().expect("test mutex");
        Ok(guard
            .0
            .iter()
            .filter(|s| s.target.as_ref().is_none_or(|t| t == target))
            .filter(|s| s.starts_at <= at && at < s.ends_at)
            .max_by_key(|s| (s.ends_at, s.id))
            .cloned())
    }

    async fn record_change(
        &self,
        key: &TargetKey,
        change: &RecordedChange,
    ) -> Result<(), StoreError> {
        if *self.record_change_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                key.to_string(),
                "scripted failure".into(),
            ));
        }
        let mut change = change.clone();
        match &mut change {
            RecordedChange::State { at, .. }
            | RecordedChange::FaultOpened { at, .. }
            | RecordedChange::FaultResolved { at } => *at = whole_seconds(*at),
        }
        let mut changes = self.changes.lock().expect("test mutex");
        // Past the largest id, not the count: prune leaves gaps, and a
        // reused id would misorder two rows in one second.
        let id = changes.iter().map(|r| r.id).max().unwrap_or(0) + 1;
        changes.push(ChangeRow {
            id,
            key: key.clone(),
            change,
        });
        Ok(())
    }

    async fn changes(&self, since: DateTime<Utc>) -> Result<Vec<ChangeRow>, StoreError> {
        let all = self.changes.lock().expect("test mutex").clone();
        Ok(changes_since(all, since))
    }

    async fn key_changes(
        &self,
        key: &TargetKey,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeRow>, StoreError> {
        let since = whole_seconds(since);
        let mut rows: Vec<ChangeRow> = self
            .changes
            .lock()
            .expect("test mutex")
            .iter()
            .filter(|r| &r.key == key && r.change.at() >= since)
            .cloned()
            .collect();
        rows.sort_by_key(|r| (r.change.at(), r.id));
        Ok(rows)
    }

    async fn record_change_events(&self, events: &[ChangeEvent]) -> Result<(), StoreError> {
        let mut stored = self.change_events.lock().expect("test mutex");
        for event in events {
            if stored
                .iter()
                .any(|s| s.event.source == event.source && s.event.link == event.link)
            {
                continue;
            }
            // Past the largest id, as SQLite's rowid: prune leaves gaps.
            let id = stored.iter().map(|s| s.id).max().unwrap_or(0) + 1;
            stored.push(StoredChangeEvent {
                id,
                event: ChangeEvent {
                    at: whole_seconds(event.at),
                    ..event.clone()
                },
            });
        }
        Ok(())
    }

    async fn change_events_in(
        &self,
        scopes: &[String],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<StoredChangeEvent>, StoreError> {
        if *self.change_events_in_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                "change_events".into(),
                "scripted failure".into(),
            ));
        }
        let (from, to) = (whole_seconds(from), whole_seconds(to));
        let mut found: Vec<StoredChangeEvent> = self
            .change_events
            .lock()
            .expect("test mutex")
            .iter()
            .filter(|s| scopes.contains(&s.event.scope))
            .filter(|s| from <= s.event.at && s.event.at <= to)
            .cloned()
            .collect();
        found.sort_by_key(|s| (s.event.at, s.id));
        Ok(found)
    }

    async fn change_event(&self, id: i64) -> Result<Option<StoredChangeEvent>, StoreError> {
        if *self.change_events_in_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                "change_events".into(),
                "scripted failure".into(),
            ));
        }
        Ok(self
            .change_events
            .lock()
            .expect("test mutex")
            .iter()
            .find(|s| s.id == id)
            .cloned())
    }

    async fn target_silences(
        &self,
        target: &TargetId,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Silence>, StoreError> {
        let (from, to) = (whole_seconds(from), whole_seconds(to));
        let guard = self.silences.lock().expect("test mutex");
        let mut found: Vec<Silence> = guard
            .0
            .iter()
            .filter(|s| s.target.as_ref() == Some(target))
            .filter(|s| s.starts_at < to && s.ends_at > from)
            .cloned()
            .collect();
        found.sort_by_key(|s| (s.starts_at, s.id));
        Ok(found)
    }

    async fn record_checkin(
        &self,
        token_hash: &str,
        kind: CheckInKind,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        if *self.record_checkin_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                "checkins".into(),
                "scripted failure".into(),
            ));
        }
        // Milliseconds, as SqliteStore stores them.
        let now = DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap_or(now);
        let mut checkins = self.checkins.lock().expect("test mutex");
        let row = checkins
            .entry(token_hash.to_string())
            .or_insert_with(|| CheckInRow {
                first_seen: now,
                last_ok: None,
                last_fail: None,
                fail_reason: None,
            });
        match kind {
            CheckInKind::Ok => row.last_ok = Some(now),
            CheckInKind::Fail => {
                row.last_fail = Some(now);
                row.fail_reason = reason.map(str::to_string);
            }
        }
        Ok(())
    }

    async fn checkin(&self, token_hash: &str) -> Result<Option<CheckInRow>, StoreError> {
        if *self.checkin_fails.lock().expect("test mutex") {
            return Err(StoreError::Query(
                "checkins".into(),
                "scripted failure".into(),
            ));
        }
        Ok(self
            .checkins
            .lock()
            .expect("test mutex")
            .get(token_hash)
            .cloned())
    }

    async fn note_first_seen(
        &self,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, StoreError> {
        let now = DateTime::from_timestamp_millis(now.timestamp_millis()).unwrap_or(now);
        let mut checkins = self.checkins.lock().expect("test mutex");
        let row = checkins
            .entry(token_hash.to_string())
            .or_insert_with(|| CheckInRow {
                first_seen: now,
                last_ok: None,
                last_fail: None,
                fail_reason: None,
            });
        Ok(row.first_seen)
    }

    async fn ping(&self, _now: DateTime<Utc>) -> Result<(), PingError> {
        *self.pings.lock().expect("test mutex") += 1;
        let scripted = || StoreError::Query("ping".into(), "scripted failure".into());
        match *self.ping_fails.lock().expect("test mutex") {
            Some(PingSide::Read) => Err(PingError::Read(scripted())),
            Some(PingSide::Write) => Err(PingError::Write(scripted())),
            None => Ok(()),
        }
    }

    async fn rename_target(&self, old: &TargetId, new: &TargetId) -> Result<(), StoreError> {
        if old == new {
            return Ok(());
        }
        for r in self.recorded.lock().expect("test mutex").iter_mut() {
            if &r.key.target == old {
                r.key.target = new.clone();
            }
        }
        {
            let mut states = self.states.lock().expect("test mutex");
            states.retain(|(k, _)| &k.target != new);
            for (k, _) in states.iter_mut() {
                if &k.target == old {
                    k.target = new.clone();
                }
            }
        }
        for (target, _, _, _) in self.signals.lock().expect("test mutex").iter_mut() {
            if target == old {
                *target = new.clone();
            }
        }
        {
            let mut analyst = self.analyst_states.lock().expect("test mutex");
            let moving: Vec<_> = analyst
                .keys()
                .filter(|(t, _, _)| t == old)
                .cloned()
                .collect();
            for key in moving {
                if let Some(val) = analyst.remove(&key) {
                    analyst.insert((new.clone(), key.1, key.2), val);
                }
            }
        }
        for s in self.silences.lock().expect("test mutex").0.iter_mut() {
            if s.target.as_ref() == Some(old) {
                s.target = Some(new.clone());
            }
        }
        for c in self.changes.lock().expect("test mutex").iter_mut() {
            if &c.key.target == old {
                c.key.target = new.clone();
            }
        }
        for prefix in ["systemd:", "docker:"] {
            let old_prefix = format!("{prefix}{}/", old.0);
            let new_prefix = format!("{prefix}{}/", new.0);
            for e in self.change_events.lock().expect("test mutex").iter_mut() {
                if let Some(rest) = e.event.scope.strip_prefix(&old_prefix) {
                    e.event.scope = format!("{new_prefix}{rest}");
                }
            }
        }
        for g in self.groups.lock().expect("test mutex").iter_mut() {
            if &g.target == old {
                g.target = new.clone();
            }
        }
        {
            let mut diags = self.diagnoses.lock().expect("test mutex");
            diags.retain(|d| &d.incident.key.target != new);
            for d in diags.iter_mut() {
                if &d.incident.key.target == old {
                    d.incident.key.target = new.clone();
                }
                if let Some(v) = d.verdict.as_mut() {
                    for co in &mut v.shared_with {
                        if &co.target == old {
                            co.target = new.clone();
                            co.target_name = new.0.clone();
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn oldest_kept_probe(&self) -> Result<Option<DateTime<Utc>>, StoreError> {
        // First recorded, as SqliteStore's lowest id.
        let recorded = self.recorded.lock().expect("test mutex");
        Ok(recorded.first().map(|r| r.at))
    }

    async fn prune(&self, keep: Duration) -> Result<u64, StoreError> {
        // Same fallback direction as SqliteStore::prune: a failed conversion
        // must keep everything, not delete everything, since `keep` is how
        // much history to retain.
        let cutoff = match chrono::Duration::from_std(keep) {
            Ok(keep) => Utc::now() - keep,
            Err(_) => DateTime::<Utc>::MIN_UTC,
        };
        let mut recorded = self.recorded.lock().expect("test mutex");
        let before = recorded.len();
        recorded.retain(|r| r.at >= cutoff);
        let probes_removed = before - recorded.len();

        let mut signals = self.signals.lock().expect("test mutex");
        let before = signals.len();
        signals.retain(|(_, _, _, e)| e.last_at >= cutoff);
        let signals_removed = before - signals.len();

        // The same rule as SqliteStore::prune: old changes go, except the
        // rows `changes(cutoff)` reads back from before the cutoff.
        let mut changes = self.changes.lock().expect("test mutex");
        let spared: Vec<i64> = changes_since(changes.clone(), cutoff)
            .iter()
            .filter(|r| r.change.at() < cutoff)
            .map(|r| r.id)
            .collect();
        let before = changes.len();
        changes.retain(|r| r.change.at() >= cutoff || spared.contains(&r.id));
        let changes_removed = before - changes.len();

        // As SqliteStore::prune: a diagnosis goes once its incident's
        // opening row has, a group with its last diagnosis, and an old
        // change event unless a kept group is explained by it.
        let mut diagnoses = self.diagnoses.lock().expect("test mutex");
        let before = diagnoses.len();
        diagnoses.retain(|d| {
            d.incident.started_at >= cutoff
                || changes.iter().any(|r| {
                    r.key == d.incident.key
                        && matches!(r.change, RecordedChange::State { .. })
                        && r.change.at() == d.incident.started_at
                })
        });
        let diagnoses_removed = before - diagnoses.len();
        drop(changes);
        let mut groups = self.groups.lock().expect("test mutex");
        let before = groups.len();
        groups.retain(|g| g.opened_at >= cutoff || diagnoses.iter().any(|d| d.group == Some(g.id)));
        let groups_removed = before - groups.len();
        let explaining: Vec<i64> = groups.iter().filter_map(|g| g.explained_by).collect();
        drop(groups);
        drop(diagnoses);

        let mut states = self.analyst_states.lock().expect("test mutex");
        let before = states.len();
        states.retain(|_, (_, _, saved_at)| *saved_at >= cutoff);
        let states_removed = before - states.len();

        let mut guard = self.silences.lock().expect("test mutex");
        let before = guard.0.len();
        guard.0.retain(|s| s.ends_at >= cutoff);
        let silences_removed = before - guard.0.len();
        drop(guard);

        let mut events = self.change_events.lock().expect("test mutex");
        let before = events.len();
        events.retain(|s| s.event.at >= cutoff || explaining.contains(&s.id));
        let events_removed = before - events.len();

        Ok((probes_removed
            + changes_removed
            + signals_removed
            + states_removed
            + silences_removed
            + diagnoses_removed
            + groups_removed
            + events_removed) as u64)
    }
}

/// `Store::changes` over `FakeStore`'s rows, by the rule `SqliteStore`
/// applies in SQL: rows at or after `since`, plus each key's `state` rows
/// back to the opening of the incident open at `since` and the opening row
/// of the fault open at `since`, by `(at, id)`.
fn changes_since(mut all: Vec<ChangeRow>, since: DateTime<Utc>) -> Vec<ChangeRow> {
    use crate::domain::HealthState::{Degraded, Down, Unknown, Up};

    all.sort_by_key(|r| (r.change.at(), r.id));
    let (before, recent): (Vec<ChangeRow>, Vec<ChangeRow>) =
        all.into_iter().partition(|r| r.change.at() < since);

    let mut keys: Vec<&TargetKey> = before.iter().map(|r| &r.key).collect();
    keys.sort();
    keys.dedup();

    let mut picked: Vec<ChangeRow> = Vec::new();
    for key in keys {
        let rows: Vec<&ChangeRow> = before.iter().filter(|r| &r.key == key).collect();
        let states: Vec<&ChangeRow> = rows
            .iter()
            .copied()
            .filter(|r| matches!(r.change, RecordedChange::State { .. }))
            .collect();
        let open = matches!(
            states.last().map(|r| &r.change),
            Some(RecordedChange::State {
                to: Down | Degraded,
                ..
            })
        );
        if open {
            let opening = states
                .iter()
                .rposition(|r| {
                    matches!(
                        r.change,
                        RecordedChange::State {
                            from: Up | Unknown,
                            to: Down | Degraded,
                            ..
                        }
                    )
                })
                .unwrap_or(0);
            picked.extend(states[opening..].iter().map(|r| (*r).clone()));
        }
        let last_fault = rows
            .iter()
            .rev()
            .find(|r| !matches!(r.change, RecordedChange::State { .. }));
        if let Some(r) = last_fault {
            if matches!(r.change, RecordedChange::FaultOpened { .. }) {
                picked.push((*r).clone());
            }
        }
    }

    picked.extend(recent);
    picked.sort_by_key(|r| (r.change.at(), r.id));
    picked
}

/// `at` truncated to whole seconds, as `SqliteStore` stores it.
fn whole_seconds(at: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::from_timestamp(at.timestamp(), 0).unwrap_or(at)
}

/// `incident` with its start in whole seconds, as `SqliteStore` stores and
/// looks it up.
fn whole_incident(incident: &IncidentRef) -> IncidentRef {
    IncidentRef {
        key: incident.key.clone(),
        started_at: whole_seconds(incident.started_at),
    }
}

/// Captures alerts instead of delivering them.
#[derive(Default)]
pub struct RecordingNotifier {
    sent: Mutex<Vec<AlertEvent>>,
    /// What `Notifier::follow_ups` answers.
    follow_ups: bool,
    /// What `Notifier::host` answers.
    host: Option<String>,
}

impl RecordingNotifier {
    /// A notifier with follow-ups off, the default.
    pub fn new() -> Self {
        Self::default()
    }

    /// A notifier that takes follow-ups.
    pub fn with_follow_ups() -> Self {
        Self {
            follow_ups: true,
            ..Self::default()
        }
    }

    /// The same notifier, reporting `host` as its `Notifier::host`, so a
    /// test can tell two recording notifiers apart as `(name(), host())`.
    pub fn at_host(mut self, host: &str) -> Self {
        self.host = Some(host.to_string());
        self
    }

    /// Every alert delivered so far.
    pub fn sent(&self) -> Vec<AlertEvent> {
        self.sent.lock().expect("test mutex").clone()
    }
}

#[async_trait]
impl Notifier for RecordingNotifier {
    fn name(&self) -> &str {
        "recording"
    }

    fn host(&self) -> Option<String> {
        self.host.clone()
    }

    fn follow_ups(&self) -> bool {
        self.follow_ups
    }

    async fn send(&self, event: &AlertEvent) -> Result<(), NotifyError> {
        self.sent.lock().expect("test mutex").push(event.clone());
        Ok(())
    }
}

/// A change source that answers every scope item with the events it was
/// given whose `scope` is that item's key.
pub struct FakeChangeSource {
    id: String,
    events: Vec<ChangeEvent>,
}

impl FakeChangeSource {
    /// A source called `id` that knows `events`.
    pub fn new(id: &str, events: Vec<ChangeEvent>) -> Self {
        Self {
            id: id.to_string(),
            events,
        }
    }
}

#[async_trait]
impl ChangeSource for FakeChangeSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn covers(&self, _scope: &ScopeItem) -> bool {
        true
    }

    async fn change_events(
        &self,
        scope: &ScopeItem,
        _ctx: &SourceContext<'_>,
        _since: DateTime<Utc>,
    ) -> Result<Vec<ChangeEvent>, SourceError> {
        let key = scope.key();
        Ok(self
            .events
            .iter()
            .filter(|e| e.scope == key)
            .cloned()
            .collect())
    }
}

/// A fact source that answers every scope item with the facts it was given
/// about that item's key.
pub struct FakeFactSource {
    id: String,
    facts: Vec<Fact>,
}

impl FakeFactSource {
    /// A source called `id` that knows `facts`.
    pub fn new(id: &str, facts: Vec<Fact>) -> Self {
        Self {
            id: id.to_string(),
            facts,
        }
    }
}

#[async_trait]
impl FactSource for FakeFactSource {
    fn id(&self) -> &str {
        &self.id
    }

    fn covers(&self, _scope: &ScopeItem) -> bool {
        true
    }

    async fn facts(
        &self,
        scope: &ScopeItem,
        _ctx: &SourceContext<'_>,
    ) -> Result<Vec<Fact>, SourceError> {
        let key = scope.key();
        Ok(self
            .facts
            .iter()
            .filter(|f| fact_key(f) == key)
            .cloned()
            .collect())
    }
}

fn fact_key(fact: &Fact) -> &str {
    match fact {
        Fact::Guest { scope, .. } | Fact::Unit { scope, .. } | Fact::Container { scope, .. } => {
            scope
        }
    }
}

/// A change and fact source that covers everything and never answers, as
/// a source behind a dead network would.
pub struct HangingSource;

#[async_trait]
impl ChangeSource for HangingSource {
    fn id(&self) -> &str {
        "hanging"
    }

    fn covers(&self, _scope: &ScopeItem) -> bool {
        true
    }

    async fn change_events(
        &self,
        _scope: &ScopeItem,
        _ctx: &SourceContext<'_>,
        _since: DateTime<Utc>,
    ) -> Result<Vec<ChangeEvent>, SourceError> {
        std::future::pending().await
    }
}

#[async_trait]
impl FactSource for HangingSource {
    fn id(&self) -> &str {
        "hanging"
    }

    fn covers(&self, _scope: &ScopeItem) -> bool {
        true
    }

    async fn facts(
        &self,
        _scope: &ScopeItem,
        _ctx: &SourceContext<'_>,
    ) -> Result<Vec<Fact>, SourceError> {
        std::future::pending().await
    }
}

/// A local SMTP server speaking just enough of RFC 5321 for lettre with
/// `security = "none"`: 220 greeting, EHLO/HELO → 250, MAIL → 250,
/// RCPT → 250 (or 550 with `rejecting_recipients`, 450 with
/// `deferring_recipients`),
/// DATA → 354 then 250 after the terminating ".", QUIT → 221, RSET/NOOP → 250.
pub struct FakeSmtp {
    port: u16,
    messages: Arc<Mutex<Vec<String>>>,
    listener: tokio::task::JoinHandle<()>,
}

impl FakeSmtp {
    /// A server that accepts every recipient.
    pub async fn start() -> Self {
        Self::listen(None).await
    }

    /// A server that answers every `RCPT` with 550.
    pub async fn rejecting_recipients() -> Self {
        Self::listen(Some(b"550 5.1.1 no such mailbox\r\n")).await
    }

    /// A server that answers every `RCPT` with 450: reached, but "try again
    /// later".
    pub async fn deferring_recipients() -> Self {
        Self::listen(Some(b"450 4.2.1 mailbox busy, try again later\r\n")).await
    }

    /// `rcpt_reply` answers every `RCPT` when set; `None` accepts them.
    async fn listen(rcpt_reply: Option<&'static [u8]>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake smtp");
        let port = listener.local_addr().expect("fake smtp addr").port();
        let messages = Arc::new(Mutex::new(Vec::new()));
        let inbox = messages.clone();
        let listener = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let inbox = inbox.clone();
                tokio::spawn(async move {
                    // A dropped connection ends the session; nothing to report.
                    let _ = smtp_session(stream, rcpt_reply, inbox).await;
                });
            }
        });
        Self {
            port,
            messages,
            listener,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Every message accepted so far, as raw DATA text (dot-unstuffed).
    pub fn messages(&self) -> Vec<String> {
        self.messages.lock().expect("test mutex").clone()
    }

    /// An `EmailSection` pointing at this server: security none, from
    /// "beacon@example.com", to ["oncall@example.com"].
    pub fn section(&self) -> EmailSection {
        EmailSection {
            host: "127.0.0.1".into(),
            port: Some(self.port),
            security: Security::Plaintext,
            username: None,
            password: None,
            from: "beacon@example.com".into(),
            to: vec!["oncall@example.com".into()],
            follow_ups: false,
        }
    }
}

impl Drop for FakeSmtp {
    fn drop(&mut self) {
        self.listener.abort();
    }
}

/// One SMTP conversation, until QUIT or the peer hangs up.
async fn smtp_session(
    stream: tokio::net::TcpStream,
    rcpt_reply: Option<&'static [u8]>,
    inbox: Arc<Mutex<Vec<String>>>,
) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (read, mut write) = stream.into_split();
    let mut read = BufReader::new(read);
    write.write_all(b"220 fake-smtp ESMTP ready\r\n").await?;
    let mut accepted_recipients = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if read.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let verb = line
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        let reply: &[u8] = match verb.as_str() {
            "EHLO" | "HELO" => b"250 fake-smtp\r\n",
            "MAIL" => {
                accepted_recipients = 0;
                b"250 2.1.0 sender ok\r\n"
            }
            "RCPT" => match rcpt_reply {
                Some(reply) => reply,
                None => {
                    accepted_recipients += 1;
                    b"250 2.1.5 recipient ok\r\n"
                }
            },
            "DATA" if accepted_recipients == 0 => b"554 5.5.1 no valid recipients\r\n",
            "DATA" => {
                write
                    .write_all(b"354 end data with <CR><LF>.<CR><LF>\r\n")
                    .await?;
                let mut message = String::new();
                loop {
                    line.clear();
                    if read.read_line(&mut line).await? == 0 {
                        return Ok(());
                    }
                    if line == ".\r\n" || line == ".\n" {
                        break;
                    }
                    message.push_str(line.strip_prefix('.').unwrap_or(&line));
                }
                inbox.lock().expect("test mutex").push(message);
                accepted_recipients = 0;
                b"250 2.0.0 queued\r\n"
            }
            "RSET" => {
                accepted_recipients = 0;
                b"250 2.0.0 ok\r\n"
            }
            "NOOP" => b"250 2.0.0 ok\r\n",
            "QUIT" => {
                write.write_all(b"221 2.0.0 bye\r\n").await?;
                return Ok(());
            }
            _ => b"502 5.5.2 command not implemented\r\n",
        };
        write.write_all(reply).await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DownReason, Outcome, Target, TargetId, TargetKey};
    use crate::plugin::Metric;
    use crate::store::Store;
    use std::time::Duration;

    #[tokio::test]
    async fn scripted_metric_returns_outcomes_in_order_then_repeats_last() {
        let c = ScriptedMetric::new(vec![
            Outcome::Up { status: 200 },
            Outcome::Down {
                reason: DownReason::Dns,
            },
        ]);
        let t = crate::testing::sample_target();

        assert_eq!(c.probe(&t).await.outcome, Outcome::Up { status: 200 });
        assert_eq!(
            c.probe(&t).await.outcome,
            Outcome::Down {
                reason: DownReason::Dns
            }
        );
        assert_eq!(
            c.probe(&t).await.outcome,
            Outcome::Down {
                reason: DownReason::Dns
            },
            "past the end, the last outcome repeats"
        );
    }

    #[tokio::test]
    async fn fake_store_round_trips_state() {
        let s = FakeStore::new();
        let id = TargetKey::new(TargetId("api".into()), "web-vitals", "uptime");

        // Save a state with specific values.
        let original = TargetState {
            state: crate::domain::HealthState::Down,
            since: Utc::now(),
            consecutive_failures: 3,
            consecutive_successes: 0,
            consecutive_latency_samples: 0,
            last_alert_at: None,
            last_alarm_attempt_at: None,
            consecutive_unmeasured: 0,
            fault_since: None,
            last_fault_alert_at: None,
            last_fault_attempt_at: None,
            streak_since: None,
            outage_since: None,
            last_reminder_at: None,
            last_reminder_attempt_at: None,
            owed_recovery: None,
        };
        s.save_state(&id, &original).await.unwrap();

        // Load it back and verify all fields match.
        let loaded = s.load_state(&id).await.unwrap();
        assert_eq!(loaded.state, crate::domain::HealthState::Down);
        assert_eq!(loaded.consecutive_failures, 3);
        assert_eq!(loaded.consecutive_successes, 0);

        // Save a different state for the same id and verify it replaces the old one.
        let replacement = TargetState {
            state: crate::domain::HealthState::Up,
            since: Utc::now(),
            consecutive_failures: 0,
            consecutive_successes: 2,
            consecutive_latency_samples: 0,
            last_alert_at: None,
            last_alarm_attempt_at: None,
            consecutive_unmeasured: 0,
            fault_since: None,
            last_fault_alert_at: None,
            last_fault_attempt_at: None,
            streak_since: None,
            outage_since: None,
            last_reminder_at: None,
            last_reminder_attempt_at: None,
            owed_recovery: None,
        };
        s.save_state(&id, &replacement).await.unwrap();

        let reloaded = s.load_state(&id).await.unwrap();
        assert_eq!(reloaded.state, crate::domain::HealthState::Up);
        assert_eq!(reloaded.consecutive_successes, 2);
    }

    #[tokio::test]
    async fn recording_notifier_captures_every_alert() {
        use crate::notify::AlertKind;
        use crate::state::StateChange;

        let n = RecordingNotifier::new();
        assert!(n.sent().is_empty());

        // Send first alert.
        let event1 = AlertEvent {
            target_name: "api".into(),
            target_address: "https://example.com/health".into(),
            plugin: "web-vitals".into(),
            metric: "uptime".into(),
            kind: AlertKind::StateChange(StateChange {
                from: crate::domain::HealthState::Unknown,
                to: crate::domain::HealthState::Down,
                reason: Some(DownReason::Dns),
                at: Utc::now(),
            }),
            headline: String::new(),
            samples: vec![],
            outage: None,
            incident: None,
        };
        n.send(&event1).await.unwrap();

        // Send second alert with different target_name.
        let event2 = AlertEvent {
            target_name: "db".into(),
            target_address: "https://example.com/db".into(),
            plugin: "web-vitals".into(),
            metric: "uptime".into(),
            kind: AlertKind::StateChange(StateChange {
                from: crate::domain::HealthState::Down,
                to: crate::domain::HealthState::Up,
                reason: None,
                at: Utc::now(),
            }),
            headline: String::new(),
            samples: vec![],
            outage: None,
            incident: None,
        };
        n.send(&event2).await.unwrap();

        // Verify both were captured in order.
        let sent = n.sent();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].target_name, "api");
        assert_eq!(sent[1].target_name, "db");
    }

    #[test]
    fn sample_target_has_documented_thresholds() {
        let t: Target = sample_target();
        assert_eq!(t.failure_threshold, 3);
        assert_eq!(t.recovery_threshold, 2);
        assert_eq!(t.interval, Duration::from_secs(30));
    }

    #[test]
    #[should_panic(expected = "requires at least one scripted outcome")]
    fn empty_script_is_rejected_at_construction() {
        let _ = ScriptedMetric::new(vec![]);
    }
}
