// Chart geometry for one sample's bucketed series: scales, ticks and SVG paths.
//
// Rationale: the chart is hand-rolled SVG with no library (spec approach A),
// so its arithmetic is ours to get right. It lives here as pure functions
// over the API's points, apart from the DOM renderer in ../chart.ts, so the
// cases that break charts -- no points, one point, a flat series, a gap in
// the data -- have unit tests. Every coordinate this returns is finite: a
// NaN in a path makes the browser drop the whole path without a word. A gap
// longer than one bucket splits the line, so hours with no readings never
// read as a straight line through them. No state colours: the chart shows a
// trend, not a verdict. The y labels read in the sample's declared unit,
// through the same `formatValue` as every other screen.

import type { SeriesPointView, Unit } from "../api";
import { formatSampleValue, formatValue } from "./format";

/// The chart's ranges, as `/series` takes them and `/api/uptime` keys its
/// windows, with how the range buttons and the uptime line name them.
export const CHART_RANGES = [
  { id: "24h", label: "24 h" },
  { id: "7d", label: "7 d" },
  { id: "30d", label: "30 d" },
] as const;

export type ChartRange = (typeof CHART_RANGES)[number]["id"];

/// The chart's width when its box has not been laid out.
export const CHART_DEFAULT_WIDTH = 600;

/// The narrowest viewBox the axis labels fit in.
const CHART_MIN_WIDTH = 320;

/// The chart's viewBox width for a box measured `measured` pixels wide.
///
/// The SVG scales its viewBox to the box, text included, so a fixed
/// viewBox drew larger labels the wider the window. A viewBox as wide as
/// the box draws at one unit per pixel: labels keep their CSS size at any
/// width. An unmeasured box (0, as before layout) gets the old default.
export function chartWidth(measured: number): number {
  if (!Number.isFinite(measured) || measured <= 0) return CHART_DEFAULT_WIDTH;
  return Math.max(CHART_MIN_WIDTH, Math.round(measured));
}

/// Space around the plot area, in viewBox units, for the axis labels.
export const CHART_PAD = { left: 64, right: 16, top: 12, bottom: 24 } as const;

/// Whether `[lo, hi]` is flat: no wider than float noise at its magnitude.
/// Two readings of one value can differ in their last bits (6e-12 apart at
/// 54.5), and an axis fitted to that gap draws noise as a cliff.
function isFlat(lo: number, hi: number): boolean {
  return hi - lo <= 1e-9 * Math.max(Math.abs(lo), Math.abs(hi), 1);
}

/// Round-numbered ticks (steps of 1, 2 or 5 times a power of ten) spanning
/// `[min, max]`, at most `count` of them. A flat range (see `isFlat`) spans
/// `min ± 1`, never below zero when `min` is zero or more: a series that
/// cannot be negative (a pass/fail sample, a count) must not show an axis
/// that is.
export function niceTicks(min: number, max: number, count: number): number[] {
  if (!Number.isFinite(min) || !Number.isFinite(max)) return [];
  let lo = Math.min(min, max);
  let hi = Math.max(min, max);
  if (isFlat(lo, hi)) {
    lo = lo >= 0 ? Math.max(0, lo - 1) : lo - 1;
    hi += 1;
    // Beyond 2^53 adding 1 changes nothing; widen by a fraction instead.
    if (isFlat(lo, hi)) {
      lo -= Math.abs(lo) * 0.01;
      hi += Math.abs(hi) * 0.01;
    }
  }
  const want = Math.max(2, Math.floor(count));
  const span = hi - lo;
  if (!Number.isFinite(span) || span <= 0) return [];

  // Start below the step that would give `want` ticks and grow until the
  // ticks fit. Each candidate is at most 2.5x the last, so with `want` of 5
  // the first fit still has at least 3 ticks.
  const start = Math.floor(Math.log10(span / want)) - 1;
  for (let exp = start; exp <= start + 32; exp++) {
    for (const m of [1, 2, 5]) {
      const step = m * 10 ** exp;
      const first = Math.floor(lo / step);
      const last = Math.ceil(hi / step);
      if (last - first + 1 <= want) {
        // Round away float noise (0.1 * 3 is 0.30000000000000004).
        const digits = Math.min(20, Math.max(0, -exp));
        const ticks: number[] = [];
        for (let i = first; i <= last; i++) ticks.push(Number((i * step).toFixed(digits)));
        return ticks;
      }
    }
  }
  return [];
}

/// The most decimals a y label shows. Finer than this is float noise, not
/// a reading anyone took.
const MAX_LABEL_DECIMALS = 6;

/// One y tick's label. Whole numbers and steps of 0.1 or more read as
/// `formatSampleValue` does; a finer step gets the decimals it needs, so
/// ticks 0.05 apart never share a one-decimal label, up to
/// `MAX_LABEL_DECIMALS`.
export function tickLabel(value: number, ticks: number[]): string {
  if (Number.isInteger(value) || ticks.length < 2) return formatSampleValue(value);
  // The mean step, so float noise in one gap (0.3 - 0.2) cannot tip it.
  const step = (ticks[ticks.length - 1] - ticks[0]) / (ticks.length - 1);
  const decimals = Math.min(
    MAX_LABEL_DECIMALS,
    Math.max(1, Math.ceil(-Math.log10(step) - 1e-9)),
  );
  return value.toFixed(decimals);
}

/// The scale and suffix y labels fall back to when `formatValue` is too
/// coarse for the tick step: plain numbers in the unit the largest tick
/// reads in, so ticks 0.05 ms apart read "0.15 ms", never "0 ms" twice.
function axisScale(unit: Unit, largest: number): { scale: number; suffix: string } {
  switch (unit) {
    case "ms":
      return formatValue(largest, "ms").endsWith(" s") ? { scale: 1000, suffix: " s" } : { scale: 1, suffix: " ms" };
    case "seconds":
      return { scale: 1, suffix: " s" };
    case "hours":
      return { scale: 1, suffix: " h" };
    case "bytes": {
      const units = ["B", "KiB", "MiB", "GiB", "TiB"];
      const i = Math.max(0, units.indexOf(formatValue(largest, "bytes").split(" ")[1]));
      return { scale: 1024 ** i, suffix: ` ${units[i]}` };
    }
    case "percent":
      return { scale: 1, suffix: "%" };
    case "per_second":
      return { scale: 1, suffix: "/s" };
    case "days":
      return { scale: 1, suffix: " days" };
    case "count":
    case "check":
      return { scale: 1, suffix: "" };
  }
}

/// The y labels for `ticks`: plain numbers (see `tickLabel`) with no unit,
/// else `formatValue`'s text. When that text would give two ticks one
/// label (a step finer than it rounds to), each reads as a plain number in
/// the unit's scale instead (see `axisScale`), so no two ticks share one.
export function yLabels(ticks: number[], unit: Unit | null): string[] {
  if (unit === null) return ticks.map((v) => tickLabel(v, ticks));
  const formatted = ticks.map((v) => formatValue(v, unit));
  if (new Set(formatted).size === formatted.length) return formatted;
  const largest = ticks.reduce((a, v) => (Math.abs(v) > Math.abs(a) ? v : a), 0);
  const { scale, suffix } = axisScale(unit, largest);
  const scaled = ticks.map((v) => v / scale);
  return scaled.map((v) => tickLabel(v, scaled) + suffix);
}

const MINUTE_MS = 60_000;
const DAY_MS = 24 * 60 * MINUTE_MS;
const WEEK_MS = 7 * DAY_MS;

/// The time axis's steps, smallest first: 1, 2, 5, 10, 15, 30 min; 1, 3, 6,
/// 12 h; 1, 2, 7 d.
const TIME_STEPS_MS = [1, 2, 5, 10, 15, 30, 60, 180, 360, 720, 1440, 2880, 10080].map(
  (m) => m * MINUTE_MS,
);

/// `ms`'s local wall-clock time, as the epoch ms that reads as it in UTC.
/// Stepping in wall-clock time puts ticks on local round times, midnight
/// included, whatever the viewer's offset and across a DST change.
function wallClock(ms: number): number {
  const d = new Date(ms);
  return Date.UTC(
    d.getFullYear(),
    d.getMonth(),
    d.getDate(),
    d.getHours(),
    d.getMinutes(),
    d.getSeconds(),
    d.getMilliseconds(),
  );
}

/// The moment the local wall-clock time `w` (as `wallClock` gives it)
/// happens. A time a DST change skips resolves to the time after the gap.
function fromWallClock(w: number): number {
  const d = new Date(w);
  return new Date(
    d.getUTCFullYear(),
    d.getUTCMonth(),
    d.getUTCDate(),
    d.getUTCHours(),
    d.getUTCMinutes(),
  ).getTime();
}

/// The ticks every `step` of local wall-clock time within `[t0, t1]`, in
/// order and unique, or `null` once there are more than `max`. Week steps
/// fall on Mondays (wall-clock day 0, 1 Jan 1970, was a Thursday).
function ticksEvery(step: number, t0: number, t1: number, max: number): number[] | null {
  const origin = step % WEEK_MS === 0 ? 4 * DAY_MS : 0;
  const w0 = wallClock(t0);
  const w1 = wallClock(t1);
  const ticks: number[] = [];
  for (let w = Math.ceil((w0 - origin) / step) * step + origin; w <= w1; w += step) {
    const t = fromWallClock(w);
    if (t < t0 || t > t1 || (ticks.length > 0 && t <= ticks[ticks.length - 1])) continue;
    ticks.push(t);
    if (ticks.length > max) return null;
  }
  return ticks;
}

/// Tick times (ms) on round steps (1, 2, 5, 10, 15, 30 min; 1, 3, 6, 12 h;
/// 1, 2, 7 d) within [t0, t1], at most `maxTicks`, at least 2; day steps
/// align to local midnight.
///
/// The smallest step that fits wins, so labels are as fine as there is
/// room for, and ticks on round times never share a label. A span too
/// short for two round ticks (under a minute, say) gets its two ends.
/// Past 7 d the step doubles in weeks, so a long span still fits.
export function timeTicks(t0: number, t1: number, maxTicks: number): number[] {
  if (!Number.isFinite(t0) || !Number.isFinite(t1)) return [];
  const lo = Math.min(t0, t1);
  const hi = Math.max(t0, t1);
  const max = Number.isFinite(maxTicks) ? Math.max(2, Math.floor(maxTicks)) : 2;
  const span = hi - lo;
  const steps = [...TIME_STEPS_MS];
  for (let w = WEEK_MS; w * (max - 1) < span; ) {
    w *= 2;
    steps.push(w);
  }
  for (const step of steps) {
    const ticks = ticksEvery(step, lo, hi, max);
    if (ticks === null) continue;
    return ticks.length >= 2 ? ticks : [lo, hi];
  }
  return [lo, hi];
}

/// A time label's rough width per character, in viewBox units: 12px axis
/// text (style.css) averages under 0.6em a character.
const X_LABEL_CHAR_WIDTH = 7;

/// The least room between two time labels, in viewBox units.
const X_LABEL_GAP = 8;

/// A time label's estimated `[left, right]` extent once anchored.
function xLabelExtent(t: { x: number; label: string; anchor: "start" | "middle" | "end" }): [number, number] {
  const w = t.label.length * X_LABEL_CHAR_WIDTH;
  if (t.anchor === "start") return [t.x, t.x + w];
  if (t.anchor === "end") return [t.x - w, t.x];
  return [t.x - w / 2, t.x + w / 2];
}

/// How a time label at `x` sits on its tick: centred, unless centring
/// would carry it past the chart's edge, in which case it starts or ends
/// at its tick so it stays in view.
function xLabelAnchor(x: number, label: string, width: number): "start" | "middle" | "end" {
  const half = (label.length * X_LABEL_CHAR_WIDTH) / 2;
  if (x - half < 0) return "start";
  if (x + half > width) return "end";
  return "middle";
}

/// A chart ready to draw, in viewBox units (`0 0 width height`).
export interface ChartModel {
  /// No points: draw "no samples in this range" instead of axes.
  empty: boolean;
  width: number;
  height: number;
  /// The sample's declared unit, null when it has none.
  unit: Unit | null;
  /// One path over `avg` per run of consecutive buckets.
  lines: string[];
  /// One closed min-max path per run, drawn under its line.
  bands: string[];
  /// A run of one bucket, which has no length to draw as a line.
  dots: Array<{ x: number; y: number }>;
  /// Every plotted bucket, in time order, for summary stats and hover crosshair.
  points: Array<{ x: number; y: number; t: number; min: number; avg: number; max: number }>;
  /// In time order, no two with one label; `anchor` is the label's
  /// `text-anchor` (see `xLabelAnchor`).
  xTicks: Array<{ x: number; label: string; anchor: "start" | "middle" | "end" }>;
  yTicks: Array<{ y: number; label: string }>;
}

/// One coordinate as path text. One decimal is finer than a pixel at any
/// width the dashboard is shown at, and keeps the markup short.
function c(v: number): string {
  return v.toFixed(1);
}

/// Scales, ticks and paths for `points` (bucket starts `bucketSecs` apart),
/// with y labels in `unit` (the selected sample's declared unit, null for
/// plain numbers). Buckets more than one bucket apart start a new run, so a
/// gap in the data shows as a gap in the line.
export function chartModel(
  points: SeriesPointView[],
  bucketSecs: number,
  opts: { width: number; height: number; unit: Unit | null; timeLabel: (ms: number) => string },
): ChartModel {
  const { width, height, unit } = opts;
  const model: ChartModel = {
    empty: true,
    width,
    height,
    unit,
    lines: [],
    bands: [],
    dots: [],
    points: [],
    xTicks: [],
    yTicks: [],
  };

  // A point with an unreadable time or value cannot be placed; drawing it
  // would put NaN in a path, so it is left out.
  const usable = points
    .map((p) => ({ t: Date.parse(p.at), min: p.min, avg: p.avg, max: p.max }))
    .filter((p) => [p.t, p.min, p.avg, p.max].every(Number.isFinite))
    .sort((a, b) => a.t - b.t);
  if (usable.length === 0) return model;
  model.empty = false;

  const bucketMs = (Number.isFinite(bucketSecs) && bucketSecs > 0 ? bucketSecs : 1) * 1000;

  // x: bucket starts onto the plot's width. One bucket alone spans a bucket
  // either side, so it sits in the middle instead of dividing by zero.
  let t0 = usable[0].t;
  let t1 = usable[usable.length - 1].t;
  if (t0 === t1) {
    t0 -= bucketMs;
    t1 += bucketMs;
  }
  const xLeft = CHART_PAD.left;
  const xRight = width - CHART_PAD.right;
  const x = (t: number): number => xLeft + ((t - t0) / (t1 - t0)) * (xRight - xLeft);

  // y: the tick domain onto the plot's height, higher values higher up.
  const ticks = niceTicks(
    Math.min(...usable.map((p) => p.min)),
    Math.max(...usable.map((p) => p.max)),
    5,
  );
  const yLo = ticks[0];
  const yHi = ticks[ticks.length - 1];
  const yBottom = height - CHART_PAD.bottom;
  const yTop = CHART_PAD.top;
  const y = (v: number): number => yBottom - ((v - yLo) / (yHi - yLo)) * (yBottom - yTop);

  const labels = yLabels(ticks, unit);
  model.yTicks = ticks.map((v, i) => ({ y: y(v), label: labels[i] }));

  // Time labels on round times. The ticks follow the data's span, but the
  // labeller follows the range (7 d reads by the hour, 30 d by the day), so
  // a span shorter than its range ticks finer than its labels read: a tick
  // whose label repeats the last one kept is dropped. The ticks are round
  // multiples of their step, so each kept tick after the first falls where
  // its label begins. Up to 7 ticks, but only as many as the plot has room
  // for: from 7 down, the first count whose labels leave `X_LABEL_GAP`
  // between neighbours wins. Two round ticks can still sit closer than
  // one label (noon and midnight on a day-long 7 d chart at 320), so past
  // that the span's two ends, a whole plot width apart, are labelled
  // instead, and if even they meet, only the first.
  const xLabels = (times: number[]): ChartModel["xTicks"] => {
    const out: ChartModel["xTicks"] = [];
    for (const t of times) {
      const label = opts.timeLabel(t);
      if (out.length > 0 && out[out.length - 1].label === label) continue;
      out.push({ x: x(t), label, anchor: xLabelAnchor(x(t), label, width) });
    }
    return out;
  };
  const fits = (ticks: ChartModel["xTicks"]): boolean =>
    ticks.every((t, i) => i === 0 || xLabelExtent(ticks[i - 1])[1] + X_LABEL_GAP <= xLabelExtent(t)[0]);
  const fitting = [7, 6, 5, 4, 3, 2]
    .map((maxTicks) => xLabels(timeTicks(t0, t1, maxTicks)))
    .find(fits);
  const ends = xLabels([t0, t1]);
  model.xTicks = fitting ?? (fits(ends) ? ends : ends.slice(0, 1));

  model.points = usable.map((p) => ({
    x: x(p.t),
    y: y(p.avg),
    t: p.t,
    min: p.min,
    avg: p.avg,
    max: p.max,
  }));

  // Runs of buckets no more than one bucket apart.
  const runs: (typeof usable)[] = [];
  for (const p of usable) {
    const run = runs[runs.length - 1];
    if (run && p.t - run[run.length - 1].t <= bucketMs) run.push(p);
    else runs.push([p]);
  }

  for (const run of runs) {
    if (run.length === 1) {
      model.dots.push({ x: x(run[0].t), y: y(run[0].avg) });
      continue;
    }
    model.lines.push(
      run.map((p, i) => `${i === 0 ? "M" : "L"}${c(x(p.t))} ${c(y(p.avg))}`).join(" "),
    );
    const upper = run.map((p, i) => `${i === 0 ? "M" : "L"}${c(x(p.t))} ${c(y(p.max))}`);
    const lower = [...run].reverse().map((p) => `L${c(x(p.t))} ${c(y(p.min))}`);
    model.bands.push([...upper, ...lower, "Z"].join(" "));
  }

  return model;
}
