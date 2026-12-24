//! The persistence seam.
//!
//! Rationale: SQLite is the only implementation in v0, but the trait is shaped
//! so Postgres can be added without touching collectors. A trait also keeps the
//! store injectable, avoiding the global `OnceLock` database singletons that
//! made earlier SAIREN storage untestable.
//!
//! State is keyed on `TargetKey` (target, plugin, metric), not bare
//! `TargetId`: several metrics can watch one target, and a `TargetId`-keyed
//! row would let them silently clobber each other's verdicts. Numeric samples
//! and advisory signals get their own tables (`probe_samples`, `signals`)
//! rather than columns bolted onto `probe_results`, so a signal can never be
//! mistaken for a health verdict.

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use thiserror::Error;

use crate::diagnosis::{AnswerRecord, Cause, ChangeEvent, IncidentRef, StoredChangeEvent, Verdict};
use crate::domain::{
    DownReason, HealthState, ProbeResult, RecordedChange, Signal, TargetId, TargetKey, TargetState,
};
use crate::plugin::Checkpoint;

pub mod backup;
mod held;
mod held_checkins;
pub mod migrate;
pub mod sqlite;
pub mod watch;

/// One target's current state joined with its most recent probe.
///
/// Exists so the dashboard makes one call rather than one per target.
#[derive(Debug, Clone)]
pub struct StatusRow {
    /// Which target this describes.
    pub target_id: TargetId,
    /// Which plugin produced this state.
    pub plugin_id: String,
    /// Which metric produced this state.
    pub metric_id: String,
    /// Confirmed health state.
    pub state: HealthState,
    /// When the target entered `state`.
    pub since: DateTime<Utc>,
    /// When the most recent probe completed, absent if never probed.
    pub last_probe_at: Option<DateTime<Utc>>,
    /// Tag of the most recent outcome: "up", "degraded", "down",
    /// "unmeasured" or "skipped".
    pub last_outcome: Option<String>,
    /// Round-trip latency of the most recent probe.
    pub last_latency_ms: Option<i64>,
    /// Samples recorded with this key's most recent probe, sorted by name.
    ///
    /// Empty if the key was never probed or if its most recent probe
    /// recorded none — never an older probe's samples carried forward, or a
    /// failed check would keep displaying its predecessor's reading.
    pub last_samples: Vec<(String, f64)>,
    /// The latest probe's stored reason: a serialized `DownReason`, or an
    /// unmeasured or skipped probe's reason text.
    pub last_reason: Option<String>,
    /// When the open BEACON fault began; `None` when none is open.
    pub fault_since: Option<DateTime<Utc>>,
    /// When the last confirmed outage began (its first failing probe), kept
    /// through the recovery; `None` for a key never Down, or a row written
    /// before it was recorded.
    pub outage_since: Option<DateTime<Utc>>,
}

impl StatusRow {
    /// When this row's metric entered its state. A change to Down is
    /// recorded at the current down run's first failing probe
    /// (`scheduler::change_at`), and `outage_since` holds that probe, so a
    /// Down reads from it: `/api/status`, the `/metrics` gauge and the
    /// incidents API's stored-state fallback then agree on when the outage
    /// began. Never later than the confirmation; a row with no
    /// `outage_since` (written before it was kept) reads its `since`.
    pub fn entered(&self) -> DateTime<Utc> {
        match self.outage_since {
            Some(start) if self.state == HealthState::Down => start.min(self.since),
            _ => self.since,
        }
    }
}

/// One historical probe result, for the target detail view.
#[derive(Debug, Clone)]
pub struct HistoryRow {
    /// When the probe completed.
    pub at: DateTime<Utc>,
    /// Outcome tag: "up", "degraded", "down", "unmeasured" or "skipped".
    pub outcome: String,
    /// HTTP status, absent for a transport failure or an unmeasured or
    /// skipped probe.
    pub status: Option<i64>,
    /// A serialized `DownReason`, or an unmeasured or skipped probe's
    /// reason text; absent when the probe succeeded.
    pub reason: Option<String>,
    /// Round-trip latency.
    pub latency_ms: Option<i64>,
    /// Named numeric measurements recorded with this probe.
    pub samples: Vec<(String, f64)>,
}

/// One stored episode of advisory signals.
///
/// Repeated signals from one analyst about one target collapse into one row
/// (see `episode`), so a row spans `first_at..=last_at` and holds `count`
/// signals.
#[derive(Debug, Clone)]
pub struct SignalRow {
    /// Which target the episode is about.
    pub target_id: TargetId,
    /// When the episode's first signal was observed.
    pub first_at: DateTime<Utc>,
    /// When the episode's latest signal was observed.
    pub last_at: DateTime<Utc>,
    /// How many signals the episode holds.
    pub count: u64,
    /// Which plugin's analyst produced this.
    pub plugin_id: String,
    /// Which analyst produced this.
    pub analyst_id: String,
    /// Severity tag: "info", "warning" or "critical".
    pub severity: String,
    /// One-line summary shown in the plugin UI.
    pub summary: String,
    /// Optional longer explanation.
    pub detail: Option<String>,
}

/// One bucket of a stored sample's readings, for a chart.
///
/// A bucket spans `at..at + bucket_secs`; `at` is a multiple of the bucket
/// width since the epoch, so buckets line up across metrics and requests.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesPoint {
    /// Start of the bucket.
    pub at: DateTime<Utc>,
    /// Smallest reading in the bucket.
    pub min: f64,
    /// Mean of the bucket's readings.
    pub avg: f64,
    /// Largest reading in the bucket.
    pub max: f64,
    /// How many readings the bucket holds.
    pub count: u64,
}

/// Counted probe outcomes in one window, for an uptime percentage.
///
/// Unmeasured (BEACON's own fault) and skipped probes are never counted:
/// they say nothing about the target, so a window of nothing else is all
/// zeros ("no data"), never 0% up.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct OutcomeCounts {
    /// Probes that were up.
    pub up: u64,
    /// Probes that were degraded: slow, but a measured acceptable response.
    pub degraded: u64,
    /// Probes that were down.
    pub down: u64,
}

/// One metric's outcome counts over the last day, week and month.
#[derive(Debug, Clone, PartialEq)]
pub struct UptimeRow {
    /// Which target, plugin and metric these counts describe.
    pub key: TargetKey,
    /// Probes in the last 24 hours.
    pub day: OutcomeCounts,
    /// Probes in the last 7 days.
    pub week: OutcomeCounts,
    /// Probes in the last 30 days.
    pub month: OutcomeCounts,
}

/// A period during which alerts for one target, or all, are held.
///
/// Times are whole seconds, like every other stored timestamp. Active means
/// `starts_at <= now < ends_at`; upcoming means `starts_at > now`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Silence {
    /// Row id, used to end or cancel the silence.
    pub id: i64,
    /// `None` silences every target.
    pub target: Option<TargetId>,
    /// When the silence begins holding alarms.
    pub starts_at: DateTime<Utc>,
    /// When it stops holding them; exclusive.
    pub ends_at: DateTime<Utc>,
    /// Why, as given by whoever created it.
    pub reason: Option<String>,
    /// When it was created. An audit column: stored and read back, but
    /// neither the API's `SilenceView` nor the scheduler uses it.
    pub created_at: DateTime<Utc>,
}

/// A silence to add; the store assigns its id.
///
/// `add_silence` truncates every timestamp to whole seconds.
#[derive(Debug, Clone)]
pub struct NewSilence {
    /// `None` silences every target.
    pub target: Option<TargetId>,
    /// When the silence begins holding alarms.
    pub starts_at: DateTime<Utc>,
    /// When it stops holding them; exclusive.
    pub ends_at: DateTime<Utc>,
    /// Why, as given by whoever created it.
    pub reason: Option<String>,
    /// When it was created.
    pub created_at: DateTime<Utc>,
}

/// One stored `state_changes` row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRow {
    /// Row id, in insertion order. `Store::changes` returns rows ordered by
    /// `at`, then by this id, so same-second rows come back oldest inserted
    /// first; the fold relies on that slice order, not on reading this field.
    pub id: i64,
    /// Which target, plugin and metric changed.
    pub key: TargetKey,
    /// What changed, and when (whole seconds).
    pub change: RecordedChange,
}

/// One stored diagnosis: what one diagnoser found about one incident.
///
/// Times are whole seconds, except inside `verdict`, which round-trips as
/// it was given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosisRow {
    /// Which incident.
    pub incident: IncidentRef,
    /// Which diagnoser (`CAUSE_VERIFIER_ID` for the rules).
    pub diagnoser: String,
    /// True until `finish_diagnosis` stores a verdict.
    pub pending: bool,
    /// What the diagnoser concluded, once it has.
    pub verdict: Option<Verdict>,
    /// The group the incident joined, once it has.
    pub group: Option<i64>,
    /// The notifiers that accepted the incident's Down alert, as
    /// `(name(), host())`, in the order they were first noted.
    pub delivered_to: Vec<(String, Option<String>)>,
    /// When the Down was confirmed.
    pub detected_at: DateTime<Utc>,
}

/// One diagnosis group: incidents that share one cause, one follow-up and
/// one answer. Times are whole seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRow {
    pub id: i64,
    /// The target of the incident that opened the group.
    pub target: TargetId,
    pub cause: Cause,
    /// The change event that explains every incident in it, when one does.
    pub explained_by: Option<i64>,
    pub opened_at: DateTime<Utc>,
    /// When its follow-up was sent; set at most once.
    pub followup_sent_at: Option<DateTime<Utc>>,
    /// The operator's answer to "Planned?", the latest one given.
    pub answer: Option<AnswerRecord>,
}

/// Which group `assign_group` puts a diagnosis in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupChoice {
    /// A new group with these fields.
    New {
        target: TargetId,
        cause: Cause,
        explained_by: Option<i64>,
        opened_at: DateTime<Utc>,
    },
    /// The existing group with this id.
    Join(i64),
}

/// Which kind of check-in a heartbeat's job sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckInKind {
    /// `/ping/<token>`: the job ran.
    Ok,
    /// `/ping/<token>/fail`: the job ran and failed.
    Fail,
}

/// One token's recorded check-ins.
///
/// Times keep their milliseconds, unlike the rest of the store: a job that
/// reports `/fail` and then succeeds on a retry within the same second must
/// read as Up, which whole seconds cannot order.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckInRow {
    /// When the token was first seen, by a check-in or by the plugin's
    /// first read. Never moves once set.
    pub first_seen: DateTime<Utc>,
    /// The latest `/ping/<token>`, if any.
    pub last_ok: Option<DateTime<Utc>>,
    /// The latest `/ping/<token>/fail`, if any.
    pub last_fail: Option<DateTime<Utc>>,
    /// The reason sent with the latest fail, if it sent one.
    pub fail_reason: Option<String>,
}

/// Failures of BEACON's own persistence, never of a monitored service.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database at {0} could not be opened: {1}")]
    Open(String, String),

    #[error("query failed for key {0}: {1}")]
    Query(String, String),

    #[error("stored state for key {0} is invalid: {1}")]
    Corrupt(String, String),

    /// The row asked for does not exist (or, for a silence, has ended).
    #[error("{0} not found")]
    NotFound(String),
}

/// Which half of a `Store::ping` failed, and why.
#[derive(Debug, Error)]
pub enum PingError {
    #[error("store read failed: {0}")]
    Read(StoreError),
    #[error("store write failed: {0}")]
    Write(StoreError),
}

/// Durable probe history, per-metric state and advisory signals.
#[async_trait]
pub trait Store: Send + Sync {
    /// Append one measurement. Returns the probe row id so samples attach.
    async fn record(&self, result: &ProbeResult) -> Result<i64, StoreError>;

    /// Load one metric's state for one target, `unknown` when absent.
    /// `SqliteStore` answers from the state it holds in memory when a save
    /// of that state failed, or when the database cannot be read.
    async fn load_state(&self, key: &TargetKey) -> Result<TargetState, StoreError>;

    /// Persist one metric's state for one target. When the database refuses
    /// it, `SqliteStore` still holds it in memory as the check's newest
    /// state, and returns the error.
    async fn save_state(&self, key: &TargetKey, state: &TargetState) -> Result<(), StoreError>;

    /// Every known (target, plugin, metric)'s state with its latest probe.
    ///
    /// The order is defined so a dashboard rendering these rows does not
    /// reshuffle between polls. Only rows with a persisted state row appear.
    /// The scheduler always saves state, so every probed metric qualifies; a
    /// caller that records probe results without saving state would not show
    /// up here.
    async fn status(&self) -> Result<Vec<StatusRow>, StoreError>;

    /// Probe history for one (target, plugin, metric), newest first.
    ///
    /// Keyed on the full `TargetKey` rather than a bare `TargetId`: with five
    /// metrics per target, a `TargetId`-keyed history would interleave five
    /// unrelated series into one chart.
    ///
    /// `before` pages backwards through time; `limit` caps the page size.
    async fn history(
        &self,
        key: &TargetKey,
        limit: i64,
        before: Option<DateTime<Utc>>,
    ) -> Result<Vec<HistoryRow>, StoreError>;

    /// One sample's readings for `key` since `since`, bucketed for a chart.
    ///
    /// Buckets are `bucket_secs` wide and aligned to multiples of
    /// `bucket_secs` since the epoch, oldest first; a bucket with no reading
    /// is omitted rather than reported as zero. Only probes that recorded a
    /// sample named `sample` contribute.
    async fn series(
        &self,
        key: &TargetKey,
        sample: &str,
        since: DateTime<Utc>,
        bucket_secs: i64,
    ) -> Result<Vec<SeriesPoint>, StoreError>;

    /// Outcome counts for every key with any probe in the 30 days before
    /// `now`: `day` covers `at >= now - 24h`, `week` `now - 7d` and `month`
    /// `now - 30d`.
    ///
    /// Up, degraded and down are counted. Unmeasured and skipped are never
    /// counted: BEACON's own fault is not the customer's outage, and a
    /// skipped probe had no response to judge.
    async fn uptime(&self, now: DateTime<Utc>) -> Result<Vec<UptimeRow>, StoreError>;

    /// The reason of the newest stored Down probe for `key`, or `None` when
    /// the key has no stored Down probe.
    ///
    /// Lets an undelivered Down alarm be retried while probes are
    /// unmeasured and still say why the site went down (the user's ruling
    /// on whole-branch finding 8). Same-second rows tie-break newest
    /// inserted first, as `history` does.
    async fn latest_down_reason(&self, key: &TargetKey) -> Result<Option<DownReason>, StoreError>;

    /// Append one change for `key`. `at` is truncated to whole seconds.
    async fn record_change(
        &self,
        key: &TargetKey,
        change: &RecordedChange,
    ) -> Result<(), StoreError>;

    /// Every row with `at >= since`, plus, per key, the earlier rows back to
    /// the opening of the incident and of the BEACON fault already open at
    /// `since`, oldest first (`at`, then `id`).
    ///
    /// A key's run is open at `since` when its latest `state` row before
    /// `since` changed to down or degraded; its `state` rows are then
    /// included back to the latest one before `since` that changed from up
    /// or unknown to down or degraded (all of them, if none did). That is a
    /// superset of what the incident fold needs: an incident is an outage
    /// (it opens on down and stays open through degraded), so these rows
    /// always reach back to its opening change to down. A key's
    /// fault is open at `since` when its latest fault row before `since` is
    /// `FaultOpened`; that row is included. A stored reason that is not a
    /// `DownReason` is `StoreError::Corrupt`.
    async fn changes(&self, since: DateTime<Utc>) -> Result<Vec<ChangeRow>, StoreError>;

    /// One key's `state_changes` rows with `at >= since`, oldest first
    /// (`at`, then `id`). Unlike `changes`, nothing from before `since` is
    /// read back: the caller picks `since` far enough back for its fold.
    async fn key_changes(
        &self,
        key: &TargetKey,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeRow>, StoreError>;

    /// Store change events, each at most once: an event whose `(source,
    /// link)` is already stored is skipped (`INSERT OR IGNORE`), so a source
    /// that reads the same task twice stores it once. `at` is truncated to
    /// whole seconds.
    async fn record_change_events(&self, events: &[ChangeEvent]) -> Result<(), StoreError>;

    /// The stored change events whose scope is one of `scopes` and whose
    /// `at` is in `[from, to]` (both ends included, in whole seconds),
    /// oldest first (`at`, then id).
    async fn change_events_in(
        &self,
        scopes: &[String],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<StoredChangeEvent>, StoreError>;

    /// The stored change event with this id, if any: how a verdict's
    /// `explained_by` is read back, whatever its age.
    async fn change_event(&self, id: i64) -> Result<Option<StoredChangeEvent>, StoreError>;

    /// `target`'s own silences overlapping `[from, to)`
    /// (`starts_at < to && ends_at > from`), by `starts_at` then id. A
    /// silence of every target is never included: it says nothing about
    /// whether this target's outage was planned.
    async fn target_silences(
        &self,
        target: &TargetId,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Silence>, StoreError>;

    /// Open a pending diagnosis of `incident` by `diagnoser`, confirmed at
    /// `detected_at`. True when this call created the row. False when the
    /// row already exists (a re-Down inside an open incident, or the same
    /// incident offered twice), which is left exactly as it was. Times are
    /// truncated to whole seconds, here and in every lookup by incident.
    async fn open_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        detected_at: DateTime<Utc>,
    ) -> Result<bool, StoreError>;

    /// Store `verdict` for the row and mark it finished, replacing any
    /// earlier verdict. `StoreError::NotFound` when the row was never
    /// opened.
    async fn finish_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        verdict: &Verdict,
    ) -> Result<(), StoreError>;

    /// One diagnoser's row for one incident, `None` when there is none.
    async fn diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
    ) -> Result<Option<DiagnosisRow>, StoreError>;

    /// Every row whose incident started at or after `from`, by `started_at`,
    /// then target, plugin, metric and diagnoser.
    async fn diagnoses_since(&self, from: DateTime<Utc>) -> Result<Vec<DiagnosisRow>, StoreError>;

    /// Every row still pending, in `diagnoses_since`'s order.
    async fn pending_diagnoses(&self) -> Result<Vec<DiagnosisRow>, StoreError>;

    /// Add `notifiers` to the row's `delivered_to`, as a set union: one
    /// already noted is not noted again, and the first-noted order is kept.
    /// `StoreError::NotFound` when the row was never opened.
    async fn note_delivered(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        notifiers: &[(String, Option<String>)],
    ) -> Result<(), StoreError>;

    /// A group with the same `cause` that either has the same
    /// `explained_by` (only when it is `Some`; any target, any time), or
    /// has the same `target` and `opened_at >= opened_since`. When several
    /// match, one with the same `explained_by` wins, then the newest id.
    async fn find_group(
        &self,
        target: &TargetId,
        cause: Cause,
        explained_by: Option<i64>,
        opened_since: DateTime<Utc>,
    ) -> Result<Option<GroupRow>, StoreError>;

    /// Put the row in a group: a new one (`GroupChoice::New`) or an existing
    /// one (`GroupChoice::Join`), replacing any group it was in. Returns the
    /// group as stored. `StoreError::NotFound` when the row was never
    /// opened or the group to join does not exist; nothing is changed then.
    async fn assign_group(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        choice: GroupChoice,
    ) -> Result<GroupRow, StoreError>;

    /// One group, `None` when there is none.
    async fn group(&self, id: i64) -> Result<Option<GroupRow>, StoreError>;

    /// The incidents of every row in group `id`, each once, by
    /// `started_at`, then target, plugin and metric.
    async fn group_members(&self, id: i64) -> Result<Vec<IncidentRef>, StoreError>;

    /// Mark group `id`'s follow-up sent at `at`, only if it is not already
    /// (`UPDATE ... WHERE followup_sent_at IS NULL`). True iff this call set
    /// it, so of any number of racing callers exactly one is told to send.
    /// False for a group that does not exist.
    async fn mark_followup_sent(&self, id: i64, at: DateTime<Utc>) -> Result<bool, StoreError>;

    /// Record the operator's answer for group `id`, replacing an earlier
    /// one. `StoreError::NotFound` when the group does not exist.
    async fn answer_group(&self, id: i64, answer: &AnswerRecord) -> Result<(), StoreError>;

    /// Record one advisory signal, observed at `at` (the probe's time, not
    /// the wall clock). It extends the analyst's open episode for this
    /// target, or opens one. Never affects any health state.
    async fn record_signal(
        &self,
        target: &TargetId,
        plugin_id: &str,
        signal: &Signal,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError>;

    /// Recent episodes for a target, newest `last_at` first, across every
    /// plugin.
    async fn signals(&self, id: &TargetId, limit: i64) -> Result<Vec<SignalRow>, StoreError>;

    /// The newest episodes across `targets`, newest `last_at` first (ties by
    /// id, newest first). `limit` is clamped to 1..=1000 as `signals` clamps it.
    async fn recent_signals(
        &self,
        targets: &[TargetId],
        limit: i64,
    ) -> Result<Vec<SignalRow>, StoreError>;

    /// Save one analyst's checkpoint for one target, replacing any earlier
    /// one. `steps` is how many samples it had learned from; `at` is when
    /// it was saved, which `prune` ages rows out by.
    async fn save_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
        checkpoint: &Checkpoint,
        steps: u64,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError>;

    /// One analyst's saved checkpoint for one target, `None` when there is
    /// none.
    async fn load_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
    ) -> Result<Option<Checkpoint>, StoreError>;

    /// Add a silence, returning it as stored (with its id, and every
    /// timestamp truncated to whole seconds).
    async fn add_silence(&self, silence: &NewSilence) -> Result<Silence, StoreError>;

    /// Active (`starts_at <= now < ends_at`) and upcoming (`starts_at >
    /// now`) silences, by `starts_at` then id.
    async fn silences(&self, now: DateTime<Utc>) -> Result<Vec<Silence>, StoreError>;

    /// End silence `id`: an active one gets `ends_at = now`, an upcoming one
    /// is deleted. An ended or unknown id is `StoreError::NotFound`.
    async fn end_silence(&self, id: i64, now: DateTime<Utc>) -> Result<(), StoreError>;

    /// The active silence covering `target` at `at` (its own or an
    /// all-targets one) that ends last, if any. Ties go to the newest id.
    async fn active_silence(
        &self,
        target: &TargetId,
        at: DateTime<Utc>,
    ) -> Result<Option<Silence>, StoreError>;

    /// The `at` of the first-recorded probe result still stored, `None`
    /// when none is.
    ///
    /// `prune` deletes every probe result older than its cutoff and spares
    /// none, so after a prune that ran to completion this is at or after
    /// the latest cutoff any prune applied, whatever `[store] retention`
    /// says today. A prune stopped part way (a restart or a failed batch)
    /// may leave an older probe while later state changes are already
    /// gone; the next completed prune closes that gap unless retention was
    /// raised in between. `/api/reports`
    /// counts time before it as unmeasured, so history an earlier, smaller
    /// retention pruned never reads as measured after retention is raised.
    /// First recorded rather than smallest `at`: the scheduler records in
    /// time order, and the first row is found without a scan.
    async fn oldest_kept_probe(&self) -> Result<Option<DateTime<Utc>>, StoreError>;

    /// Delete probe results older than `keep`, signal episodes whose
    /// latest signal is older than `keep` (a running episode is kept however
    /// long ago it opened), and analyst checkpoints last saved before
    /// `keep`, so a removed target's learned state ages out like its
    /// signals, silences that ended before `keep`, and state changes older
    /// than `keep` except the rows `changes(now - keep)` returns, so an
    /// incident or BEACON fault still open at the cutoff keeps its rows back
    /// to its opening. Returns rows removed, pruned state changes included.
    ///
    /// The cause verifier's rows are kept as long as the state changes:
    /// a diagnosis whose incident opened before the cutoff goes only once
    /// that incident's opening row has (so an incident open at the cutoff
    /// keeps it), a diagnosis group goes with its last diagnosis, and a
    /// change event older than `keep` goes unless a kept group is explained
    /// by it. All three are counted in the rows removed.
    ///
    /// Never touches `checkins`: a heartbeat that has not checked in for
    /// longer than the retention window must keep its `first_seen`, or it
    /// would go back to waiting for its first check-in and stop alarming.
    /// A row is a few hundred bytes per token ever used.
    ///
    /// Relies on `ON DELETE CASCADE` from `probe_samples` to `probe_results`
    /// to avoid leaking orphaned sample rows; the implementation must ensure
    /// foreign key enforcement is actually turned on for this to work.
    async fn prune(&self, keep: Duration) -> Result<u64, StoreError>;

    /// Record one check-in for the token whose hash is `token_hash`: an
    /// upsert that sets `last_ok` (Ok) or `last_fail` and `fail_reason`
    /// (Fail) to `now`. `first_seen` is set to `now` only when the row is
    /// new. A Fail with `None` clears any older reason. Neither kind clears
    /// the other's time: the heartbeat metric compares the two.
    async fn record_checkin(
        &self,
        token_hash: &str,
        kind: CheckInKind,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError>;

    /// The check-ins recorded for `token_hash`, `None` when there is no row.
    async fn checkin(&self, token_hash: &str) -> Result<Option<CheckInRow>, StoreError>;

    /// Insert `{ first_seen: now }` for `token_hash` if it has no row, and
    /// return the stored `first_seen`, which a later call never moves.
    async fn note_first_seen(
        &self,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, StoreError>;

    /// Prove the store can read and write right now: one read on the read
    /// path, then a one-row heartbeat upsert on the write path. A read alone
    /// passes on a full disk or a read-only filesystem; the write does not.
    async fn ping(&self, now: DateTime<Utc>) -> Result<(), PingError>;

    /// Atomically migrate all stored rows keyed by `old` (probe history,
    /// current state, state changes, signals, analyst checkpoints, silences,
    /// diagnoses, diagnosis groups, and exporter scope references) to `new`.
    /// No-op when `old == new`.
    async fn rename_target(&self, old: &TargetId, new: &TargetId) -> Result<(), StoreError>;
}
