import { describe, expect, it } from "vitest";
import type { MetricStatus } from "../api";
import type { MetricView } from "../panels/types";
import { cardFor, fallbackCard } from "./metric-card";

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

describe("cardFor", () => {
  it("uses the registered view's card for its plugin/metric", () => {
    const views: Record<string, () => MetricView> = {
      "p/m": () => ({ card: () => ({ headline: "from the view", sub: "view sub" }) }),
    };
    expect(cardFor(metric(), views)).toEqual({ headline: "from the view", sub: "view sub" });
  });

  it("falls back for a metric with no registered view", () => {
    const views: Record<string, () => MetricView> = {
      "p/other": () => ({ card: () => ({ headline: "not this one" }) }),
    };
    const m = metric({ declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: { latency_ms: 172 } });
    expect(cardFor(m, views)).toEqual({ headline: "172 ms" });
  });

  it("falls back when a view returns an empty headline", () => {
    const views: Record<string, () => MetricView> = {
      "p/m": () => ({ card: () => ({ headline: "" }) }),
    };
    const m = metric({ declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: { latency_ms: 172 } });
    expect(cardFor(m, views)).toEqual({ headline: "172 ms" });
  });
});

describe("fallbackCard", () => {
  it("reads the first declared sample's value and unit", () => {
    const m = metric({ declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: { latency_ms: 172 } });
    expect(fallbackCard(m)).toEqual({ headline: "172 ms" });
  });

  it("uses the first declared sample, not the first sorted one", () => {
    const m = metric({
      declared_samples: [{ name: "total_ms", unit: "ms", label: "Total" }, { name: "bytes", unit: "bytes", label: "Page size" }],
      samples: { bytes: 512, total_ms: 232.4 },
    });
    expect(fallbackCard(m)).toEqual({ headline: "232 ms" });
  });

  it("formats the value by its first declared sample's unit", () => {
    // Nothing in the name says bytes: the unit comes from the declaration.
    const m = metric({
      declared_samples: [{ name: "available", unit: "bytes", label: "Memory available" }],
      samples: { available: 1.2 * 1024 ** 3 },
    });
    expect(fallbackCard(m)).toEqual({ headline: "1.2 GiB" });
    const hours = metric({ declared_samples: [{ name: "to_full", unit: "hours", label: "Full in" }], samples: { to_full: 3.67 } });
    expect(fallbackCard(hours)).toEqual({ headline: "3h 40m" });
  });

  it("reads a count sample as a whole number", () => {
    const m = metric({ declared_samples: [{ name: "address_count", unit: "count", label: "Addresses" }], samples: { address_count: 4 } });
    expect(fallbackCard(m)).toEqual({ headline: "4" });
  });

  it("falls back to the state label when the declared sample is missing", () => {
    const m = metric({ state: "up", declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: {} });
    expect(fallbackCard(m)).toEqual({ headline: "up" });
  });

  it("reads the state label when nothing is declared", () => {
    expect(fallbackCard(metric({ state: "degraded", last_outcome: "degraded" }))).toEqual({
      headline: "degraded",
    });
  });

  it("reads an unmeasured latest probe as metricDisplay's label and detail", () => {
    const m = metric({
      state: "up",
      last_outcome: "unmeasured",
      last_reason: "DNS resolver unreachable",
      declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
      samples: { latency_ms: 172 },
    });
    expect(fallbackCard(m)).toEqual({
      headline: "not measured",
      sub: "DNS resolver unreachable · last confirmed: up",
    });
  });

  it("reads a skipped latest probe as metricDisplay's label and detail", () => {
    const m = metric({
      state: "up",
      last_outcome: "skipped",
      last_reason: null,
      declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
      samples: {},
    });
    expect(fallbackCard(m)).toEqual({
      headline: "no response",
      sub: "no response to measure · last confirmed: up",
    });
  });

  it("a_never_probed_metric_has_a_readable_card", () => {
    expect(fallbackCard(metric({ last_probe_at: null, samples: {} })).headline).toBe("not measured yet");
  });

  it("a not-running metric shows its reason, not 'not measured yet'", () => {
    const c = fallbackCard(
      metric({
        last_probe_at: null,
        last_outcome: "unmeasured",
        state: "unknown",
        since: null,
        last_reason: "not running: could not prepare network/ping for target X: invalid [target.settings.network.ping]",
      }),
    );
    expect(c).toEqual({
      headline: "not running",
      sub: "could not prepare network/ping for target X: invalid [target.settings.network.ping]",
    });
    // Positive control: no probe time and no outcome is still a metric not yet probed.
    expect(fallbackCard(metric({ last_probe_at: null, last_outcome: null })).headline).toBe("not measured yet");
  });

  it("never reads undefined, NaN or null before the first probe", () => {
    const c = fallbackCard(
      metric({
        state: "unknown",
        since: null,
        last_probe_at: null,
        last_outcome: null,
        last_latency_ms: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
        samples: {},
      }),
    );
    expect(c).toEqual({ headline: "not measured yet" });
  });
});
