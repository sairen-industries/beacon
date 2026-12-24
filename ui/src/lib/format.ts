// Text formatting for probe results, shared by the screens and the metric
// views.
//
// Rationale: these were private copies inside targets.ts and the web-vitals
// metric views, where nothing could test them. As pure functions in one
// module each has one definition and a unit test, so a sample, a latency or
// an uptime figure reads the same way on every screen that shows it. A
// sample's unit comes from its plugin's declaration (`SampleView.unit`), and
// `formatValue` is the one place a unit turns into text: the chart, the
// fallback card and every plugin view call it, so "1.2 GiB" never reads as
// "1228.8 MB" on another screen.

import type { HistoryEntry, SampleView, Unit } from "../api";

/// Integral values without decimals, others to one decimal place.
export function formatSampleValue(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(1);
}

/// One history row's outcome, status and latency, e.g. "up - status 200 - 120 ms".
export function formatOutcome(entry: HistoryEntry): string {
  const parts = [entry.outcome];
  // 0 is never a real HTTP status: metrics that don't produce one (e.g. TLS)
  // record `status: 0` as a placeholder, and printing "status 0" would read
  // as a genuine (bogus) HTTP response.
  if (entry.status != null && entry.status !== 0) parts.push(`status ${entry.status}`);
  if (entry.latency_ms != null) parts.push(`${entry.latency_ms} ms`);
  return parts.join(" - ");
}

/// `Math.round`, without the "-0" a small negative value rounds to.
function whole(value: number): number {
  return Math.round(value) + 0;
}

/// Binary byte units above B, one decimal each.
const BYTE_UNITS = ["KiB", "MiB", "GiB", "TiB"];

/// "512 B", else KiB up to TiB to one decimal. A value that would round to
/// 1024 of one unit reads as 1.0 of the next.
function bytesValue(value: number): string {
  if (Math.abs(whole(value)) < 1024) return `${whole(value)} B`;
  let scaled = value / 1024;
  let unit = 0;
  while (Math.abs(Number(scaled.toFixed(1))) >= 1024 && unit < BYTE_UNITS.length - 1) {
    scaled /= 1024;
    unit += 1;
  }
  return `${scaled.toFixed(1)} ${BYTE_UNITS[unit]}`;
}

/// A duration in seconds as its two largest non-zero parts in d, h, m and
/// s: "45s", "2h 14m", "3d 4h", "1d 5m" (1d 0h 5m), "1d". The value is
/// rounded to whole seconds first, so 59.6 s reads "1m"; the parts below
/// the two shown are dropped, not rounded in.
function durationValue(seconds: number): string {
  const s = whole(seconds);
  if (s < 0) return `-${durationValue(-s)}`;
  if (s === 0) return "0s";
  const parts: [number, string][] = [
    [Math.floor(s / 86_400), "d"],
    [Math.floor((s % 86_400) / 3600), "h"],
    [Math.floor((s % 3600) / 60), "m"],
    [s % 60, "s"],
  ];
  return parts
    .filter(([n]) => n !== 0)
    .slice(0, 2)
    .map(([n, unit]) => `${n}${unit}`)
    .join(" ");
}

/// A sample's value in its declared unit (spec §2), or "-" when it is not
/// finite:
/// - `ms`: "120 ms"; from 1000 ms (after rounding) seconds to one decimal,
///   "1.2 s".
/// - `seconds` and `hours`: a compact duration, "45s", "2h 14m", "3d 4h".
/// - `bytes`: "512 B", then KiB, MiB, GiB and TiB to one decimal.
/// - `percent`: a whole number from 10 ("54%"), one decimal below
///   ("2.5%"); a value that rounds to 10.0 reads "10%".
/// - `per_second`: one decimal, "3.4/s".
/// - `days`: "1 day", else "N days", rounded.
/// - `count`: a whole number with thousands separators, "1,204".
/// - `check`: 1 is "pass", 0 is "fail", anything else the bare number.
export function formatValue(value: number, unit: Unit): string {
  if (!Number.isFinite(value)) return "-";
  switch (unit) {
    case "ms":
      return Math.abs(whole(value)) < 1000 ? `${whole(value)} ms` : `${(value / 1000).toFixed(1)} s`;
    case "seconds":
      return durationValue(value);
    case "hours":
      return durationValue(value * 3600);
    case "bytes":
      return bytesValue(value);
    case "percent": {
      const tenths = Number(value.toFixed(1));
      return Math.abs(tenths) >= 10 ? `${whole(value)}%` : `${tenths.toFixed(1)}%`;
    }
    case "per_second":
      return `${(Number(value.toFixed(1)) + 0).toFixed(1)}/s`;
    case "days": {
      const days = whole(value);
      return days === 1 ? "1 day" : `${days} days`;
    }
    case "count":
      return whole(value).toLocaleString("en");
    case "check":
      return value === 1 ? "pass" : value === 0 ? "fail" : String(value);
  }
}

/// `value` in the unit `declared` gives `name`; a sample the metric does
/// not declare (a stored row from an older version) reads as
/// `formatSampleValue` does.
export function formatByName(value: number, name: string, declared: SampleView[]): string {
  const sample = declared.find((s) => s.name === name);
  return sample ? formatValue(value, sample.unit) : formatSampleValue(value);
}

/// An uptime percentage, or `empty` when there is no data. `null` means no
/// probe in the window counted (e.g. every one was BEACON's own fault), so it
/// never reads as 0%. Below 100 it rounds down to one decimal: "100%" is shown
/// only for exactly 100, so a window with any downtime never reads as perfect.
export function uptimeText(pct: number | null, empty: string): string {
  return pct === null ? empty : pct >= 100 ? "100%" : (Math.floor(pct * 10) / 10).toFixed(1) + "%";
}
