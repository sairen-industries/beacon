// The home page's 24-hour timeline: each target's rolled-up state over the
// window, its text alternative and the hour ticks under it.
//
// Rationale: `/api/timeline` stays per metric, like `/api/status`, so the
// target-level bar is rolled up here, as a pure function with tests, and
// home.ts only draws it. At each moment a metric inside a BEACON fault
// interval reads "unmeasured" whatever its stored state, exactly as
// lib/status.ts's statusKind reads a probe BEACON could not take, and the
// target takes the worst kind by STATUS_ORDER: a fault is never drawn as
// down, while a metric really down during another metric's fault still is
// (monitoring semantics). Bands are placed within the response's own
// `from`..`to`, never the browser's clock, so a machine whose clock
// disagrees with the server's neither shifts nor clips the bar. Every band
// is also listed in a plain-text alternative for screen readers. Names no
// plugin or metric.

import type { TimelineMetric, TimelineTarget } from "../api";
import { STATUS_GLYPH, STATUS_ORDER, type StatusKind } from "./status";

/// A span of one rolled-up kind; `left` and `width` are fractions of the window (0..1).
export interface Band {
  from: number;
  to: number;
  kind: StatusKind;
  left: number;
  width: number;
}

/// A half-open interval `[from, to)` in epoch ms, with the kind it carries.
interface Span {
  from: number;
  to: number;
  kind: StatusKind;
}

const HOUR_MS = 3_600_000;
const QUARTER_HOUR_MS = HOUR_MS / 4;

/// A segment's state as a kind; anything unexpected is not yet known.
function segmentKind(state: string): StatusKind {
  switch (state) {
    case "up":
    case "degraded":
    case "down":
    case "unknown":
      return state;
    default:
      return "unknown";
  }
}

/// Parsed intervals, dropping any whose times do not parse or that are empty.
function spans(list: { from: string; to: string }[], kind: (i: number) => StatusKind): Span[] {
  const out: Span[] = [];
  list.forEach((s, i) => {
    const from = Date.parse(s.from);
    const to = Date.parse(s.to);
    if (Number.isNaN(from) || Number.isNaN(to) || to <= from) return;
    out.push({ from, to, kind: kind(i) });
  });
  return out;
}

/// One metric's segments and faults, parsed once.
interface Parsed {
  segments: Span[];
  faults: Span[];
}

function parse(m: TimelineMetric): Parsed {
  return {
    segments: spans(m.segments, (i) => segmentKind(m.segments[i].state)),
    faults: spans(m.faults, () => "unmeasured"),
  };
}

const covers = (s: Span, at: number): boolean => s.from <= at && at < s.to;

/// One metric's kind at `at`: not measured inside a fault, else its segment's
/// state, else not yet known.
function kindAt(m: Parsed, at: number): StatusKind {
  if (m.faults.some((f) => covers(f, at))) return "unmeasured";
  return m.segments.find((s) => covers(s, at))?.kind ?? "unknown";
}

/// The worst kind by STATUS_ORDER; not yet known with no metrics.
function worst(kinds: StatusKind[]): StatusKind {
  if (kinds.length === 0) return "unknown";
  const rank = (k: StatusKind) => STATUS_ORDER.indexOf(k);
  return kinds.reduce((w, k) => (rank(k) < rank(w) ? k : w));
}

/// One target's bands across `[from, to]` (epoch ms from the response):
/// per moment, each metric's kind is "unmeasured" inside a fault interval,
/// else its segment state; the target's kind is the worst by STATUS_ORDER.
/// Adjacent bands of one kind merge. Covers the window exactly.
export function rollup(t: TimelineTarget, from: number, to: number): Band[] {
  if (!(to > from)) return [];
  const metrics = t.metrics.map(parse);
  // Every edge inside the window; between two neighbours nothing changes.
  const edges = new Set<number>([from, to]);
  for (const m of metrics) {
    for (const s of [...m.segments, ...m.faults]) {
      for (const edge of [s.from, s.to]) if (edge > from && edge < to) edges.add(edge);
    }
  }
  const points = [...edges].sort((a, b) => a - b);
  const span = to - from;
  const bands: Band[] = [];
  for (let i = 0; i + 1 < points.length; i++) {
    const a = points[i];
    const b = points[i + 1];
    const kind = worst(metrics.map((m) => kindAt(m, a)));
    const prev = bands[bands.length - 1];
    if (prev && prev.kind === kind) {
      prev.to = b;
      prev.width = (b - prev.from) / span;
    } else {
      bands.push({ from: a, to: b, kind, left: (a - from) / span, width: (b - a) / span });
    }
  }
  return bands;
}

/// A local wall-clock time, e.g. "14:02".
function clock(ms: number, locale?: string): string {
  return new Date(ms).toLocaleTimeString(locale, { hour: "2-digit", minute: "2-digit" });
}

/// Text alternative, e.g. "api: down 14:02–14:20; degraded 16:00–16:30",
/// or "api: up for the whole window". Only non-up bands are listed; unknown reads "not yet known".
/// A band at the window's start reads "until …", one at its end "since …".
export function timelineLabel(name: string, bands: Band[], locale?: string): string {
  if (bands.length === 0) return `${name}: ${STATUS_GLYPH.unknown.label}`;
  const problems = bands.filter((b) => b.kind !== "up");
  if (problems.length === 0) return `${name}: up for the whole window`;
  // Bands cover the window, so the first starts at its start and the last
  // ends at its end (now). Those edges are a day apart, so a band touching
  // one reads "until"/"since" rather than a span that looks backwards.
  const first = bands[0];
  const last = bands[bands.length - 1];
  const parts = problems.map((b) => {
    const label = STATUS_GLYPH[b.kind].label;
    if (b === first && b === last) return `${label} for the whole window`;
    if (b === first) return `${label} until ${clock(b.to, locale)}`;
    if (b === last) return `${label} since ${clock(b.from, locale)}`;
    return `${label} ${clock(b.from, locale)}–${clock(b.to, locale)}`;
  });
  return `${name}: ${parts.join("; ")}`;
}

/// Tick times (epoch ms) on whole hours every `stepHours` within [from, to].
/// Hours are local, and a step of 6 falls on 00, 06, 12 and 18 o'clock.
export function hourTicks(from: number, to: number, stepHours: number): number[] {
  const step = Math.max(1, Math.round(stepHours));
  if (!(to >= from) || !Number.isFinite(step)) return [];
  const start = new Date(from);
  start.setMinutes(0, 0, 0);
  const ticks: number[] = [];
  // Quarter-hour by quarter-hour in epoch ms, keeping those that read as a
  // whole local hour on the step. Every real UTC offset is a multiple of 15
  // minutes, so a daylight-saving shift of 30 minutes (Lord Howe) or an hour
  // still lands on each whole hour after it; an hour repeated when clocks go
  // back gets a tick at each of its two instants.
  for (let t = start.getTime(); t <= to; t += QUARTER_HOUR_MS) {
    const d = new Date(t);
    if (t >= from && d.getMinutes() === 0 && d.getHours() % step === 0) ticks.push(t);
  }
  return ticks;
}
