//! The UI's TypeScript API types, rendered from the Rust types the API
//! serializes and deserializes.
//!
//! Rationale (row 7.1): the UI used to carry hand-written mirrors of these
//! types, so a renamed Rust field became a blank cell instead of a compile
//! error. `render()` produces the whole of `ui/src/generated/api.ts`, and
//! `crates/core/tests/generated_types_are_current.rs` fails when the
//! committed file differs, so the mirror cannot drift. Behind the `ts`
//! feature so release builds never compile `ts-rs`.

use ts_rs::{Config, TS};

use crate::api::incidents::{
    AnswerInput, AnswerView, ChangeEventView, IncidentCauseView, IncidentView, TimelineIncident,
    TimelineMetric, TimelineResponse, TimelineSegment, TimelineSpan, TimelineTarget,
};
use crate::api::notifiers::TestResult;
use crate::api::reports::{ReportMetric, ReportResponse, ReportTarget};
use crate::api::settings::{
    DefaultsView, EmailInput, EmailView, NotifierSummary, SettingsInput, SettingsResponse,
};
use crate::api::silences::{SilenceInput, SilenceView};
use crate::api::status::{
    HistoryEntry, MetricStatus, SampleView, SeriesPointView, SeriesResponse, SignalEntry,
    TargetConfig, TargetStatus, UptimeEntry, UptimeWindow, UptimeWindows,
};
use crate::api::targets::{
    DetectedExporterPlatform, ExporterProbeResponse, ScopeFields, TargetConfigView, TargetInput,
    UrlProbeResponse,
};
use crate::api::uptime::{TargetUptime, UptimeSpan};
use crate::domain::AnalystStatus;
use crate::plugin::{FieldKind, SettingsField, UiManifest, Unit};
use crate::status_board::AnalystStatusEntry;

/// The first lines of `ui/src/generated/api.ts`.
const HEADER: &str = "// Generated from BEACON's Rust API types by crates/core/tests/generated_types_are_current.rs. Do not edit.\n// Regenerate: BEACON_WRITE_GENERATED=1 cargo test -p beacon-core --test generated_types_are_current\n";

/// The whole content of `ui/src/generated/api.ts`: the header, then one
/// `export type` per API type, sorted by name.
///
/// 64-bit integers render as `number`, not `ts-rs`'s default `bigint`:
/// `serde_json` writes them as plain JSON numbers and `JSON.parse` reads
/// them back as `number`, so `bigint` would describe a value the UI never
/// receives. Every count and latency here fits in 2^53.
pub fn render() -> String {
    let cfg = Config::new().with_large_int("number");
    let mut decls = vec![
        decl::<TargetConfig>(&cfg),
        decl::<MetricStatus>(&cfg),
        decl::<SampleView>(&cfg),
        decl::<Unit>(&cfg),
        decl::<TargetStatus>(&cfg),
        decl::<HistoryEntry>(&cfg),
        decl::<SignalEntry>(&cfg),
        decl::<SeriesResponse>(&cfg),
        decl::<SeriesPointView>(&cfg),
        decl::<UptimeEntry>(&cfg),
        decl::<UptimeWindows>(&cfg),
        decl::<UptimeWindow>(&cfg),
        decl::<IncidentView>(&cfg),
        decl::<IncidentCauseView>(&cfg),
        decl::<ChangeEventView>(&cfg),
        decl::<AnswerView>(&cfg),
        decl::<AnswerInput>(&cfg),
        decl::<TimelineResponse>(&cfg),
        decl::<TimelineTarget>(&cfg),
        decl::<TimelineMetric>(&cfg),
        decl::<TimelineIncident>(&cfg),
        decl::<TimelineSegment>(&cfg),
        decl::<TimelineSpan>(&cfg),
        decl::<ReportResponse>(&cfg),
        decl::<ReportTarget>(&cfg),
        decl::<ReportMetric>(&cfg),
        decl::<TargetUptime>(&cfg),
        decl::<UptimeSpan>(&cfg),
        decl::<AnalystStatus>(&cfg),
        decl::<AnalystStatusEntry>(&cfg),
        decl::<DefaultsView>(&cfg),
        decl::<NotifierSummary>(&cfg),
        decl::<TestResult>(&cfg),
        decl::<SilenceView>(&cfg),
        decl::<SilenceInput>(&cfg),
        decl::<EmailView>(&cfg),
        decl::<EmailInput>(&cfg),
        decl::<SettingsResponse>(&cfg),
        decl::<SettingsInput>(&cfg),
        decl::<TargetInput>(&cfg),
        decl::<TargetConfigView>(&cfg),
        decl::<ScopeFields>(&cfg),
        decl::<DetectedExporterPlatform>(&cfg),
        decl::<ExporterProbeResponse>(&cfg),
        decl::<UrlProbeResponse>(&cfg),
        decl::<UiManifest>(&cfg),
        decl::<SettingsField>(&cfg),
        decl::<FieldKind>(&cfg),
    ];
    decls.sort();
    let mut out = HEADER.to_string();
    for (_, text) in decls {
        out.push('\n');
        out.push_str(&text);
    }
    out
}

/// One type's name, and its doc comment and `export` declaration.
fn decl<T: TS>(cfg: &Config) -> (String, String) {
    let docs = T::docs().unwrap_or_default();
    (T::ident(cfg), format!("{docs}export {}\n", T::decl(cfg)))
}
