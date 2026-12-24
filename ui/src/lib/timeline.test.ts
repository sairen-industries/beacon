import { afterEach, describe, expect, it, vi } from "vitest";
import type { TimelineMetric, TimelineTarget } from "../api";
import { type Band, hourTicks, rollup, timelineLabel } from "./timeline";

// Every time is built in the machine's local zone and handed to the helpers
// as the API reports it (RFC 3339, UTC), so each expectation reads the same
// in any time zone. The locale is passed explicitly for the same reason.
const H = 3_600_000;
const FROM = new Date(2026, 8, 24, 15, 0).getTime();
const TO = FROM + 24 * H;
/// `h` hours into the window.
const at = (h: number): number => FROM + h * H;
const iso = (ms: number): string => new Date(ms).toISOString();

/// One segment from `a` to `b` hours into the window.
function seg(a: number, b: number, state: string) {
  return { from: iso(at(a)), to: iso(at(b)), state };
}

/// One fault interval from `a` to `b` hours into the window.
function fault(a: number, b: number) {
  return { from: iso(at(a)), to: iso(at(b)) };
}

function metric(
  name: string,
  segments: TimelineMetric["segments"],
  faults: TimelineMetric["faults"] = [],
): TimelineMetric {
  return { plugin: "web-vitals", metric: name, segments, faults, incidents: [] };
}

function target(metrics: TimelineMetric[]): TimelineTarget {
  return { name: "api", metrics };
}

/// Kind and hour offsets of each band, for readable expectations.
function shape(bands: Band[]): [string, number, number][] {
  return bands.map((b) => [b.kind, (b.from - FROM) / H, (b.to - FROM) / H]);
}

afterEach(() => {
  vi.useRealTimers();
});

describe("rollup", () => {
  it("a_metric_down_in_the_middle_makes_a_down_band", () => {
    const t = target([metric("uptime", [seg(0, 10, "up"), seg(10, 12, "down"), seg(12, 24, "up")])]);
    const bands = rollup(t, FROM, TO);
    expect(shape(bands)).toEqual([
      ["up", 0, 10],
      ["down", 10, 12],
      ["up", 12, 24],
    ]);
    expect(bands[1].left).toBeCloseTo(10 / 24, 10);
    expect(bands[1].width).toBeCloseTo(2 / 24, 10);
  });

  it("the_worst_metric_wins_at_each_moment", () => {
    const t = target([
      metric("uptime", [seg(0, 4, "up"), seg(4, 5, "down"), seg(5, 24, "up")]),
      metric("lcp", [seg(0, 2, "up"), seg(2, 6, "degraded"), seg(6, 24, "up")]),
      metric("tls", [seg(0, 1, "unknown"), seg(1, 24, "up")]),
    ]);
    expect(shape(rollup(t, FROM, TO))).toEqual([
      ["unknown", 0, 1],
      ["up", 1, 2],
      ["degraded", 2, 4],
      ["down", 4, 5],
      ["degraded", 5, 6],
      ["up", 6, 24],
    ]);
  });

  it("a_fault_reads_as_not_measured_and_never_as_down", () => {
    // A fault on an up metric is BEACON's own, never the site's.
    const faultOnUp = target([metric("uptime", [seg(0, 24, "up")], [fault(3, 4)])]);
    expect(shape(rollup(faultOnUp, FROM, TO))).toEqual([
      ["up", 0, 3],
      ["unmeasured", 3, 4],
      ["up", 4, 24],
    ]);

    // Inside a fault the metric reads not measured whatever its stored
    // state, as statusKind reads a latest probe BEACON could not take.
    const faultOnDown = target([metric("uptime", [seg(0, 2, "up"), seg(2, 24, "down")], [fault(3, 4)])]);
    expect(shape(rollup(faultOnDown, FROM, TO))).toEqual([
      ["up", 0, 2],
      ["down", 2, 3],
      ["unmeasured", 3, 4],
      ["down", 4, 24],
    ]);

    // Another metric really down during the fault still reads down.
    const otherDown = target([
      metric("uptime", [seg(0, 24, "up")], [fault(3, 4)]),
      metric("lcp", [seg(0, 3, "up"), seg(3, 4, "down"), seg(4, 24, "up")]),
    ]);
    expect(shape(rollup(otherDown, FROM, TO))).toEqual([
      ["up", 0, 3],
      ["down", 3, 4],
      ["up", 4, 24],
    ]);
  });

  it("bands_cover_the_window_and_merge_neighbours", () => {
    const t = target([
      // Adjacent segments of one state, a segment running past the window
      // on each side, and a metric only known from hour 2.
      metric("uptime", [seg(-3, 8, "up"), seg(8, 27, "up")]),
      metric("lcp", [seg(0, 4, "up"), seg(4, 6, "degraded"), seg(6, 7, "up"), seg(7, 24, "up")]),
      metric("tls", [seg(2, 24, "up")]),
    ]);
    const bands = rollup(t, FROM, TO);
    expect(shape(bands)).toEqual([
      ["unknown", 0, 2],
      ["up", 2, 4],
      ["degraded", 4, 6],
      ["up", 6, 24],
    ]);
    expect(bands[0].from).toBe(FROM);
    expect(bands[0].left).toBe(0);
    expect(bands[bands.length - 1].to).toBe(TO);
    for (let i = 1; i < bands.length; i++) {
      expect(bands[i].from).toBe(bands[i - 1].to);
      expect(bands[i].kind).not.toBe(bands[i - 1].kind);
      expect(bands[i].left).toBeCloseTo(bands[i - 1].left + bands[i - 1].width, 10);
    }
    expect(bands.reduce((sum, b) => sum + b.width, 0)).toBeCloseTo(1, 10);

    // A target with no metrics is not yet known across the whole window.
    expect(shape(rollup(target([]), FROM, TO))).toEqual([["unknown", 0, 24]]);
  });

  it("bands_use_the_response_window_not_the_browser_clock", () => {
    const t = target([metric("uptime", [seg(0, 20, "up"), seg(20, 24, "down")])]);
    for (const skew of [-24 * H, 24 * H]) {
      vi.useFakeTimers();
      vi.setSystemTime(TO + skew);
      const bands = rollup(t, FROM, TO);
      expect(shape(bands)).toEqual([
        ["up", 0, 20],
        ["down", 20, 24],
      ]);
      expect(bands[0].left).toBe(0);
      const last = bands[bands.length - 1];
      expect(last.left + last.width).toBeCloseTo(1, 10);
      vi.useRealTimers();
    }
  });
});

describe("timelineLabel", () => {
  /// A band from `a` to `b`, local times on 25 September.
  function band(kind: Band["kind"], a: [number, number], b: [number, number]): Band {
    return {
      kind,
      from: new Date(2026, 8, 25, a[0], a[1]).getTime(),
      to: new Date(2026, 8, 25, b[0], b[1]).getTime(),
      left: 0,
      width: 0,
    };
  }

  it("the_label_lists_problems_or_says_up_all_window", () => {
    const bands = [
      band("unknown", [0, 0], [1, 0]),
      band("up", [1, 0], [14, 2]),
      band("down", [14, 2], [14, 20]),
      band("up", [14, 20], [15, 0]),
      band("unmeasured", [15, 0], [15, 10]),
      band("up", [15, 10], [16, 0]),
      band("degraded", [16, 0], [16, 30]),
      band("up", [16, 30], [23, 59]),
    ];
    expect(timelineLabel("api", bands, "en-GB")).toBe(
      "api: not yet known until 01:00; down 14:02–14:20; not measured 15:00–15:10; degraded 16:00–16:30",
    );
    expect(timelineLabel("api", [band("up", [0, 0], [23, 59])], "en-GB")).toBe("api: up for the whole window");
  });

  it("a_band_at_a_window_edge_reads_until_or_since", () => {
    // The first band starts at the window's start and the last ends at its
    // end (now), a day apart: "22:00–21:00" would read backwards.
    const start = new Date(2026, 8, 24, 22, 0).getTime();
    const edge = (kind: Band["kind"], from: number, to: number): Band => ({ kind, from, to, left: 0, width: 0 });
    const t = (h: number, m = 0): number => new Date(2026, 8, 25, h, m).getTime();
    expect(
      timelineLabel("api", [edge("unknown", start, t(9, 16)), edge("up", t(9, 16), t(20)), edge("down", t(20), t(21))], "en-GB"),
    ).toBe("api: not yet known until 09:16; down since 20:00");
    expect(timelineLabel("api", [edge("down", start, t(21))], "en-GB")).toBe("api: down for the whole window");
  });
});

describe("hourTicks", () => {
  it("hour_ticks_fall_on_whole_hours", () => {
    const from = new Date(2026, 8, 24, 14, 20).getTime();
    const to = from + 24 * H;
    const hourly = hourTicks(from, to, 1);
    expect(hourly).toHaveLength(24);
    expect(hourly[0]).toBe(new Date(2026, 8, 24, 15, 0).getTime());
    expect(hourly[23]).toBe(new Date(2026, 8, 25, 14, 0).getTime());
    for (const tick of hourly) {
      const d = new Date(tick);
      expect([d.getMinutes(), d.getSeconds(), d.getMilliseconds()]).toEqual([0, 0, 0]);
      expect(tick).toBeGreaterThanOrEqual(from);
      expect(tick).toBeLessThanOrEqual(to);
    }

    // Every 6 h falls on 00, 06, 12 and 18 o'clock.
    const sixHourly = hourTicks(from, to, 6);
    expect(sixHourly.map((t) => new Date(t).getHours())).toEqual([18, 0, 6, 12]);

    // Both window edges count when they fall on a whole hour.
    const whole = new Date(2026, 8, 24, 12, 0).getTime();
    expect(hourTicks(whole, whole + 6 * H, 6)).toEqual([whole, whole + 6 * H]);
  });

  it("a_half_hour_daylight_saving_shift_keeps_every_later_tick", () => {
    // Lord Howe Island moves its clocks 30 minutes, not an hour: on
    // 4 Oct 2026, 02:00 becomes 02:30. Every whole hour after the shift must
    // still get its tick.
    const zone = process.env.TZ;
    process.env.TZ = "Australia/Lord_Howe";
    try {
      const from = new Date(2026, 9, 3, 12, 0).getTime();
      const to = from + 24 * H;
      const hourly = hourTicks(from, to, 1);
      // 12:00–23:00 on the 3rd, 00:00 and 01:00, then 03:00–12:00 on the 4th.
      expect(hourly).toHaveLength(24);
      expect(hourly[hourly.length - 1]).toBe(new Date(2026, 9, 4, 12, 0).getTime());
      for (const tick of hourly) expect(new Date(tick).getMinutes()).toBe(0);
    } finally {
      if (zone === undefined) delete process.env.TZ;
      else process.env.TZ = zone;
    }
  });
});
