// Status, readable: a metric's and a target's health kind, and an
// analyst's status line.
//
// Rationale: the sidebar, the home screen and the target page all draw a
// health state as an icon, so the mapping from `/api/status` to one of five
// kinds lives here once, as pure functions with tests. `unmeasured` is its
// own kind, never folded into `down`: a probe BEACON could not take says
// nothing about the site (monitoring semantics), so a target whose metrics
// are all unmeasured rolls up grey, below degraded. A skipped probe is not
// unmeasured: it had nothing to measure yet (a new heartbeat, a host metric
// waiting for its second sample), so the check reads as its confirmed state.
// Only Down and a real BEACON fault earn a problem card (CARD_KINDS);
// Degraded is a warning. The analyst status line was a private helper in
// targets.ts and is tested here beside them.

import type { AnalystStatus, MetricStatus, TargetStatus } from "../api";

/// One of the five ways a health state is drawn.
export type StatusKind = "down" | "degraded" | "unmeasured" | "unknown" | "up";

/// Worst first: the topbar's worst state, the overview's order and the
/// rollup's precedence (the sidebar itself is by name).
export const STATUS_ORDER: readonly StatusKind[] = ["down", "degraded", "unmeasured", "unknown", "up"];

/// Glyph and accessible label for a kind: a shape as well as a colour.
/// The kinds that need attention: a card is highlighted for them and the
/// target page prefers to open on them. "Not yet known" is not a problem.
export type AttentionKind = Extract<StatusKind, "down" | "degraded" | "unmeasured">;

/// Every attention kind, worst first.
export const ATTENTION: readonly AttentionKind[] = ["down", "degraded", "unmeasured"];

/// Whether `kind` needs attention.
export function needsAttention(kind: StatusKind): kind is AttentionKind {
  return (ATTENTION as readonly StatusKind[]).includes(kind);
}

/// Kinds that earn a problem card on the overview: a Down check or a real
/// BEACON fault. Degraded is a warning (home's Warnings section), not a card.
export const CARD_KINDS: readonly AttentionKind[] = ["down", "unmeasured"];

/// Whether `kind` earns a problem card on the overview.
export function makesCard(kind: StatusKind): kind is AttentionKind {
  return (CARD_KINDS as readonly StatusKind[]).includes(kind);
}

export const STATUS_GLYPH: Record<StatusKind, { glyph: string; label: string }> = {
  up: { glyph: "✓", label: "up" },
  degraded: { glyph: "!", label: "degraded" },
  down: { glyph: "✕", label: "down" },
  unknown: { glyph: "?", label: "not yet known" },
  unmeasured: { glyph: "–", label: "not measured" },
};

/// One metric's kind: `unmeasured` when its latest probe was unmeasured
/// (whatever its confirmed state), else its confirmed state. A skipped probe
/// falls through to the confirmed state: nothing to measure is not a fault.
export function statusKind(m: MetricStatus | undefined): StatusKind {
  if (!m) return "unknown";
  if (m.last_outcome === "unmeasured") return "unmeasured";
  switch (m.state) {
    case "up":
    case "degraded":
    case "down":
      return m.state;
    default:
      return "unknown";
  }
}

/// The icon on a metric's card on the target's own page. It is
/// `statusKind`, except that a card whose latest probe was skipped and whose
/// confirmed state is up or degraded is the grey "not measured" glyph with a
/// label saying so: a green tick beside "no response" would say the check
/// passed. The sidebar and the overview keep the confirmed state (statusKind
/// is unchanged), and a skipped check whose confirmed state is down stays
/// down. Presentation only: state and alerting are untouched.
export function cardIcon(m: MetricStatus): { kind: StatusKind; label?: string } {
  const kind = statusKind(m);
  if (m.last_outcome === "skipped" && (kind === "up" || kind === "degraded")) {
    return { kind: "unmeasured", label: `latest probe could not measure; last confirmed: ${kind}` };
  }
  return { kind };
}

/// A target's worst metric kind; `unknown` with no metrics.
export function worstKind(t: TargetStatus): StatusKind {
  if (t.metrics.length === 0) return "unknown";
  const rank = (k: StatusKind) => STATUS_ORDER.indexOf(k);
  return t.metrics.map(statusKind).reduce((worst, k) => (rank(k) < rank(worst) ? k : worst));
}

/// What an analyst is doing, readable. Plain text, no state colour: this
/// explains the signals list, it is not a health verdict. `labelOf` names
/// a missing sample the way the page does (its declared label); by default
/// the name itself.
export function analystStatusText(
  status: AnalystStatus,
  labelOf: (name: string) => string = (name) => name,
): string {
  switch (status.state) {
    case "learning":
      return `Learning: ${status.seen} of ${status.needed} samples`;
    case "ready":
      return "Ready";
    case "not_applicable":
      return `Not applicable (needs ${status.missing.map(labelOf).join(", ")})`;
    case "disabled":
      return `Disabled (${status.reason})`;
  }
}
