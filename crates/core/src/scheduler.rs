//! Per-target probe loop.
//!
//! Rationale: each target owns its task and its own interval, so a slow probe
//! cannot delay another target's schedule. Cancellation is passed *in* rather
//! than satisfied by moving ownership away — an earlier SAIREN daemon declared
//! a `shutdown()` hook that became unreachable for exactly that reason.
//!
//! ## Analysts run in a separate branch from state
//!
//! Analysts run in their target's `AnalystHost`, not here. `probe_once`
//! offers each result to the host through an `AnalystFeed` *after* the
//! probe is recorded, and the offer never awaits: a full queue drops the
//! result, so a probe never waits for an analyst. The feed carries only the
//! `ProbeResult`; the host's `AnalystRunner::feed` narrows it to `&TargetId`,
//! an aligned sample vector and `dt` before it ever reaches
//! `Analyst::observe`. State evaluation (`evaluate`, `save_state`) happens
//! below in this same function, and alert delivery in `deliver_fault` and
//! `deliver_state_alert`, which it calls, through a completely separate set
//! of variables that analysts never touch. This separation — not just the
//! trait shape — is what keeps analysts advisory: a scheduler wired
//! carelessly could still hand an analyst a context object reaching into
//! state, and this module deliberately does not.
//!
//! ## Silences hold alarms; they never drop them
//!
//! A silence is checked only once an alert is about to go out, after the
//! change and cooldown decisions and before any attempt is recorded. A held
//! alarm (a Down alarm or its retry, an Up ↔ Degraded change, a fault
//! opening) therefore leaves no trace in state: nothing paces it, and the
//! retry path sends it on the first probe after the silence ends if the
//! target is still down or still unmeasured. A recovery from Down goes out
//! inside a silence only when the outage's alarm was delivered, since news
//! that an outage nobody heard of is over is noise; fault resolutions keep
//! their own rule. A silence lookup that fails counts as no silence, because
//! a sent alarm beats one held on a broken lookup.
//!
//! ## Reminders repeat an announced outage
//!
//! A Down alarm that was delivered but missed would otherwise be the last
//! word until the recovery. With `Target::remind_every` set,
//! `deliver_reminder` sends a reminder (`AlertKind::Reminder`) each time
//! that long has passed since the last notification about the outage: the
//! Down alarm's delivery, then each delivered reminder. It is decided on the
//! check's own probe, from the stored state alone, so a restart changes
//! nothing about what is due.
//!
//! It is reached only from the branch of `deliver_state_alert` that has
//! nothing else to do: no confirmed change, and no undelivered alarm to
//! retry. So a probe sends an alarm, a retried alarm or a reminder, never
//! two of them, and a reminder is never an outage's first news. Only a check
//! whose confirmed state is Down and whose alarm was delivered is reminded
//! about, and never on a probe that succeeded. While BEACON cannot measure
//! such a check its reminders continue, with the latest stored Down reason,
//! as the alarm's retry does. A silence holds a reminder and records
//! nothing, so it goes out on the first probe after the silence ends if it
//! is still due.
//!
//! A reminder writes `last_reminder_attempt_at` and `last_reminder_at` and
//! no other field. The alarm rules read `last_alert_at` and
//! `last_alarm_attempt_at`, which a reminder never moves, so the first
//! alarm, its retry, the cooldown and the recovery are what they are with
//! reminders off. The cooldown's one part in a reminder is to pace the retry
//! of one that reached no notifier.
//!
//! ## A recovery nobody received is owed
//!
//! A recovery from Down that no notifier accepted is stored on the check's
//! state as `TargetState::owed_recovery`, and `deliver_owed_recovery` sends
//! it again, with the back-off a failed Down alarm has (`retry_due`), until
//! it is delivered. It is void, with nothing written, once the check is Down
//! again or `outage_since` names another outage. It is decided in the
//! branch reminders are, with nothing to announce and no alarm to retry:
//! reminders for a check that is Down, an owed recovery for one that is not,
//! so a probe sends at most one of the two, and never beside a probe that
//! failed or while failures are counting. The late message is the recovery
//! it would have been, with the time the target recovered, not the time it
//! was sent.
//!
//! It writes `owed_recovery` (its attempt time, then nothing once
//! delivered) and no other field. In particular it does not move
//! `last_alert_at`: a late recovery must not make the next outage's alarm
//! wait out a cooldown it would not have waited had the recovery been lost.
//!
//! ## Changes are recorded, not announced
//!
//! Right after `save_state`, and before any delivery decision, `probe_once`
//! appends every confirmed health change and every BEACON fault edge to the
//! store's `state_changes` through `record_changes`. Incidents and the
//! timeline are folded from those rows, so they are facts, not alerts: a
//! change a silence holds, one out of Unknown that is never alerted, and one
//! whose alert fails to deliver are all recorded alike. A write that fails
//! is logged and changes nothing else, since a lost history row must never
//! cost an alarm.
//!
//! An outage is dated from its first failing probe to its first good one,
//! as its alerts already are, so a change to Down and a recovery from Down
//! are recorded at `streak_since`, the first probe of the run that confirmed
//! them. Recording them at the confirming probe would lag each edge by
//! (threshold - 1) x interval: the start of every outage would count as up
//! for (failure threshold - 1) x interval, and the start of every recovery
//! as down for (recovery threshold - 1) x interval. A back-dated change is
//! capped at the previous change (`since`), so recorded times never run
//! backwards for the incident fold. Every other change, and one whose run
//! start is unknown, keeps the confirming probe's time.
//!
//! ## Diagnosis is offered, never awaited
//!
//! When a probe records a change to Down on an availability metric
//! (`Metric::is_availability`), `probe_once` offers `DiagnosisEvent::Opened`
//! to the diagnosis host, and after a Down alert of that metric reaches at
//! least one notifier it offers `DiagnosisEvent::Delivered` with the
//! notifiers that took it. Both go through `DiagnosisFeed::offer`, which
//! never awaits and drops on a full queue, so the host can lose a follow-up
//! but never delay or change an alert. The trigger is the recorded change,
//! not the alert, so a Down the cooldown defers or a silence holds is still
//! diagnosed (plan deviation 5).
//!
//! Every Down alert, fresh or retried, names its incident (`incident`) the
//! way `/api/incidents` lists it: `open_incident_start` over the key's
//! recorded changes, read back from the store. `Opened` uses the same read,
//! so a re-Down inside an incident still open names the same incident and
//! the host opens no second diagnosis. A read that fails leaves the alert's
//! `incident` empty and the alert still goes; `Opened` then falls back to
//! the change's own time in whole seconds, as the store would keep it.

use std::sync::Arc;

use chrono::{DateTime, SubsecRound, Utc};
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::{error, info, warn};

use crate::analyst_host::AnalystFeed;
use crate::diagnosis::IncidentRef;
use crate::diagnosis_host::{DiagnosisEvent, DiagnosisFeed};
use crate::domain::{
    before, DownReason, HealthState, Outcome, ProbeResult, RecordedChange, Target, TargetKey,
    TargetState,
};
use crate::incidents::open_incident_start;
use crate::notify::{
    headline, AlertChange, AlertEvent, AlertFacts, AlertKind, Notifier, NotifierSet, Reminder,
};
use crate::plugin::{Measurement, Metric};
use crate::state::{evaluate, FaultChange, StateChange, Transition};
use crate::store::{Silence, Store};

/// Run one probe, persist it, offer it to the target's advisory analysts,
/// record any confirmed change or fault edge, offer a confirmed
/// availability outage to the diagnosis host, and deliver any resulting
/// alert.
///
/// The metric returns only a `Measurement`; this function stamps `key` (the
/// (target, plugin, metric) it was scheduled under) and the completion time
/// onto it to build the `ProbeResult`. Identity belongs to the scheduler, so
/// a metric cannot record under a key nothing reads.
///
/// Split out from the loop so the whole policy is testable without timers.
pub async fn probe_once(
    key: &TargetKey,
    target: &Target,
    metric: &Arc<dyn Metric>,
    store: &Arc<dyn Store>,
    notifiers: &[Arc<dyn Notifier>],
    analysts: Option<&AnalystFeed>,
    diagnosis: Option<&DiagnosisFeed>,
) {
    let Measurement {
        outcome,
        latency,
        samples,
    } = metric.probe(target).await;
    let result = ProbeResult {
        key: key.clone(),
        at: Utc::now(),
        outcome,
        latency,
        samples,
    };

    info!(
        target = %target.name,
        outcome = %result.outcome,
        latency_ms = result.latency.map(|d| d.as_millis() as u64),
        "probe complete"
    );

    if let Err(e) = store.record(&result).await {
        error!(target = %target.name, error = %e, "could not record probe result");
    }

    // Advisory branch: the target's analyst host sees this probe's samples.
    // `offer` never awaits, so a slow analyst cannot delay the state
    // evaluation below, and analysts can only ever emit `Signal`s through
    // their runner's own call to `Store::record_signal`. Nothing here can
    // reach or influence that evaluation.
    if let Some(feed) = analysts {
        feed.offer(&result);
    }

    let state = match store.load_state(&result.key).await {
        Ok(state) => state,
        Err(e) => {
            error!(target = %target.name, error = %e, "could not load state; skipping evaluation");
            return;
        }
    };

    let transition = evaluate(target, &state, &result);

    if let Err(e) = store.save_state(&result.key, &transition.next).await {
        error!(target = %target.name, error = %e, "could not save state");
    }

    record_changes(target, &state, &transition, &result, store).await;

    let incident = offer_opened(
        target,
        metric.as_ref(),
        &result,
        &state,
        &transition.next,
        store,
        diagnosis,
    )
    .await;

    let next = deliver_fault(
        target,
        &result,
        transition.fault,
        transition.next,
        store,
        notifiers,
    )
    .await;
    deliver_state_alert(
        target,
        metric.as_ref(),
        &result,
        &state,
        next,
        transition.alert,
        store,
        notifiers,
        incident,
    )
    .await;
}

/// This probe's part in diagnosis, handed from `offer_opened` to the alert.
struct IncidentContext<'a> {
    /// The feed to offer `Delivered` to: `None` unless the metric is an
    /// availability check and a feed was given.
    feed: Option<&'a DiagnosisFeed>,
    /// The open incident's start, when this probe already read it: `Some`
    /// of the read's answer, which is `None` when it failed or found none.
    start: Option<Option<DateTime<Utc>>>,
    /// The incident this probe offered as `Opened`, so its `Delivered`
    /// names the same one even when the read failed.
    opened: Option<IncidentRef>,
}

/// Offer `Opened` when this probe recorded a change to Down on an
/// availability metric. Never awaits the host: only the store is read.
async fn offer_opened<'a>(
    target: &Target,
    metric: &dyn Metric,
    result: &ProbeResult,
    prev: &TargetState,
    next: &TargetState,
    store: &Arc<dyn Store>,
    diagnosis: Option<&'a DiagnosisFeed>,
) -> IncidentContext<'a> {
    let feed = diagnosis.filter(|_| metric.is_availability());
    let mut context = IncidentContext {
        feed,
        start: None,
        opened: None,
    };
    let Some(feed) = feed else { return context };
    if next.state != HealthState::Down || prev.state == HealthState::Down {
        return context;
    }

    let start = incident_start(store, target, &result.key, next).await;
    context.start = Some(start);
    let incident = IncidentRef {
        key: result.key.clone(),
        started_at: start.unwrap_or_else(|| change_at(prev, next, result).trunc_subsecs(0)),
    };
    let reason = match &result.outcome {
        Outcome::Down { reason } => Some(reason.to_string()),
        _ => None,
    };
    feed.offer(DiagnosisEvent::Opened {
        incident: incident.clone(),
        target: target.clone(),
        reason,
        opened_from_unknown: prev.state == HealthState::Unknown,
        detected_at: result.at,
    });
    context.opened = Some(incident);
    context
}

/// When `key`'s open incident started, read back from its recorded changes
/// by the fold `/api/incidents` uses. `None`, logged, when the read fails or
/// finds no incident open (its change to Down was not written).
async fn incident_start(
    store: &Arc<dyn Store>,
    target: &Target,
    key: &TargetKey,
    next: &TargetState,
) -> Option<DateTime<Utc>> {
    // The rows reach back past the change into the current state; an
    // incident that went Down, Degraded and Down again opened before it.
    let since = before(next.since, std::time::Duration::from_secs(31 * 24 * 3600));
    match store.key_changes(key, since).await {
        Ok(rows) => {
            let start = open_incident_start(&rows);
            if start.is_none() {
                warn!(
                    target = %target.name,
                    key = %key,
                    "no open incident is recorded for this Down; its alert names none"
                );
            }
            start
        }
        Err(e) => {
            error!(
                target = %target.name,
                key = %key,
                error = %e,
                "could not read the incident this Down belongs to; its alert names none"
            );
            None
        }
    }
}

/// Record what this probe changed: a confirmed health change, then a BEACON
/// fault opening or resolving. Recorded whatever silences or delivery do
/// next; a failed write is logged and never stops the alarm path.
async fn record_changes(
    target: &Target,
    prev: &TargetState,
    transition: &Transition,
    result: &ProbeResult,
    store: &Arc<dyn Store>,
) {
    let mut changes = Vec::with_capacity(2);
    let to = transition.next.state;
    if to != prev.state {
        let reason = match &result.outcome {
            Outcome::Down { reason } if to == HealthState::Down => Some(reason.clone()),
            _ => None,
        };
        changes.push(RecordedChange::State {
            from: prev.state,
            to,
            reason,
            at: change_at(prev, &transition.next, result),
        });
    }
    match &transition.fault {
        Some(FaultChange::Opened { reason, since, .. }) => {
            changes.push(RecordedChange::FaultOpened {
                reason: reason.clone(),
                at: *since,
            });
        }
        Some(FaultChange::Resolved { at, .. }) => {
            changes.push(RecordedChange::FaultResolved { at: *at });
        }
        None => {}
    }
    for change in &changes {
        if let Err(e) = store.record_change(&result.key, change).await {
            error!(target = %target.name, error = %e, "could not record state change");
        }
    }
}

/// When a confirmed health change happened. A change to Down, or a recovery
/// from Down, happened at the first probe of its run (`streak_since`), but
/// never before the change it follows (`prev.since`). Anything else, or a
/// run with no recorded start, happened at the confirming probe.
fn change_at(prev: &TargetState, next: &TargetState, result: &ProbeResult) -> DateTime<Utc> {
    let outage_edge = next.state == HealthState::Down
        || (prev.state == HealthState::Down
            && matches!(next.state, HealthState::Up | HealthState::Degraded));
    match next.streak_since {
        Some(run_start) if outage_edge => run_start.max(prev.since),
        _ => result.at,
    }
}

/// Announce a BEACON fault opening or resolving, with the delivery rules state
/// alarms use: the attempt is recorded before delivery, the delivery only on
/// success, and an opening nobody received is retried at the cooldown's pace.
/// Returns the state as saved, so the state-alarm path builds on it.
async fn deliver_fault(
    target: &Target,
    result: &ProbeResult,
    fault: Option<FaultChange>,
    mut next: TargetState,
    store: &Arc<dyn Store>,
    notifiers: &[Arc<dyn Notifier>],
) -> TargetState {
    let change = match fault {
        // Reopening within the cooldown of the last delivered opening is not
        // announced now; the retry arm below picks it up once the cooldown
        // passes, so a flapping fault cannot storm the webhook.
        Some(FaultChange::Opened { .. })
            if within(next.last_fault_alert_at, result.at, target.alert_cooldown) =>
        {
            None
        }
        Some(opened @ FaultChange::Opened { .. }) => Some(opened),
        // Telling someone a fault they never heard about has resolved is noise.
        Some(FaultChange::Resolved { since, at }) => next
            .last_fault_alert_at
            .is_some_and(|delivered| delivered >= since)
            .then_some(FaultChange::Resolved { since, at }),
        None => match (next.fault_since, &result.outcome) {
            (Some(since), Outcome::Unmeasured { reason })
                if next
                    .last_fault_alert_at
                    .is_none_or(|delivered| delivered < since)
                    && !notifiers.is_empty()
                    && !within(next.last_fault_attempt_at, result.at, target.alert_cooldown) =>
            {
                Some(FaultChange::Opened {
                    reason: reason.clone(),
                    since,
                    at: result.at,
                    last_confirmed: next.state,
                })
            }
            _ => None,
        },
    };
    let Some(change) = change else { return next };

    let opening = matches!(change, FaultChange::Opened { .. });
    // A held opening records no attempt, so the retry arm above sends it on
    // the first unmeasured probe after the silence ends.
    if opening {
        if let Some(silence) = silence_for(store, target, result.at).await {
            held(target, result, &silence, "fault opening held by a silence");
            return next;
        }
        next.last_fault_attempt_at = Some(result.at);
        if let Err(e) = store.save_state(&result.key, &next).await {
            error!(target = %target.name, error = %e, "could not record fault alert attempt");
        }
    }

    let event = AlertEvent {
        target_name: target.name.clone(),
        target_address: target.address.display(),
        plugin: result.key.plugin.clone(),
        metric: result.key.metric.clone(),
        headline: headline::fault(&target.name, &result.key.metric, &change),
        kind: AlertKind::BeaconFault(change),
        samples: result.samples.clone(),
        outage: None,
        // Only a Down state alert names an incident; a fault is BEACON's own.
        incident: None,
    };
    if !deliver(&event, notifiers).await.is_empty() && opening {
        next.last_fault_alert_at = Some(result.at);
        if let Err(e) = store.save_state(&result.key, &next).await {
            error!(target = %target.name, error = %e, "could not record fault alert delivery");
        }
    }
    next
}

/// Announce a confirmed state change, or retry the current outage's
/// undelivered Down alarm, including while probes are unmeasured, on the
/// next probe and then at a gap growing to the cooldown. With neither to do,
/// hand the probe to `deliver_reminder` for a check that is Down, or to
/// `deliver_owed_recovery` for any other. `metric` writes the alert's
/// headline through `Metric::describe`, or leaves it to core's fallback.
// `metric` pushed this to 8 arguments, one over clippy's default limit, and
// `incident` to 9. A params struct would only move the same state one level
// away for a private function with one caller (`probe_once`), as
// `run_target` notes.
#[allow(clippy::too_many_arguments)]
async fn deliver_state_alert(
    target: &Target,
    metric: &dyn Metric,
    result: &ProbeResult,
    prev: &TargetState,
    next: TargetState,
    alert: Option<StateChange>,
    store: &Arc<dyn Store>,
    notifiers: &[Arc<dyn Notifier>],
    incident: IncidentContext<'_>,
) {
    // A transition produces a fresh alert, which always fires immediately —
    // the cooldown/attempt gates below must never delay the first alarm of a
    // new outage. Otherwise, if the current state was never successfully
    // announced, re-emit it: `evaluate` only reports transitions, so without
    // this a delivery that failed once would never be retried and the
    // customer would be told nothing for the rest of the outage. Restricted
    // to `Down`: `Unknown -> Up`/`Unknown -> Degraded` are deliberately
    // silent and so also leave `last_alert_at` unset forever — re-emitting
    // for any non-Unknown state would make a healthy target that came up
    // quietly start alerting on every single probe.
    //
    // "Never successfully announced" is per outage: the Down state is
    // unannounced while no alert has been delivered since it began
    // (`last_alert_at` before `since`). `last_alert_at` is never cleared, so
    // checking it for `None` alone would retry only a key's first outage and
    // silently drop every later one whose alarm failed.
    //
    // A re-emission passes two tests. The cooldown's own: it waits while
    // `last_alert_at` is inside the cooldown, which is what holds a fresh
    // alarm the cooldown deferred (it records no attempt) until the cooldown
    // from the last alert the customer actually received has passed. And
    // the back-off: once this outage's alarm has been attempted
    // (`last_alarm_attempt_at` at or after `since`), the next attempt waits
    // as long as the alarm had already been trying at that attempt, counted
    // from when it could first have gone (`alarm_first_chance`), capped at
    // the cooldown (`retry_due`). So a failed alarm is retried on the next
    // probe, then at a gap that about doubles, and a webhook that never
    // succeeds is not hammered on every probe. It is also retried one
    // cooldown after that first chance and every cooldown from then on, so
    // an alarm first attempted on the probe that confirmed Down is still
    // attempted at every time the single cooldown wait used to attempt it.
    // One first attempted later (after a deferring cooldown or a silence)
    // has those attempts counted from its first chance, not from its first
    // attempt, which can put each up to that delay ahead of the old one
    // (`retry_due` says what that costs).
    //
    // An unmeasured probe carries no news about the site and never produces
    // a fresh alert, but it does not stop this retry (the user's ruling on
    // whole-branch finding 8): an outage whose alarm failed must still reach
    // the customer while BEACON cannot measure. A retrying probe that is not
    // itself Down (unmeasured, or a success short of recovery_threshold) has
    // no Down reason of its own, so the retry carries the latest stored Down
    // probe's reason, or none if none is stored — a reasonless Down alarm
    // beats no alarm.
    let is_fresh_transition = alert.is_some();
    let change = match alert {
        Some(change) => change,
        None => {
            let needs_retry = next.state == HealthState::Down
                && next.last_alert_at.is_none_or(|t| t < next.since)
                && !notifiers.is_empty();
            if !needs_retry {
                // Nothing to announce and nothing to retry: the one place a
                // reminder or an owed recovery is decided, so no probe sends
                // two messages. A reminder is for a check that is Down, an
                // owed recovery for one that is not.
                if next.state == HealthState::Down {
                    deliver_reminder(target, metric, result, &next, store, notifiers).await;
                } else {
                    deliver_owed_recovery(target, metric, result, &next, store, notifiers).await;
                }
                return;
            }
            if within(next.last_alert_at, result.at, target.alert_cooldown) {
                return;
            }
            let attempted = next.last_alarm_attempt_at.filter(|at| *at >= next.since);
            if let Some(last) = attempted {
                let first = alarm_first_chance(&next, target.alert_cooldown);
                if !retry_due(first, last, result.at, target.alert_cooldown) {
                    return;
                }
            }
            // Only a Down probe carries its own reason. Any other retrying
            // probe (Unmeasured, or a measured success short of
            // recovery_threshold) takes the latest stored Down probe's.
            let reason = down_reason(target, result, store).await;
            StateChange {
                from: next.state,
                to: next.state,
                reason,
                at: result.at,
            }
        }
    };

    // Cooldown gates alarms, not recoveries. Its purpose is to stop a target
    // oscillating at the threshold from storming the customer's webhook;
    // silently withholding the news that a service came back is a different
    // and worse failure, so a recovery always goes out. The cooldown counts
    // from the last delivered Down alarm or recovery from Down: a degraded
    // or improved notice neither starts it nor is held by it. A fresh Down
    // alarm that lands inside it is deferred, not dropped: it records no
    // attempt, so while the key stays Down the retry above sends it once the
    // cooldown has passed. (A re-emission was already paced above and skips
    // this check.)
    let is_recovery = change.to != HealthState::Down;

    if !is_recovery && is_fresh_transition {
        if let Some(last) = prev.last_alert_at {
            let elapsed = change.at.signed_duration_since(last);
            if let Ok(cooldown) = chrono::Duration::from_std(target.alert_cooldown) {
                if elapsed < cooldown {
                    warn!(
                        target = %target.name,
                        "alarm deferred by cooldown; sent once it passes if the target is still down"
                    );
                    return;
                }
            }
        }
    }

    // A silence holds everything but the news that an announced outage is
    // over. Held alarms record no attempt, so the retry above sends a Down
    // alarm on the first probe after the silence ends.
    if let Some(silence) = silence_for(store, target, change.at).await {
        let is_recovery_from_down =
            change.from == HealthState::Down && change.to != HealthState::Down;
        let announced = prev
            .last_alert_at
            .is_some_and(|delivered| delivered >= prev.outage_since.unwrap_or(prev.since));
        if !is_recovery_from_down {
            held(target, result, &silence, "alarm held by a silence");
            return;
        }
        if !announced {
            held(
                target,
                result,
                &silence,
                "recovery of an outage never announced dropped inside a silence",
            );
            return;
        }
    }

    // Record the attempt regardless of delivery outcome, before attempting
    // delivery, so a webhook that keeps failing is retried at a growing gap
    // (`retry_due`) rather than on every subsequent probe.
    if !is_recovery {
        let mut attempted = next.clone();
        attempted.last_alarm_attempt_at = Some(change.at);
        if let Err(e) = store.save_state(&result.key, &attempted).await {
            error!(target = %target.name, error = %e, "could not record alarm attempt time");
        }
    }

    // The outage this alert ends, on a recovery from Down only. A retried
    // Down alarm (`from == to == Down`) ends nothing.
    let outage = headline::outage(prev, &next, change.at)
        .filter(|_| change.from == HealthState::Down && change.to != HealthState::Down);
    // A retry carries the triggering probe's samples only when that probe is
    // itself Down. Any other retrying probe (Unmeasured, Skipped, or a
    // success short of recovery_threshold) measured nothing that explains
    // the alarm, and a success's samples would contradict it.
    let samples: &[(String, f64)] =
        if is_fresh_transition || matches!(result.outcome, Outcome::Down { .. }) {
            &result.samples
        } else {
            &[]
        };
    let facts = AlertFacts {
        change: AlertChange::of(&change),
        reason: change.reason.as_ref(),
        samples,
        outage,
    };
    let headline = metric
        .describe(target, &facts)
        .unwrap_or_else(|| headline::fallback_state(&target.name, &result.key.metric, &facts));

    // A Down alert, fresh or retried, names the incident it belongs to, from
    // the read `offer_opened` made if it made one. A failed read names none
    // and the alert still goes.
    let is_down = change.to == HealthState::Down;
    let named = if is_down {
        let start = match incident.start {
            Some(start) => start,
            None => incident_start(store, target, &result.key, &next).await,
        };
        start.map(|started_at| IncidentRef {
            key: result.key.clone(),
            started_at,
        })
    } else {
        None
    };

    let change_at = change.at;
    let change_from = change.from;
    let event = AlertEvent {
        target_name: target.name.clone(),
        target_address: target.address.display(),
        // C6: `result.key` already identifies which plugin and metric this
        // probe belongs to; sourcing the alert's plugin/metric from it
        // (rather than leaving them off `AlertEvent` entirely, as before)
        // is what lets a webhook consumer tell a TLS expiry warning apart
        // from a genuine uptime outage instead of receiving an identical
        // `"to": "down"` for both.
        plugin: result.key.plugin.clone(),
        metric: result.key.metric.clone(),
        kind: AlertKind::StateChange(change),
        headline,
        samples: samples.to_vec(),
        outage,
        incident: named.clone(),
    };

    let accepted = deliver(&event, notifiers).await;
    if accepted.is_empty() {
        // Do not record an alert the customer never received: the cooldown
        // on `last_alert_at` would then suppress the retry, and a webhook
        // outage would silently become a monitoring outage. This is also the
        // expected path when no notifiers are configured at all, where
        // nothing is retried and nothing is owed. A Down alarm's attempt was
        // already recorded above, and paces its retry (`retry_due`); a
        // recovery from Down is recorded as owed, for
        // `deliver_owed_recovery`; a notice is sent once.
        if notifiers.is_empty() {
            return;
        }
        if is_down {
            warn!(
                target = %target.name,
                "Down alarm reached no notifier; it is retried on the next probe, then at a growing gap up to alert_cooldown, while the target stays down"
            );
        } else if let Some(outage) = outage {
            let mut owing = next.clone();
            owing.owed_recovery = Some(crate::domain::OwedRecovery {
                at: change_at,
                down_since: outage.started_at,
                ended_at: outage.ended_at,
                last_attempt_at: change_at,
            });
            match store.save_state(&result.key, &owing).await {
                Ok(()) => warn!(
                    target = %target.name,
                    "recovery reached no notifier; it is owed, and retried until it is delivered or the target goes down again"
                ),
                Err(e) => error!(
                    target = %target.name,
                    error = %e,
                    "could not record the owed recovery; it is held in memory and sent once the database can be written, unless BEACON restarts first"
                ),
            }
        } else {
            warn!(
                target = %target.name,
                "degraded or improved notice reached no notifier; it is not retried"
            );
        }
        return;
    }

    // The host may now follow this incident up. On an availability metric
    // only, and never awaited.
    if let (true, Some(feed)) = (is_down, incident.feed) {
        match incident.opened.or(named) {
            Some(incident) => feed.offer(DiagnosisEvent::Delivered {
                incident,
                notifiers: accepted,
                at: Utc::now(),
            }),
            None => warn!(
                target = %target.name,
                "a delivered Down alert names no incident, so its diagnosis gets no follow-up"
            ),
        }
    }

    // Only a Down alarm or a recovery from Down moves the alert times: they
    // are what the cooldown damps. A degraded or improved notice writes
    // nothing, so it never defers the Down alarm that follows it.
    if change_from != HealthState::Down && !is_down {
        return;
    }

    let mut delivered = next.clone();
    delivered.last_alert_at = Some(change_at);
    delivered.owed_recovery = None;
    delivered.last_alarm_attempt_at = if is_recovery {
        next.last_alarm_attempt_at
    } else {
        Some(change_at)
    };
    if let Err(e) = store.save_state(&result.key, &delivered).await {
        error!(target = %target.name, error = %e, "could not record alert time");
    }
}

/// The Down reason a message sent on this probe carries: the probe's own
/// when it is Down, otherwise the latest stored Down probe's, or none
/// (logged) when the read fails.
async fn down_reason(
    target: &Target,
    result: &ProbeResult,
    store: &Arc<dyn Store>,
) -> Option<DownReason> {
    match &result.outcome {
        Outcome::Down { reason } => Some(reason.clone()),
        _ => match store.latest_down_reason(&result.key).await {
            Ok(reason) => reason,
            Err(e) => {
                error!(
                    target = %target.name,
                    error = %e,
                    "could not load the latest down reason; sending without one"
                );
                None
            }
        },
    }
}

/// Remind about an outage that was announced and is still going on.
/// Writes `last_reminder_attempt_at` before delivery and
/// `last_reminder_at` after it, and no other field.
///
/// Called only when this probe has no state change to announce and no
/// undelivered alarm to retry. Returns, having sent and written nothing,
/// unless every one of these holds: the target has a reminder interval; the
/// check's confirmed state is Down; the probe is not a success (a Down, an
/// unmeasured or a skipped probe); a notifier is configured; this outage's
/// Down alarm was delivered; the interval has passed since the later of that
/// delivery and this outage's last delivered reminder; a reminder that
/// reached nobody is not still inside the cooldown; no silence covers the
/// target; and the attempt could be recorded.
async fn deliver_reminder(
    target: &Target,
    metric: &dyn Metric,
    result: &ProbeResult,
    next: &TargetState,
    store: &Arc<dyn Store>,
    notifiers: &[Arc<dyn Notifier>],
) {
    // Off unless set: nothing below runs, reads or writes without it.
    let Some(every) = target.remind_every else {
        return;
    };
    // Saying "still down" beside a probe that succeeded would contradict it,
    // even one short of the recovery threshold.
    if next.state != HealthState::Down || result.outcome.is_success() || notifiers.is_empty() {
        return;
    }
    // A reminder is never an outage's first news. `>=`, not `>`: an alarm
    // delivered on the probe that confirmed Down has the same time as
    // `since`, and the store keeps whole seconds.
    let Some(announced_at) = next.last_alert_at.filter(|at| *at >= next.since) else {
        return;
    };
    // The reminder times are never cleared, so ones from before this outage
    // was confirmed belong to an earlier outage and count for nothing here.
    let of_this_outage = |at: Option<DateTime<Utc>>| at.filter(|at| *at >= next.since);
    let delivered = of_this_outage(next.last_reminder_at);
    let attempted = of_this_outage(next.last_reminder_attempt_at);

    // Not due until the interval has passed since the operator last heard
    // about this outage. Not `within`: that answers "not within" for an
    // interval chrono cannot hold, which is right for an alarm's cooldown
    // (send it) and wrong here, where it would remind on every probe. An
    // interval too long to measure has never passed.
    let Ok(every) = chrono::Duration::from_std(every) else {
        return;
    };
    let last_heard = delivered.map_or(announced_at, |at| at.max(announced_at));
    if result.at.signed_duration_since(last_heard) < every {
        return;
    }
    // A reminder that reached no notifier is retried at the cooldown's pace,
    // not on every probe, as an undelivered alarm is.
    if attempted > delivered && within(attempted, result.at, target.alert_cooldown) {
        return;
    }
    // A held reminder records nothing, so the first probe after the silence
    // ends sends it if it is still due.
    if let Some(silence) = silence_for(store, target, result.at).await {
        held(target, result, &silence, "reminder held by a silence");
        return;
    }

    // The attempt is recorded before delivery, so a notifier that keeps
    // failing is retried at the cooldown's pace. Only the two reminder
    // times are ever changed here: every alarm rule sees the state it would
    // see with reminders off.
    let mut reminded = next.clone();
    reminded.last_reminder_attempt_at = Some(result.at);
    // A store that cannot write this cannot stop the next probe finding the
    // same reminder due, so nothing is sent: a reminder is never an
    // outage's first news, and one a probe is better lost than a storm.
    if let Err(e) = store.save_state(&result.key, &reminded).await {
        error!(
            target = %target.name,
            error = %e,
            "could not record reminder attempt time; reminder not sent"
        );
        return;
    }

    // The reminding probe's own reason and samples when it is Down. Any
    // other (an unmeasured or a skipped probe) measured nothing that
    // explains the outage, so it takes the latest stored Down probe's
    // reason and carries no samples, as a retried alarm does.
    let reason = down_reason(target, result, store).await;
    let samples: &[(String, f64)] = if result.outcome.is_down() {
        &result.samples
    } else {
        &[]
    };
    // Timed from the outage's first failed probe, as a recovery's downtime
    // is; a key migrated mid-outage has only when it was confirmed.
    let down_since = next.outage_since.unwrap_or(next.since);
    let down_for = (result.at - down_since).to_std().unwrap_or_default();
    // The headline the Down alarm carried, said again as a reminder.
    let facts = AlertFacts {
        change: AlertChange::Down,
        reason: reason.as_ref(),
        samples,
        outage: None,
    };
    let down_headline = metric
        .describe(target, &facts)
        .unwrap_or_else(|| headline::fallback_state(&target.name, &result.key.metric, &facts));
    // The incident its Down alarm named, by the same read.
    let incident = incident_start(store, target, &result.key, next)
        .await
        .map(|started_at| IncidentRef {
            key: result.key.clone(),
            started_at,
        });

    let event = AlertEvent {
        target_name: target.name.clone(),
        target_address: target.address.display(),
        plugin: result.key.plugin.clone(),
        metric: result.key.metric.clone(),
        kind: AlertKind::Reminder(Reminder {
            reason,
            down_since,
            down_for,
            at: result.at,
        }),
        headline: headline::reminder(&down_headline, down_for),
        samples: samples.to_vec(),
        outage: None,
        incident,
    };

    // Nothing is offered to the diagnosis host: a reminder opens no
    // incident and delivers no first alert.
    if deliver(&event, notifiers).await.is_empty() {
        warn!(
            target = %target.name,
            "reminder reached no notifier; retried once the cooldown has passed if the target is still down"
        );
        return;
    }

    reminded.last_reminder_at = Some(result.at);
    if let Err(e) = store.save_state(&result.key, &reminded).await {
        error!(target = %target.name, error = %e, "could not record reminder time");
    }
}

/// Whether an alert that reached no notifier may be tried again now.
///
/// `first` is when it could first have gone and `last` its latest attempt.
/// The wait is as long as it had already been trying at that attempt,
/// capped at `cap`: nothing after the first attempt, so the next probe
/// retries, then about double each time. It is also due on the first probe
/// at or after `first + cap` when no attempt was made that late yet, and
/// from then on every `cap`.
///
/// So when the first attempt was made at `first`, as an alarm sent on the
/// probe that confirmed Down is, every attempt the one-cooldown pace made
/// before the back-off is still made, at the same time. When the first
/// attempt came later than `first` (on the first probe after a deferring
/// cooldown or a silence ended), the attempts a cooldown apart count from
/// `first`, not from it, so each can fall up to that delay before the one
/// the old pace made. A receiver that comes back between the two then gets
/// the alert on the next, up to one cooldown less that delay later than the
/// old pace would have sent it. A `cap` chrono cannot hold waits nothing,
/// as `within` treats such a cooldown.
fn retry_due(
    first: DateTime<Utc>,
    last: DateTime<Utc>,
    now: DateTime<Utc>,
    cap: std::time::Duration,
) -> bool {
    let Ok(cap) = chrono::Duration::from_std(cap) else {
        return true;
    };
    let tried_for = last
        .signed_duration_since(first)
        .max(chrono::Duration::zero());
    now.signed_duration_since(last) >= tried_for.min(cap)
        || (tried_for < cap && now.signed_duration_since(first) >= cap)
}

/// When this outage's Down alarm could first have gone: when Down was
/// confirmed, or the end of the cooldown that deferred it when that is
/// later. An alarm a silence held has no stored release time and counts
/// from `since`.
fn alarm_first_chance(next: &TargetState, cooldown: std::time::Duration) -> DateTime<Utc> {
    let released = chrono::Duration::from_std(cooldown)
        .ok()
        .and_then(|cooldown| next.last_alert_at?.checked_add_signed(cooldown));
    match released {
        Some(released) if released > next.since => released,
        _ => next.since,
    }
}

/// Retry a recovery from Down that no notifier accepted. Writes
/// `owed_recovery.last_attempt_at` before delivery, and after it clears
/// `owed_recovery`. It writes no other field: not `last_alert_at`, so no
/// alarm rule sees anything it would not see had the recovery been lost.
///
/// Called only when this probe has no state change to announce and no
/// undelivered alarm to retry, and the check is not Down. Returns, having
/// sent and written nothing, unless every one of these holds: a recovery is
/// owed; it is still this check's (the check is Up or Degraded and
/// `outage_since` is still the outage it ended); the probe is not Down and
/// no failures are counting toward a new outage; a notifier is configured;
/// the retry is due; no silence holds it (a silence holds only the recovery
/// of an outage never announced); and the attempt could be recorded.
async fn deliver_owed_recovery(
    target: &Target,
    metric: &dyn Metric,
    result: &ProbeResult,
    next: &TargetState,
    store: &Arc<dyn Store>,
    notifiers: &[Arc<dyn Notifier>],
) {
    let Some(owed) = next.owed_recovery else {
        return;
    };
    // A new outage voids the debt, without anything being written.
    let ours = matches!(next.state, HealthState::Up | HealthState::Degraded)
        && next
            .outage_since
            .is_none_or(|since| since == owed.down_since);
    if !ours {
        return;
    }
    // "Back up" beside a probe that failed would contradict it, even one
    // short of the failure threshold, and so would one that follows failed
    // probes without a success between (an unmeasured or a skipped probe
    // leaves the failures counting).
    if result.outcome.is_down() || next.consecutive_failures > 0 || notifiers.is_empty() {
        return;
    }
    if !retry_due(
        owed.at,
        owed.last_attempt_at,
        result.at,
        target.alert_cooldown,
    ) {
        return;
    }
    // The rule a first-try recovery follows: inside a silence, news that an
    // outage nobody heard of is over is held. Nothing is written, so it goes
    // on the first due probe after the silence.
    if let Some(silence) = silence_for(store, target, result.at).await {
        let announced = next
            .last_alert_at
            .is_some_and(|delivered| delivered >= owed.down_since);
        if !announced {
            held(
                target,
                result,
                &silence,
                "owed recovery of an outage never announced held by a silence",
            );
            return;
        }
    }

    // A store that cannot record the attempt cannot stop the next probe
    // finding the same retry due, so nothing is sent rather than a storm.
    let mut attempted = next.clone();
    attempted.owed_recovery = Some(crate::domain::OwedRecovery {
        last_attempt_at: result.at,
        ..owed
    });
    if let Err(e) = store.save_state(&result.key, &attempted).await {
        error!(
            target = %target.name,
            error = %e,
            "could not record recovery attempt time; recovery not sent"
        );
        return;
    }

    // The recovery it would have been, with the time the target recovered.
    // `to` is the check's state now; the samples are this probe's when it
    // measured, as a retried alarm's are.
    let change = StateChange {
        from: HealthState::Down,
        to: next.state,
        reason: None,
        at: owed.at,
    };
    let outage = crate::notify::Outage {
        started_at: owed.down_since,
        ended_at: owed.ended_at,
        duration: (owed.ended_at - owed.down_since)
            .to_std()
            .unwrap_or_default(),
    };
    let samples: &[(String, f64)] = if result.outcome.is_success() {
        &result.samples
    } else {
        &[]
    };
    let facts = AlertFacts {
        change: AlertChange::of(&change),
        reason: None,
        samples,
        outage: Some(outage),
    };
    let headline = metric
        .describe(target, &facts)
        .unwrap_or_else(|| headline::fallback_state(&target.name, &result.key.metric, &facts));
    let event = AlertEvent {
        target_name: target.name.clone(),
        target_address: target.address.display(),
        plugin: result.key.plugin.clone(),
        metric: result.key.metric.clone(),
        kind: AlertKind::StateChange(change),
        headline,
        samples: samples.to_vec(),
        outage: Some(outage),
        // A recovery names no incident.
        incident: None,
    };

    // Nothing is offered to the diagnosis host, as a first-try recovery
    // offers nothing.
    if deliver(&event, notifiers).await.is_empty() {
        warn!(
            target = %target.name,
            "owed recovery reached no notifier; it is retried at a growing gap up to alert_cooldown"
        );
        return;
    }

    attempted.owed_recovery = None;
    if let Err(e) = store.save_state(&result.key, &attempted).await {
        error!(target = %target.name, error = %e, "could not record recovery delivery");
    }
}

/// The silence holding `target`'s alarms at `at`, if any. A failed lookup is
/// logged and treated as no silence: sending an alarm beats holding it on a
/// lookup that cannot say whether a silence is running.
async fn silence_for(
    store: &Arc<dyn Store>,
    target: &Target,
    at: DateTime<Utc>,
) -> Option<Silence> {
    match store.active_silence(&target.id, at).await {
        Ok(silence) => silence,
        Err(e) => {
            error!(
                target = %target.name,
                error = %e,
                "could not look up silences; sending the alert as if none were running"
            );
            None
        }
    }
}

/// Log an alert a silence kept from going out.
fn held(target: &Target, result: &ProbeResult, silence: &Silence, message: &str) {
    info!(
        target = %target.name,
        metric = %result.key.metric,
        silence = silence.id,
        silence_ends_at = %silence.ends_at,
        "{message}"
    );
}

/// Whether `last` is less than `cooldown` before `now`.
fn within(last: Option<DateTime<Utc>>, now: DateTime<Utc>, cooldown: std::time::Duration) -> bool {
    match (last, chrono::Duration::from_std(cooldown)) {
        (Some(t), Ok(c)) => now.signed_duration_since(t) < c,
        _ => false,
    }
}

/// Send `event` to every notifier. Returns the notifiers that accepted it,
/// as `(name(), host())`, the identity a follow-up is addressed by; empty
/// when none did. Every failure is logged, never silently dropped.
async fn deliver(
    event: &AlertEvent,
    notifiers: &[Arc<dyn Notifier>],
) -> Vec<(String, Option<String>)> {
    let mut accepted = Vec::new();
    for notifier in notifiers {
        match notifier.send(event).await {
            Ok(()) => accepted.push((notifier.name().to_string(), notifier.host())),
            Err(e) => error!(notifier = notifier.name(), error = %e, "alert delivery failed"),
        }
    }
    accepted
}

/// Probe one target on `interval` until cancelled.
///
/// `key` identifies which (target, plugin, metric) this task owns; with the
/// supervisor's running map keyed on `TargetKey` (Task 6), one task exists
/// per metric rather than per target, so a target with several metrics gets
/// one independently-scheduled loop each. `analysts` is the feed of this
/// target's analyst host, shared by every metric task of the target; each
/// probe result is offered to it after it is recorded, and nothing else in
/// this function touches it. `diagnosis` is the diagnosis host's feed,
/// shared by every task; `probe_once` only ever offers to it.
///
/// `notifiers` is the shared set a reload swaps; each probe delivers to a
/// snapshot taken as it starts, so a notifier change reaches this task's
/// next probe without restarting it.
///
/// `interval` — not `target.interval` — is this task's ticking cadence
/// (C2/C3). It is resolved once, by `MetricFactory`, from the metric's own
/// `Metric::interval()` default, overridden by any
/// `[target.settings.<plugin>.<metric>].interval` the operator configured
/// (see `Target::resolve_metric_interval`). `target.interval` remains on
/// `Target` as the *default fallback* every metric starts from before any
/// per-metric override exists (`config::into_targets`'s `[defaults]`/
/// `[[target]]`-level `interval`), but it must never again be what a metric's
/// ticker reads directly — that was the bug: every metric ticked at
/// `target.interval` (the uptime-shaped default, 30s) regardless of its own
/// declared or configured cadence, so a target's TLS certificate was
/// re-checked with a fresh TCP + TLS handshake every 30 seconds instead of
/// hourly.
// `interval` (C2/C3) pushed this from 7 arguments (already at clippy's
// default limit) to 8. A params struct would only move the same eight
// pieces of state one level of indirection away, at the cost of a second
// type every caller has to construct and keep in sync with this function's
// real parameter list; not worth it for one function with exactly one
// caller (`Supervisor::apply`).
#[allow(clippy::too_many_arguments)]
pub async fn run_target(
    key: TargetKey,
    target: Target,
    metric: Arc<dyn Metric>,
    interval: std::time::Duration,
    store: Arc<dyn Store>,
    notifiers: NotifierSet,
    analysts: Option<AnalystFeed>,
    diagnosis: Option<DiagnosisFeed>,
    cancel: CancellationToken,
) {
    // `tokio::time::interval` panics on a zero period ("period must be
    // non-zero"). `Target::resolve_metric_interval` already rejects a zero
    // `[target.settings.<plugin>.<metric>].interval` override before it
    // reaches here, but `MetricFactory` is itself a public injection point
    // (see its doc in `crates/core/src/supervisor.rs`) -- a plugin host
    // could hand this function a zero `interval` directly, with no config
    // file involved at all. A panic here is caught at the task-spawn
    // boundary and does not take down the daemon, but `Supervisor::apply`
    // has already reported this pair `added` by the time the task dies, so
    // the operator would be told a target is monitored while it silently
    // never probes again -- precisely the failure this module's own doc
    // exists to prevent. Defended here too, not only at the one known
    // config-driven source of a zero, and logged loudly rather than merely
    // guarded, since a caller handing this a zero is itself a bug worth
    // surfacing.
    let interval = if interval.is_zero() {
        let fallback = metric.interval();
        error!(
            key = %key,
            "run_target was given a zero interval, which would panic tokio::time::interval; \
             falling back to the metric's own default ({fallback:?}) instead"
        );
        fallback
    } else {
        interval
    };

    let mut ticker = tokio::time::interval(interval);
    // Default Burst would fire a backlog of probes after a container pause.
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);

    loop {
        tokio::select! {
            _ = cancel.cancelled() => {
                info!(key = %key, "target loop shutting down");
                return;
            }
            _ = ticker.tick() => {
                // Select on cancellation during the probe too, not just between
                // ticks: an in-flight probe can otherwise hold shutdown for its
                // full timeout, which with a generous per-target timeout exceeds
                // Docker's SIGKILL grace period and turns every `docker stop`
                // into a kill. Dropping the `probe_once` future mid-flight is
                // safe: it holds no lock across an await, and an abandoned
                // probe simply means that one measurement is not recorded —
                // correct behaviour when the daemon is shutting down.
                //
                // A fresh snapshot per probe, so a reload's new notifiers
                // reach this task's next alert.
                let current = notifiers.snapshot();
                tokio::select! {
                    _ = cancel.cancelled() => {
                        info!(key = %key, "target loop shutting down mid-probe");
                        return;
                    }
                    _ = probe_once(
                        &key,
                        &target,
                        &metric,
                        &store,
                        &current,
                        analysts.as_ref(),
                        diagnosis.as_ref(),
                    ) => {}
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    const CAP: std::time::Duration = std::time::Duration::from_secs(15 * 60);

    /// `secs` after the alert could first have gone.
    fn t(secs: i64) -> DateTime<Utc> {
        Utc.timestamp_opt(1_700_000_000, 0).unwrap() + chrono::Duration::seconds(secs)
    }

    /// The lead's ruling: no attempt later than when every retry waited one
    /// cooldown from the first attempt. Last attempted at 8:00, the back-off
    /// alone would next try at 16:00; the old pace tried at 15:00.
    #[test]
    fn a_retry_is_due_one_cap_after_the_first_chance() {
        let (first, last) = (t(0), t(8 * 60));
        assert!(
            !retry_due(first, last, t(15 * 60 - 1), CAP),
            "due before 15:00, which is neither a doubling nor a cap from the first chance"
        );
        assert!(
            retry_due(first, last, t(15 * 60), CAP),
            "not due at 15:00, a cooldown after the first chance"
        );

        // Then one cap after that attempt, as every retry waited before.
        let last = t(15 * 60);
        assert!(!retry_due(first, last, t(30 * 60 - 1), CAP));
        assert!(retry_due(first, last, t(30 * 60), CAP));
    }
}
