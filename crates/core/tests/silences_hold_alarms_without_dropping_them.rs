//! A silence holds alarms while it runs and lets them go once it ends; it
//! never drops an outage the customer would otherwise be told about.
//!
//! Rationale (row 5.4): planned maintenance should not page anyone, but an
//! outage that is still going on when the silence ends must page at once,
//! and news that an announced outage is over is never withheld.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use beacon_core::diagnosis::{
    AnswerRecord, Cause, ChangeEvent, IncidentRef, StoredChangeEvent, Verdict,
};
use beacon_core::domain::{
    DownReason, HealthState, Outcome, ProbeResult, RecordedChange, Signal, Target, TargetId,
    TargetKey, TargetState,
};
use beacon_core::notify::{AlertKind, Notifier};
use beacon_core::plugin::{Checkpoint, Metric};
use beacon_core::scheduler::probe_once;
use beacon_core::state::FaultChange;
use beacon_core::store::{
    ChangeRow, CheckInKind, CheckInRow, DiagnosisRow, GroupChoice, GroupRow, HistoryRow,
    NewSilence, PingError, SeriesPoint, SignalRow, Silence, StatusRow, Store, StoreError,
    UptimeRow,
};
use beacon_core::testing::{sample_target, FakeStore, RecordingNotifier, ScriptedMetric};

fn down() -> Outcome {
    Outcome::Down {
        reason: DownReason::ConnectRefused,
    }
}

fn up() -> Outcome {
    Outcome::Up { status: 200 }
}

fn unmeasured() -> Outcome {
    Outcome::Unmeasured {
        reason: "could not load the platform trust store".into(),
    }
}

/// One target (`sample_target`: "api", failure 3, recovery 2, degraded 2)
/// probed through `probe_once` against a `FakeStore`, delivering to a
/// `RecordingNotifier`.
struct Rig {
    target: Target,
    key: TargetKey,
    metric: Arc<dyn Metric>,
    fake: Arc<FakeStore>,
    store: Arc<dyn Store>,
    notifier: Arc<RecordingNotifier>,
}

impl Rig {
    fn new(script: Vec<Outcome>) -> Self {
        let fake = Arc::new(FakeStore::new());
        Self::over(script, fake.clone(), fake)
    }

    fn over(script: Vec<Outcome>, fake: Arc<FakeStore>, store: Arc<dyn Store>) -> Self {
        let target = sample_target();
        let key = TargetKey::new(target.id.clone(), "web-vitals", "uptime");
        Self {
            target,
            key,
            metric: Arc::new(ScriptedMetric::new(script)),
            fake,
            store,
            notifier: Arc::new(RecordingNotifier::new()),
        }
    }

    async fn probe(&self, times: usize) {
        let notifiers: Vec<Arc<dyn Notifier>> = vec![self.notifier.clone()];
        for _ in 0..times {
            probe_once(
                &self.key,
                &self.target,
                &self.metric,
                &self.store,
                &notifiers,
                None,
                None,
            )
            .await;
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn sent(&self) -> Vec<AlertKind> {
        self.notifier
            .sent()
            .into_iter()
            .map(|event| event.kind)
            .collect()
    }

    async fn state(&self) -> TargetState {
        self.fake.load_state(&self.key).await.unwrap()
    }

    /// A silence on `target` (`None`: every target) from now for an hour.
    async fn silence_for_an_hour(&self, target: Option<TargetId>) -> Silence {
        let now = Utc::now();
        self.fake
            .add_silence(&NewSilence {
                target,
                starts_at: now,
                ends_at: now + chrono::Duration::hours(1),
                reason: Some("maintenance".into()),
                created_at: now,
            })
            .await
            .unwrap()
    }

    /// A silence on this target ending about 250 ms from now.
    ///
    /// The store keeps whole seconds, so the end must be a whole second: this
    /// waits until the next whole second at least 250 ms away is 250 ms off,
    /// then silences from now until it.
    async fn silence_ending_soon(&self) -> Silence {
        let lead = chrono::Duration::milliseconds(250);
        let now = Utc::now();
        let mut end = DateTime::from_timestamp(now.timestamp() + 1, 0).unwrap();
        if end - now < lead {
            end += chrono::Duration::seconds(1);
        }
        if let Ok(wait) = (end - lead - now).to_std() {
            tokio::time::sleep(wait).await;
        }
        let now = Utc::now();
        let silence = self
            .fake
            .add_silence(&NewSilence {
                target: Some(self.target.id.clone()),
                starts_at: now,
                ends_at: end,
                reason: None,
                created_at: now,
            })
            .await
            .unwrap();
        assert!(
            self.fake
                .active_silence(&self.target.id, Utc::now())
                .await
                .unwrap()
                .is_some(),
            "the silence is running"
        );
        silence
    }
}

/// Sleep until 100 ms after `silence` ends.
async fn outlive(silence: &Silence) {
    let past = silence.ends_at + chrono::Duration::milliseconds(100);
    if let Ok(wait) = (past - Utc::now()).to_std() {
        tokio::time::sleep(wait).await;
    }
}

fn is_down_alarm(kind: &AlertKind) -> bool {
    matches!(kind, AlertKind::StateChange(c) if c.to == HealthState::Down)
}

#[tokio::test]
async fn an_alarm_inside_a_silence_is_not_sent() {
    let rig = Rig::new(vec![down()]);
    rig.silence_for_an_hour(Some(rig.target.id.clone())).await;

    rig.probe(3).await;

    assert!(
        rig.sent().is_empty(),
        "a confirmed outage inside a silence: {:?}",
        rig.sent()
    );
    let state = rig.state().await;
    assert_eq!(
        state.state,
        HealthState::Down,
        "the outage is still confirmed"
    );
    assert_eq!(
        state.last_alarm_attempt_at, None,
        "a held alarm records no attempt, so nothing paces it once the silence ends"
    );
    assert_eq!(state.last_alert_at, None);
}

#[tokio::test]
async fn an_alarm_held_by_a_silence_goes_out_after_it_ends() {
    let rig = Rig::new(vec![down()]);
    let silence = rig.silence_ending_soon().await;

    rig.probe(3).await;
    assert!(
        rig.sent().is_empty(),
        "held while the silence runs: {:?}",
        rig.sent()
    );

    outlive(&silence).await;
    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(
        sent.len(),
        1,
        "exactly one alarm, on the first probe after: {sent:?}"
    );
    assert!(is_down_alarm(&sent[0]), "{sent:?}");
    assert!(
        rig.state().await.last_alert_at.is_some(),
        "and it is recorded as delivered"
    );
}

#[tokio::test]
async fn a_silence_on_every_target_holds_this_one() {
    let rig = Rig::new(vec![down()]);
    rig.silence_for_an_hour(None).await;

    rig.probe(3).await;

    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
}

#[tokio::test]
async fn a_recovery_of_an_announced_outage_is_sent_inside_a_silence() {
    let rig = Rig::new(vec![down(), down(), down(), up()]);
    rig.probe(3).await;
    assert_eq!(rig.sent().len(), 1, "the outage was announced");

    rig.silence_for_an_hour(Some(rig.target.id.clone())).await;
    rig.probe(2).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        matches!(&sent[1], AlertKind::StateChange(c)
            if c.from == HealthState::Down && c.to == HealthState::Up),
        "the recovery goes out: {sent:?}"
    );
}

#[tokio::test]
async fn a_recovery_of_an_unannounced_outage_is_dropped_inside_a_silence() {
    let rig = Rig::new(vec![down(), down(), down(), up()]);
    rig.silence_for_an_hour(Some(rig.target.id.clone())).await;

    rig.probe(5).await;

    assert_eq!(rig.state().await.state, HealthState::Up, "it did recover");
    assert!(
        rig.sent().is_empty(),
        "news that an outage nobody heard of is over is noise: {:?}",
        rig.sent()
    );
}

#[tokio::test]
async fn a_fault_opening_is_held_and_sent_after() {
    let rig = Rig::new(vec![unmeasured()]);
    let silence = rig.silence_ending_soon().await;

    rig.probe(3).await;
    assert!(
        rig.state().await.fault_since.is_some(),
        "the fault opened inside the silence"
    );
    assert!(
        rig.sent().is_empty(),
        "its announcement is held: {:?}",
        rig.sent()
    );
    assert_eq!(rig.state().await.last_fault_attempt_at, None);

    outlive(&silence).await;
    rig.probe(1).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        matches!(&sent[0], AlertKind::BeaconFault(FaultChange::Opened { .. })),
        "the opening goes out once the silence ends: {sent:?}"
    );
}

#[tokio::test]
async fn a_silence_for_another_target_holds_nothing_here() {
    let rig = Rig::new(vec![down()]);
    rig.silence_for_an_hour(Some(TargetId("other".into())))
        .await;

    rig.probe(3).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_down_alarm(&sent[0]));
}

#[tokio::test]
async fn a_degraded_change_inside_a_silence_is_not_sent() {
    let rig = Rig::new(vec![
        up(),
        up(),
        Outcome::Degraded {
            status: 200,
            reason: None,
        },
    ]);
    rig.silence_for_an_hour(Some(rig.target.id.clone())).await;

    rig.probe(4).await;

    assert_eq!(
        rig.state().await.state,
        HealthState::Degraded,
        "Up then Degraded were confirmed"
    );
    assert!(rig.sent().is_empty(), "{:?}", rig.sent());
}

/// A `FakeStore` whose silence lookup always fails.
struct SilenceLookupFails(Arc<FakeStore>);

#[async_trait]
impl Store for SilenceLookupFails {
    async fn record(&self, result: &ProbeResult) -> Result<i64, StoreError> {
        self.0.record(result).await
    }
    async fn load_state(&self, key: &TargetKey) -> Result<TargetState, StoreError> {
        self.0.load_state(key).await
    }
    async fn save_state(&self, key: &TargetKey, state: &TargetState) -> Result<(), StoreError> {
        self.0.save_state(key, state).await
    }
    async fn status(&self) -> Result<Vec<StatusRow>, StoreError> {
        self.0.status().await
    }
    async fn history(
        &self,
        key: &TargetKey,
        limit: i64,
        before: Option<DateTime<Utc>>,
    ) -> Result<Vec<HistoryRow>, StoreError> {
        self.0.history(key, limit, before).await
    }
    async fn series(
        &self,
        key: &TargetKey,
        sample: &str,
        since: DateTime<Utc>,
        bucket_secs: i64,
    ) -> Result<Vec<SeriesPoint>, StoreError> {
        self.0.series(key, sample, since, bucket_secs).await
    }
    async fn uptime(&self, now: DateTime<Utc>) -> Result<Vec<UptimeRow>, StoreError> {
        self.0.uptime(now).await
    }
    async fn latest_down_reason(&self, key: &TargetKey) -> Result<Option<DownReason>, StoreError> {
        self.0.latest_down_reason(key).await
    }
    async fn open_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        detected_at: DateTime<Utc>,
    ) -> Result<bool, StoreError> {
        self.0
            .open_diagnosis(incident, diagnoser, detected_at)
            .await
    }
    async fn finish_diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        verdict: &Verdict,
    ) -> Result<(), StoreError> {
        self.0.finish_diagnosis(incident, diagnoser, verdict).await
    }
    async fn diagnosis(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
    ) -> Result<Option<DiagnosisRow>, StoreError> {
        self.0.diagnosis(incident, diagnoser).await
    }
    async fn diagnoses_since(&self, from: DateTime<Utc>) -> Result<Vec<DiagnosisRow>, StoreError> {
        self.0.diagnoses_since(from).await
    }
    async fn pending_diagnoses(&self) -> Result<Vec<DiagnosisRow>, StoreError> {
        self.0.pending_diagnoses().await
    }
    async fn note_delivered(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        notifiers: &[(String, Option<String>)],
    ) -> Result<(), StoreError> {
        self.0.note_delivered(incident, diagnoser, notifiers).await
    }
    async fn find_group(
        &self,
        target: &TargetId,
        cause: Cause,
        explained_by: Option<i64>,
        opened_since: DateTime<Utc>,
    ) -> Result<Option<GroupRow>, StoreError> {
        self.0
            .find_group(target, cause, explained_by, opened_since)
            .await
    }
    async fn assign_group(
        &self,
        incident: &IncidentRef,
        diagnoser: &str,
        choice: GroupChoice,
    ) -> Result<GroupRow, StoreError> {
        self.0.assign_group(incident, diagnoser, choice).await
    }
    async fn group(&self, id: i64) -> Result<Option<GroupRow>, StoreError> {
        self.0.group(id).await
    }
    async fn group_members(&self, id: i64) -> Result<Vec<IncidentRef>, StoreError> {
        self.0.group_members(id).await
    }
    async fn mark_followup_sent(&self, id: i64, at: DateTime<Utc>) -> Result<bool, StoreError> {
        self.0.mark_followup_sent(id, at).await
    }
    async fn answer_group(&self, id: i64, answer: &AnswerRecord) -> Result<(), StoreError> {
        self.0.answer_group(id, answer).await
    }
    async fn record_signal(
        &self,
        target: &TargetId,
        plugin_id: &str,
        signal: &Signal,
        at: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.0.record_signal(target, plugin_id, signal, at).await
    }
    async fn signals(&self, id: &TargetId, limit: i64) -> Result<Vec<SignalRow>, StoreError> {
        self.0.signals(id, limit).await
    }
    async fn recent_signals(
        &self,
        targets: &[TargetId],
        limit: i64,
    ) -> Result<Vec<SignalRow>, StoreError> {
        self.0.recent_signals(targets, limit).await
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
        self.0
            .save_analyst_state(target, plugin_id, analyst_id, checkpoint, steps, at)
            .await
    }
    async fn load_analyst_state(
        &self,
        target: &TargetId,
        plugin_id: &str,
        analyst_id: &str,
    ) -> Result<Option<Checkpoint>, StoreError> {
        self.0
            .load_analyst_state(target, plugin_id, analyst_id)
            .await
    }
    async fn add_silence(&self, silence: &NewSilence) -> Result<Silence, StoreError> {
        self.0.add_silence(silence).await
    }
    async fn silences(&self, now: DateTime<Utc>) -> Result<Vec<Silence>, StoreError> {
        self.0.silences(now).await
    }
    async fn end_silence(&self, id: i64, now: DateTime<Utc>) -> Result<(), StoreError> {
        self.0.end_silence(id, now).await
    }
    async fn active_silence(
        &self,
        _target: &TargetId,
        _at: DateTime<Utc>,
    ) -> Result<Option<Silence>, StoreError> {
        Err(StoreError::Query(
            "silences".into(),
            "database is locked".into(),
        ))
    }
    async fn record_change(
        &self,
        key: &TargetKey,
        change: &RecordedChange,
    ) -> Result<(), StoreError> {
        self.0.record_change(key, change).await
    }
    async fn changes(&self, since: DateTime<Utc>) -> Result<Vec<ChangeRow>, StoreError> {
        self.0.changes(since).await
    }
    async fn key_changes(
        &self,
        key: &TargetKey,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeRow>, StoreError> {
        self.0.key_changes(key, since).await
    }
    async fn record_change_events(&self, events: &[ChangeEvent]) -> Result<(), StoreError> {
        self.0.record_change_events(events).await
    }
    async fn change_events_in(
        &self,
        scopes: &[String],
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<StoredChangeEvent>, StoreError> {
        self.0.change_events_in(scopes, from, to).await
    }
    async fn change_event(&self, id: i64) -> Result<Option<StoredChangeEvent>, StoreError> {
        self.0.change_event(id).await
    }
    async fn target_silences(
        &self,
        target: &TargetId,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
    ) -> Result<Vec<Silence>, StoreError> {
        self.0.target_silences(target, from, to).await
    }
    async fn oldest_kept_probe(&self) -> Result<Option<DateTime<Utc>>, StoreError> {
        self.0.oldest_kept_probe().await
    }
    async fn prune(&self, keep: Duration) -> Result<u64, StoreError> {
        self.0.prune(keep).await
    }
    async fn record_checkin(
        &self,
        token_hash: &str,
        kind: CheckInKind,
        reason: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), StoreError> {
        self.0.record_checkin(token_hash, kind, reason, now).await
    }
    async fn checkin(&self, token_hash: &str) -> Result<Option<CheckInRow>, StoreError> {
        self.0.checkin(token_hash).await
    }
    async fn note_first_seen(
        &self,
        token_hash: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, StoreError> {
        self.0.note_first_seen(token_hash, now).await
    }
    async fn ping(&self, now: DateTime<Utc>) -> Result<(), PingError> {
        self.0.ping(now).await
    }
    async fn rename_target(&self, old: &TargetId, new: &TargetId) -> Result<(), StoreError> {
        self.0.rename_target(old, new).await
    }
}

/// Positive control: sending an alarm beats holding it on a lookup that
/// cannot say whether a silence is running.
#[tokio::test]
async fn a_failed_silence_lookup_sends_the_alarm() {
    let fake = Arc::new(FakeStore::new());
    let store: Arc<dyn Store> = Arc::new(SilenceLookupFails(fake.clone()));
    let rig = Rig::over(vec![down()], fake, store);
    rig.silence_for_an_hour(Some(rig.target.id.clone())).await;

    rig.probe(3).await;

    let sent = rig.sent();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(is_down_alarm(&sent[0]));
}
