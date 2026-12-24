// Generic accessors over /api/status's per-metric entries.
//
// Rationale: knows no plugin. Every helper reads only the entry or state it
// is handed (state, last outcome, reason, fault time) and never looks one up
// by plugin or metric id, so the home and target screens that use it name
// none. This is the UI half of "core knows nobody".

import type { MetricStatus } from "../api";
import { localWhen } from "./time";

/// CSS class for a health state badge. Health states only -- never use this
/// for a signal's severity.
export function stateClass(state: string): string {
  switch (state) {
    case "up":
      return "state-up";
    case "degraded":
      return "state-degraded";
    case "down":
      return "state-down";
    default:
      return "state-unknown";
  }
}

/// How one metric's state badge reads.
export interface MetricDisplay {
  label: string;
  cssClass: string;
  /// Extra context for a tooltip or a detail cell, when there is any.
  detail: string | null;
  /// The exact time behind a local time in `detail`, for its tooltip.
  detailTitle: string | null;
}

/// How to show one metric's state. A latest probe that BEACON could not take
/// is "not measured" in grey, never an up/degraded/down colour: it says
/// nothing about the site, and the last confirmed state is kept as context.
/// A skipped probe had no response to measure: it reads "no response" in the
/// same grey, since the outage it reflects is `uptime`'s to report, and it is
/// not a BEACON fault. An open fault's start reads in local time, "BEACON
/// fault since today 14:02"; `now` is a parameter so a test can pin it.
export function metricDisplay(m: MetricStatus | undefined, now: Date = new Date()): MetricDisplay {
  if (!m) return { label: "unknown", cssClass: "state-unknown", detail: null, detailTitle: null };
  if (m.last_outcome === "skipped") {
    const parts = [m.last_reason ?? "no response to measure", `last confirmed: ${m.state}`];
    return { label: "no response", cssClass: "state-unmeasured", detail: parts.join(" · "), detailTitle: null };
  }
  if (m.last_outcome === "unmeasured") {
    const parts = [m.last_reason ?? "BEACON could not take this measurement", `last confirmed: ${m.state}`];
    if (m.beacon_fault_since) parts.push(`BEACON fault since ${localWhen(m.beacon_fault_since, now)}`);
    return {
      label: "not measured",
      cssClass: "state-unmeasured",
      detail: parts.join(" · "),
      detailTitle: m.beacon_fault_since ?? null,
    };
  }
  return { label: m.state, cssClass: stateClass(m.state), detail: null, detailTitle: null };
}

/// The label of `name` among every metric's declared samples on this target, else `name`.
/// A sample no metric declares (a stored one a plugin has since dropped)
/// still reads, by its name.
export function sampleLabel(name: string, metrics: MetricStatus[]): string {
  for (const m of metrics) {
    const declared = m.declared_samples.find((s) => s.name === name);
    if (declared) return declared.label;
  }
  return name;
}

const METRIC_TITLES: Record<string, string> = {
  cpu: "CPU",
  dns: "DNS",
  tls: "TLS certificate",
  perf: "Page performance",
  disk_io: "Disk I/O",
  checkin: "Check-in",
  check_in: "Check-in",
  domain_expiry: "Domain expiry",
  tcp: "TCP port",
};

/// A metric id as a human-readable title: "disk_space" -> "Disk space", "cpu" -> "CPU".
export function metricTitle(id: string): string {
  if (METRIC_TITLES[id]) return METRIC_TITLES[id];
  const words = id.replace(/_/g, " ");
  return words ? words[0].toUpperCase() + words.slice(1) : id;
}
