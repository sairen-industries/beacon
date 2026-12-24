// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, SampleView } from "../../src/api";
import { metricDisplay } from "../../src/lib/metrics";
import { METRIC_VIEWS } from "../../src/panels/registry";
import { pingView, portView } from "./views";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// A full network `MetricStatus`, every field of the generated type set,
/// with `overrides` on top.
function metric(overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "network",
    metric: "port",
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: 12,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
    ...overrides,
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
});

afterEach(() => {
  vi.useRealTimers();
});

const ALL_VIEWS = { port: portView, ping: pingView };

describe("port view", () => {
  it("reads an open port's connect time", () => {
    const m = metric({ declared_samples: [{ name: "connect_ms", unit: "ms", label: "Connect time" }], samples: { connect_ms: 12.3 } });
    expect(portView().card(m)).toEqual({ headline: "12 ms to connect", sub: "up for 21m" });
  });

  it("reads a slow port's connect time and how long it has been degraded", () => {
    const m = metric({
      state: "degraded",
      last_outcome: "degraded",
      since: ago(180),
      declared_samples: [{ name: "connect_ms", unit: "ms", label: "Connect time" }],
      samples: { connect_ms: 950 },
    });
    expect(portView().card(m)).toEqual({ headline: "950 ms to connect", sub: "degraded for 3m" });
  });

  it("reads a closed port as down with its reason", () => {
    const m = metric({
      state: "down",
      last_outcome: "down",
      last_latency_ms: null,
      last_reason: "connection refused",
      declared_samples: [{ name: "connect_ms", unit: "ms", label: "Connect time" }],
      samples: {},
    });
    expect(portView().card(m)).toEqual({ headline: "down", sub: "connection refused" });
  });

  it("has no detail", () => {
    expect(portView().detail).toBeUndefined();
  });
});

describe("ping view", () => {
  const declared: SampleView[] = [{ name: "rtt_ms", unit: "ms", label: "Round trip" }, { name: "rtt_max_ms", unit: "ms", label: "Slowest round trip" }, { name: "loss_pct", unit: "percent", label: "Packet loss" }];

  it("reads the mean round trip and the loss", () => {
    const m = metric({
      metric: "ping",
      declared_samples: declared,
      samples: { rtt_ms: 18.4, rtt_max_ms: 25, loss_pct: 0 },
    });
    // loss_pct is a percent: one decimal below 10.
    expect(pingView().card(m)).toEqual({ headline: "18 ms · 0.0% loss", sub: "max 25 ms" });
  });

  it("reads a lossy host's loss", () => {
    const m = metric({
      metric: "ping",
      state: "degraded",
      last_outcome: "degraded",
      declared_samples: declared,
      samples: { rtt_ms: 20, rtt_max_ms: 31, loss_pct: 40 },
    });
    expect(pingView().card(m)).toEqual({ headline: "20 ms · 40% loss", sub: "max 31 ms" });
  });

  it("reads a host that answered nothing as no reply, with the reason", () => {
    const m = metric({
      metric: "ping",
      state: "down",
      last_outcome: "down",
      last_latency_ms: null,
      last_reason: "no reply to 5 pings",
      declared_samples: declared,
      samples: { loss_pct: 100 },
    });
    expect(pingView().card(m)).toEqual({ headline: "no reply", sub: "no reply to 5 pings" });
  });

  it("reads a name that did not resolve as down with its reason, never no reply", () => {
    const m = metric({
      metric: "ping",
      state: "down",
      last_outcome: "down",
      last_latency_ms: null,
      last_reason: "dns resolution failed",
      declared_samples: declared,
      samples: {},
    });
    expect(pingView().card(m)).toEqual({ headline: "down", sub: "dns resolution failed" });
  });

  it("reads a refused socket as not measured, never down", () => {
    const m = metric({
      metric: "ping",
      state: "up",
      last_outcome: "unmeasured",
      last_reason: "ICMP is not permitted for BEACON's group; see net.ipv4.ping_group_range",
      declared_samples: declared,
      samples: {},
    });
    const display = metricDisplay(m);
    expect(pingView().card(m)).toEqual({ headline: "not measured", sub: display.detail });
  });

  it("has no detail", () => {
    expect(pingView().detail).toBeUndefined();
  });
});

describe("every network view", () => {
  it("reads a metric before its first probe as core's not-measured card", () => {
    for (const [name, view] of Object.entries(ALL_VIEWS)) {
      const c = view().card(metric({ metric: name, last_probe_at: null, last_outcome: null, samples: {} }));
      expect(c, name).toEqual({ headline: "not measured yet" });
    }
  });

  it("reads an unmeasured latest probe as metricDisplay's label and detail, never a number", () => {
    for (const [name, view] of Object.entries(ALL_VIEWS)) {
      const m = metric({
        metric: name,
        last_outcome: "unmeasured",
        last_reason: "could not ping: out of memory",
        samples: { connect_ms: 12, rtt_ms: 18, rtt_max_ms: 25, loss_pct: 0 },
      });
      const display = metricDisplay(m);
      expect(view().card(m), name).toEqual({ headline: display.label, sub: display.detail });
    }
  });

  it("is registered under network/<metric>", () => {
    for (const [name, view] of Object.entries(ALL_VIEWS)) {
      expect(METRIC_VIEWS[`network/${name}`], name).toBe(view);
    }
  });
});
