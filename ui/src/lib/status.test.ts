import { describe, expect, it } from "vitest";
import type { MetricStatus, TargetStatus } from "../api";
import { analystStatusText, cardIcon, STATUS_ORDER, statusKind, type StatusKind, worstKind } from "./status";

/// A full `MetricStatus`, every field of the generated type set, with
/// `overrides` on top.
function metric(overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "p",
    metric: "m",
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

/// A full `TargetStatus` holding `metrics`.
function target(metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name: "example",
    address: "https://example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// A metric whose kind is `kind`.
function metricOfKind(kind: StatusKind): MetricStatus {
  switch (kind) {
    case "unmeasured":
      return metric({ state: "up", last_outcome: "unmeasured", last_reason: "dns lookup failed" });
    case "unknown":
      return metric({ state: "unknown", since: null, last_probe_at: null, last_outcome: null, last_latency_ms: null });
    default:
      return metric({ state: kind, last_outcome: kind });
  }
}

const CONFIRMED = ["up", "degraded", "down", "unknown"] as const;

describe("statusKind", () => {
  it.each(CONFIRMED)("is the confirmed state %s when the latest probe was measured", (state) => {
    expect(statusKind(metric({ state, last_outcome: state === "unknown" ? null : state }))).toBe(state);
  });
  it.each(CONFIRMED)("is unmeasured when the latest probe was unmeasured over %s", (state) => {
    expect(statusKind(metric({ state, last_outcome: "unmeasured" }))).toBe("unmeasured");
  });
  it("a_skipped_check_shows_its_confirmed_state", () => {
    // A skipped probe had nothing to measure yet (a new heartbeat, a host
    // metric waiting for its second sample): that is not a BEACON fault,
    // so the check reads as whatever it last confirmed.
    for (const state of CONFIRMED) {
      const kind = statusKind(metric({ state, last_outcome: "skipped" }));
      expect(kind, `skipped over ${state}`).toBe(state);
      expect(kind, `skipped over ${state}`).not.toBe("unmeasured");
    }
  });
  it("unmeasured_is_still_unmeasured", () => {
    for (const state of CONFIRMED) {
      expect(statusKind(metric({ state, last_outcome: "unmeasured" })), `unmeasured over ${state}`).toBe("unmeasured");
    }
  });
  it("is unknown for a state it does not know", () => {
    expect(statusKind(metric({ state: "flapping", last_outcome: "up" }))).toBe("unknown");
  });
  it("is unknown for a missing metric", () => {
    expect(statusKind(undefined)).toBe("unknown");
  });
});

describe("cardIcon", () => {
  const LABEL = (state: string) => `latest probe could not measure; last confirmed: ${state}`;

  it("a skipped check that was up or degraded is grey, and says what happened", () => {
    expect(cardIcon(metric({ last_outcome: "skipped", state: "up" }))).toEqual({
      kind: "unmeasured",
      label: LABEL("up"),
    });
    expect(cardIcon(metric({ last_outcome: "skipped", state: "degraded" }))).toEqual({
      kind: "unmeasured",
      label: LABEL("degraded"),
    });
  });

  it("a skipped check that was down stays down, and one not yet known stays unknown", () => {
    expect(cardIcon(metric({ last_outcome: "skipped", state: "down" }))).toEqual({ kind: "down" });
    expect(cardIcon(metric({ last_outcome: "skipped", state: "unknown" }))).toEqual({ kind: "unknown" });
  });

  it("any other outcome is its own kind with no label", () => {
    expect(cardIcon(metric({ last_outcome: "up", state: "up" }))).toEqual({ kind: "up" });
    expect(cardIcon(metric({ last_outcome: "unmeasured", state: "up" }))).toEqual({ kind: "unmeasured" });
  });

  it("statusKind still reads a skipped check by its confirmed state", () => {
    expect(statusKind(metric({ last_outcome: "skipped", state: "up" }))).toBe("up");
  });
});

describe("worstKind", () => {
  const pairs = STATUS_ORDER.flatMap((a) => STATUS_ORDER.map((b) => [a, b] as const));
  it.each(pairs)("of %s and %s is the worse by STATUS_ORDER", (a, b) => {
    const worse = STATUS_ORDER.indexOf(a) <= STATUS_ORDER.indexOf(b) ? a : b;
    expect(worstKind(target([metricOfKind(a), metricOfKind(b)]))).toBe(worse);
  });
  it("of a single metric is that metric's kind", () => {
    for (const kind of STATUS_ORDER) expect(worstKind(target([metricOfKind(kind)]))).toBe(kind);
  });
  it("is unknown with no metrics", () => {
    expect(worstKind(target([]))).toBe("unknown");
  });
  it("a_beacon_fault_never_rolls_up_as_down", () => {
    const t = target([metric({ state: "down", last_outcome: "unmeasured" }), metric({ state: "up", last_outcome: "unmeasured" })]);
    expect(worstKind(t)).toBe("unmeasured");
    expect(STATUS_ORDER.indexOf("unmeasured")).toBeGreaterThan(STATUS_ORDER.indexOf("degraded"));
  });
});

describe("STATUS_ORDER", () => {
  it("is worst first", () => {
    expect(STATUS_ORDER).toEqual(["down", "degraded", "unmeasured", "unknown", "up"]);
  });
});

describe("analystStatusText", () => {
  it("reads every state", () => {
    expect(analystStatusText({ state: "learning", seen: 123, needed: 400 })).toBe("Learning: 123 of 400 samples");
    expect(analystStatusText({ state: "ready" })).toBe("Ready");
    expect(analystStatusText({ state: "not_applicable", missing: ["days_remaining", "ttfb_ms"] })).toBe("Not applicable (needs days_remaining, ttfb_ms)");
    expect(analystStatusText({ state: "disabled", reason: "panicked" })).toBe("Disabled (panicked)");
  });
  it("not_applicable_names_samples_by_label", () => {
    const labels: Record<string, string> = { latency_ms: "Response time", ttfb_ms: "First byte" };
    const labelOf = (name: string): string => labels[name] ?? name;
    expect(analystStatusText({ state: "not_applicable", missing: ["latency_ms", "ttfb_ms"] }, labelOf)).toBe(
      "Not applicable (needs Response time, First byte)",
    );
    // A sample no metric on the target declares still shows, by name.
    expect(analystStatusText({ state: "not_applicable", missing: ["latency_ms", "gone"] }, labelOf)).toBe(
      "Not applicable (needs Response time, gone)",
    );
    // Only "missing" names samples; the other states read as before.
    expect(analystStatusText({ state: "ready" }, labelOf)).toBe("Ready");
  });
});
