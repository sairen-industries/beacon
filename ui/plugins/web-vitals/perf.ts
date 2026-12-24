// Where one fetch's time goes: the perf metric's phase bar and its legend.
//
// Rationale: the phase bar shows each phase's share of the total fetch, so a
// slow first byte and a slow TLS handshake look different at a glance; the
// same numbers are in the bar's accessible label, so the colours are never
// the only way to read it. A bar's colours mean nothing until named, and a
// hover title reaches neither a phone nor a keyboard, so a visible legend
// sits under it: each phase's swatch and time ("DNS 12 ms"), styled as the
// overview's timeline legend. Bar label and legend read their times through
// core's `formatValue`, so they always agree. A skipped probe (no response
// to measure) carries no samples, so there is neither bar nor legend, and
// noBarText says why in words.

import type { MetricStatus } from "../../src/api";
import { formatValue } from "../../src/lib/format";
import { metricDisplay } from "../../src/lib/metrics";
import { notRunningReason } from "../../src/lib/target-page";

/// The phases of one fetch, in order: sample name, readable name, CSS class.
/// `tls_ms` is present only when a hop was https.
const PHASES: ReadonlyArray<[string, string, string]> = [
  ["dns_ms", "DNS", "phase-dns"],
  ["connect_ms", "connect", "phase-connect"],
  ["tls_ms", "TLS", "phase-tls"],
  ["ttfb_ms", "first byte", "phase-ttfb"],
  ["transfer_ms", "transfer", "phase-transfer"],
];

/// One present phase: its time, its words ("DNS 12 ms") and its CSS class.
interface Phase {
  value: number;
  label: string;
  cssClass: string;
}

/// The phases `samples` holds, in fetch order, or null when the probe has
/// no total to share them out of.
function presentPhases(samples: Record<string, number>): { total: number; phases: Phase[] } | null {
  const total = samples["total_ms"];
  if (total === undefined || total <= 0) return null;
  const phases: Phase[] = [];
  for (const [sample, name, cssClass] of PHASES) {
    const value = samples[sample];
    if (value === undefined) continue;
    phases.push({ value, label: `${name} ${formatValue(value, "ms")}`, cssClass });
  }
  return { total, phases };
}

/// A flex row of one span per phase, each as wide as its share of
/// `total_ms`, or null when the probe has no timings to show. Used by the
/// target page's perf detail (views.ts).
export function phaseBar(samples: Record<string, number>): HTMLElement | null {
  const present = presentPhases(samples);
  if (present === null) return null;

  const bar = document.createElement("div");
  bar.className = "phase-bar";
  bar.setAttribute("role", "img");
  for (const { value, label, cssClass } of present.phases) {
    const span = document.createElement("span");
    span.className = cssClass;
    span.style.width = `${Math.min(100, Math.max(0, (value / present.total) * 100))}%`;
    span.title = label;
    bar.appendChild(span);
  }
  // Read by screen readers as "DNS 12 ms, connect 20 ms, ...".
  bar.setAttribute("aria-label", present.phases.map((p) => p.label).join(", "));
  return bar;
}

/// The bar's legend: a `ul.phase-legend` with one item per present phase,
/// its colour swatch (hidden from screen readers: the text says it) and
/// "DNS 12 ms"; null exactly when phaseBar is, or when no phase is present.
export function phaseLegend(samples: Record<string, number>): HTMLElement | null {
  const present = presentPhases(samples);
  if (present === null || present.phases.length === 0) return null;

  const legend = document.createElement("ul");
  legend.className = "phase-legend";
  for (const { label, cssClass } of present.phases) {
    const li = document.createElement("li");
    const swatch = document.createElement("span");
    swatch.className = `legend-swatch ${cssClass}`;
    swatch.setAttribute("aria-hidden", "true");
    li.append(swatch, label);
    legend.appendChild(li);
  }
  return legend;
}

/// The perf detail's text on the target page when there is no bar to draw.
export function noBarText(m: MetricStatus): string {
  const notRunning = notRunningReason(m);
  if (notRunning !== null) return notRunning;
  if (m.last_probe_at === null) return "Not measured yet";
  return metricDisplay(m).detail ?? (m.last_outcome === "down" ? m.last_reason : null) ?? "-";
}
