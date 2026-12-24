// host's per-metric views: a card per resource metric on the target page.
//
// Rationale: a host target's page asks "is the exporter answering, and is
// the machine behind it healthy?". Each view reads only its own
// MetricStatus, so the target page's poll serves every card and no view
// fetches (spec §6).
// - A measured probe reads its number: "43% busy", "82% full",
//   "3 of 3 running". A Down one keeps the number and puts the metric's
//   reason under it, since the reason names the mount, device or service
//   at fault. A Degraded one does the same with its own reason (which
//   /api/status carries since Outcome::Degraded gained one); a Degraded
//   row with no reason reads the number alone.
// - A Skipped or Unmeasured probe measured nothing this tick (a failed
//   scrape, a first sample, a counter reset, a family the exporter does not
//   serve), so the card reads its reason, which the page shows in grey,
//   never a number. With no reason, and before the first probe, it reads
//   as core's fallback card does.
// - A sample that is missing or not finite is never printed: the card
//   falls back to the state and its reason, so no card reads "NaN%".
// Every number reads through core's `formatValue` in its sample's declared
// unit, so "1.2 GiB" and "3h 40m" read here as on the chart and in history.
// These helpers are kept here rather than shared with another plugin's
// views: one plugin's UI never imports another's.

import type { MetricStatus } from "../../src/api";
import { fallbackCard } from "../../src/lib/metric-card";
import { metricDisplay } from "../../src/lib/metrics";
import { formatValue } from "../../src/lib/format";
import type { MetricCard, MetricView } from "../../src/panels/types";

/// The card when the latest probe measured nothing: core's fallback
/// before the first probe or with no reason, else the reason itself
/// (grey on the page). Null when the probe measured.
function notMeasuredCard(m: MetricStatus): MetricCard | null {
  if (m.last_probe_at === null) return fallbackCard(m);
  if (m.last_outcome === "skipped" || m.last_outcome === "unmeasured") {
    return m.last_reason ? { headline: m.last_reason } : fallbackCard(m);
  }
  return null;
}

/// A finite sample's value, else undefined.
function sample(m: MetricStatus, name: string): number | undefined {
  const value = m.samples[name];
  return value !== undefined && Number.isFinite(value) ? value : undefined;
}

/// True when the probe was Down or Degraded: its reason, when it has one
/// (a Down one does), goes under the number.
function failing(m: MetricStatus): boolean {
  return m.last_outcome === "down" || m.last_outcome === "degraded";
}

/// `headline`, with the probe's reason under it when it failed and has one,
/// else `sub` when there is one.
function withReason(m: MetricStatus, headline: string, sub?: string): MetricCard {
  if (failing(m) && m.last_reason) return { headline, sub: m.last_reason };
  return sub ? { headline, sub } : { headline };
}

/// A measured probe without the sample a view reads (an exporter that did
/// not answer, a service the exporter does not list): the state, and the
/// probe's reason.
function noValueCard(m: MetricStatus): MetricCard {
  const headline = metricDisplay(m).label;
  return m.last_reason ? { headline, sub: m.last_reason } : { headline };
}

/// exporter: "scraped in 40 ms · 1,204 series" from scrape_ms and series;
/// the reason when the exporter did not answer.
export function exporterView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const ms = sample(m, "scrape_ms");
      const series = sample(m, "series");
      if (m.last_outcome === "down" || ms === undefined || series === undefined) return noValueCard(m);
      return withReason(m, `scraped in ${formatValue(ms, "ms")} · ${formatValue(series, "count")} series`);
    },
  };
}

/// A view reading one 0–100 share as "{pct} {word}": cpu and disk_io.
function shareView(name: string, word: string): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const value = sample(m, name);
      if (value === undefined) return noValueCard(m);
      return { ...withReason(m, `${formatValue(value, "percent")} ${word}`), meter: value };
    },
  };
}

/// cpu: "43% busy" from cpu_pct; the reason under it when down.
export function cpuView(): MetricView {
  return shareView("cpu_pct", "busy");
}

/// memory: "71% used", sub "1.2 GiB available", from used_pct and
/// available_bytes; the reason as the sub when down.
export function memoryView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const used = sample(m, "used_pct");
      if (used === undefined) return noValueCard(m);
      const free = sample(m, "available_bytes");
      const sub = free === undefined ? undefined : `${formatValue(free, "bytes")} available`;
      return { ...withReason(m, `${formatValue(used, "percent")} used`, sub), meter: used };
    },
  };
}

/// The mount the reason names first, when its first clause is
/// "{mount} is {pct}% full" for the same share as `used` (the fullest
/// mount's). Any other reason may be about another disk, so none.
function fullestMount(reason: string | null, used: number): string | null {
  if (!reason) return null;
  const first = reason.split("; ")[0];
  const match = /^(.+) is (\d+(?:\.\d+)?)% full$/.exec(first);
  if (!match) return null;
  return Number(match[2]) === Math.round(used * 10) / 10 ? match[1] : null;
}

/// disk_space: "82% full" from used_pct (the fullest mount), with the
/// mount's name when a Down reason names that mount; sub "fills in 3h 40m"
/// from hours_to_full. A Down disk's reason replaces the forecast: it may
/// name another mount, or one that is gone.
export function diskSpaceView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const used = sample(m, "used_pct");
      if (used === undefined) return noValueCard(m);
      const mount = fullestMount(m.last_reason, used);
      const full = `${formatValue(used, "percent")} full`;
      const headline = mount ? `${mount} ${full}` : full;
      const hours = sample(m, "hours_to_full");
      if (m.last_outcome === "down" || hours === undefined) return { ...withReason(m, headline), meter: used };
      return { headline, sub: `fills in ${formatValue(hours, "hours")}`, meter: used, subCallout: true };
    },
  };
}

/// disk_io: "12% busy" from busy_pct (the busiest device); the reason,
/// naming the device, under it when down.
export function diskIoView(): MetricView {
  return shareView("busy_pct", "busy");
}

/// service: "3 of 3 running" from running and expected; the reason, naming
/// each service not running, under it when down.
export function serviceView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const running = sample(m, "running");
      const expected = sample(m, "expected");
      if (running === undefined || expected === undefined) return noValueCard(m);
      return withReason(m, `${Math.round(running)} of ${Math.round(expected)} running`);
    },
  };
}

/// traffic: "12.0/s requests · 0.4% errors" from requests_per_s and
/// error_pct, or "12.0/s requests" without an error share; the reason
/// under it when down.
export function trafficView(): MetricView {
  return {
    card(m) {
      const pending = notMeasuredCard(m);
      if (pending) return pending;
      const rate = sample(m, "requests_per_s");
      if (rate === undefined) return noValueCard(m);
      const errors = sample(m, "error_pct");
      const requests = `${formatValue(rate, "per_second")} requests`;
      const headline = errors === undefined ? requests : `${requests} · ${formatValue(errors, "percent")} errors`;
      return withReason(m, headline);
    },
  };
}
