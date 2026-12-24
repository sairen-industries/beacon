import { describe, expect, it } from "vitest";
import type { MetricStatus, TargetStatus } from "../api";
import { chartRefreshDue, defaultMetric, defaultSample, historyRefreshDue, notRunningReason, outcomeKind, reasonClass, targetNotRunning } from "./target-page";

/// A full web-vitals `MetricStatus` for `name`, every field of the
/// generated type set, up unless `overrides` say otherwise.
function metric(name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: name,
    state: "up",
    since: "2026-09-24T00:00:00Z",
    last_probe_at: "2026-09-24T12:00:00Z",
    last_outcome: "up",
    last_latency_ms: 120,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
    ...overrides,
  };
}

/// A full `TargetStatus` with `metrics`.
function target(metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name: "shop",
    address: "https://shop.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

const DEGRADED = { state: "degraded", last_outcome: "degraded" } as const;

describe("defaultMetric", () => {
  it("opens on the deep link's metric when the target has it", () => {
    const t = target([metric("uptime"), metric("tls"), metric("perf", DEGRADED)]);
    expect(defaultMetric(t, { plugin: "web-vitals", metric: "tls" })).toEqual({ index: 1, note: null });
  });

  it("opens on the worst metric when the deep link names one the target lacks, and says so", () => {
    const t = target([metric("uptime"), metric("tls"), metric("perf", DEGRADED)]);
    const { index, note } = defaultMetric(t, { plugin: "web-vitals", metric: "dns" });
    expect(index).toBe(2);
    expect(note).not.toBeNull();
    expect(note).toContain("web-vitals/dns");
    expect(note).toContain("not monitored for this target");
    expect(note).toContain("web-vitals/perf");
  });

  it("opens on a degraded third metric with no deep link", () => {
    const t = target([metric("uptime"), metric("tls"), metric("perf", DEGRADED), metric("dns")]);
    expect(defaultMetric(t, null)).toEqual({ index: 2, note: null });
  });

  it("default_metric_is_the_worst_not_the_first", () => {
    const DOWN = { state: "down", last_outcome: "down" } as const;
    const UNMEASURED = { last_outcome: "unmeasured" } as const;
    // Degraded comes first in registry order; the Down one is opened.
    expect(defaultMetric(target([metric("uptime"), metric("tls", DEGRADED), metric("perf", DOWN)]), null)).toEqual({
      index: 2,
      note: null,
    });
    // A BEACON fault outranks Degraded, and Down outranks a BEACON fault.
    expect(defaultMetric(target([metric("tls", DEGRADED), metric("perf", UNMEASURED)]), null).index).toBe(1);
    expect(defaultMetric(target([metric("perf", UNMEASURED), metric("dns", DOWN)]), null).index).toBe(1);
    // Registry order breaks a tie.
    expect(defaultMetric(target([metric("uptime"), metric("tls", DOWN), metric("perf", DOWN)]), null).index).toBe(1);
    // A deep link to a missing metric falls back to the worst, too.
    const { index, note } = defaultMetric(target([metric("tls", DEGRADED), metric("perf", DOWN)]), {
      plugin: "web-vitals",
      metric: "dns",
    });
    expect(index).toBe(1);
    expect(note).toContain("showing web-vitals/perf");
  });

  it("counts an unmeasured latest probe as not up", () => {
    const t = target([metric("uptime"), metric("tls", { last_outcome: "unmeasured" })]);
    expect(defaultMetric(t, null)).toEqual({ index: 1, note: null });
  });

  it("opens on the first metric when every metric is up", () => {
    const t = target([metric("uptime"), metric("tls"), metric("perf")]);
    expect(defaultMetric(t, null)).toEqual({ index: 0, note: null });
  });

  it("opens on the first metric when the rest are only not yet known", () => {
    const t = target([metric("uptime"), metric("tls", { state: "unknown", last_outcome: null, last_probe_at: null })]);
    expect(defaultMetric(t, null)).toEqual({ index: 0, note: null });
  });
});

describe("outcomeKind", () => {
  it.each([
    ["up", "up"],
    ["degraded", "degraded"],
    ["down", "down"],
    ["unmeasured", "unmeasured"],
    ["skipped", "unmeasured"],
  ] as const)("draws a %s outcome as %s", (outcome, kind) => {
    expect(outcomeKind(outcome)).toBe(kind);
  });

  it("draws an outcome it does not know as not yet known, never up", () => {
    expect(outcomeKind("something-new")).toBe("unknown");
  });
});

describe("reasonClass", () => {
  it.each([
    ["down", "reason-down"],
    ["degraded", "reason-degraded"],
    ["up", "reason-muted"],
    ["unmeasured", "reason-muted"],
    ["skipped", "reason-muted"],
    ["something-new", "reason-muted"],
    [null, "reason-muted"],
  ] as const)("reason_class_by_outcome: a %s outcome's reason is %s", (outcome, cls) => {
    expect(reasonClass(outcome)).toBe(cls);
  });
});

/// The headers metric's declared checks, in its declared order (hsts first).
const HEADER_SAMPLES: MetricStatus["declared_samples"] = [
  { name: "hsts", unit: "check", label: "Strict-Transport-Security" },
  { name: "csp", unit: "check", label: "Content-Security-Policy" },
  { name: "nosniff", unit: "check", label: "X-Content-Type-Options" },
  { name: "score", unit: "percent", label: "Score" },
];

describe("defaultSample", () => {
  it("the_chart_opens_on_a_sample_with_data", () => {
    // A plain-http site has no hsts sample: the chart opens on csp, not an
    // empty hsts.
    const m = metric("headers", { declared_samples: HEADER_SAMPLES, samples: { nosniff: 0, csp: 1, score: 50 } });
    expect(defaultSample(m)).toBe("csp");
  });

  it("falls_back_to_the_first_declared", () => {
    // Nothing measured yet (or a probe with no samples): the first declared.
    expect(defaultSample(metric("headers", { declared_samples: HEADER_SAMPLES, samples: {} }))).toBe("hsts");
    // A stored sample the metric does not declare is never charted by default.
    expect(defaultSample(metric("headers", { declared_samples: HEADER_SAMPLES, samples: { old_check: 1 } }))).toBe(
      "hsts",
    );
    // A metric that declares nothing has no chart sample.
    expect(defaultSample(metric("checkin", { declared_samples: [], samples: { anything: 1 } }))).toBeNull();
  });
});

const NOT_RUNNING = {
  state: "unknown",
  since: null,
  last_probe_at: null,
  last_outcome: "unmeasured",
  last_reason: "not running: count must be 1 to 20, not 500",
} as const;

describe("notRunningReason", () => {
  it("strips the leading 'not running: ' from a metric BEACON never started", () => {
    expect(notRunningReason(metric("ping", NOT_RUNNING))).toBe("count must be 1 to 20, not 500");
  });

  it("keeps a reason that has no such prefix, and falls back when there is none", () => {
    expect(notRunningReason(metric("ping", { ...NOT_RUNNING, last_reason: "odd" }))).toBe("odd");
    expect(notRunningReason(metric("ping", { ...NOT_RUNNING, last_reason: null }))).toBe(
      "BEACON could not start this target",
    );
  });

  it("is null for a metric that was probed or is only not yet probed", () => {
    expect(notRunningReason(metric("ping"))).toBeNull();
    expect(notRunningReason(metric("ping", { last_probe_at: null, last_outcome: null }))).toBeNull();
    expect(notRunningReason(metric("ping", { last_outcome: "unmeasured" }))).toBeNull();
  });
});

describe("targetNotRunning", () => {
  it("gives the reason when every metric is not running", () => {
    const t = target([metric("ping", NOT_RUNNING), metric("loss", NOT_RUNNING)]);
    expect(targetNotRunning(t)).toBe("count must be 1 to 20, not 500");
  });

  it("is null when one metric is running, or there are none", () => {
    expect(targetNotRunning(target([metric("ping", NOT_RUNNING), metric("loss")]))).toBeNull();
    expect(targetNotRunning(target([]))).toBeNull();
  });
});

describe("chartRefreshDue", () => {
  const P1 = "2026-09-24T12:00:00Z";
  const P2 = "2026-09-24T12:00:30Z";
  const base = { loadedProbeAt: P1, probeAt: P2, drawnPoints: 5, bucketSecs: 14400, fetchedAtMs: 1_000_000, nowMs: 1_000_000 + 600_000, sampleSeen: true };

  it("is due for an empty chart with a changed probe time", () => {
    expect(chartRefreshDue({ ...base, drawnPoints: 0, loadedProbeAt: null })).toBe(true);
  });

  it("waits a bucket for an empty chart whose sample the latest status does not carry", () => {
    const empty = { ...base, drawnPoints: 0, sampleSeen: false, bucketSecs: 300 };
    expect(chartRefreshDue({ ...empty, nowMs: empty.fetchedAtMs + 299_000 })).toBe(false);
    expect(chartRefreshDue({ ...empty, nowMs: empty.fetchedAtMs + 300_000 })).toBe(true);
  });

  it("is not due for a 30-day series fetched ten minutes ago", () => {
    expect(chartRefreshDue(base)).toBe(false);
  });

  it("is due once a bucket's width has passed", () => {
    expect(chartRefreshDue({ ...base, nowMs: base.fetchedAtMs + 4 * 3600_000 - 1 })).toBe(false);
    expect(chartRefreshDue({ ...base, nowMs: base.fetchedAtMs + 4 * 3600_000 })).toBe(true);
  });

  it("is never due when the probe time is unchanged or missing", () => {
    expect(chartRefreshDue({ ...base, probeAt: P1, drawnPoints: 0 })).toBe(false);
    expect(chartRefreshDue({ ...base, probeAt: null, drawnPoints: 0 })).toBe(false);
  });
});

describe("historyRefreshDue", () => {
  it("is due when the probe time has changed to a real one", () => {
    expect(historyRefreshDue(null, "2026-09-24T12:00:00Z")).toBe(true);
    expect(historyRefreshDue("2026-09-24T12:00:00Z", "2026-09-24T12:00:30Z")).toBe(true);
  });

  it("is not due when it is unchanged, or the metric was never probed", () => {
    expect(historyRefreshDue("2026-09-24T12:00:00Z", "2026-09-24T12:00:00Z")).toBe(false);
    expect(historyRefreshDue(null, null)).toBe(false);
  });
});
