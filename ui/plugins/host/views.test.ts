// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, SampleView } from "../../src/api";
import { fallbackCard } from "../../src/lib/metric-card";
import { METRIC_VIEWS } from "../../src/panels/registry";
import type { MetricView } from "../../src/panels/types";
import {
  cpuView,
  diskIoView,
  diskSpaceView,
  exporterView,
  memoryView,
  serviceView,
  trafficView,
} from "./views";

const NOW = Date.parse("2026-09-27T12:00:00Z");
const GIB = 1024 * 1024 * 1024;

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// Each host metric's view and the samples it declares, keyed by metric id.
const VIEWS: Record<string, { view: () => MetricView; declared: SampleView[] }> = {
  exporter: { view: exporterView, declared: [{ name: "scrape_ms", unit: "ms", label: "Scrape time" }, { name: "series", unit: "count", label: "Series" }] },
  cpu: { view: cpuView, declared: [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }] },
  memory: { view: memoryView, declared: [{ name: "used_pct", unit: "percent", label: "Memory used" }, { name: "available_bytes", unit: "bytes", label: "Memory available" }] },
  disk_space: { view: diskSpaceView, declared: [{ name: "used_pct", unit: "percent", label: "Disk used" }, { name: "free_bytes", unit: "bytes", label: "Disk free" }, { name: "hours_to_full", unit: "hours", label: "Full in" }] },
  disk_io: { view: diskIoView, declared: [{ name: "busy_pct", unit: "percent", label: "Disk busy" }] },
  service: { view: serviceView, declared: [{ name: "running", unit: "count", label: "Running" }, { name: "expected", unit: "count", label: "Expected" }] },
  traffic: { view: trafficView, declared: [{ name: "requests_per_s", unit: "per_second", label: "Requests" }, { name: "error_pct", unit: "percent", label: "Errors" }] },
};

/// A full host `MetricStatus` for `metric`, every field of the generated
/// type set, up and measured, with `overrides` on top.
function metric(name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "host",
    metric: name,
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: null,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: VIEWS[name].declared,
    ...overrides,
  };
}

/// A Down probe's fields, with its reason.
function down(reason: string): Partial<MetricStatus> {
  return { state: "down", last_outcome: "down", last_reason: reason };
}

/// A Degraded probe's fields, with its reason when it has one (a row
/// stored before Degraded carried a reason has none).
function degraded(reason: string | null = null): Partial<MetricStatus> {
  return { state: "degraded", last_outcome: "degraded", last_reason: reason };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
});

afterEach(() => {
  vi.useRealTimers();
});

describe("exporter view", () => {
  it("reads the scrape's time and series count", () => {
    const m = metric("exporter", { samples: { scrape_ms: 40.3, series: 1204 } });
    expect(exporterView().card(m)).toEqual({ headline: "scraped in 40 ms · 1,204 series" });
  });

  it("reads an exporter that did not answer as down with the reason", () => {
    const m = metric("exporter", down("connection refused by 127.0.0.1:9100"));
    expect(exporterView().card(m)).toEqual({ headline: "down", sub: "connection refused by 127.0.0.1:9100" });
  });
});

describe("cpu view", () => {
  it("reads the busy share", () => {
    const m = metric("cpu", { samples: { cpu_pct: 43.2 } });
    expect(cpuView().card(m)).toEqual({ headline: "43% busy", meter: 43.2 });
  });

  it("reads a busy CPU as down with the reason under the number", () => {
    const m = metric("cpu", { ...down("CPU 97.0% busy"), samples: { cpu_pct: 97 } });
    expect(cpuView().card(m)).toEqual({ headline: "97% busy", sub: "CPU 97.0% busy", meter: 97 });
  });

  it("reads a degraded CPU as its number alone", () => {
    const m = metric("cpu", { ...degraded(), samples: { cpu_pct: 93.4 } });
    expect(cpuView().card(m)).toEqual({ headline: "93% busy", meter: 93.4 });
  });

  it("reads a first sample as waiting for a second sample, never a number", () => {
    const m = metric("cpu", { last_outcome: "skipped", last_reason: "waiting for a second sample" });
    expect(cpuView().card(m)).toEqual({ headline: "waiting for a second sample" });
  });

  it("reads a counter reset as waiting, in grey", () => {
    const m = metric("cpu", {
      last_outcome: "skipped",
      last_reason: "counter reset; waiting for a second sample",
      samples: { cpu_pct: 43 },
    });
    expect(cpuView().card(m)).toEqual({ headline: "counter reset; waiting for a second sample" });
  });
});

describe("memory view", () => {
  it("reads the used share and what is available", () => {
    // available_bytes is declared in bytes: formatValue reads it as the
    // memory metric's reasons write bytes, "1.2 GiB".
    const m = metric("memory", { samples: { used_pct: 71.4, available_bytes: 1.2 * GIB } });
    expect(memoryView().card(m)).toEqual({ headline: "71% used", sub: "1.2 GiB available", meter: 71.4 });
  });

  it("reads little available memory in MiB", () => {
    const m = metric("memory", { samples: { used_pct: 60, available_bytes: 512 * 1024 * 1024 } });
    expect(memoryView().card(m)).toEqual({ headline: "60% used", sub: "512.0 MiB available", meter: 60 });
  });

  it("reads full memory as down with the reason", () => {
    const m = metric("memory", {
      ...down("memory 96.0% used (512.0 MiB free)"),
      samples: { used_pct: 96, available_bytes: 512 * 1024 * 1024 },
    });
    expect(memoryView().card(m)).toEqual({
      headline: "96% used",
      sub: "memory 96.0% used (512.0 MiB free)",
      meter: 96,
    });
  });

  it("reads an exporter without memory metrics as unmeasured, with the reason", () => {
    const reason = "the scrape has no node_memory_MemAvailable_bytes";
    const m = metric("memory", { last_outcome: "unmeasured", last_reason: reason });
    expect(memoryView().card(m)).toEqual({ headline: reason });
  });
});

describe("disk_space view", () => {
  it("reads the fullest disk's share", () => {
    const m = metric("disk_space", { samples: { used_pct: 82.1, free_bytes: 9 * GIB } });
    expect(diskSpaceView().card(m)).toEqual({ headline: "82% full", meter: 82.1 });
  });

  it("reads a forecast as when the disk fills", () => {
    const m = metric("disk_space", { samples: { used_pct: 62, free_bytes: 9 * GIB, hours_to_full: 30.5 } });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "62% full",
      sub: "fills in 1d 6h",
      meter: 62,
      subCallout: true,
    });
  });

  it("reads a disk filling soon as degraded, filling in hours and minutes", () => {
    const m = metric("disk_space", {
      ...degraded(),
      samples: { used_pct: 62, free_bytes: 9 * GIB, hours_to_full: 3.67 },
    });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "62% full",
      sub: "fills in 3h 40m",
      meter: 62,
      subCallout: true,
    });
  });

  it("names the mount when a Down reason names the fullest one", () => {
    const m = metric("disk_space", {
      ...down("/var is 88.0% full"),
      samples: { used_pct: 88, free_bytes: 2 * GIB },
    });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "/var 88% full",
      sub: "/var is 88.0% full",
      meter: 88,
    });
  });

  it("names a degraded disk's mount from its reason", () => {
    const m = metric("disk_space", {
      ...degraded("/var is 88.0% full"),
      samples: { used_pct: 88, free_bytes: 2 * GIB },
    });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "/var 88% full",
      sub: "/var is 88.0% full",
      meter: 88,
    });
  });

  it("reads a degraded disk with no reason without a mount name", () => {
    const m = metric("disk_space", { ...degraded(), samples: { used_pct: 88, free_bytes: 2 * GIB } });
    expect(diskSpaceView().card(m)).toEqual({ headline: "88% full", meter: 88 });
  });

  it("never names a mount the reason gives for another disk", () => {
    const m = metric("disk_space", {
      ...down("/data is not in the scrape; /var is 88.0% full"),
      samples: { used_pct: 88, free_bytes: 2 * GIB },
    });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "88% full",
      sub: "/data is not in the scrape; /var is 88.0% full",
      meter: 88,
    });
  });

  it("reads a full disk as down with the reason, over its forecast", () => {
    const m = metric("disk_space", {
      ...down("/ is 97.0% full"),
      samples: { used_pct: 97, free_bytes: 1 * GIB, hours_to_full: 30 },
    });
    expect(diskSpaceView().card(m)).toEqual({
      headline: "/ 97% full",
      sub: "/ is 97.0% full",
      meter: 97,
    });
  });
});

describe("disk_io view", () => {
  it("reads the busiest device's share", () => {
    const m = metric("disk_io", { samples: { busy_pct: 12.3 } });
    expect(diskIoView().card(m)).toEqual({ headline: "12% busy", meter: 12.3 });
  });

  it("reads a busy disk as degraded, its number alone", () => {
    const m = metric("disk_io", { ...degraded(), samples: { busy_pct: 94 } });
    expect(diskIoView().card(m)).toEqual({ headline: "94% busy", meter: 94 });
  });

  it("reads a busy disk as down with the reason naming the device", () => {
    const m = metric("disk_io", { ...down("sda 97.0% busy"), samples: { busy_pct: 97 } });
    expect(diskIoView().card(m)).toEqual({ headline: "97% busy", sub: "sda 97.0% busy", meter: 97 });
  });

  it("reads macOS, which reports no busy time, as its reason", () => {
    const reason = "node_exporter on macOS does not report disk busy time";
    const m = metric("disk_io", { last_outcome: "skipped", last_reason: reason });
    expect(diskIoView().card(m)).toEqual({ headline: reason });
  });

  it("reads a first sample as waiting for a second sample", () => {
    const m = metric("disk_io", { last_outcome: "skipped", last_reason: "waiting for a second sample" });
    expect(diskIoView().card(m)).toEqual({ headline: "waiting for a second sample" });
  });
});

describe("service view", () => {
  it("reads how many named services run", () => {
    const m = metric("service", { samples: { running: 3, expected: 3 } });
    expect(serviceView().card(m)).toEqual({ headline: "3 of 3 running" });
  });

  it("reads a failed service as down, naming it", () => {
    const m = metric("service", { ...down("postgresql.service is failed"), samples: { running: 1, expected: 2 } });
    expect(serviceView().card(m)).toEqual({ headline: "1 of 2 running", sub: "postgresql.service is failed" });
  });

  it("reads a service the exporter does not list as down with the reason", () => {
    const m = metric("service", down("nginx is not listed by the exporter"));
    expect(serviceView().card(m)).toEqual({ headline: "down", sub: "nginx is not listed by the exporter" });
  });
});

describe("traffic view", () => {
  it("reads the request rate and the error share", () => {
    // requests_per_s is per_second and error_pct percent: one decimal each.
    const m = metric("traffic", { samples: { requests_per_s: 12.2, error_pct: 0.4 } });
    expect(trafficView().card(m)).toEqual({ headline: "12.2/s requests · 0.4% errors" });
  });

  it("reads only the rate when there is no error share", () => {
    const m = metric("traffic", { samples: { requests_per_s: 12.2 } });
    expect(trafficView().card(m)).toEqual({ headline: "12.2/s requests" });
  });

  it("reads a quiet rate to one decimal", () => {
    const m = metric("traffic", { samples: { requests_per_s: 0.45 } });
    expect(trafficView().card(m)).toEqual({ headline: "0.5/s requests" });
  });

  it("reads failing requests as down with the reason", () => {
    // An error share from 10% reads as a whole number.
    const reason = "60.0% of requests failed with 5xx (60 of 100)";
    const m = metric("traffic", { ...down(reason), samples: { requests_per_s: 10, error_pct: 60 } });
    expect(trafficView().card(m)).toEqual({ headline: "10.0/s requests · 60% errors", sub: reason });
  });

  it("reads a first sample as waiting for a second sample", () => {
    const m = metric("traffic", { last_outcome: "skipped", last_reason: "waiting for a second sample" });
    expect(trafficView().card(m)).toEqual({ headline: "waiting for a second sample" });
  });
});

describe("every host view", () => {
  for (const [name, { view }] of Object.entries(VIEWS)) {
    it(`${name}: reads a metric before its first probe as core's not-measured card`, () => {
      const m = metric(name, { last_probe_at: null, last_outcome: null, samples: {} });
      expect(view().card(m)).toEqual({ headline: "not measured yet" });
    });

    it(`${name}: reads a failed scrape as its reason, never a number`, () => {
      const reason = "no scrape: the exporter check reports why";
      const samples = Object.fromEntries(VIEWS[name].declared.map((s) => [s.name, 42]));
      const m = metric(name, { last_outcome: "skipped", last_reason: reason, samples });
      expect(view().card(m)).toEqual({ headline: reason });
    });

    it(`${name}: reads a skipped probe without a reason as core's fallback`, () => {
      const m = metric(name, { last_outcome: "skipped", last_reason: null });
      expect(view().card(m)).toEqual(fallbackCard(m));
    });

    it(`${name}: never prints NaN`, () => {
      const samples = Object.fromEntries(VIEWS[name].declared.map((s) => [s, Number.NaN]));
      for (const outcome of [{}, down("the exporter answered 500"), degraded()]) {
        const card = view().card(metric(name, { ...outcome, samples }));
        expect(card.headline, name).not.toContain("NaN");
        expect(card.sub ?? "", name).not.toContain("NaN");
        expect(card.headline, name).not.toBe("");
      }
    });

    it(`${name}: has no detail`, () => {
      expect(view().detail).toBeUndefined();
    });

    it(`${name}: is registered under host/${name}`, () => {
      expect(METRIC_VIEWS[`host/${name}`]).toBe(view);
    });
  }
});
