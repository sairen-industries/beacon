//! The evidence seam: where a diagnosis gets what changed around a target
//! and what is true of it now, and the diagnosers that read that evidence.
//!
//! Rationale: core knows nobody. The Proxmox API, a host's exporter and the
//! Docker script are each a source a plugin crate provides; the diagnosis
//! host only knows these traits. Change sources say what was asked for
//! (stored, so a task read twice counts once); fact sources say how things
//! stand at diagnosis time (never stored). A diagnoser turns the bundle the
//! host builds from both into a verdict, so a second diagnoser (slice 19's
//! AI diagnosis) can sit beside the rules on the same incident.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::diagnosis::{ChangeEvent, EvidenceBundle, Fact, ScopeItem, Verdict};
use crate::domain::Target;

/// What a source is told beside the scope item it is asked about.
#[derive(Debug, Clone, Copy)]
pub struct SourceContext<'a> {
    /// The host target named by a unit's or container's `exporter`, when it
    /// exists. `None` for a guest, and for an exporter naming no target.
    pub exporter: Option<&'a Target>,
    /// When the diagnosis is gathering.
    pub now: DateTime<Utc>,
}

/// Why a source could not answer, for a person to read. Never carries a
/// credential.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SourceError(pub String);

/// Somewhere change events come from: who asked for what, and when.
#[async_trait]
pub trait ChangeSource: Send + Sync {
    /// Short name used in evidence lines and logs ("proxmox").
    fn id(&self) -> &str;

    /// Whether this source can say anything about `scope`.
    fn covers(&self, scope: &ScopeItem) -> bool;

    /// The change events about `scope`, at least back to `since`; a source
    /// may read further (Proxmox reads back to the last start task).
    async fn change_events(
        &self,
        scope: &ScopeItem,
        ctx: &SourceContext<'_>,
        since: DateTime<Utc>,
    ) -> Result<Vec<ChangeEvent>, SourceError>;
}

/// Somewhere facts come from: how a scope item stands right now.
#[async_trait]
pub trait FactSource: Send + Sync {
    /// Short name used in evidence lines and logs.
    fn id(&self) -> &str;

    /// Whether this source can say anything about `scope`.
    fn covers(&self, scope: &ScopeItem) -> bool;

    /// What is true of `scope` now.
    async fn facts(
        &self,
        scope: &ScopeItem,
        ctx: &SourceContext<'_>,
    ) -> Result<Vec<Fact>, SourceError>;
}

/// Every registered source, as the wiring built them.
#[derive(Clone, Default)]
pub struct EvidenceSources {
    pub changes: Vec<Arc<dyn ChangeSource>>,
    pub facts: Vec<Arc<dyn FactSource>>,
}

/// Something that turns one incident's evidence into a verdict.
#[async_trait]
pub trait Diagnoser: Send + Sync {
    /// The id its diagnoses are stored under (`CAUSE_VERIFIER_ID`).
    fn id(&self) -> &str;

    /// The verdict on `bundle`. The host bounds it by its deadline and
    /// isolates a panic, either of which becomes `unknown`.
    async fn diagnose(&self, bundle: &EvidenceBundle) -> Verdict;
}
