//! The diagnosis host: one task that diagnoses confirmed availability
//! outages and sends each group's one follow-up.
//!
//! Rationale:
//!
//! - **Off the alarm path.** The scheduler offers `Opened` and `Delivered`
//!   through `DiagnosisFeed::offer`, which never awaits: a full queue drops
//!   the event and counts it. Everything the host does is advisory, so a
//!   slow source, a stuck store or a buggy diagnoser can delay or lose a
//!   follow-up but never an alert.
//! - **Bounded and isolated.** Every source of one diagnosis runs in its
//!   own task under one deadline (5 s by default). A source that errors,
//!   panics or is not back in time becomes a `missing` line, and anything it
//!   would have said later is ignored (plan deviation 3). Each diagnoser
//!   runs in its own task under the same deadline, so a panic or a hang is
//!   `unknown`. All of these are logged as BEACON's own fault and never
//!   recorded as a target's state.
//! - **Once, after the alert.** A follow-up needs both a finished verdict
//!   and a delivered Down alert, which arrive in either order, so both
//!   paths call `try_follow_up`, and each reads the row after its own
//!   write: whichever finishes second sees both. The store's atomic
//!   `mark_followup_sent` makes "once" hold across that race and across
//!   restarts.
//! - **One stop, one question.** Incidents are grouped from the cause
//!   verifier's verdict: by the change event that explains them, or by
//!   target within the co-failure window, and only with the same cause
//!   (plan deviation 6). Grouping runs under one lock, so incidents
//!   diagnosed at once cannot open two groups for one stop. A group sends
//!   one follow-up; an incident joining a group already sent sends nothing.
//! - **Shared, both ways.** The spec's `shared` is kept beside the cause,
//!   whatever it is, so an `unknown` incident shared with other targets is
//!   still followed up. Of two targets down together, the one diagnosed
//!   first cannot see the other; under the grouping lock, the second links
//!   itself into the first's stored verdict (a later update), and the
//!   first is followed up then if it had not been.
//! - **Per notifier.** A follow-up reaches only the notifiers that accepted
//!   the incident's Down alert, are still configured, and have follow-ups
//!   on, each identified by `(name(), host())` (plan deviation 7). With none
//!   left the group is still marked sent: the incident shows the diagnosis.
//! - **Restarts.** A diagnosis still pending when the host starts was cut
//!   off by a restart and is finished as `unknown`, so none stays pending.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::mpsc::{self, error::TrySendError};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, warn};

use crate::cause::{CauseRules, CAUSE_VERIFIER_ID};
use crate::diagnosis::{
    Cause, ChangeEvent, CoFailure, EvidenceBundle, Fact, IncidentRef, ScopeItem, Verdict,
};
use crate::domain::{before, HealthState, Target, TargetId};
use crate::evidence::{Diagnoser, EvidenceSources, SourceContext, SourceError};
use crate::incidents::{incidents, IncidentKind};
use crate::notify::{followup, AlertEvent, AlertKind, FollowUp, NotifierSet};
use crate::store::{GroupChoice, Store, StoreError};

/// The evidence line of a diagnosis a restart cut off.
const INTERRUPTED: &str = "diagnosis interrupted by a restart";

/// What the scheduler tells the host.
// `Opened` carries the whole target, as the plan's interface has it. One
// event goes per outage, so the size difference costs nothing worth a box.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum DiagnosisEvent {
    /// A Down on an availability metric was recorded: diagnose it.
    Opened {
        incident: IncidentRef,
        /// The target as the probe task holds it: as configured when the
        /// task was spawned. A scope edit does not respawn the
        /// task, so this can be older than the published target; the host
        /// diagnoses with the published one of the same id when the list
        /// has it (`published`).
        target: Target,
        /// The opening Down's reason, as text.
        reason: Option<String>,
        /// The key was `Unknown` before this Down.
        opened_from_unknown: bool,
        /// When the Down was confirmed.
        detected_at: DateTime<Utc>,
    },
    /// The incident's Down alert reached these notifiers, as
    /// `(name(), host())`.
    Delivered {
        incident: IncidentRef,
        notifiers: Vec<(String, Option<String>)>,
        at: DateTime<Utc>,
    },
}

/// Hands events to the host without ever waiting on it.
#[derive(Clone)]
pub struct DiagnosisFeed {
    tx: mpsc::Sender<DiagnosisEvent>,
    dropped: Arc<AtomicU64>,
    /// When a drop was last logged, in epoch seconds (`i64::MIN`: never).
    last_warned: Arc<AtomicI64>,
}

impl DiagnosisFeed {
    /// A feed and the receiving end of its queue, which holds `queue`
    /// events (at least one). `DiagnosisHost::spawn` reads the receiver; a
    /// test can read it itself, or never, to stand in for a stalled host.
    pub fn channel(queue: usize) -> (Self, mpsc::Receiver<DiagnosisEvent>) {
        // `mpsc::channel` panics on zero capacity.
        let (tx, rx) = mpsc::channel(queue.max(1));
        let feed = Self {
            tx,
            dropped: Arc::new(AtomicU64::new(0)),
            last_warned: Arc::new(AtomicI64::new(i64::MIN)),
        };
        (feed, rx)
    }

    /// Queue `event` for the host. Never awaits: when the queue is full the
    /// event is dropped and counted, logged at most once a minute, because
    /// a probe must never wait on an advisory diagnosis.
    pub fn offer(&self, event: DiagnosisEvent) {
        match self.tx.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                let n = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                let now = Utc::now().timestamp();
                let last = self.last_warned.load(Ordering::Relaxed);
                if now.saturating_sub(last) >= 60
                    && self
                        .last_warned
                        .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                        .is_ok()
                {
                    warn!(
                        dropped = n,
                        "diagnosis queue full; dropping an incident's diagnosis event (BEACON's own problem, not a target's)"
                    );
                }
            }
            // The host is stopping; nothing will read this event.
            Err(TrySendError::Closed(_)) => {}
        }
    }

    /// How many events `offer` has dropped on a full queue. A test seam:
    /// the tests that fill or stall the queue read it. The operator learns
    /// of drops from `offer`'s warning (at most once a minute, with this
    /// count); `/metrics` does not carry it, as the plan names no metric
    /// for an advisory queue.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// How far back the host reads change events, and the span the incidents
/// API reads them over to list the ones behind a diagnosis. 7 days: long
/// enough to reach the start before a week-long run; a guest's own last start
/// comes from its facts anyway.
pub const LOOKBACK: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long to wait before one bounded re-check when Docker container facts
/// were written before the incident began (for example, the 30 s
/// `beacon-docker-facts.timer` has not run yet).
pub const STALE_DOCKER_RETRY: Duration = Duration::from_secs(35);

/// Tuning for the host.
#[derive(Debug, Clone)]
pub struct DiagnosisConfig {
    /// How long one diagnosis's sources, and each diagnoser, may take.
    pub deadline: Duration,
    /// How far back change events are read and kept as evidence. The
    /// incidents API lists an incident's change events over `LOOKBACK`, so
    /// the daemon runs the host with that value (`wiring`'s tests hold it).
    pub lookback: Duration,
    /// Events the host may hold before `offer` starts dropping.
    pub queue: usize,
    /// The cause rules' windows; the co-failure window also bounds grouping.
    pub rules: CauseRules,
    /// How long to wait before one bounded re-check when the cause verifier
    /// returns `unknown` and Docker container facts pre-date `started_at`.
    /// `None` disables the delayed re-check.
    pub stale_docker_retry: Option<Duration>,
}

impl Default for DiagnosisConfig {
    fn default() -> Self {
        Self {
            // 5 s (the spec's default): a local API or exporter answers in
            // well under a second, and a follow-up that waits longer is
            // worth less than one that goes with what there is.
            deadline: Duration::from_secs(5),
            lookback: LOOKBACK,
            // One event per outage and one per delivered Down alert: 256 is
            // far more than a whole site going down at once produces.
            queue: 256,
            rules: CauseRules::default(),
            stale_docker_retry: Some(STALE_DOCKER_RETRY),
        }
    }
}

/// Whether a `(plugin, metric)` pair is an availability check
/// (`Metric::is_availability`).
pub type IsAvailability = Arc<dyn Fn(&str, &str) -> bool + Send + Sync>;

/// What the host works with.
pub struct DiagnosisDeps {
    pub store: Arc<dyn Store>,
    /// The notifiers alerting uses right now; a follow-up snapshots it.
    pub notifiers: NotifierSet,
    pub sources: EvidenceSources,
    pub diagnosers: Vec<Arc<dyn Diagnoser>>,
    /// The configured targets, for exporter and name lookups, and for the
    /// outage's own target as published now (its scope saved since its
    /// task started). `reload` replaces the list on every save.
    pub targets: Arc<tokio::sync::RwLock<Vec<Target>>>,
    pub availability: IsAvailability,
}

/// The running host.
pub struct DiagnosisHost {
    handle: JoinHandle<()>,
    cancel: CancellationToken,
}

impl DiagnosisHost {
    /// Start the host and return the feed the scheduler offers through.
    ///
    /// Its token is a child of `parent`, so a process-wide shutdown stops
    /// it with everything else. Before it reads any event it finishes every
    /// diagnosis left pending as `unknown`.
    pub fn spawn(
        deps: DiagnosisDeps,
        config: DiagnosisConfig,
        parent: &CancellationToken,
    ) -> (Self, DiagnosisFeed) {
        let (feed, rx) = DiagnosisFeed::channel(config.queue);
        let cancel = parent.child_token();
        let shared = Arc::new(Shared {
            deps,
            config,
            grouping: tokio::sync::Mutex::new(()),
        });
        let handle = tokio::spawn(run_host(shared, rx, cancel.clone()));
        (Self { handle, cancel }, feed)
    }

    /// Stop the host and wait for it. Diagnoses still running are dropped;
    /// the next start finishes their rows as interrupted.
    pub async fn stop(self) {
        self.cancel.cancel();
        if let Err(e) = self.handle.await {
            error!(error = %e, "diagnosis host panicked while stopping");
        }
    }
}

/// Everything the host's tasks share.
struct Shared {
    deps: DiagnosisDeps,
    config: DiagnosisConfig,
    /// Held while one incident finds or opens its group.
    grouping: tokio::sync::Mutex<()>,
}

/// One diagnosis to run, after its rows were opened.
struct Work {
    incident: IncidentRef,
    target: Target,
    reason: Option<String>,
    opened_from_unknown: bool,
    detected_at: DateTime<Utc>,
    diagnosers: Vec<Arc<dyn Diagnoser>>,
}

async fn run_host(
    shared: Arc<Shared>,
    mut rx: mpsc::Receiver<DiagnosisEvent>,
    cancel: CancellationToken,
) {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        () = finish_interrupted(&shared) => {}
    }

    let mut tasks: JoinSet<()> = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            Some(done) = tasks.join_next(), if !tasks.is_empty() => {
                if let Err(e) = done {
                    if e.is_panic() {
                        error!(error = %e, "a diagnosis task panicked (BEACON's own fault)");
                    }
                }
            }
            event = rx.recv() => match event {
                Some(DiagnosisEvent::Opened {
                    incident,
                    target,
                    reason,
                    opened_from_unknown,
                    detected_at,
                }) => {
                    let diagnosers = open_rows(&shared, &incident, detected_at).await;
                    if !diagnosers.is_empty() {
                        let target = published(&shared, target).await;
                        let work = Work {
                            incident,
                            target,
                            reason,
                            opened_from_unknown,
                            detected_at,
                            diagnosers,
                        };
                        tasks.spawn(diagnose(Arc::clone(&shared), work, cancel.clone()));
                    }
                }
                Some(DiagnosisEvent::Delivered { incident, notifiers, at }) => {
                    // When the alert went is what a follow-up waits on, so
                    // a slow follow-up can be traced back to it.
                    debug!(key = %incident.key, delivered_at = %at, notifiers = notifiers.len(), "a Down alert was delivered");
                    if note_delivered(&shared, &incident, &notifiers).await {
                        tasks.spawn(try_follow_up(Arc::clone(&shared), incident));
                    }
                }
                // Every feed was dropped.
                None => break,
            },
        }
    }
    tasks.shutdown().await;
}

/// The target as published now, by id: a task is not respawned for a
/// scope edit, so the one it offers can be older. `offered`
/// when the list no longer has it.
async fn published(shared: &Shared, offered: Target) -> Target {
    shared
        .deps
        .targets
        .read()
        .await
        .iter()
        .find(|t| t.id == offered.id)
        .cloned()
        .unwrap_or(offered)
}

/// Note on each diagnoser's row which notifiers took the incident's Down
/// alert. True when any row was there to note it on.
async fn note_delivered(
    shared: &Shared,
    incident: &IncidentRef,
    notifiers: &[(String, Option<String>)],
) -> bool {
    let mut noted = false;
    for diagnoser in &shared.deps.diagnosers {
        match shared
            .deps
            .store
            .note_delivered(incident, diagnoser.id(), notifiers)
            .await
        {
            Ok(()) => noted = true,
            // Its Opened was dropped, or the metric opens none.
            Err(StoreError::NotFound(_)) => {
                debug!(key = %incident.key, diagnoser = diagnoser.id(), "delivered alert has no diagnosis");
            }
            Err(e) => error!(
                key = %incident.key,
                diagnoser = diagnoser.id(),
                error = %e,
                "could not note an alert's delivery for its diagnosis (BEACON's own fault)"
            ),
        }
    }
    noted
}

/// Finish every pending row as `unknown`: the process that opened it
/// stopped before it finished.
async fn finish_interrupted(shared: &Shared) {
    let store = &shared.deps.store;
    let pending = match store.pending_diagnoses().await {
        Ok(rows) => rows,
        Err(e) => {
            error!(error = %e, "could not read pending diagnoses (BEACON's own fault)");
            return;
        }
    };
    if pending.is_empty() {
        return;
    }
    info!(
        count = pending.len(),
        "finishing diagnoses a restart interrupted as unknown"
    );
    let verdict = unknown(vec![INTERRUPTED.to_string()]);
    for row in pending {
        if let Err(e) = store
            .finish_diagnosis(&row.incident, &row.diagnoser, &verdict)
            .await
        {
            error!(
                key = %row.incident.key,
                error = %e,
                "could not finish an interrupted diagnosis"
            );
        }
    }
}

/// Open a row for each diagnoser; the diagnosers whose row this call
/// created. None when every row already existed: a re-Down inside an open
/// incident, or the same incident offered twice.
async fn open_rows(
    shared: &Shared,
    incident: &IncidentRef,
    detected_at: DateTime<Utc>,
) -> Vec<Arc<dyn Diagnoser>> {
    let mut opened = Vec::new();
    for diagnoser in &shared.deps.diagnosers {
        match shared
            .deps
            .store
            .open_diagnosis(incident, diagnoser.id(), detected_at)
            .await
        {
            Ok(true) => opened.push(Arc::clone(diagnoser)),
            Ok(false) => {}
            Err(e) => error!(
                key = %incident.key,
                diagnoser = diagnoser.id(),
                error = %e,
                "could not open a diagnosis (BEACON's own fault)"
            ),
        }
    }
    opened
}

/// Gather, diagnose, store, group, then try the follow-up, and the
/// follow-up of any earlier incident this one was shared with.
async fn diagnose(shared: Arc<Shared>, mut work: Work, cancel: CancellationToken) {
    let store = &shared.deps.store;
    let incident = work.incident.clone();
    let mut base = build_bundle(&shared, &work).await;

    // Each diagnoser is given the verdicts of those before it, so a later
    // one (slice 19's) reads the cause verifier's.
    let mut retried = false;
    let mut linked;
    loop {
        let mut verdicts: Vec<(String, Verdict)> = Vec::new();
        let mut retry_stale_docker = false;
        linked = None;

        for diagnoser in &work.diagnosers {
            let mut bundle = base.clone();
            bundle.verdicts = verdicts.clone();
            let mut verdict = run_diagnoser(Arc::clone(diagnoser), Arc::new(bundle), &shared).await;
            // Groups and shared links come from the cause verifier's verdict
            // only.
            if diagnoser.id() == CAUSE_VERIFIER_ID {
                // When Docker facts pre-date `started_at`, a fast probe
                // interval likely confirmed Down before the 30 s
                // `beacon-docker-facts.timer` wrote the new container state.
                // Keep the row pending (off the alarm path) and perform one
                // bounded delayed re-check before finalizing `unknown`.
                if !retried
                    && verdict.cause == Cause::Unknown
                    && has_stale_docker_facts(&work.target, &base)
                {
                    if let Some(delay) = shared.config.stale_docker_retry {
                        debug!(
                            key = %incident.key,
                            delay_secs = delay.as_secs(),
                            "Docker facts pre-date incident start; scheduling one delayed re-check"
                        );
                        retried = true;
                        retry_stale_docker = true;
                        break;
                    }
                }
                match settle_verdict(&shared, &incident, &mut verdict).await {
                    Ok(others) => linked = Some(others),
                    Err(e) => error!(
                        key = %incident.key,
                        error = %e,
                        "could not store or group a diagnosis (BEACON's own fault)"
                    ),
                }
            } else if let Err(e) = store
                .finish_diagnosis(&incident, diagnoser.id(), &verdict)
                .await
            {
                error!(
                    key = %incident.key,
                    diagnoser = diagnoser.id(),
                    error = %e,
                    "could not store a diagnosis (BEACON's own fault)"
                );
            }
            verdicts.push((diagnoser.id().to_string(), verdict));
        }

        if !retry_stale_docker {
            break;
        }

        let delay = shared.config.stale_docker_retry.unwrap_or(Duration::ZERO);
        tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            () = tokio::time::sleep(delay) => {}
        }
        work.target = published(&shared, work.target).await;
        base = build_bundle(&shared, &work).await;
    }

    let Some(others) = linked else {
        return;
    };
    try_follow_up(Arc::clone(&shared), incident).await;
    // An earlier incident that had no follow-up yet (it was `unknown` on
    // its own) is now shared and gets one; one already sent is not resent.
    for other in others {
        try_follow_up(Arc::clone(&shared), other).await;
    }
}

/// True when `target`'s scope names at least one Docker container and
/// `bundle` carries a container fact for that scope written before the
/// incident began.
fn has_stale_docker_facts(target: &Target, bundle: &EvidenceBundle) -> bool {
    let has_docker_scope = target
        .scope
        .items
        .iter()
        .any(|item| matches!(item, ScopeItem::Container { .. }));
    if !has_docker_scope {
        return false;
    }
    bundle.facts.iter().any(|fact| {
        matches!(
            fact,
            Fact::Container {
                scope,
                written_at,
                ..
            } if bundle.scope.iter().any(|s| s == scope)
                && *written_at < bundle.incident.started_at
        )
    })
}

/// Store the cause verifier's verdict and group it, linking it both ways
/// with the other targets' diagnosed incidents within the co-failure
/// window. The verdict's co-failures come from the state changes stored
/// when it was gathered, which miss a target whose Down was recorded
/// later; and an incident diagnosed first never sees one diagnosed after
/// it. So under the grouping lock, this verdict gains every other target
/// with a diagnosis row in the window, and each such row already finished
/// gains this target (the spec's later update). Whichever of two
/// incidents finishes second links both. Returns the incidents whose
/// stored verdict this call changed.
async fn settle_verdict(
    shared: &Shared,
    incident: &IncidentRef,
    verdict: &mut Verdict,
) -> Result<Vec<IncidentRef>, StoreError> {
    let store = &shared.deps.store;
    let window = shared.config.rules.co_failure_window;
    let latest = chrono::Duration::from_std(window)
        .ok()
        .and_then(|w| incident.started_at.checked_add_signed(w))
        .unwrap_or(DateTime::<Utc>::MAX_UTC);
    let _held = shared.grouping.lock().await;

    let rows = match store
        .diagnoses_since(before(incident.started_at, window))
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            error!(key = %incident.key, error = %e, "could not read diagnoses for co-failures (BEACON's own fault)");
            Vec::new()
        }
    };
    let names = shared.deps.targets.read().await.clone();
    let mut linked = Vec::new();
    for row in rows {
        let key = &row.incident.key;
        if row.diagnoser != CAUSE_VERIFIER_ID
            || key.target == incident.key.target
            || row.incident.started_at > latest
            || !(shared.deps.availability)(&key.plugin, &key.metric)
        {
            continue;
        }
        if !verdict.shared_with.iter().any(|c| c.target == key.target) {
            verdict.shared_with.push(CoFailure {
                target_name: name_of(&names, &key.target),
                target: key.target.clone(),
                started_at: row.incident.started_at,
            });
        }
        // A row still pending links itself when it finishes.
        let Some(mut other) = row.verdict.filter(|_| !row.pending) else {
            continue;
        };
        if other
            .shared_with
            .iter()
            .any(|c| c.target == incident.key.target)
        {
            continue;
        }
        other.shared_with.push(CoFailure {
            target_name: name_of(&names, &incident.key.target),
            target: incident.key.target.clone(),
            started_at: incident.started_at,
        });
        other.shared_with.sort_by_key(|c| c.started_at);
        match store
            .finish_diagnosis(&row.incident, CAUSE_VERIFIER_ID, &other)
            .await
        {
            Ok(()) => linked.push(row.incident),
            Err(e) => error!(
                key = %row.incident.key,
                error = %e,
                "could not add a co-failure to an earlier diagnosis (BEACON's own fault)"
            ),
        }
    }
    verdict.shared_with.sort_by_key(|c| c.started_at);

    store
        .finish_diagnosis(incident, CAUSE_VERIFIER_ID, verdict)
        .await?;
    assign_group(shared, incident, verdict).await?;
    Ok(linked)
}

/// Everything the diagnosers are given about one incident.
async fn build_bundle(shared: &Shared, work: &Work) -> EvidenceBundle {
    let store = &shared.deps.store;
    let incident = &work.incident;
    let started = incident.started_at;
    let since = before(started, shared.config.lookback);
    let co_since = before(started, shared.config.rules.co_failure_window);
    let mut missing = Vec::new();

    let (fresh, facts) = gather(shared, &work.target, since, &mut missing).await;
    if !fresh.is_empty() {
        if let Err(e) = store.record_change_events(&fresh).await {
            error!(error = %e, "could not store change events (BEACON's own fault)");
            missing.push(format!(
                "store: the change events read could not be stored ({e})"
            ));
        }
    }

    // A source reads back to the scope's last start, which can be older
    // than the lookback (a guest BEACON meets already off: the CRM, shut
    // down nine days before the proof instance first saw it). What the
    // sources returned is this incident's history, so the store is read
    // from the earliest of it; the rules decide what is close enough.
    let read_from = fresh
        .iter()
        .map(|e| e.at)
        .min()
        .map_or(since, |earliest| earliest.min(since));

    let scope = work.target.scope.keys();
    let changes = if work.target.scope.is_empty() {
        Vec::new()
    } else {
        match store
            .change_events_in(&scope, read_from, work.detected_at)
            .await
        {
            Ok(events) => events,
            Err(e) => {
                error!(error = %e, "could not read change events (BEACON's own fault)");
                missing.push(format!("store: the change events could not be read ({e})"));
                Vec::new()
            }
        }
    };

    let co_failures = co_failures(shared, incident, co_since, work.detected_at).await;

    let target_silences = match store
        .target_silences(&incident.key.target, since, work.detected_at)
        .await
    {
        Ok(silences) => silences,
        Err(e) => {
            error!(error = %e, "could not read the target's silences (BEACON's own fault)");
            missing.push(format!(
                "store: the target's silences could not be read ({e})"
            ));
            Vec::new()
        }
    };

    EvidenceBundle {
        incident: incident.clone(),
        target_name: work.target.name.clone(),
        reason: work.reason.clone(),
        opened_from_unknown: work.opened_from_unknown,
        detected_at: work.detected_at,
        scope,
        changes,
        facts,
        co_failures,
        target_silences,
        missing,
        verdicts: Vec::new(),
    }
}

/// What one source task brought back.
enum SourceAnswer {
    Changes(Vec<ChangeEvent>),
    Facts(Vec<Fact>),
}

/// Ask every covering source about every scope item, in parallel, under
/// one deadline. A source that errors, panics or is late adds a `missing`
/// line; what it would have said after the deadline is ignored.
async fn gather(
    shared: &Shared,
    target: &Target,
    since: DateTime<Utc>,
    missing: &mut Vec<String>,
) -> (Vec<ChangeEvent>, Vec<Fact>) {
    let sources = &shared.deps.sources;
    let now = Utc::now();
    let targets = shared.deps.targets.read().await.clone();
    let mut set: JoinSet<Result<SourceAnswer, SourceError>> = JoinSet::new();
    // (task, source id, scope key), in the order they were started.
    let mut running: Vec<(tokio::task::Id, String, String)> = Vec::new();

    for item in &target.scope.items {
        let key = item.key();
        let exporter = exporter_of(item, &targets);
        let mut covered = false;
        for source in sources.changes.iter().filter(|s| s.covers(item)) {
            covered = true;
            let (source, item, exporter) = (Arc::clone(source), item.clone(), exporter.clone());
            let id = source.id().to_string();
            let handle = set.spawn(async move {
                let ctx = SourceContext {
                    exporter: exporter.as_ref(),
                    now,
                };
                source
                    .change_events(&item, &ctx, since)
                    .await
                    .map(SourceAnswer::Changes)
            });
            running.push((handle.id(), id, key.clone()));
        }
        for source in sources.facts.iter().filter(|s| s.covers(item)) {
            covered = true;
            let (source, item, exporter) = (Arc::clone(source), item.clone(), exporter.clone());
            let id = source.id().to_string();
            let handle = set.spawn(async move {
                let ctx = SourceContext {
                    exporter: exporter.as_ref(),
                    now,
                };
                source.facts(&item, &ctx).await.map(SourceAnswer::Facts)
            });
            running.push((handle.id(), id, key.clone()));
        }
        if !covered {
            missing.push(format!("{key}: no evidence source covers it"));
        }
    }

    let mut events = Vec::new();
    let mut facts = Vec::new();
    let deadline = tokio::time::Instant::now() + shared.config.deadline;
    let mut note = |line: String| {
        if !missing.contains(&line) {
            missing.push(line);
        }
    };
    loop {
        let next = match tokio::time::timeout_at(deadline, set.join_next_with_id()).await {
            Ok(Some(next)) => next,
            Ok(None) | Err(_) => break,
        };
        let (id, outcome) = match next {
            Ok((id, answer)) => (id, Ok(answer)),
            Err(e) => (e.id(), Err(e)),
        };
        let Some(pos) = running.iter().position(|(task, _, _)| *task == id) else {
            continue;
        };
        let (_, source, key) = running.remove(pos);
        match outcome {
            Ok(Ok(SourceAnswer::Changes(mut got))) => events.append(&mut got),
            Ok(Ok(SourceAnswer::Facts(mut got))) => facts.append(&mut got),
            Ok(Err(e)) => {
                warn!(
                    source = %source,
                    scope = %key,
                    error = %e,
                    "an evidence source could not answer; evidence omitted"
                );
                note(format!("{source}: could not read {key} ({e})"));
            }
            Err(e) => {
                error!(
                    source = %source,
                    scope = %key,
                    error = %e,
                    "an evidence source failed (BEACON's own fault)"
                );
                note(format!("{source}: failed while reading {key}"));
            }
        }
    }
    set.abort_all();
    for (_, source, key) in running {
        warn!(
            source = %source,
            scope = %key,
            "an evidence source missed the diagnosis deadline; evidence omitted"
        );
        note(format!(
            "{source}: no answer within {} for {key}",
            seconds(shared.config.deadline)
        ));
    }
    (events, facts)
}

/// The host target a unit's or container's `exporter` names, if any.
fn exporter_of(item: &ScopeItem, targets: &[Target]) -> Option<Target> {
    let exporter = match item {
        ScopeItem::Unit { exporter, .. } | ScopeItem::Container { exporter, .. } => exporter,
        ScopeItem::Guest { .. } | ScopeItem::Node { .. } => return None,
    };
    targets.iter().find(|t| t.id == *exporter).cloned()
}

/// Other targets' incidents on availability metrics open in
/// `[from, to]`, each with the start the incident fold gives it.
async fn co_failures(
    shared: &Shared,
    incident: &IncidentRef,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Vec<CoFailure> {
    let rows = match shared.deps.store.changes(from).await {
        Ok(rows) => rows,
        Err(e) => {
            error!(error = %e, "could not read state changes for co-failures (BEACON's own fault)");
            return Vec::new();
        }
    };
    let keys: BTreeSet<_> = rows
        .iter()
        .map(|row| &row.key)
        .filter(|key| {
            key.target != incident.key.target
                && (shared.deps.availability)(&key.plugin, &key.metric)
        })
        .cloned()
        .collect();
    let targets = shared.deps.targets.read().await;
    let mut found = Vec::new();
    for key in keys {
        for other in incidents(&key, &rows, None, from, to) {
            if other.kind == IncidentKind::Incident
                && other.started_at >= from
                && other.started_at <= to
            {
                found.push(CoFailure {
                    target_name: name_of(&targets, &key.target),
                    target: key.target.clone(),
                    started_at: other.started_at,
                });
            }
        }
    }
    found.sort_by_key(|c| c.started_at);
    found
}

/// One diagnoser's verdict, in its own task under the deadline. A panic or
/// a hang is `unknown`, logged as BEACON's own fault.
async fn run_diagnoser(
    diagnoser: Arc<dyn Diagnoser>,
    bundle: Arc<EvidenceBundle>,
    shared: &Shared,
) -> Verdict {
    let id = diagnoser.id().to_string();
    let deadline = shared.config.deadline;
    let mut task = tokio::spawn(async move { diagnoser.diagnose(&bundle).await });
    match tokio::time::timeout(deadline, &mut task).await {
        Ok(Ok(verdict)) => verdict,
        Ok(Err(e)) => {
            error!(
                diagnoser = %id,
                error = %e,
                "a diagnoser failed; the cause is unknown (BEACON's own fault)"
            );
            unknown(vec![format!(
                "{id}: the diagnoser failed, so the cause is unknown"
            )])
        }
        Err(_) => {
            task.abort();
            error!(
                diagnoser = %id,
                "a diagnoser missed the deadline; the cause is unknown (BEACON's own fault)"
            );
            unknown(vec![format!(
                "{id}: no verdict within {}, so the cause is unknown",
                seconds(deadline)
            )])
        }
    }
}

/// Put the incident in the group its verdict joins, or a new one. The
/// caller holds the grouping lock, so incidents diagnosed at once cannot
/// open two groups for one stop.
async fn assign_group(
    shared: &Shared,
    incident: &IncidentRef,
    verdict: &Verdict,
) -> Result<(), StoreError> {
    let store = &shared.deps.store;
    let since = before(incident.started_at, shared.config.rules.co_failure_window);
    let choice = match store
        .find_group(
            &incident.key.target,
            verdict.cause,
            verdict.explained_by,
            since,
        )
        .await?
    {
        Some(group) => GroupChoice::Join(group.id),
        None => GroupChoice::New {
            target: incident.key.target.clone(),
            cause: verdict.cause,
            explained_by: verdict.explained_by,
            opened_at: incident.started_at,
        },
    };
    store
        .assign_group(incident, CAUSE_VERIFIER_ID, choice)
        .await?;
    Ok(())
}

/// Send the incident's group its follow-up if everything is in: a
/// finished verdict that is not `unknown` or is shared, a delivered Down alert, a group,
/// and this call being the one that marks the group sent.
async fn try_follow_up(shared: Arc<Shared>, incident: IncidentRef) {
    if let Err(e) = follow_up(&shared, &incident).await {
        error!(key = %incident.key, error = %e, "could not send a follow-up (BEACON's own fault)");
    }
}

async fn follow_up(shared: &Shared, incident: &IncidentRef) -> Result<(), StoreError> {
    let store = &shared.deps.store;
    let Some(row) = store.diagnosis(incident, CAUSE_VERIFIER_ID).await? else {
        return Ok(());
    };
    let (Some(verdict), Some(group)) = (row.verdict.as_ref(), row.group) else {
        return Ok(());
    };
    // `unknown` alone says nothing the alert did not; `unknown` shared
    // with other targets still says what else is down.
    let says_something = verdict.cause != Cause::Unknown || !verdict.shared_with.is_empty();
    if row.pending || row.delivered_to.is_empty() || !says_something {
        return Ok(());
    }
    if !store.mark_followup_sent(group, Utc::now()).await? {
        return Ok(());
    }

    // The group is marked sent, so no later call can send it: from here a
    // failed read degrades the follow-up rather than losing it.
    let mut members = match store.group_members(group).await {
        Ok(members) => members,
        Err(e) => {
            warn!(key = %incident.key, error = %e, "could not read the follow-up's group; sending for this incident only");
            Vec::new()
        }
    };
    if members.is_empty() {
        members.push(incident.clone());
    }
    let target = shared
        .deps
        .targets
        .read()
        .await
        .iter()
        .find(|t| t.id == incident.key.target)
        .cloned();
    let recovered = match store.load_state(&incident.key).await {
        Ok(state) => state.state != HealthState::Down,
        Err(e) => {
            warn!(key = %incident.key, error = %e, "could not read whether the target recovered");
            false
        }
    };
    // By id, whatever its age: the event that explains a guest found
    // already off can be older than the lookback.
    let (actor, stopped_at) = match (verdict.explained_by, &target) {
        (Some(id), Some(_)) => match store.change_event(id).await {
            Ok(Some(e)) => (e.event.actor, Some(e.event.at)),
            Ok(None) => (None, None),
            Err(e) => {
                warn!(key = %incident.key, error = %e, "could not read the explaining change event; sending without its actor");
                (None, None)
            }
        },
        _ => (None, None),
    };
    let mut also_down: Vec<String> = Vec::new();
    for co in &verdict.shared_with {
        if !also_down.contains(&co.target_name) {
            also_down.push(co.target_name.clone());
        }
    }
    // The silence that declared the plan may have been ended early since
    // the verdict: the follow-up names its end as it stands now. The
    // silence is the one holding at the stop, as the verifier chose it.
    let planned_until = match (verdict.planned_until, stopped_at) {
        (Some(planned), Some(at)) => match store
            .target_silences(&incident.key.target, at, at + chrono::Duration::seconds(1))
            .await
        {
            Ok(silences) => Some(
                silences
                    .iter()
                    .filter(|s| s.target.is_some() && s.starts_at <= at)
                    .map(|s| s.ends_at)
                    .max()
                    .unwrap_or(planned),
            ),
            Err(e) => {
                warn!(key = %incident.key, error = %e, "could not re-read the planning silence; using its end as diagnosed");
                Some(planned)
            }
        },
        (planned, _) => planned,
    };
    let f = FollowUp {
        incidents: members,
        cause: verdict.cause,
        evidence: verdict.evidence.clone(),
        also_down,
        recovered,
        actor,
        stopped_at,
        planned_until,
        ask: verdict.cause == Cause::CleanStop,
    };
    let target_name = target
        .as_ref()
        .map_or_else(|| incident.key.target.0.clone(), |t| t.name.clone());
    let event = AlertEvent {
        headline: followup::headline(&target_name, &f),
        target_name,
        target_address: target
            .as_ref()
            .map(|t| t.address.display())
            .unwrap_or_default(),
        plugin: incident.key.plugin.clone(),
        metric: incident.key.metric.clone(),
        kind: AlertKind::FollowUp(f),
        samples: Vec::new(),
        outage: None,
        incident: Some(incident.clone()),
    };

    let notifiers = shared.deps.notifiers.snapshot();
    let mut sent = 0;
    for notifier in notifiers.iter() {
        let id = (notifier.name().to_string(), notifier.host());
        if !notifier.follow_ups() || !row.delivered_to.contains(&id) {
            continue;
        }
        sent += 1;
        // Advisory: logged, never retried.
        if let Err(e) = notifier.send(&event).await {
            warn!(notifier = notifier.name(), error = %e, "follow-up delivery failed; not retried");
        }
    }
    if sent == 0 {
        debug!(
            key = %incident.key,
            "follow-up marked sent; no notifier that took the alert has follow-ups on"
        );
    }
    Ok(())
}

/// An `unknown` verdict with these lines and nothing else.
fn unknown(evidence: Vec<String>) -> Verdict {
    Verdict {
        cause: Cause::Unknown,
        evidence,
        explained_by: None,
        shared_with: Vec::new(),
        planned_until: None,
    }
}

fn name_of(targets: &[Target], id: &TargetId) -> String {
    targets
        .iter()
        .find(|t| t.id == *id)
        .map_or_else(|| id.0.clone(), |t| t.name.clone())
}

/// "5 s", or "200 ms" for a deadline under a whole second.
fn seconds(d: Duration) -> String {
    if d.subsec_millis() == 0 && d.as_secs() > 0 {
        format!("{} s", d.as_secs())
    } else {
        format!("{} ms", d.as_millis())
    }
}
