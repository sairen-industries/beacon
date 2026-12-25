// The target form's rules: which core fields a kind shows, what a blank
// field's placeholder says, what a blank field sends, when Advanced opens
// by itself, and what the "What stands behind it" fields send and where the
// server's refusal of them belongs.
//
// Rationale: the form has one rule for every field, "a blank field uses
// the default shown" (spec §5). The placeholder is the real default, and
// emptying a configured field removes it from beacon.toml, which the
// server does when it is sent `null`. The danger is sending `null` for a
// field the form never loaded: after a failed config load every field is
// blank, and a `null` then would silently wipe the target's thresholds.
// `blankRule` is the one place that decides, so the core fields, the port
// and every plugin setting decide the same way. Pure here, the DOM in
// ../targets.ts and ../settings-form.ts, so each case has a unit test.
//
// `[target.scope]` is sent whole, so its five fields follow the same rule
// as a group (`scopeToSend`): untouched is not sent, all blank removes a
// configured scope, and a scope the form never loaded is never sent. The
// form checks nothing in it: the server is the validator, and
// `scopeRefusal` only finds which field its words are about.

import type { ScopeFields } from "../api";
import type { TargetKind } from "./target-kind";

/// The core tuning keys the target form offers.
export type CoreKey = "timeout" | "failure_threshold" | "recovery_threshold" | "degraded_threshold" | "alert_cooldown";

const ALL_CORE: CoreKey[] = ["timeout", "failure_threshold", "recovery_threshold", "degraded_threshold", "alert_cooldown"];

/// Core tuning fields shown for `kind`: all five, less timeout and
/// degraded_threshold for a heartbeat, which never fetches anything and
/// never reaches a Degraded outcome.
export function coreFieldsFor(kind: TargetKind): CoreKey[] {
  if (kind === "heartbeat") return ALL_CORE.filter((k) => k !== "timeout" && k !== "degraded_threshold");
  return [...ALL_CORE];
}

/// "30s (default)" from a known default; the kind hint when defaults could
/// not be read, or the field has none.
export function defaultPlaceholder(value: string | number | null, hint: string): string {
  return value === null || value === "" ? hint : `${value} (default)`;
}

/// What to send for one field: the typed value; null when blank and
/// `loaded` is non-null; undefined (omit) when blank and nothing was
/// configured or the config never loaded. An omitted field keeps whatever
/// is on disk, so a form that could not load the config never removes
/// anything.
export function blankRule<T>(raw: string, loaded: T | null | undefined, parse: (s: string) => T): T | null | undefined {
  const typed = raw.trim();
  if (typed !== "") return parse(typed);
  return loaded === null || loaded === undefined ? undefined : null;
}

/// Whether Advanced opens by itself: any field inside has a configured
/// value, so an override is never hidden.
export function advancedOpen(configured: Array<unknown>): boolean {
  return configured.some((v) => v !== null && v !== undefined);
}

/// The five scope fields as typed.
export interface ScopeText {
  guest: string;
  node: string;
  exporter: string;
  units: string;
  containers: string;
}

const SCOPE_KEYS = ["guest", "node", "exporter", "units", "containers"] as const;

/// What the fields show for a configured scope: each list joined with
/// ", ", every field blank for none.
export function scopeText(scope: ScopeFields | null): ScopeText {
  return {
    guest: scope?.guest ?? "",
    node: scope?.node ?? "",
    exporter: scope?.exporter ?? "",
    units: (scope?.units ?? []).join(", "),
    containers: (scope?.containers ?? []).join(", "),
  };
}

/// A typed list: split on commas, spaces and line breaks, blanks dropped.
/// Neither a unit name nor a container name can hold a comma or a space.
export function scopeNames(raw: string): string[] {
  return raw
    .split(/[,\s]/)
    .map((name) => name.trim())
    .filter((name) => name !== "");
}

/// What to send as `scope`. `loaded` is the configured scope, null when
/// none is configured, undefined when an edit's configuration never loaded.
/// - undefined (omit): `loaded` is undefined; or every field reads as
///   `scopeText(loaded)` does; or every field is blank and `loaded` is null.
/// - null: every field is blank and `loaded` is a scope.
/// - otherwise the five fields, guest, node and exporter trimmed (null when
///   blank) and the lists through `scopeNames`.
export function scopeToSend(typed: ScopeText, loaded: ScopeFields | null | undefined): ScopeFields | null | undefined {
  if (loaded === undefined) return undefined;
  const shown = scopeText(loaded);
  if (SCOPE_KEYS.every((key) => typed[key] === shown[key])) return undefined;
  const sent: ScopeFields = {
    guest: typed.guest.trim() || null,
    node: typed.node.trim() || null,
    exporter: typed.exporter.trim() || null,
    units: scopeNames(typed.units),
    containers: scopeNames(typed.containers),
  };
  const blank =
    sent.guest === null &&
    sent.node === null &&
    sent.exporter === null &&
    sent.units.length === 0 &&
    sent.containers.length === 0;
  if (!blank) return sent;
  return loaded === null ? undefined : null;
}

/// The marker every scope refusal carries, as the server writes it
/// (crates/core/src/config/mod.rs; pinned by
/// crates/core/tests/api_targets_say_what_stands_behind_them.rs).
const SCOPE_MARKER = "[target.scope] ";

/// Where a refused save's message belongs: null when it does not contain
/// "[target.scope] "; else the server's words after that marker and the
/// field they are about ("guest", "node", or else "exporter").
export function scopeRefusal(message: string): { field: "guest" | "node" | "exporter"; text: string } | null {
  const at = message.indexOf(SCOPE_MARKER);
  if (at < 0) return null;
  const text = message.slice(at + SCOPE_MARKER.length);
  const field = text.startsWith("guest") ? "guest" : text.startsWith("node") ? "node" : "exporter";
  return { field, text };
}
