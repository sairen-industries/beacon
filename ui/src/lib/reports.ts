// The Reports page's logic: which months the picker offers, how a report's
// figures read in the table, and the CSV built from the same JSON.
//
// Rationale: a report is a document someone hands on, so what each figure
// reads as lives here as pure functions with tests, and reports.ts only
// draws it. Month bounds are the operator's local midnights, computed in the
// browser and sent as RFC 3339, so "September" is their September, daylight
// saving included. Uptime rounds down, as uptimeText does, so a month with
// any downtime never reads as perfect. The CSV is RFC 4180 with CRLF line
// ends, and a text cell that a spreadsheet would run as a formula (a leading
// `=`, `+`, `-` or `@`) is prefixed with `'`; numbers are written as numbers
// and never prefixed. Names no plugin or metric.

import type { ReportMetric, ReportResponse, ReportTarget } from "../api";

/// One month the picker offers: local-midnight bounds as RFC 3339.
export interface MonthOption {
  key: string; // "2026-09"
  label: string; // "September 2026 (so far)"
  from: string;
  to: string;
}

/// The current month ("September 2026 (so far)") and the previous
/// `count - 1`, newest first. The current month's `to` is next month's
/// start; the server clips it to now.
export function monthOptions(now: Date, count = 12, locale?: string): MonthOption[] {
  const options: MonthOption[] = [];
  const year = now.getFullYear();
  const month = now.getMonth();
  for (let i = 0; i < count; i++) {
    const from = new Date(year, month - i, 1);
    const to = new Date(year, month - i + 1, 1);
    const key = `${from.getFullYear()}-${String(from.getMonth() + 1).padStart(2, "0")}`;
    const name = from.toLocaleDateString(locale, { month: "long", year: "numeric" });
    options.push({
      key,
      label: i === 0 ? `${name} (so far)` : name,
      from: from.toISOString(),
      to: to.toISOString(),
    });
  }
  return options;
}

/// "—" for null, "45 s", "25 min", "1 h 5 min", "2 d 3 h": the two largest
/// units, the smaller rounded down and dropped when it is zero.
export function durationText(secs: number | null): string {
  if (secs === null) return "—";
  const s = Math.max(0, Math.round(secs));
  if (s < 60) return `${s} s`;
  if (s < 3600) return `${Math.floor(s / 60)} min`;
  const pair = (big: number, bigUnit: string, small: number, smallUnit: string): string =>
    small === 0 ? `${big} ${bigUnit}` : `${big} ${bigUnit} ${small} ${smallUnit}`;
  if (s < 86_400) return pair(Math.floor(s / 3600), "h", Math.floor((s % 3600) / 60), "min");
  return pair(Math.floor(s / 86_400), "d", Math.floor((s % 86_400) / 3600), "h");
}

/// "99.93 %" (two decimals, rounded down) or "No data" when nothing was
/// measured.
export function uptimeCell(pct: number | null): string {
  if (pct === null) return "No data";
  if (pct >= 100) return "100.00 %";
  // The small nudge keeps a value stored as 99.92999… reading as 99.93.
  return `${(Math.floor(pct * 100 + 1e-9) / 100).toFixed(2)} %`;
}

/// The incident count alone: "3", "0". Every incident is an outage, so
/// `down_incidents` always equals it and is left to the CSV and the API.
export function incidentsCell(incidents: number): string {
  return String(incidents);
}

const COLUMNS = [
  "month",
  "from",
  "to",
  "target",
  "plugin",
  "metric",
  "uptime_pct",
  "measured_secs",
  "down_secs",
  "incidents",
  "down_incidents",
  "mttr_secs",
  "longest_secs",
];

/// A text cell: defused against formula injection, then quoted if needed.
function textCell(value: string): string {
  const safe = /^[=+\-@]/.test(value) ? `'${value}` : value;
  return /[",\r\n]/.test(safe) ? `"${safe.replace(/"/g, '""')}"` : safe;
}

/// A number cell: written as is, null as an empty cell.
function numberCell(value: number | null): string {
  return value === null ? "" : String(value);
}

/// The figures a target line and a metric line share.
function figures(r: ReportTarget | ReportMetric): string[] {
  return [
    numberCell(r.uptime_pct),
    numberCell(r.measured_secs),
    numberCell(r.down_secs),
    numberCell(r.incidents),
    numberCell(r.down_incidents),
    numberCell(r.mttr_secs),
    numberCell(r.longest_secs),
  ];
}

/// The CSV text (RFC 4180, CRLF line ends, header first): one line per
/// target, then one per metric under it. `from` and `to` are the window as
/// the server served it (the current month's `to` clipped to now), since
/// that is the window the figures cover.
export function reportCsv(report: ReportResponse, month: MonthOption): string {
  const window = [textCell(month.key), textCell(report.from), textCell(report.to)];
  const lines = [COLUMNS.join(",")];
  for (const t of report.targets) {
    lines.push([...window, textCell(t.name), "", "", ...figures(t)].join(","));
    for (const m of t.metrics) {
      lines.push([...window, textCell(t.name), textCell(m.plugin), textCell(m.metric), ...figures(m)].join(","));
    }
  }
  return lines.map((line) => `${line}\r\n`).join("");
}
