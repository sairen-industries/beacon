// network's per-metric views: port's and ping's cards on the target page.
//
// Rationale: a host target's page asks "does it accept connections, and
// does it answer?". Each view reads only its own MetricStatus, so the
// target page's poll serves both cards and no view fetches. A probe that
// measured nothing (never probed, or unmeasured because BEACON could not
// open its ICMP socket) reads exactly as core's fallback card does, so
// BEACON's own fault is grey text, never a number or "no reply". A failed
// probe without the sample a view reads shows the state and its reason.
// These helpers are kept here rather than shared with web-vitals' views:
// one plugin's UI never imports another's.

import type { MetricStatus } from "../../src/api";
import { fallbackCard } from "../../src/lib/metric-card";
import { metricDisplay } from "../../src/lib/metrics";
import { formatValue } from "../../src/lib/format";
import { timeSince } from "../../src/lib/time";
import type { MetricCard, MetricView } from "../../src/panels/types";

/// Core's fallback card when the latest probe measured nothing of this
/// metric (never probed, unmeasured, skipped), else null.
function notMeasuredCard(m: MetricStatus): MetricCard | null {
  if (m.last_probe_at === null || m.last_outcome === "unmeasured" || m.last_outcome === "skipped") {
    return fallbackCard(m);
  }
  return null;
}

/// A measured probe without the sample a view reads (a refused port, a
/// name that did not resolve): the state, and the probe's reason.
function noValueCard(m: MetricStatus): MetricCard {
  const headline = metricDisplay(m).label;
  return m.last_reason ? { headline, sub: m.last_reason } : { headline };
}

/// "up for 21m" or "degraded for 3m", when the metric is in either state.
function inState(m: MetricStatus): MetricCard["sub"] {
  return (m.state === "up" || m.state === "degraded") && m.since !== null
    ? `${m.state} for ${timeSince(m.since)}`
    : undefined;
}

/// port: "12 ms to connect" from connect_ms; the reason when down.
export function portView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const connect = m.samples["connect_ms"];
      if (m.last_outcome === "down" || connect === undefined) return noValueCard(m);
      const headline = `${formatValue(connect, "ms")} to connect`;
      const sub = inState(m);
      return sub ? { headline, sub } : { headline };
    },
  };
}

/// ping: "18 ms · 0.0% loss" from rtt_ms and loss_pct; "no reply" when down
/// because every request went unanswered.
export function pingView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const rtt = m.samples["rtt_ms"];
      const loss = m.samples["loss_pct"];
      // Every request lost: the host was reached for, and said nothing.
      // Any other down (the name did not resolve) keeps core's label.
      if (m.last_outcome === "down" && loss === 100) {
        return m.last_reason ? { headline: "no reply", sub: m.last_reason } : { headline: "no reply" };
      }
      if (m.last_outcome === "down" || rtt === undefined || loss === undefined) return noValueCard(m);
      const headline = `${formatValue(rtt, "ms")} · ${formatValue(loss, "percent")} loss`;
      const max = m.samples["rtt_max_ms"];
      return max === undefined ? { headline } : { headline, sub: `max ${formatValue(max, "ms")}` };
    },
  };
}
