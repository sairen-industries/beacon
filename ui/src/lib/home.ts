// The home page's logic: the health summary, the problem cards, when to
// refetch the slower sections, and how a signal reads.
//
// Rationale: the home page answers "is anything wrong, where, and since
// when?" from the shared 5 s poll, so its choices live here as pure
// functions with tests, and home.ts only draws them. Every target rolls up
// by lib/status.ts's worstKind, so a BEACON fault counts as "not measured",
// never as down (monitoring semantics). Only a target whose worst kind is
// Down or a real BEACON fault makes a card (status.ts's makesCard), and the
// card lists only those checks; Degraded is a warning, counted in the
// summary but not carded: `warnings` lists those checks for the overview's
// Warnings card, longest-standing first. Problem cards sort worst first
// (lib/sidebar.ts's worstFirst: the sidebar itself is by name) and link
// through targetHref, so a name with spaces, `/` or `#` still works. When
// no card shows and not all is up, `quietText` says why, dropping any count
// that is zero. `changed` is the rule that
// refetches the timeline, incidents and signals at once: those are built
// from recorded state changes and fault edges, and a new `since` or
// `beacon_fault_since` is exactly when one was recorded, while a new probe
// alone records nothing. Signals are advisory, so a signal line is plain
// text and carries no state kind. Names no plugin or metric.

import type { MetricStatus, SeriesPointView, SignalEntry, TargetStatus } from "../api";
import { targetHref } from "./deeplink";
import { metricDisplay } from "./metrics";
import { sidebarEntries, worstFirst } from "./sidebar";
import {
  type AttentionKind,
  makesCard,
  STATUS_GLYPH,
  STATUS_ORDER,
  type StatusKind,
  statusKind,
  worstKind,
} from "./status";
import { timeSince } from "./time";

/// Targets per worst kind, and the total.
export interface SummaryCounts {
  total: number;
  byKind: Record<StatusKind, number>;
}

/// Each target counted once, by its worst kind; every kind is present,
/// zero when no target has it.
export function summaryCounts(targets: TargetStatus[]): SummaryCounts {
  const byKind = Object.fromEntries(STATUS_ORDER.map((k) => [k, 0])) as Record<StatusKind, number>;
  for (const t of targets) byKind[worstKind(t)] += 1;
  return { total: targets.length, byKind };
}

/// The overview's quiet message when no target makes a card and not all
/// are up: "No target is down; 2 have warnings, 1 not yet known". Zero
/// counts are dropped, "1 has a warning" is singular, and it is null when
/// there is nothing to say: a card speaks (a down or unmeasured target), or
/// nothing is degraded or not yet known (the all-clear speaks).
export function quietText(counts: SummaryCounts): string | null {
  const { down, unmeasured, degraded, unknown } = counts.byKind;
  if (down > 0 || unmeasured > 0) return null;
  const parts: string[] = [];
  if (degraded > 0) parts.push(degraded === 1 ? "1 has a warning" : `${degraded} have warnings`);
  if (unknown > 0) parts.push(`${unknown} not yet known`);
  return parts.length === 0 ? null : `No target is down; ${parts.join(", ")}`;
}

/// One problem metric on a card. `text` names the metric, its state and the
/// duration, e.g. "web-vitals / uptime · down for 12m", which is all a card
/// draws for it.
export interface ProblemMetric {
  text: string;
}

/// One card: a target whose worst kind makes a card (down or unmeasured).
export interface Problem {
  target: string;
  kind: AttentionKind;
  /// `targetHref(target, { plugin, metric })` of the worst metric.
  href: string;
  metrics: ProblemMetric[];
  /// The worst metric's readable `last_reason`, or its `metricDisplay` detail.
  reason: string | null;
  /// A tooltip for `reason`: the exact time behind a local time it shows.
  reasonTitle: string | null;
  /// The worst metric (first in registry order among the worst kind), for the sparkline.
  worst: MetricStatus;
}

/// When a problem metric's current reading began: an unmeasured metric's
/// open fault, else its latest probe; a confirmed state's `since`.
function problemStart(m: MetricStatus, kind: AttentionKind): string | null {
  if (kind === "unmeasured") return m.beacon_fault_since ?? m.last_probe_at;
  return m.since;
}

/// "<plugin> / <metric> · <label> for <duration>"; the duration is left out
/// when the start time is missing, rather than reading "for -".
function problemText(m: MetricStatus, kind: AttentionKind, now: number): string {
  const head = `${m.plugin} / ${m.metric} · ${STATUS_GLYPH[kind].label}`;
  const start = problemStart(m, kind);
  const elapsed = timeSince(start, now);
  return start === null || elapsed === "-" ? head : `${head} for ${elapsed}`;
}

/// Problem targets, worst first (STATUS_ORDER, then name).
export function problems(targets: TargetStatus[], now: number): Problem[] {
  const byName = new Map(targets.map((t) => [t.name, t]));
  const out: Problem[] = [];
  for (const entry of worstFirst(sidebarEntries(targets, null))) {
    const t = byName.get(entry.name);
    const kind = entry.kind;
    if (!t || !makesCard(kind)) continue;
    const worst = t.metrics.find((m) => statusKind(m) === kind);
    if (!worst) continue;
    const metrics: ProblemMetric[] = [];
    for (const m of t.metrics) {
      const k = statusKind(m);
      if (!makesCard(k)) continue;
      metrics.push({ text: problemText(m, k, now) });
    }
    out.push({
      target: t.name,
      kind,
      href: targetHref(t.name, { plugin: worst.plugin, metric: worst.metric }),
      metrics,
      reason: worst.last_reason ?? metricDisplay(worst).detail,
      reasonTitle: worst.last_reason ? null : metricDisplay(worst).detailTitle,
      worst,
    });
  }
  return out;
}

/// One line of the overview's Warnings card: a check whose kind is degraded.
export interface Warning {
  target: string;
  plugin: string;
  metric: string;
  reason: string | null;
  since: string | null;
}

/// Every check whose statusKind is "degraded", longest-standing first.
export function warnings(targets: TargetStatus[]): Warning[] {
  const out: Warning[] = [];
  for (const t of targets) {
    for (const m of t.metrics) {
      if (statusKind(m) !== "degraded") continue;
      out.push({ target: t.name, plugin: m.plugin, metric: m.metric, reason: m.last_reason, since: m.since });
    }
  }
  // Oldest `since` first; a missing or unreadable one last. Ties keep the
  // targets' and the registry's order (a stable sort).
  const start = (w: Warning): number => {
    const at = w.since === null ? NaN : Date.parse(w.since);
    return Number.isFinite(at) ? at : Infinity;
  };
  return out.sort((a, b) => {
    const [x, y] = [start(a), start(b)];
    return x === y ? 0 : x < y ? -1 : 1;
  });
}

/// Every (target, plugin, metric) in a poll, keyed to what `changed` compares.
function edges(targets: TargetStatus[]): Map<string, string> {
  const out = new Map<string, string>();
  for (const t of targets) {
    // JSON keys cannot collide however the ids are spelled.
    out.set(JSON.stringify([t.name]), "");
    for (const m of t.metrics) {
      out.set(JSON.stringify([t.name, m.plugin, m.metric]), JSON.stringify([m.since, m.beacon_fault_since]));
    }
  }
  return out;
}

/// True when any metric's `since` or `beacon_fault_since` differs between
/// polls, or a target or metric appeared or went away. `prev === null` is true.
export function changed(prev: TargetStatus[] | null, next: TargetStatus[]): boolean {
  if (prev === null) return true;
  const a = edges(prev);
  const b = edges(next);
  if (a.size !== b.size) return true;
  for (const [key, value] of a) {
    if (b.get(key) !== value) return true;
  }
  return false;
}

/// One signals-feed line, plain text, no state colour.
export interface SignalLine {
  target: string;
  href: string;
  summary: string;
  meta: string;
}

/// meta = "<severity> · <count> times · <timeSince(last_at)> ago" ("once" for count 1).
export function signalLine(s: SignalEntry, now: number): SignalLine {
  const times = s.count === 1 ? "once" : `${s.count} times`;
  return {
    target: s.target,
    href: targetHref(s.target),
    summary: s.summary,
    meta: `${s.severity} · ${times} · ${timeSince(s.last_at, now)} ago`,
  };
}

/// A day, in ms: the span of a problem card's sparkline.
const DAY_MS = 86_400_000;

/// The window, in epoch ms, a card's 24 h sparkline is placed in.
///
/// A series response carries no window of its own, so `to` is the
/// browser's `now` unless the points prove that clock wrong: a bucket that
/// ends after `now` means the browser is behind, so `to` moves up to that
/// end; a bucket that starts over a day before `to` means it is ahead, so
/// `to` moves back to a day after that start. Either way the points keep
/// their spacing instead of clamping to one edge. Recent data alone (a
/// metric that started reporting an hour ago) proves nothing and keeps
/// `now`, so a short history still reads as short.
export function trendWindow(points: SeriesPointView[], bucketSecs: number, now: number): { from: number; to: number } {
  const starts = points.map((p) => Date.parse(p.at)).filter((t) => Number.isFinite(t));
  let to = now;
  if (starts.length > 0) {
    to = Math.max(to, Math.max(...starts) + bucketSecs * 1000);
    to = Math.min(to, Math.min(...starts) + DAY_MS);
  }
  return { from: to - DAY_MS, to };
}
