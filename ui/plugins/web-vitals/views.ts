// web-vitals' per-metric views: each metric's card and detail on the target
// page.
//
// Rationale: a target page asks "how is this site doing on everything?".
// Each view reads only its own MetricStatus, so the target page's poll serves
// every card and no view fetches. The views share one definition of the
// phase bar and its legend (perf.ts), the header checks (headers.ts) and
// core's `formatValue` (src/lib/format.ts), each number in its sample's
// declared unit, so a number always reads the same. A probe that measured
// nothing of this metric's own (never probed, unmeasured, skipped) reads
// exactly as core's fallback card does, so a BEACON fault is
// grey text on every card, never a number or a verdict; a probe that failed
// without the sample a view reads shows the state and its reason, never
// "undefined ms". content and domain_expiry skip on purpose (an error page
// is uptime's to report; a TLD may have no RDAP service), so their skipped
// probe reads "Not checked" with its reason instead of "no response".

import type { MetricStatus } from "../../src/api";
import { fallbackCard } from "../../src/lib/metric-card";
import { metricDisplay } from "../../src/lib/metrics";
import { formatValue } from "../../src/lib/format";
import { notRunningReason } from "../../src/lib/target-page";
import { timeSince } from "../../src/lib/time";
import type { MetricCard, MetricView } from "../../src/panels/types";
import { CHECKS, checkLabel, failingChecks } from "./headers";
import { noBarText, phaseBar, phaseLegend } from "./perf";

/// "1 day", "32 days".
function count(n: number, one: string, many: string): string {
  return `${n} ${n === 1 ? one : many}`;
}

/// Core's fallback card when the latest probe measured nothing of this
/// metric (never probed, unmeasured, skipped), else null.
function notMeasuredCard(m: MetricStatus): MetricCard | null {
  if (m.last_probe_at === null || m.last_outcome === "unmeasured" || m.last_outcome === "skipped") {
    return fallbackCard(m);
  }
  return null;
}

/// A measured probe without the sample a view reads (a failed check, a
/// refused connection): the state, and the probe's reason when it has one.
function noValueCard(m: MetricStatus): MetricCard {
  const headline = metricDisplay(m).label;
  return m.last_reason ? { headline, sub: m.last_reason } : { headline };
}

/// `{ headline }`, with `sub` only when there is one to show.
function withSub(headline: string, parts: string[]): MetricCard {
  return parts.length > 0 ? { headline, sub: parts.join(" · ") } : { headline };
}

/// A detail element: the detail views' one root, so the target page mounts
/// whatever a view returns under the chart.
function detailRoot(): HTMLElement {
  const root = document.createElement("div");
  root.className = "metric-detail";
  return root;
}

/// A paragraph of plain text.
function para(text: string, title?: string | null): HTMLElement {
  const p = document.createElement("p");
  p.textContent = text;
  if (title) p.title = title;
  return p;
}

/// A deliberate skip (content's error page is uptime's to report; a TLD
/// with no RDAP service has nothing to check): "Not checked" and why,
/// never core's "no response", since the site may well have answered.
function notCheckedCard(m: MetricStatus): MetricCard {
  return m.last_reason ? { headline: "Not checked", sub: m.last_reason } : { headline: "Not checked" };
}

/// "checked 8s ago", when there has been a probe.
function checkedAgo(m: MetricStatus): string[] {
  return m.last_probe_at ? [`checked ${timeSince(m.last_probe_at)} ago`] : [];
}

/// A days-remaining sample as a headline, rounded down: a registration or
/// certificate with 0.5 days left has 0 whole days, and one that expired
/// half a day ago reads as expired, never "0 days left".
function daysLeftText(days: number): string {
  const whole = Math.floor(days);
  return whole >= 0 ? `${count(whole, "day", "days")} left` : `expired ${count(-whole, "day", "days")} ago`;
}

export function uptimeView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      if (m.state === "down" || m.last_latency_ms === null) return noValueCard(m);
      const inState = (m.state === "up" || m.state === "degraded") && m.since !== null;
      return withSub(formatValue(m.last_latency_ms, "ms"), inState ? [`${m.state} for ${timeSince(m.since)}`] : []);
    },
  };
}

export function tlsView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const days = m.samples["days_remaining"];
      if (days === undefined) return noValueCard(m);
      return withSub(daysLeftText(days), checkedAgo(m));
    },
  };
}

export function perfView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const ttfb = m.samples["ttfb_ms"];
      if (ttfb === undefined) return noValueCard(m);
      const parts: string[] = [];
      if (m.samples["total_ms"] !== undefined) parts.push(`total ${formatValue(m.samples["total_ms"], "ms")}`);
      if (m.samples["bytes"] !== undefined) parts.push(formatValue(m.samples["bytes"], "bytes"));
      return withSub(`TTFB ${formatValue(ttfb, "ms")}`, parts);
    },
    detail(m) {
      const root = detailRoot();
      const bar = phaseBar(m.samples);
      if (bar === null) {
        root.appendChild(para(noBarText(m), metricDisplay(m).detailTitle));
        return root;
      }
      root.appendChild(bar);
      const legend = phaseLegend(m.samples);
      if (legend !== null) root.appendChild(legend);
      return root;
    },
  };
}

export function headersView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      // A check with no sample did not apply (hsts on plain http).
      const applicable = CHECKS.filter((c) => m.samples[c] !== undefined);
      if (applicable.length === 0) return noValueCard(m);
      const present = applicable.filter((c) => m.samples[c] === 1).length;
      const failing = failingChecks(m).map((c) => checkLabel(m, c));
      return {
        headline: `${present} of ${applicable.length} present`,
        sub: failing.length === 0 ? "all present" : `missing: ${failing.join(", ")}`,
      };
    },
    detail(m) {
      const root = detailRoot();
      if (!CHECKS.some((c) => m.samples[c] !== undefined)) {
        // Nothing was checked: say why, never "All checks pass".
        const notRunning = notRunningReason(m);
        const why =
          notRunning !== null
            ? notRunning
            : m.last_probe_at === null
            ? "Not checked yet"
            : (metricDisplay(m).detail ?? m.last_reason ?? "No checks recorded");
        root.appendChild(para(why, m.last_probe_at === null ? null : metricDisplay(m).detailTitle));
        return root;
      }
      const failing = failingChecks(m);
      if (failing.length === 0) {
        root.appendChild(para("All checks pass"));
        return root;
      }
      const heading = document.createElement("h3");
      heading.className = "detail-heading";
      heading.textContent = "Failing checks";
      root.appendChild(heading);
      const list = document.createElement("ul");
      list.className = "failing-checks";
      for (const check of failing) {
        const item = document.createElement("li");
        item.textContent = checkLabel(m, check);
        list.appendChild(item);
      }
      root.appendChild(list);
      return root;
    },
  };
}

export function dnsView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const addresses = m.samples["address_count"];
      if (addresses === undefined) return noValueCard(m);
      const headline = count(Math.round(addresses), "address", "addresses");
      // A mismatched or empty answer records its samples and is still down:
      // the reason says why the card is red, where the timings would not.
      if (m.last_outcome === "down" && m.last_reason) return { headline, sub: m.last_reason };
      const parts: string[] = [];
      if (m.samples["resolve_ms"] !== undefined) parts.push(`resolved in ${formatValue(m.samples["resolve_ms"], "ms")}`);
      if (m.samples["ttl_s"] !== undefined) parts.push(`TTL ${formatValue(m.samples["ttl_s"], "seconds")}`);
      return withSub(headline, parts);
    },
  };
}

/// content's Down reasons, as content.rs writes them: the phrase quoted as
/// the operator typed it, and a note when only the first 5 MiB was read.
const MISSING = /^page does not contain "(.*)"( in its first 5 MiB)?$/;
const CONTAINS = /^page contains "(.*)"$/;

export function contentView(): MetricView {
  return {
    card(m) {
      if (m.last_probe_at !== null && m.last_outcome === "skipped") return notCheckedCard(m);
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      if (m.last_outcome === "up") return withSub("Found", checkedAgo(m));
      const reason = m.last_outcome === "down" ? (m.last_reason ?? "") : "";
      const missing = MISSING.exec(reason);
      if (missing) {
        const capped = missing[2] ? ["in its first 5 MiB"] : [];
        return withSub(`Missing "${missing[1]}"`, [...capped, ...checkedAgo(m)]);
      }
      const contains = CONTAINS.exec(reason);
      if (contains) return withSub(`Contains "${contains[1]}"`, checkedAgo(m));
      return noValueCard(m);
    },
  };
}

export function domainExpiryView(): MetricView {
  return {
    card(m) {
      if (m.last_probe_at !== null && m.last_outcome === "skipped") return notCheckedCard(m);
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const days = m.samples["days_remaining"];
      if (days === undefined) return noValueCard(m);
      return withSub(daysLeftText(days), checkedAgo(m));
    },
  };
}
