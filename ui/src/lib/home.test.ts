import { describe, expect, it } from "vitest";
import type { MetricStatus, SeriesPointView, SignalEntry, TargetStatus } from "../api";
import { changed, problems, quietText, type SummaryCounts, signalLine, summaryCounts, trendWindow, warnings } from "./home";
import { metricDisplay } from "./metrics";

/// The clock every duration below is measured against.
const NOW = Date.parse("2026-09-24T12:00:00Z");

/// A full `MetricStatus`, every field of the generated type set; up by default.
function metric(plugin: string, name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin,
    metric: name,
    state: "up",
    since: "2026-09-24T00:00:00Z",
    last_probe_at: "2026-09-24T11:59:30Z",
    last_outcome: "up",
    last_latency_ms: 120,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
    ...overrides,
  };
}

/// A confirmed Down, entered at `since`.
function down(plugin: string, name: string, since: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return metric(plugin, name, { state: "down", since, last_outcome: "down", ...overrides });
}

/// A confirmed Degraded, entered at `since`.
function degraded(plugin: string, name: string, since: string): MetricStatus {
  return metric(plugin, name, { state: "degraded", since, last_outcome: "degraded" });
}

/// A latest probe BEACON could not take, whatever the confirmed state.
function unmeasured(plugin: string, name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return metric(plugin, name, {
    last_outcome: "unmeasured",
    last_reason: "DNS resolver unreachable from BEACON",
    beacon_fault_since: "2026-09-24T11:30:00Z",
    ...overrides,
  });
}

/// A full `TargetStatus`, every field of the generated type set.
function target(name: string, metrics: MetricStatus[]): TargetStatus {
  return {
    name,
    address: "https://example.com/",
    kind: "url",
    interval: "1m",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics,
  };
}

/// A full `SignalEntry`, every field of the generated type set.
function signal(overrides: Partial<SignalEntry> = {}): SignalEntry {
  return {
    target: "api",
    first_at: "2026-09-24T11:00:00Z",
    last_at: "2026-09-24T11:57:00Z",
    count: 3,
    plugin: "web-vitals",
    analyst: "lcp-trend",
    severity: "warning",
    summary: "p75 LCP rose 40% over the baseline",
    detail: "4.2 s against a 3.0 s baseline",
    ...overrides,
  };
}

describe("summaryCounts", () => {
  it("counts_each_target_once_by_its_worst_kind", () => {
    const counts = summaryCounts([
      target("api", [down("uptime", "uptime", "2026-09-24T11:48:00Z"), metric("web-vitals", "tls")]),
      target("shop", [metric("uptime", "uptime"), degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z")]),
      target("blog", [metric("uptime", "uptime")]),
      target("new", []),
    ]);
    expect(counts).toEqual({
      total: 4,
      byKind: { down: 1, degraded: 1, unmeasured: 0, unknown: 1, up: 1 },
    });
  });

  it("a_beacon_fault_never_counts_as_down", () => {
    // The last confirmed state was down, but every latest probe is one
    // BEACON could not take: that says nothing about the site.
    const counts = summaryCounts([
      target("api", [
        unmeasured("uptime", "uptime", { state: "down" }),
        unmeasured("web-vitals", "tls", { beacon_fault_since: null }),
      ]),
    ]);
    expect(counts.byKind.down).toBe(0);
    expect(counts.byKind.unmeasured).toBe(1);
    expect(counts.total).toBe(1);
  });

  it("summary_counts_still_count_degraded", () => {
    // Degraded makes no card, but the summary chips still count it.
    const counts = summaryCounts([
      target("shop", [metric("uptime", "uptime"), degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z")]),
      target("blog", [metric("uptime", "uptime")]),
    ]);
    expect(counts.byKind.degraded).toBe(1);
    expect(counts.byKind.up).toBe(1);
    expect(counts.total).toBe(2);
  });
});

describe("problems", () => {
  it("problems_are_the_card_targets_worst_first_then_by_name", () => {
    const list = problems(
      [
        target("zeta", [down("uptime", "uptime", "2026-09-24T11:00:00Z")]),
        target("gamma", [unmeasured("uptime", "uptime")]),
        target("healthy", [metric("uptime", "uptime")]),
        target("alpha", [degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z")]),
        target("beta", [metric("uptime", "uptime"), down("web-vitals", "tls", "2026-09-24T11:00:00Z")]),
      ],
      NOW,
    );
    // alpha is only Degraded: a warning, not a card.
    expect(list.map((p) => [p.target, p.kind])).toEqual([
      ["beta", "down"],
      ["zeta", "down"],
      ["gamma", "unmeasured"],
    ]);
  });

  it("unknown_targets_are_not_problems", () => {
    const list = problems(
      [
        target("new", []),
        target("waiting", [metric("uptime", "uptime", { state: "unknown", since: null, last_outcome: null })]),
        target("fine", [metric("uptime", "uptime")]),
      ],
      NOW,
    );
    expect(list).toEqual([]);
  });

  it("a_problem_lists_every_card_metric_with_its_duration", () => {
    const [p] = problems(
      [
        target("api", [
          down("uptime", "uptime", "2026-09-24T11:48:00Z"),
          metric("web-vitals", "inp"),
          degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z"),
          // An open fault: its duration is the fault's, not the stored state's.
          unmeasured("web-vitals", "tls", { since: "2026-09-20T00:00:00Z" }),
          // Unmeasured, no fault open: its duration runs from its latest probe.
          unmeasured("web-vitals", "cls", {
            beacon_fault_since: null,
            last_probe_at: "2026-09-24T11:59:00Z",
          }),
        ]),
      ],
      NOW,
    );
    expect(p.metrics).toEqual([
      { text: "uptime / uptime · down for 12m" },
      { text: "web-vitals / tls · not measured for 30m" },
      { text: "web-vitals / cls · not measured for 1m" },
    ]);
  });

  it("the_card_links_to_the_worst_metric", () => {
    // Two downs: the first in registry order is the worst.
    const worst = down("web-vitals", "tls", "2026-09-24T11:00:00Z", { last_reason: "certificate expired" });
    const api = target("api", [
      metric("uptime", "uptime"),
      degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z"),
      worst,
      down("web-vitals", "cls", "2026-09-24T11:30:00Z", { last_reason: "layout shift" }),
    ]);
    // No readable reason on the worst metric: the card falls back to its detail.
    const fault = unmeasured("uptime", "uptime", { last_reason: null });
    const web = target("web", [metric("web-vitals", "lcp"), fault]);

    const [a, w] = problems([api, web], NOW);
    expect(a.kind).toBe("down");
    expect(a.worst).toBe(worst);
    expect(a.href).toBe("#/targets/api?metric=web-vitals/tls");
    expect(a.reason).toBe("certificate expired");

    expect(w.kind).toBe("unmeasured");
    expect(w.worst).toBe(fault);
    expect(w.href).toBe("#/targets/web?metric=uptime/uptime");
    expect(w.reason).not.toBeNull();
    expect(w.reason).toBe(metricDisplay(fault).detail);
  });

  it("a_degraded_only_target_makes_no_card", () => {
    const list = problems(
      [
        target("shop", [metric("uptime", "uptime"), degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z")]),
        target("slow", [degraded("uptime", "uptime", "2026-09-24T11:00:00Z"), degraded("web-vitals", "inp", "2026-09-24T09:00:00Z")]),
      ],
      NOW,
    );
    expect(list).toEqual([]);
  });

  it("a_down_target_makes_a_card_listing_only_its_down_and_fault_checks", () => {
    const list = problems(
      [
        target("api", [
          metric("uptime", "uptime"),
          down("web-vitals", "tls", "2026-09-24T11:00:00Z"),
          degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z"),
          unmeasured("web-vitals", "inp"),
          // Skipped over up: nothing to measure yet, not a fault.
          metric("heartbeat", "ping", { last_outcome: "skipped", last_reason: "no ping yet" }),
          // Skipped over down: still down.
          down("host", "disk", "2026-09-24T11:30:00Z", { last_outcome: "skipped" }),
        ]),
      ],
      NOW,
    );
    expect(list).toHaveLength(1);
    const [p] = list;
    expect(p.kind).toBe("down");
    expect(p.href).toBe("#/targets/api?metric=web-vitals/tls");
    expect(p.metrics).toEqual([
      { text: "web-vitals / tls · down for 1h" },
      { text: "web-vitals / inp · not measured for 30m" },
      { text: "host / disk · down for 30m" },
    ]);
  });

  it("a_waiting_heartbeat_makes_no_card_and_counts_as_not_yet_known", () => {
    // A new heartbeat: never confirmed, its latest probe skipped (no ping yet).
    const waiting = target("cron", [
      metric("heartbeat", "ping", {
        state: "unknown",
        since: null,
        last_outcome: "skipped",
        last_latency_ms: null,
        last_reason: "no ping received yet",
      }),
    ]);
    expect(problems([waiting], NOW)).toEqual([]);
    const counts = summaryCounts([waiting]);
    expect(counts.byKind.unknown).toBe(1);
    expect(counts.byKind.unmeasured).toBe(0);
    expect(counts.byKind.up).toBe(0);
    expect(counts.byKind.down).toBe(0);
  });

  it("a_skipped_up_heartbeat_makes_no_card_and_still_counts_as_up", () => {
    // BEACON restarted: the heartbeat's latest probe was skipped, its
    // confirmed state is still up. The overview keeps showing that state.
    const restarted = target("cron", [
      metric("heartbeat", "ping", { last_outcome: "skipped", last_reason: "BEACON restarted; waiting for the next check-in" }),
    ]);
    expect(problems([restarted], NOW)).toEqual([]);
    const counts = summaryCounts([restarted]);
    expect(counts.byKind.up).toBe(1);
    expect(counts.byKind.unmeasured).toBe(0);
    expect(counts.byKind.unknown).toBe(0);
  });

  it("problem_links_encode_the_name", () => {
    const [p] = problems([target("a b/#c", [down("uptime", "uptime", "2026-09-24T11:00:00Z")])], NOW);
    expect(p.target).toBe("a b/#c");
    expect(p.href).toBe("#/targets/a%20b%2F%23c?metric=uptime/uptime");
  });
});

describe("warnings", () => {
  it("warnings_list_degraded_checks_longest_first", () => {
    const list = warnings([
      target("shop", [
        metric("uptime", "uptime"),
        { ...degraded("web-vitals", "lcp", "2026-09-24T10:00:00Z"), last_reason: "LCP 4.2 s over 2.5 s" },
        // Down is a card, not a warning.
        down("web-vitals", "tls", "2026-09-24T11:00:00Z"),
      ]),
      target("api", [
        // Degraded but not measured right now: a BEACON fault, not a warning.
        unmeasured("uptime", "uptime", { state: "degraded", since: "2026-09-24T08:00:00Z" }),
        // Skipped over degraded: still degraded, and the longest-standing.
        {
          ...degraded("host", "disk", "2026-09-24T09:00:00Z"),
          last_outcome: "skipped",
          last_reason: "disk 91% full",
        },
      ]),
      target("blog", [degraded("web-vitals", "inp", "2026-09-24T11:30:00Z")]),
    ]);
    expect(list).toEqual([
      { target: "api", plugin: "host", metric: "disk", reason: "disk 91% full", since: "2026-09-24T09:00:00Z" },
      {
        target: "shop",
        plugin: "web-vitals",
        metric: "lcp",
        reason: "LCP 4.2 s over 2.5 s",
        since: "2026-09-24T10:00:00Z",
      },
      { target: "blog", plugin: "web-vitals", metric: "inp", reason: null, since: "2026-09-24T11:30:00Z" },
    ]);
  });
});

describe("changed", () => {
  it("changed_sees_a_new_since_or_fault_and_ignores_a_new_probe", () => {
    const base = (): TargetStatus[] => [
      target("api", [down("uptime", "uptime", "2026-09-24T11:48:00Z"), metric("web-vitals", "tls")]),
      target("blog", [metric("uptime", "uptime")]),
    ];
    /// `base()` with one edit applied to target 0's metric `i`.
    const edit = (i: number, patch: Partial<MetricStatus>): TargetStatus[] => {
      const next = base();
      next[0].metrics[i] = { ...next[0].metrics[i], ...patch };
      return next;
    };

    expect(changed(null, base())).toBe(true);
    expect(changed(base(), base())).toBe(false);

    // A new probe alone, with its new latency and samples, is not a change.
    expect(
      changed(base(), edit(1, { last_probe_at: "2026-09-24T12:00:30Z", last_latency_ms: 90, samples: { lcp_ms: 2100 } })),
    ).toBe(false);

    expect(changed(base(), edit(0, { state: "up", since: "2026-09-24T12:00:00Z" }))).toBe(true);
    expect(changed(base(), edit(1, { beacon_fault_since: "2026-09-24T12:00:00Z" }))).toBe(true);
    expect(changed(edit(1, { beacon_fault_since: "2026-09-24T12:00:00Z" }), base())).toBe(true);

    const extraMetric = base();
    extraMetric[1].metrics.push(metric("web-vitals", "lcp"));
    expect(changed(base(), extraMetric)).toBe(true);
    expect(changed(extraMetric, base())).toBe(true);

    const extraTarget = [...base(), target("shop", [metric("uptime", "uptime")])];
    expect(changed(base(), extraTarget)).toBe(true);
    expect(changed(extraTarget, base())).toBe(true);

    // Same count, different target: a target went away and another appeared.
    const renamed = base();
    renamed[1] = target("docs", [metric("uptime", "uptime")]);
    expect(changed(base(), renamed)).toBe(true);
  });
});

describe("signalLine", () => {
  it("a_signal_line_reads_plainly", () => {
    expect(signalLine(signal({ target: "a b/#c" }), NOW)).toEqual({
      target: "a b/#c",
      href: "#/targets/a%20b%2F%23c",
      summary: "p75 LCP rose 40% over the baseline",
      meta: "warning · 3 times · 3m ago",
    });
    expect(signalLine(signal({ count: 1, severity: "info", last_at: "2026-09-24T10:00:00Z" }), NOW).meta).toBe(
      "info · once · 2h ago",
    );
  });
});

describe("trendWindow", () => {
  const HOUR = 3_600_000;
  const DAY = 24 * HOUR;
  const BUCKET_SECS = 300;
  /// A bucket starting `ms` before NOW.
  const point = (ms: number): SeriesPointView => ({
    at: new Date(NOW - ms).toISOString(),
    min: 1,
    avg: 1,
    max: 1,
    count: 1,
  });

  it("ends at the browser's now when the points agree with it", () => {
    expect(trendWindow([point(2 * HOUR), point(HOUR)], BUCKET_SECS, NOW)).toEqual({ from: NOW - DAY, to: NOW });
  });

  it("ends at the browser's now with no points", () => {
    expect(trendWindow([], BUCKET_SECS, NOW)).toEqual({ from: NOW - DAY, to: NOW });
  });

  it("keeps a metric that started reporting an hour ago at the right", () => {
    // One recent hour of data is not evidence of a skewed clock.
    expect(trendWindow([point(HOUR), point(HOUR / 2)], BUCKET_SECS, NOW)).toEqual({ from: NOW - DAY, to: NOW });
  });

  it("moves forward to hold a bucket newer than a browser clock that is behind", () => {
    // The browser is 2 h behind the server: its newest bucket began an
    // hour after the browser's now.
    const now = NOW - 2 * HOUR;
    const to = NOW - HOUR + BUCKET_SECS * 1000;
    expect(trendWindow([point(2 * HOUR), point(HOUR)], BUCKET_SECS, now)).toEqual({ from: to - DAY, to });
  });

  it("moves back to hold a bucket older than a day before a browser clock that is ahead", () => {
    // The browser is 30 h ahead: every bucket is over a day before its now.
    const now = NOW + 30 * HOUR;
    expect(trendWindow([point(2 * HOUR), point(HOUR)], BUCKET_SECS, now)).toEqual({
      from: NOW - 2 * HOUR,
      to: NOW - 2 * HOUR + DAY,
    });
  });
});

/// Counts for a fleet with the given kinds; every other kind is zero.
function counts(byKind: Partial<SummaryCounts["byKind"]>): SummaryCounts {
  const full = { down: 0, degraded: 0, unmeasured: 0, unknown: 0, up: 0, ...byKind };
  return { total: Object.values(full).reduce((a, b) => a + b, 0), byKind: full };
}

describe("quietText", () => {
  it("quiet_text_counts_warnings_and_drops_zeroes", () => {
    expect(quietText(counts({ degraded: 2, up: 3 }))).toBe("No target is down; 2 have warnings");
    expect(quietText(counts({ unknown: 2, up: 1 }))).toBe("No target is down; 2 not yet known");
  });

  it("singular_warning", () => {
    expect(quietText(counts({ degraded: 1, up: 3 }))).toBe("No target is down; 1 has a warning");
  });

  it("with_unknown_too", () => {
    expect(quietText(counts({ degraded: 2, unknown: 1, up: 3 }))).toBe(
      "No target is down; 2 have warnings, 1 not yet known",
    );
  });

  it("has_nothing_to_say_when_all_is_up_or_a_card_speaks", () => {
    expect(quietText(counts({ up: 3 }))).toBeNull();
    expect(quietText(counts({}))).toBeNull();
    expect(quietText(counts({ down: 1, degraded: 1 }))).toBeNull();
    expect(quietText(counts({ unmeasured: 1, degraded: 1 }))).toBeNull();
  });
});
