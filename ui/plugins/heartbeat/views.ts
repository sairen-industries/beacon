// heartbeat's per-metric view: checkin's card on the target page.
//
// Rationale: a heartbeat target's page asks "when did the job last run,
// and when is it next due?". The view reads only its own MetricStatus, so
// the target page's poll serves the card and the view never fetches.
// - Up reads the last check-in's age and the time left in the period (or
//   how far past it the job is, while it is still inside its grace).
// - Down reads the metric's own reason: a missed check-in or the job's
//   reported failure, which says more than an age would.
// - A wait is a Skipped probe: for the first check-in, or for the next
//   one after BEACON restarted. Core's fallback would read "no response",
//   which on a heartbeat sounds like an outage, so the view names the
//   wait with the reason the metric gave ("waiting for the first
//   check-in" when there is none).
// - A probe that measured nothing (never probed, or a check-in read that
//   failed) reads exactly as core's fallback card does, so BEACON's own
//   fault is grey text, never an age.
// Every span reads through core's `formatValue` as a `seconds` sample does.
// These helpers are kept here rather than shared with another plugin's
// views: one plugin's UI never imports another's.

import type { MetricStatus } from "../../src/api";
import { fallbackCard } from "../../src/lib/metric-card";
import { formatValue } from "../../src/lib/format";
import { metricDisplay } from "../../src/lib/metrics";
import type { MetricCard, MetricView } from "../../src/panels/types";

/// "next due in 21h", "due now", or "overdue by 2h" while inside the grace.
function dueText(since: number, period: number): string {
  const left = period - since;
  if (left > 0) return `next due in ${formatValue(left, "seconds")}`;
  if (left === 0) return "due now";
  return `overdue by ${formatValue(-left, "seconds")}`;
}

/// checkin: "checked in 3h ago", sub "next due in 21h" or "overdue by 2h",
/// from since_checkin_seconds and period_seconds; the reason when down or
/// skipped, and "waiting for the first check-in" when skipped with none.
export function checkinView(): MetricView {
  return {
    card(m: MetricStatus): MetricCard {
      if (m.last_probe_at === null || m.last_outcome === "unmeasured") return fallbackCard(m);
      if (m.last_outcome === "skipped") return { headline: m.last_reason || "waiting for the first check-in" };
      const since = m.samples["since_checkin_seconds"];
      if (m.last_outcome === "down" || since === undefined) {
        const headline = metricDisplay(m).label;
        return m.last_reason ? { headline, sub: m.last_reason } : { headline };
      }
      // A check-in stamped a moment ahead of BEACON's clock reads "0s ago".
      const headline = `checked in ${formatValue(Math.max(0, since), "seconds")} ago`;
      const period = m.samples["period_seconds"];
      return period === undefined ? { headline } : { headline, sub: dueText(since, period) };
    },
  };
}
