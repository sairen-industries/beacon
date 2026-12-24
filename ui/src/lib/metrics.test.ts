import { describe, expect, it } from "vitest";
import type { MetricStatus } from "../api";
import { metricDisplay, sampleLabel, stateClass } from "./metrics";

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

describe("stateClass", () => {
  it("maps health states to their classes", () => {
    expect(stateClass("up")).toBe("state-up");
    expect(stateClass("degraded")).toBe("state-degraded");
    expect(stateClass("down")).toBe("state-down");
  });
  it("maps anything else to unknown", () => {
    expect(stateClass("weird")).toBe("state-unknown");
  });
});

describe("metricDisplay", () => {
  it("reads a missing metric as unknown", () => {
    expect(metricDisplay(undefined)).toEqual({ label: "unknown", cssClass: "state-unknown", detail: null, detailTitle: null });
  });
  it("reads a skipped probe as no response, in grey, with the last confirmed state", () => {
    const d = metricDisplay(metric({ state: "up", last_outcome: "skipped", last_reason: null }));
    expect(d.label).toBe("no response");
    expect(d.cssClass).toBe("state-unmeasured");
    expect(d.detail).toBe("no response to measure · last confirmed: up");
  });
  it("reads an unmeasured probe with its reason, last confirmed state and open fault", () => {
    // Built in the machine's local zone and handed over as the API reports
    // it (UTC), so the local clock reading is the same in any zone.
    const now = new Date(2026, 8, 25, 12, 0);
    const since = new Date(2026, 8, 25, 10, 5).toISOString();
    const d = metricDisplay(
      metric({ state: "down", last_outcome: "unmeasured", last_reason: "probe task panicked", beacon_fault_since: since }),
      now,
    );
    expect(d.label).toBe("not measured");
    expect(d.cssClass).toBe("state-unmeasured");
    // a_fault_since_reads_in_local_time: never the raw RFC 3339 stamp.
    expect(d.detail).toMatch(/^probe task panicked · last confirmed: down · BEACON fault since today 10[:.]05\b/);
    expect(d.detail).not.toContain(since);
  });
  it("a_fault_detail_carries_its_full_time_as_title", () => {
    // The detail reads the local clock; the exact stamp goes in a tooltip,
    // as incidents and signals do.
    const since = "2026-09-25T10:05:00+00:00";
    const d = metricDisplay(metric({ state: "up", last_outcome: "unmeasured", beacon_fault_since: since }));
    expect(d.detailTitle).toBe(since);
    // No open fault, no title.
    const plain = metricDisplay(metric({ state: "up", last_outcome: "unmeasured", beacon_fault_since: null }));
    expect(plain.detailTitle).toBeNull();
  });
  it("reads a measured state as itself", () => {
    expect(metricDisplay(metric({ state: "down", last_outcome: "down" }))).toEqual({
      label: "down",
      cssClass: "state-down",
      detail: null,
      detailTitle: null,
    });
  });
});

describe("sampleLabel", () => {
  const metrics = [
    metric({ metric: "uptime", declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }] }),
    metric({ metric: "tls", declared_samples: [{ name: "days_remaining", unit: "days", label: "Certificate expires in" }] }),
  ];
  it("names a sample by its label among every metric's declarations", () => {
    expect(sampleLabel("latency_ms", metrics)).toBe("Response time");
    expect(sampleLabel("days_remaining", metrics)).toBe("Certificate expires in");
  });
  it("falls back to the name for a sample nothing declares", () => {
    expect(sampleLabel("gone_ms", metrics)).toBe("gone_ms");
    expect(sampleLabel("latency_ms", [])).toBe("latency_ms");
  });
});
