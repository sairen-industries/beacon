import { describe, expect, it } from "vitest";
import {
  CHART_DEFAULT_WIDTH,
  chartModel,
  chartWidth,
  niceTicks,
  timeTicks,
} from "./chart";
import type { Unit } from "../api";

const opts = { width: 600, height: 200, unit: "ms" as Unit | null, timeLabel: (ms: number) => String(ms) };
const at = (s: number) => new Date(Date.UTC(2026, 8, 24) + s * 1000).toISOString();
const pt = (s: number, v: number) => ({ at: at(s), min: v - 1, avg: v, max: v + 1, count: 1 });
const finite = (m: ReturnType<typeof chartModel>) =>
  [...m.lines, ...m.bands].every((d) => !/NaN|Infinity/.test(d)) &&
  m.dots.every((d) => Number.isFinite(d.x) && Number.isFinite(d.y)) &&
  m.yTicks.every((t) => Number.isFinite(t.y));

describe("niceTicks", () => {
  it("spans the range with round numbers", () => {
    const t = niceTicks(3, 97, 5);
    expect(t[0]).toBeLessThanOrEqual(3);
    expect(t[t.length - 1]).toBeGreaterThanOrEqual(97);
    expect(t.every((v) => Number.isInteger(v / 10) || Number.isInteger(v / 5))).toBe(true);
  });
  it("handles a flat range", () => {
    const t = niceTicks(5, 5, 4);
    expect(t.length).toBeGreaterThan(1);
    expect(t[0]).toBeLessThan(5);
    expect(t[t.length - 1]).toBeGreaterThan(5);
  });
  it("never takes a flat series of zero or more below zero", () => {
    // A check that always passes (0) or always fails (1) is a flat 0/1
    // series; its axis must not show negative values it can never take.
    const zeros = niceTicks(0, 0, 5);
    expect(zeros[0]).toBe(0);
    expect(zeros[zeros.length - 1]).toBeGreaterThanOrEqual(1);
    expect(niceTicks(1, 1, 5)[0]).toBeGreaterThanOrEqual(0);
    expect(niceTicks(0.5, 0.5, 5)[0]).toBeGreaterThanOrEqual(0);
  });
  it("still widens a flat negative series both ways", () => {
    const t = niceTicks(-5, -5, 4);
    expect(t[0]).toBeLessThan(-5);
    expect(t[t.length - 1]).toBeGreaterThan(-5);
  });
});

describe("chartWidth", () => {
  it("is the box's measured width, so labels keep their size at any width", () => {
    expect(chartWidth(1200)).toBe(1200);
    expect(chartWidth(640.4)).toBe(640);
  });
  it("falls back when the box is not laid out", () => {
    expect(chartWidth(0)).toBe(CHART_DEFAULT_WIDTH);
    expect(chartWidth(Number.NaN)).toBe(CHART_DEFAULT_WIDTH);
  });
  it("never goes narrower than the axis labels need", () => {
    expect(chartWidth(200)).toBe(320);
  });
});

describe("chartModel", () => {
  it("is empty with no points", () => {
    const m = chartModel([], 300, opts);
    expect(m.empty).toBe(true);
    expect(m.lines).toEqual([]);
  });
  it("draws one dot, not a path, for a single point", () => {
    const m = chartModel([pt(0, 10)], 300, opts);
    expect(m.empty).toBe(false);
    expect(m.lines).toEqual([]);
    expect(m.dots).toHaveLength(1);
    expect(finite(m)).toBe(true);
  });
  it("splits the line at a gap wider than one bucket", () => {
    const m = chartModel([pt(0, 10), pt(300, 12), pt(1500, 11), pt(1800, 13)], 300, opts);
    expect(m.lines).toHaveLength(2);
    expect(m.bands).toHaveLength(2);
    expect(finite(m)).toBe(true);
  });
  it("stays finite for a flat series", () => {
    const flat = [0, 300, 600].map((s) => ({ at: at(s), min: 5, avg: 5, max: 5, count: 1 }));
    expect(finite(chartModel(flat, 300, opts))).toBe(true);
  });
  it("labels the unit", () => {
    expect(chartModel([pt(0, 1), pt(300, 2)], 300, opts).unit).toBe("ms");
  });
  it("labels a bytes series' y ticks in GiB", () => {
    // A disk's free space, 2 to 4 GiB: the declared unit, not the name,
    // says bytes.
    const GIB = 1024 ** 3;
    const disk = [
      { at: at(0), min: 2 * GIB, avg: 3 * GIB, max: 3.5 * GIB, count: 1 },
      { at: at(300), min: 2.5 * GIB, avg: 3 * GIB, max: 4 * GIB, count: 1 },
    ];
    const m = chartModel(disk, 300, { ...opts, unit: "bytes" });
    const labels = m.yTicks.map((t) => t.label);
    expect(m.unit).toBe("bytes");
    expect(labels.length).toBeGreaterThan(2);
    expect(labels.every((l) => /^\d+\.\d GiB$/.test(l)), labels.join(", ")).toBe(true);
    expect(new Set(labels).size).toBe(labels.length);
  });
  it("labels a bytes series finer than formatValue's decimal in its unit", () => {
    // Memory available moving by a few MB around 1.2 GiB: formatValue reads
    // every tick "1.2 GiB", so the ticks read in GiB with the decimals
    // their step needs, never one label twice.
    const GIB = 1024 ** 3;
    const memory = [
      { at: at(0), min: 1.2 * GIB, avg: 1.203 * GIB, max: 1.205 * GIB, count: 1 },
      { at: at(300), min: 1.202 * GIB, avg: 1.206 * GIB, max: 1.21 * GIB, count: 1 },
    ];
    const labels = chartModel(memory, 300, { ...opts, unit: "bytes" }).yTicks.map((t) => t.label);
    expect(labels.length).toBeGreaterThan(2);
    expect(labels.every((l) => /^1\.\d{3} GiB$/.test(l)), labels.join(", ")).toBe(true);
    expect(new Set(labels).size).toBe(labels.length);
  });
  it("labels a series with no unit in plain numbers", () => {
    const m = chartModel([pt(0, 1), pt(300, 2)], 300, { ...opts, unit: null });
    expect(m.unit).toBeNull();
    const labels = m.yTicks.map((t) => t.label);
    expect(labels.length).toBeGreaterThan(1);
    expect(labels.every((l) => /^-?\d+(\.\d+)?$/.test(l))).toBe(true);
  });
  it("gives distinct y labels when the tick step is under 0.1", () => {
    // A local resolver's dns_ms: ticks every 0.05 ms need two decimals.
    const fast = [
      { at: at(0), min: 0.12, avg: 0.2, max: 0.28, count: 1 },
      { at: at(300), min: 0.14, avg: 0.18, max: 0.25, count: 1 },
    ];
    const labels = chartModel(fast, 300, { ...opts, unit: "ms" }).yTicks.map((t) => t.label);
    expect(labels.length).toBeGreaterThan(2);
    expect(new Set(labels).size).toBe(labels.length);
    expect(labels).toContain("0.15 ms");
  });
  it("keeps y labels short when the tick step is 0.1 or more", () => {
    // min 0.2, max 1.8: ticks every 0.5, whole numbers without decimals.
    const mid = [
      { at: at(0), min: 0.2, avg: 1, max: 1.8, count: 1 },
      { at: at(300), min: 0.4, avg: 0.9, max: 1.5, count: 1 },
    ];
    const labels = chartModel(mid, 300, opts).yTicks.map((t) => t.label);
    expect(labels).toEqual(["0 ms", "0.5 ms", "1 ms", "1.5 ms", "2 ms"]);
  });
});

describe("float noise", () => {
  it("float_noise_draws_flat_with_plain_labels", () => {
    // Two readings of the same value, 6e-12 apart from float arithmetic.
    const noisy = [
      { at: at(0), min: 54.545454545452, avg: 54.545454545452, max: 54.545454545452, count: 1 },
      { at: at(300), min: 54.545454545458, avg: 54.545454545458, max: 54.545454545458, count: 1 },
    ];
    const m = chartModel(noisy, 300, opts);
    const labels = m.yTicks.map((t) => t.label.replace(/ ms$/, ""));
    expect(labels.length).toBeGreaterThan(1);
    for (const l of labels) expect(l.split(".")[1]?.length ?? 0).toBeLessThanOrEqual(6);
    expect(new Set(labels).size).toBe(labels.length);
    // The line is level: every point sits at the same height.
    expect(m.lines).toHaveLength(1);
    const ys = [...m.lines[0].matchAll(/[ML][\d.-]+ ([\d.-]+)/g)].map((g) => g[1]);
    expect(new Set(ys).size).toBe(1);
  });
});

describe("timeTicks", () => {
  const MIN = 60_000;
  const HOUR = 60 * MIN;
  const DAY = 24 * HOUR;
  // Local times, so the checks hold in any viewer's time zone.
  const local = (d: number, h: number, m: number, s = 0) =>
    new Date(2026, 8, d, h, m, s).getTime();
  const ordered = (ticks: number[], t0: number, t1: number) => {
    expect(ticks.length).toBeGreaterThanOrEqual(2);
    for (let i = 1; i < ticks.length; i++) expect(ticks[i]).toBeGreaterThan(ticks[i - 1]);
    expect(ticks[0]).toBeGreaterThanOrEqual(t0);
    expect(ticks[ticks.length - 1]).toBeLessThanOrEqual(t1);
  };
  const onMinute = (t: number) => new Date(t).getSeconds() === 0 && new Date(t).getMilliseconds() === 0;

  it("time_ticks_over_five_minutes_are_unique_minutes", () => {
    const t0 = local(24, 12, 0, 17);
    const t1 = t0 + 5 * MIN;
    const ticks = timeTicks(t0, t1, 7);
    ordered(ticks, t0, t1);
    expect(ticks.length).toBeLessThanOrEqual(7);
    expect(ticks.every(onMinute)).toBe(true);
    const minutes = ticks.map((t) => Math.floor(t / MIN));
    expect(new Set(minutes).size).toBe(ticks.length);
  });

  it("time_ticks_over_a_day_are_round_hours", () => {
    const t0 = local(24, 9, 13, 42);
    const t1 = t0 + DAY;
    const ticks = timeTicks(t0, t1, 7);
    ordered(ticks, t0, t1);
    expect(ticks.length).toBeLessThanOrEqual(7);
    expect(ticks.every((t) => onMinute(t) && new Date(t).getMinutes() === 0)).toBe(true);
  });

  it("time_ticks_over_thirty_days_are_midnights", () => {
    const t0 = local(1, 15, 27, 9);
    const t1 = t0 + 30 * DAY;
    const ticks = timeTicks(t0, t1, 7);
    ordered(ticks, t0, t1);
    expect(ticks.length).toBeLessThanOrEqual(7);
    for (const t of ticks) {
      const d = new Date(t);
      expect([d.getHours(), d.getMinutes(), d.getSeconds()]).toEqual([0, 0, 0]);
    }
  });

  it("time_ticks_cross_midnight_in_order", () => {
    const t0 = local(24, 22, 47, 13);
    const t1 = local(25, 1, 12, 40);
    const ticks = timeTicks(t0, t1, 7);
    ordered(ticks, t0, t1);
    expect(ticks.length).toBeLessThanOrEqual(7);
    expect(ticks.every(onMinute)).toBe(true);
    expect(ticks).toContain(local(25, 0, 0));
  });

  it("a_single_bucket_still_has_two_ticks", () => {
    // One bucket alone spans a bucket either side of it.
    const m = chartModel([pt(0, 10)], 300, opts);
    const times = m.xTicks.map((t) => Number(t.label));
    expect(times.length).toBeGreaterThanOrEqual(2);
    expect(new Set(times).size).toBe(times.length);
    for (let i = 1; i < times.length; i++) expect(times[i]).toBeGreaterThan(times[i - 1]);
    expect(times.every(onMinute)).toBe(true);
    // A span too short for any round step falls back to its two ends.
    const t0 = local(24, 12, 0, 10);
    expect(timeTicks(t0, t0 + 30_000, 7)).toEqual([t0, t0 + 30_000]);
  });
});

describe("x labels", () => {
  const HOUR = 3_600_000;
  // The 7 d range's labeller in targets.ts: day and hour.
  const byHour = (ms: number) =>
    new Date(ms).toLocaleString([], { month: "short", day: "numeric", hour: "2-digit" });
  // The 30 d range's: the date.
  const byDay = (ms: number) => new Date(ms).toLocaleDateString([], { month: "short", day: "numeric" });
  const labels = (m: ReturnType<typeof chartModel>) => m.xTicks.map((t) => t.label);

  it("never repeat when the labeller is coarser than the span's ticks", () => {
    // Three hourly buckets on 7 d: half-hour ticks would read the same hour twice.
    const week = chartModel([pt(0, 5), pt(3600, 6), pt(7200, 7)], 3600, { ...opts, timeLabel: byHour });
    expect(labels(week).length).toBeGreaterThanOrEqual(2);
    expect(new Set(labels(week)).size, labels(week).join(" | ")).toBe(week.xTicks.length);
    // What is kept is still in time order.
    for (let i = 1; i < week.xTicks.length; i++) expect(week.xTicks[i].x).toBeGreaterThan(week.xTicks[i - 1].x);

    // One day of 4 h buckets on 30 d: 3 h ticks would read the same date many times.
    const day = chartModel(
      [0, 4, 8, 12, 16, 20].map((h) => pt((h * HOUR) / 1000, h)),
      14400,
      { ...opts, timeLabel: byDay },
    );
    expect(new Set(labels(day)).size, labels(day).join(" | ")).toBe(day.xTicks.length);
  });

  it("centre on their ticks, and only a label that would leave the chart is pulled inward", () => {
    // Half-hour of 5 min buckets: round ticks from the plot's left edge to
    // its right, each labelled with 13 digits.
    const m = chartModel(
      [0, 300, 600, 900, 1200, 1500, 1800].map((s) => pt(s, 10)),
      300,
      opts,
    );
    const anchors = m.xTicks.map((t) => t.anchor);
    expect(anchors.length).toBeGreaterThanOrEqual(3);
    // The last tick is on the plot's right edge, only 16 units from the
    // chart's: its label would run off, so it ends there.
    expect(anchors[anchors.length - 1]).toBe("end");
    // Every other one has room to centre, the first included.
    expect(anchors.slice(0, -1).every((a) => a === "middle"), anchors.join(" ")).toBe(true);

    // A label wider than the left padding starts at its tick instead:
    // 24 characters, 168 units, against 64.
    const wide = chartModel(
      [0, 300, 600, 900, 1200, 1500, 1800].map((s) => pt(s, 10)),
      300,
      { ...opts, timeLabel: (ms: number) => `${"w".repeat(10)} ${ms}` },
    );
    expect(wide.xTicks.length, wide.xTicks.map((t) => t.anchor).join(" ")).toBeGreaterThanOrEqual(2);
    expect(wide.xTicks[0].anchor).toBe("start");
    expect(wide.xTicks[wide.xTicks.length - 1].anchor).toBe("end");

    // Labels so wide (38 characters, 266 units) that even the span's two
    // ends would meet on a 520-unit plot: only the first is drawn.
    const tooWide = chartModel(
      [0, 300, 600, 900, 1200, 1500, 1800].map((s) => pt(s, 10)),
      300,
      { ...opts, timeLabel: (ms: number) => `${"w".repeat(24)} ${ms}` },
    );
    expect(tooWide.xTicks.map((t) => t.anchor)).toEqual(["start"]);
  });
  it("never overlap, even on the narrowest chart", () => {
    // The 24 h and 7 d labellers in targets.ts, pinned to en-US so the
    // widths are the same on every machine: "11:05 AM", "Sep 25, 12 AM".
    const byMinute = (ms: number) =>
      new Date(ms).toLocaleTimeString("en-US", { hour: "2-digit", minute: "2-digit" });
    const byDayHour = (ms: number) =>
      new Date(ms).toLocaleString("en-US", { month: "short", day: "numeric", hour: "2-digit" });
    // A label's extent, estimated as chart.ts does: 7 units a character.
    const extent = (t: ReturnType<typeof chartModel>["xTicks"][number]) => {
      const w = t.label.length * 7;
      if (t.anchor === "start") return [t.x, t.x + w];
      if (t.anchor === "end") return [t.x - w, t.x];
      return [t.x - w / 2, t.x + w / 2];
    };
    const series = (buckets: number, bucketSecs: number, startSecs = 0) =>
      Array.from({ length: buckets + 1 }, (_, i) => pt(startSecs + i * bucketSecs, 10));
    const noOverlap = (m: ReturnType<typeof chartModel>, name: string) => {
      const shown = m.xTicks.map((t) => `${t.label}@${t.x.toFixed(0)}/${t.anchor}`).join(" | ");
      expect(m.xTicks.length, `${name}: ${shown}`).toBeGreaterThanOrEqual(2);
      for (let i = 1; i < m.xTicks.length; i++) {
        expect(extent(m.xTicks[i - 1])[1], `${name}: ${shown}`).toBeLessThan(extent(m.xTicks[i])[0]);
      }
    };
    const cases = [
      { name: "24 h, half an hour of 5 min buckets", points: series(6, 300), bucket: 300, label: byMinute },
      { name: "24 h, a full day of 5 min buckets", points: series(288, 300), bucket: 300, label: byMinute },
      { name: "7 d, a few hourly buckets", points: series(5, 3600), bucket: 3600, label: byDayHour },
      { name: "7 d, a full week of hourly buckets", points: series(168, 3600), bucket: 3600, label: byDayHour },
    ];
    for (const width of [320, 400, CHART_DEFAULT_WIDTH]) {
      for (const k of cases) {
        const m = chartModel(k.points, k.bucket, { ...opts, width, timeLabel: k.label });
        noOverlap(m, `${k.name} at ${width}`);
      }
    }
    // Where the round ticks fall depends on the viewer's time zone, so the
    // start sweeps a whole day in quarter hours: every offset a zone can
    // have is among them, whatever zone the tests run in. A day, or a
    // couple, of hourly buckets on 7 d can put two round ticks closer than
    // one label on the narrowest chart.
    for (let start = 0; start < 24 * 3600; start += 900) {
      for (const buckets of [2, 24]) {
        const m = chartModel(series(buckets, 3600, start), 3600, {
          ...opts,
          width: 320,
          timeLabel: byDayHour,
        });
        noOverlap(m, `7 d, ${buckets} hourly buckets from +${start}s at 320`);
      }
    }
  });
});
