// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus } from "../../src/api";
import { metricDisplay } from "../../src/lib/metrics";
import { METRIC_VIEWS } from "../../src/panels/registry";
import { checkinView } from "./views";

const NOW = Date.parse("2026-09-27T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// A full heartbeat `MetricStatus`, every field of the generated type set,
/// with `overrides` on top.
function metric(overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "heartbeat",
    metric: "checkin",
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: null,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }],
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

describe("checkin view", () => {
  it("reads a recent check-in's age and when the next one is due", () => {
    const m = metric({ samples: { since_checkin_seconds: 10800, period_seconds: 86400 } });
    expect(checkinView().card(m)).toEqual({ headline: "checked in 3h ago", sub: "next due in 21h" });
  });

  it("reads a late check-in still inside its grace as overdue", () => {
    const m = metric({ samples: { since_checkin_seconds: 93600, period_seconds: 86400 } });
    expect(checkinView().card(m)).toEqual({ headline: "checked in 1d 2h ago", sub: "overdue by 2h" });
  });

  it("reads a missed check-in as down with its reason", () => {
    const m = metric({
      state: "down",
      last_outcome: "down",
      last_reason: "no check-in for 1d 2h (expected every 1d, grace 1h)",
      samples: { since_checkin_seconds: 93600, period_seconds: 86400 },
    });
    expect(checkinView().card(m)).toEqual({
      headline: "down",
      sub: "no check-in for 1d 2h (expected every 1d, grace 1h)",
    });
  });

  it("reads a reported failure as down with the job's reason", () => {
    const m = metric({
      state: "down",
      last_outcome: "down",
      last_reason: "the job reported a failure: disk full",
      samples: { since_checkin_seconds: 600, period_seconds: 86400 },
    });
    expect(checkinView().card(m)).toEqual({ headline: "down", sub: "the job reported a failure: disk full" });
  });

  it("reads a heartbeat that never checked in as waiting, never not measured", () => {
    const m = metric({
      last_outcome: "skipped",
      last_reason: "waiting for the first check-in",
      samples: { period_seconds: 86400 },
    });
    expect(checkinView().card(m)).toEqual({ headline: "waiting for the first check-in" });
  });

  it("reads a wait after a BEACON restart with the reason BEACON gave", () => {
    const m = metric({
      last_outcome: "skipped",
      last_reason: "BEACON restarted; waiting for the next check-in",
      samples: { since_checkin_seconds: 108000, period_seconds: 86400 },
    });
    expect(checkinView().card(m)).toEqual({ headline: "BEACON restarted; waiting for the next check-in" });
  });

  it("reads a skipped probe with no reason as waiting", () => {
    const m = metric({ last_outcome: "skipped", last_reason: null, samples: { period_seconds: 86400 } });
    expect(checkinView().card(m)).toEqual({ headline: "waiting for the first check-in" });
  });

  it("reads a failed check-in read as core's fallback card, never a number", () => {
    const m = metric({
      last_outcome: "unmeasured",
      last_reason: "could not read check-ins: database is locked",
      samples: { since_checkin_seconds: 10800, period_seconds: 86400 },
    });
    const display = metricDisplay(m);
    expect(checkinView().card(m)).toEqual({ headline: display.label, sub: display.detail });
  });

  it("reads a metric before its first probe as core's not-measured card", () => {
    const m = metric({ last_probe_at: null, last_outcome: null, samples: {} });
    expect(checkinView().card(m)).toEqual({ headline: "not measured yet" });
  });

  it("has no detail", () => {
    expect(checkinView().detail).toBeUndefined();
  });

  it("is registered under heartbeat/checkin", () => {
    expect(METRIC_VIEWS["heartbeat/checkin"]).toBe(checkinView);
  });
});
