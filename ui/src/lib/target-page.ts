// The target page's pure decisions: which metric it opens on, which
// sample its chart opens on, which metrics need attention, and how a
// history row's outcome and reason are drawn.
//
// Rationale: the page used to open on the deep link's metric or the first
// one. With every metric shown as a card, the one that needs attention is
// the one to chart first, and the worst of them first of all: an outage
// before a BEACON fault before a slow check, so a Degraded card listed
// early never hides a Down one. A metric that is only not yet known (just
// added, never confirmed) is not a problem to open on. The chart opens on a
// sample the latest probe has, so it never opens on an empty series that a
// sample with data sits beside. A reason is
// coloured by its outcome, so only a Down reason reads red. As pure
// functions over `/api/status` these have unit tests; the screen
// (../targets.ts) only draws what they return.

import type { MetricStatus, TargetStatus } from "../api";
import type { MetricRef } from "./deeplink";
import { type AttentionKind, needsAttention, statusKind, type StatusKind } from "./status";

/// The metric's kind when it needs attention (down, degraded, unmeasured),
/// else null.
export function attentionKind(m: MetricStatus): AttentionKind | null {
  const kind = statusKind(m);
  return needsAttention(kind) ? kind : null;
}

/// Which attention kind the page opens on first: an outage, then a BEACON
/// fault, then a slow check.
const OPEN_ORDER: readonly AttentionKind[] = ["down", "unmeasured", "degraded"];

/** Which metric the page opens on: the deep link's when the target has it;
 *  else the worst metric that needs attention (down > unmeasured >
 *  degraded, registry order breaking ties); else the first.
 *  `note` explains a deep link the target does not have. */
export function defaultMetric(t: TargetStatus, requested: MetricRef | null): { index: number; note: string | null } {
  if (requested) {
    const found = t.metrics.findIndex((m) => m.plugin === requested.plugin && m.metric === requested.metric);
    if (found !== -1) return { index: found, note: null };
  }
  let index = 0;
  let best = OPEN_ORDER.length;
  t.metrics.forEach((m, i) => {
    const kind = attentionKind(m);
    const rank = kind === null ? OPEN_ORDER.length : OPEN_ORDER.indexOf(kind);
    if (rank < best) {
      best = rank;
      index = i;
    }
  });
  if (!requested) return { index, note: null };

  const missing = `${requested.plugin}/${requested.metric} is not monitored for this target`;
  const shown = t.metrics[index];
  return { index, note: shown ? `${missing}; showing ${shown.plugin}/${shown.metric}.` : `${missing}.` };
}

/// A history row's outcome as a status kind, for its icon: a probe BEACON
/// could not take (unmeasured) or had nothing to measure (skipped) is grey,
/// never a verdict; an outcome this UI does not know is "not yet known",
/// never up.
export function outcomeKind(outcome: string): StatusKind {
  switch (outcome) {
    case "up":
    case "degraded":
    case "down":
      return outcome;
    case "unmeasured":
    case "skipped":
      return "unmeasured";
    default:
      return "unknown";
  }
}

/// The class for a reason shown beside `outcome`: down → "reason-down",
/// degraded → "reason-degraded", anything else → "reason-muted". A reason
/// BEACON gives for a probe it could not take, or had nothing to measure,
/// is context, never a verdict, so it is never red.
export function reasonClass(outcome: string | null): string {
  switch (outcome) {
    case "down":
      return "reason-down";
    case "degraded":
      return "reason-degraded";
    default:
      return "reason-muted";
  }
}

/// The sample the chart opens on: the first declared sample present in
/// m.samples (the latest probe), else the first declared, else null. A
/// plain-http site has no `hsts`, so its headers chart opens on `csp`
/// rather than on an empty series.
export function defaultSample(m: MetricStatus): string | null {
  const present = m.declared_samples.find((s) => m.samples[s.name] !== undefined);
  return (present ?? m.declared_samples[0])?.name ?? null;
}

/// The reason a metric is not running, or null. A null probe time with an
/// unmeasured outcome occurs only for a target BEACON could not start (a
/// probe that was taken always has a time), so that pair is the test; the
/// reason's text is not parsed beyond dropping its "not running: " prefix.
export function notRunningReason(m: MetricStatus): string | null {
  if (m.last_probe_at !== null || m.last_outcome !== "unmeasured") return null;
  const reason = m.last_reason;
  if (reason === null) return "BEACON could not start this target";
  const prefix = "not running: ";
  const at = reason.indexOf(prefix);
  return at === -1 ? reason : reason.slice(at + prefix.length);
}

/// The reason a whole target is not running (every metric is, which is how
/// BEACON lists one it could not start), or null.
export function targetNotRunning(t: TargetStatus): string | null {
  if (t.metrics.length === 0) return null;
  const reasons = t.metrics.map(notRunningReason);
  return reasons.every((r) => r !== null) ? reasons[0] : null;
}

/// Whether the chart should be read again on this poll. Never unless the
/// metric has a new probe time. Then when the drawn series has no points and
/// the latest probe carries the charted sample (a new target's chart fills
/// within one probe) or a bucket's width has
/// passed since it was read, so a 30-day series (4 h buckets) is read at
/// most every 4 hours, never every few seconds.
export function chartRefreshDue(args: {
  loadedProbeAt: string | null;
  probeAt: string | null;
  drawnPoints: number;
  bucketSecs: number;
  fetchedAtMs: number;
  nowMs: number;
  sampleSeen: boolean;
}): boolean {
  if (args.probeAt === null || args.probeAt === args.loadedProbeAt) return false;
  // An empty chart fills within one probe, but only when the probe records
  // the charted sample; a check that never does waits a bucket like the rest.
  if (args.drawnPoints === 0 && args.sampleSeen) return true;
  return args.nowMs - args.fetchedAtMs >= args.bucketSecs * 1000;
}

/// Whether the history's first page should be read again: the metric has a
/// new probe time. One small request per probe, not per poll.
export function historyRefreshDue(loadedProbeAt: string | null, probeAt: string | null): boolean {
  return probeAt !== null && probeAt !== loadedProbeAt;
}
