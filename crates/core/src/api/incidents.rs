//! Incident and timeline reads: `/api/incidents` and `/api/timeline`, and
//! the answer to a clean stop's "Planned?": `POST /api/incidents/answer`.
//!
//! Rationale: neither view is stored. Each request reads the raw recorded
//! changes (`Store::changes`) and each key's stored state (`Store::status`)
//! and folds them through `crate::incidents`, the one definition of what an
//! incident is. Nothing derived can drift from the facts it came from, a
//! rule change applies to history already recorded, and the window is
//! whatever the request asks for, with no cache to invalidate.
//!
//! Like `/api/status` and `/api/uptime`, both views cover configured targets
//! and their applicable metrics only, in `/api/status` order: a removed
//! target's rows stay stored until pruned but are never shown. No plugin or
//! metric is named here; the pairs come from the registry per request.
//!
//! Each incident also carries its cause (cause verifier, plan Task 15): the
//! cause verifier's stored diagnosis of it, read by the incident's key and
//! `started_at`, the way the diagnosis host stored it. An incident with no
//! diagnosis carries `cause: null`, so "not diagnosed" never reads as
//! "diagnosed as unknown". The diagnosis is advisory: nothing here changes
//! what an incident is, when it started or ended, or any uptime figure.
//!
//! An answer is stored on the diagnosis's group, so it applies to every
//! incident one stop opened, and only a `clean_stop` takes one: an answer
//! can never turn a crash, or a diagnosis still being made, into "planned".

use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{DateTime, SubsecRound, Utc};
use serde::{Deserialize, Serialize};

use crate::api::errors::store_error_response;
use crate::api::status::range_bucket;
use crate::api::AppState;
use crate::cause::{CAUSE_VERIFIER_ID, EVIDENCE_WINDOW};
use crate::diagnosis::{Answer, AnswerRecord, Cause, IncidentRef, StoredChangeEvent};
use crate::domain::{before, TargetId, TargetKey};
use crate::incidents::{self as fold, IncidentKind, KeyNow};
use crate::plugin::applicable_metrics;
use crate::store::{ChangeRow, StoreError};

/// Which window to read.
#[derive(Deserialize)]
pub struct RangeQuery {
    /// `24h`, `7d` or `30d`.
    pub range: Option<String>,
}

/// One incident or BEACON fault for one (target, plugin, metric).
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IncidentView {
    /// "incident" or "beacon_fault".
    pub kind: String,
    /// Target id.
    pub target: String,
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// RFC 3339.
    pub started_at: String,
    /// RFC 3339; null while ongoing.
    pub ended_at: Option<String>,
    /// Always "down" for an incident; null for a BEACON fault.
    pub worst: Option<String>,
    /// Readable, as `/api/status`'s `last_reason`.
    pub reason: Option<String>,
    /// The cause verifier's diagnosis; null when the incident has none (a
    /// BEACON fault never has one).
    pub cause: Option<IncidentCauseView>,
}

/// What the cause verifier found about one incident.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct IncidentCauseView {
    /// "crash" | "clean_stop" | "planned" | "unknown"; "unknown" while
    /// `pending`.
    pub cause: String,
    /// True while the diagnosis is still being made.
    pub pending: bool,
    /// One line per piece of evidence, for a person to read.
    pub evidence: Vec<String>,
    /// The change event that explains the incident, plus the change events
    /// in the target's scope within the evidence window before it began,
    /// oldest first.
    pub changes: Vec<ChangeEventView>,
    /// The names of other targets that went down with it.
    pub also_down: Vec<String>,
    /// The operator's answer to a clean stop's "Planned?", the latest one
    /// given; null until answered.
    pub answer: Option<AnswerView>,
}

/// One change event behind a diagnosis.
///
/// `action` and `actor` are part of the HTTP contract for any client of the
/// API. The bundled GUI does not read them: its change line draws `at`,
/// `source` and `summary`, and a summary already names who asked where the
/// source knows.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct ChangeEventView {
    /// RFC 3339.
    pub at: String,
    /// Which source saw it ("proxmox", "docker").
    pub source: String,
    /// "start" | "stop" | "shutdown" | "reboot" | "migrate" | "kill:<signal>"
    pub action: String,
    /// Who asked, when the source knows.
    pub actor: Option<String>,
    /// One line for a person to read.
    pub summary: String,
}

/// An answer, who gave it and when.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AnswerView {
    /// "planned" | "not_planned"
    pub answer: String,
    /// The `answered_by` the caller gave, as given.
    pub by: String,
    /// RFC 3339.
    pub at: String,
}

/// An answer to a clean stop's "Planned?", naming its incident the way the
/// alert's `incident` object does.
#[derive(Debug, Deserialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct AnswerInput {
    /// Target id.
    pub target_id: String,
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// The incident's start, RFC 3339 with any offset.
    pub started_at: String,
    /// "planned" | "not_planned"
    pub answer: String,
    /// Who answered ("ops, mobile"): 1 to 64 characters, stored as
    /// given. BEACON has one shared token, so it cannot tell callers apart.
    pub answered_by: String,
}

/// The longest `answered_by` the API accepts, in characters.
const MAX_ANSWERED_BY: usize = 64;

/// Every configured target's per-metric timeline over one window.
///
/// `range`, and each metric's `plugin` and `metric`, are part of the HTTP
/// contract (spec section 4) for any client of the API. The bundled home
/// page does not read them: it draws one rolled-up bar per target within
/// `from`..`to`, and it asked for the range itself.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineResponse {
    /// The range served: `24h`, `7d` or `30d`.
    pub range: String,
    /// Window start, RFC 3339.
    pub from: String,
    /// Window end, RFC 3339.
    pub to: String,
    /// One entry per configured target, in `/api/status` order.
    pub targets: Vec<TimelineTarget>,
}

/// One target's timeline.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineTarget {
    /// Target name, which is also its id.
    pub name: String,
    /// One entry per applicable (plugin, metric), in `/api/status` order.
    pub metrics: Vec<TimelineMetric>,
}

/// One metric's timeline.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineMetric {
    /// Plugin that owns the metric.
    pub plugin: String,
    /// Metric id, unique within its plugin.
    pub metric: String,
    /// State segments covering exactly `from`..`to`, oldest first.
    pub segments: Vec<TimelineSegment>,
    /// BEACON fault intervals, clipped to the window.
    pub faults: Vec<TimelineSpan>,
    /// Incidents overlapping the window (ongoing ones always), oldest
    /// first. BEACON faults are in `faults`, never here. Part of the HTTP
    /// contract (the spec has `/api/timeline` carry the category) for any
    /// client of the API; the bundled home page does not draw it.
    pub incidents: Vec<TimelineIncident>,
}

/// One incident on a metric's timeline, with its cause.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineIncident {
    /// RFC 3339.
    pub started_at: String,
    /// The cause verifier's category; null with no finished diagnosis.
    pub cause: Option<String>,
}

/// One stretch of a metric's timeline in a single state.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineSegment {
    /// RFC 3339.
    pub from: String,
    /// RFC 3339.
    pub to: String,
    /// "up" | "degraded" | "down" | "unknown"
    pub state: String,
}

/// One interval, from and to in RFC 3339.
#[derive(Serialize)]
#[cfg_attr(feature = "ts", derive(ts_rs::TS))]
pub struct TimelineSpan {
    /// RFC 3339.
    pub from: String,
    /// RFC 3339.
    pub to: String,
}

/// The window `[from, to]` a `range` names, ending now in whole seconds,
/// or a 400 naming the allowed ranges.
fn window(range: &str) -> Result<(DateTime<Utc>, DateTime<Utc>), (StatusCode, String)> {
    let Some((span, _)) = range_bucket(range) else {
        return Err((
            StatusCode::BAD_REQUEST,
            format!("range {range} is not one of 24h, 7d, 30d"),
        ));
    };
    let to = Utc::now().trunc_subsecs(0);
    Ok((to - span, to))
}

/// What the fold needs for every configured key: its rows since `from` and
/// its stored state. Shared with `/api/reports`, which reads the same facts.
pub(super) struct Facts {
    rows: HashMap<TargetKey, Vec<ChangeRow>>,
    pub(super) now: HashMap<TargetKey, KeyNow>,
}

impl Facts {
    pub(super) async fn read(
        state: &AppState,
        endpoint: &str,
        from: DateTime<Utc>,
    ) -> Result<Self, (StatusCode, String)> {
        let changes = state
            .store
            .changes(from)
            .await
            .map_err(|e| store_error_response(endpoint, &e))?;
        let status = state
            .store
            .status()
            .await
            .map_err(|e| store_error_response(endpoint, &e))?;

        // Grouping keeps each key's rows in the store's (`at`, `id`) order.
        let mut rows: HashMap<TargetKey, Vec<ChangeRow>> = HashMap::new();
        for row in changes {
            rows.entry(row.key.clone()).or_default().push(row);
        }
        let now = status
            .into_iter()
            .map(|r| {
                // Before the key moves the row's ids out.
                let since = r.entered();
                (
                    TargetKey::new(r.target_id, r.plugin_id, r.metric_id),
                    KeyNow {
                        state: r.state,
                        since,
                        fault_since: r.fault_since,
                    },
                )
            })
            .collect();
        Ok(Self { rows, now })
    }

    pub(super) fn rows(&self, key: &TargetKey) -> &[ChangeRow] {
        self.rows.get(key).map_or(&[], Vec::as_slice)
    }
}

/// Each configured target's scope keys, by target id, read once so the
/// targets lock is not held across store reads.
async fn scopes(state: &AppState) -> HashMap<TargetId, Vec<String>> {
    state
        .targets
        .read()
        .await
        .iter()
        .map(|t| (t.id.clone(), t.scope.keys()))
        .collect()
}

/// The cause verifier's diagnosis of `incident` as the API shows it, `None`
/// when there is none. `scope` is the target's scope keys, which bound the
/// change events listed.
async fn cause_view(
    state: &AppState,
    incident: &IncidentRef,
    scope: &[String],
) -> Result<Option<IncidentCauseView>, StoreError> {
    let store = &state.store;
    let Some(row) = store.diagnosis(incident, CAUSE_VERIFIER_ID).await? else {
        return Ok(None);
    };
    let answer = match row.group {
        Some(id) => store.group(id).await?.and_then(|g| g.answer),
        None => None,
    }
    .map(|a| AnswerView {
        answer: a.answer.tag().to_string(),
        by: a.by,
        at: a.at.to_rfc3339(),
    });
    let verdict = match row.verdict {
        Some(verdict) if !row.pending => verdict,
        _ => {
            return Ok(Some(IncidentCauseView {
                cause: Cause::Unknown.tag().to_string(),
                pending: true,
                evidence: Vec::new(),
                changes: Vec::new(),
                also_down: Vec::new(),
                answer,
            }))
        }
    };

    let changes = if scope.is_empty() {
        Vec::new()
    } else {
        // The scope's events inside the evidence window before the start,
        // plus the event the verdict names, read by id: it can be older than
        // any window (a guest found already off, days after its shutdown),
        // or fall between the start and the Down's confirmation.
        let started = incident.started_at;
        let window_from = before(started, EVIDENCE_WINDOW);
        let mut listed = store.change_events_in(scope, window_from, started).await?;
        if let Some(id) = verdict.explained_by {
            if !listed.iter().any(|e| e.id == id) {
                if let Some(e) = store.change_event(id).await? {
                    listed.push(e);
                }
            }
        }
        listed.sort_by_key(|e| (e.event.at, e.id));
        listed.into_iter().map(ChangeEventView::from).collect()
    };

    Ok(Some(IncidentCauseView {
        cause: verdict.cause.tag().to_string(),
        pending: false,
        evidence: verdict.evidence,
        changes,
        also_down: verdict
            .shared_with
            .into_iter()
            .map(|c| c.target_name)
            .collect(),
        answer,
    }))
}

impl From<StoredChangeEvent> for ChangeEventView {
    fn from(e: StoredChangeEvent) -> Self {
        Self {
            at: e.event.at.to_rfc3339(),
            source: e.event.source,
            action: e.event.action.tag(),
            actor: e.event.actor,
            summary: e.event.summary,
        }
    }
}

/// Incidents and BEACON faults overlapping the last `range` (default `7d`),
/// ongoing ones always, newest `started_at` first; ties by target, plugin,
/// then metric.
pub async fn incidents(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<Vec<IncidentView>>, (StatusCode, String)> {
    let range = q.range.unwrap_or_else(|| "7d".to_string());
    let (from, to) = window(&range)?;
    let facts = Facts::read(&state, "/api/incidents", from).await?;

    let mut out: Vec<fold::Incident> = Vec::new();
    {
        let targets = state.targets.read().await;
        for target in targets.iter() {
            for (plugin, metric) in applicable_metrics(&state.plugins, target) {
                let key = TargetKey::new(target.id.clone(), plugin, metric.id());
                out.extend(fold::incidents(
                    &key,
                    facts.rows(&key),
                    facts.now.get(&key),
                    from,
                    to,
                ));
            }
        }
    }
    // Stable, so one key's entries in one second keep the fold's order.
    out.sort_by(|a, b| {
        b.started_at.cmp(&a.started_at).then_with(|| {
            (&a.key.target.0, &a.key.plugin, &a.key.metric).cmp(&(
                &b.key.target.0,
                &b.key.plugin,
                &b.key.metric,
            ))
        })
    });

    let scopes = scopes(&state).await;
    let mut views = Vec::with_capacity(out.len());
    for i in out {
        let cause = match i.kind {
            IncidentKind::Incident => {
                let incident = IncidentRef {
                    key: i.key.clone(),
                    started_at: i.started_at,
                };
                let scope = scopes.get(&i.key.target).map_or(&[][..], Vec::as_slice);
                cause_view(&state, &incident, scope)
                    .await
                    .map_err(|e| store_error_response("/api/incidents", &e))?
            }
            IncidentKind::BeaconFault => None,
        };
        let mut view = IncidentView::from(i);
        view.cause = cause;
        views.push(view);
    }
    Ok(Json(views))
}

impl From<fold::Incident> for IncidentView {
    fn from(i: fold::Incident) -> Self {
        let TargetKey {
            target: TargetId(target),
            plugin,
            metric,
        } = i.key;
        Self {
            kind: match i.kind {
                IncidentKind::Incident => "incident",
                IncidentKind::BeaconFault => "beacon_fault",
            }
            .to_string(),
            target,
            plugin,
            metric,
            started_at: i.started_at.to_rfc3339(),
            ended_at: i.ended_at.map(|t| t.to_rfc3339()),
            worst: i.worst.map(|w| w.tag().to_string()),
            // Already readable: the fold formats a Down's `DownReason`
            // through its `Display` and keeps a fault's reason as text.
            reason: i.reason,
            // Filled from the store by the handler.
            cause: None,
        }
    }
}

/// Every configured target's per-metric state segments, fault intervals and
/// incidents (each with its cause) over the last `range` (default `24h`).
pub async fn timeline(
    State(state): State<AppState>,
    Query(q): Query<RangeQuery>,
) -> Result<Json<TimelineResponse>, (StatusCode, String)> {
    let range = q.range.unwrap_or_else(|| "24h".to_string());
    let (from, to) = window(&range)?;
    let facts = Facts::read(&state, "/api/timeline", from).await?;
    // (name, its applicable keys), so the targets lock is not held across
    // the diagnosis reads below.
    let keyed: Vec<(String, Vec<TargetKey>)> = {
        let targets = state.targets.read().await;
        targets
            .iter()
            .map(|target| {
                let keys = applicable_metrics(&state.plugins, target)
                    .into_iter()
                    .map(|(plugin, metric)| TargetKey::new(target.id.clone(), plugin, metric.id()))
                    .collect();
                (target.name.clone(), keys)
            })
            .collect()
    };

    let mut targets = Vec::with_capacity(keyed.len());
    for (name, keys) in keyed {
        let mut metrics = Vec::with_capacity(keys.len());
        for key in keys {
            let line = fold::timeline(facts.rows(&key), facts.now.get(&key), from, to);
            let mut incidents = Vec::new();
            for i in fold::incidents(&key, facts.rows(&key), facts.now.get(&key), from, to) {
                if i.kind != IncidentKind::Incident {
                    continue;
                }
                let incident = IncidentRef {
                    key: key.clone(),
                    started_at: i.started_at,
                };
                let cause = state
                    .store
                    .diagnosis(&incident, CAUSE_VERIFIER_ID)
                    .await
                    .map_err(|e| store_error_response("/api/timeline", &e))?
                    .filter(|row| !row.pending)
                    .and_then(|row| row.verdict)
                    .map(|v| v.cause.tag().to_string());
                incidents.push(TimelineIncident {
                    started_at: i.started_at.to_rfc3339(),
                    cause,
                });
            }
            metrics.push(TimelineMetric {
                plugin: key.plugin,
                metric: key.metric,
                segments: line
                    .segments
                    .into_iter()
                    .map(|s| TimelineSegment {
                        from: s.from.to_rfc3339(),
                        to: s.to.to_rfc3339(),
                        state: s.state.tag().to_string(),
                    })
                    .collect(),
                faults: line
                    .faults
                    .into_iter()
                    .map(|(from, to)| TimelineSpan {
                        from: from.to_rfc3339(),
                        to: to.to_rfc3339(),
                    })
                    .collect(),
                incidents,
            });
        }
        targets.push(TimelineTarget { name, metrics });
    }

    Ok(Json(TimelineResponse {
        range,
        from: from.to_rfc3339(),
        to: to.to_rfc3339(),
        targets,
    }))
}

/// `POST /api/incidents/answer`: record the operator's answer to a clean
/// stop's "Planned?" on the incident's group, so for every incident of it,
/// replacing an earlier answer. 200 with the incident's cause as it now
/// stands; 400 for a bad time, answer or `answered_by`; 404 when the
/// incident has no diagnosis; 409 when its cause is not `clean_stop`.
///
/// Every check runs before the store is written, so a refused request
/// stores nothing.
pub async fn answer(State(state): State<AppState>, Json(input): Json<AnswerInput>) -> Response {
    const ENDPOINT: &str = "POST /api/incidents/answer";
    let at = Utc::now().trunc_subsecs(0);
    let Ok(started_at) = DateTime::parse_from_rfc3339(&input.started_at) else {
        return (
            StatusCode::BAD_REQUEST,
            format!("started_at {:?} is not an RFC 3339 time", input.started_at),
        )
            .into_response();
    };
    let Some(answer) = Answer::from_tag(&input.answer) else {
        return (
            StatusCode::BAD_REQUEST,
            format!(
                "answer {:?} is not one of {}, {}",
                input.answer,
                Answer::Planned.tag(),
                Answer::NotPlanned.tag()
            ),
        )
            .into_response();
    };
    if input.answered_by.trim().is_empty() {
        return (StatusCode::BAD_REQUEST, "answered_by is empty".to_string()).into_response();
    }
    if input.answered_by.chars().count() > MAX_ANSWERED_BY {
        return (
            StatusCode::BAD_REQUEST,
            format!("answered_by is longer than {MAX_ANSWERED_BY} characters"),
        )
            .into_response();
    }

    let incident = IncidentRef {
        key: TargetKey::new(TargetId(input.target_id), input.plugin, input.metric),
        started_at: started_at.with_timezone(&Utc),
    };
    let row = match state.store.diagnosis(&incident, CAUSE_VERIFIER_ID).await {
        Ok(Some(row)) => row,
        Ok(None) => {
            return (
                StatusCode::NOT_FOUND,
                "that incident has no diagnosis".to_string(),
            )
                .into_response()
        }
        Err(e) => return store_error_response(ENDPOINT, &e).into_response(),
    };
    let cause = row
        .verdict
        .as_ref()
        .filter(|_| !row.pending)
        .map(|v| v.cause);
    if cause != Some(Cause::CleanStop) {
        let why = match cause {
            Some(cause) => format!("its cause is {}", cause.tag()),
            None => "its diagnosis is still being made".to_string(),
        };
        return (
            StatusCode::CONFLICT,
            format!("only a clean stop is answered, and {why}"),
        )
            .into_response();
    }
    // The host groups a diagnosis straight after storing it. A row with no
    // group is either caught between the two or one whose grouping failed,
    // which nothing retries, so the refusal promises no retry.
    let Some(group) = row.group else {
        return (
            StatusCode::CONFLICT,
            "the diagnosis has no follow-up group to keep the answer in".to_string(),
        )
            .into_response();
    };
    let record = AnswerRecord {
        answer,
        by: input.answered_by,
        at,
    };
    match state.store.answer_group(group, &record).await {
        Ok(()) => {}
        Err(StoreError::NotFound(_)) => {
            return (
                StatusCode::NOT_FOUND,
                "that incident's group is gone".to_string(),
            )
                .into_response()
        }
        Err(e) => return store_error_response(ENDPOINT, &e).into_response(),
    }

    let scope = scopes(&state)
        .await
        .remove(&incident.key.target)
        .unwrap_or_default();
    match cause_view(&state, &incident, &scope).await {
        Ok(Some(view)) => Json(view).into_response(),
        // Pruned between the write and this read: the answer was stored.
        Ok(None) => (
            StatusCode::NOT_FOUND,
            "that incident has no diagnosis".to_string(),
        )
            .into_response(),
        Err(e) => store_error_response(ENDPOINT, &e).into_response(),
    }
}
