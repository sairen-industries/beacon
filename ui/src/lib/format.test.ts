import { describe, expect, it } from "vitest";
import type { SampleView } from "../api";
import { formatByName, formatOutcome, formatSampleValue, formatValue, uptimeText } from "./format";

describe("formatSampleValue", () => {
  it("prints integers bare and others to one decimal", () => {
    expect(formatSampleValue(42)).toBe("42");
    expect(formatSampleValue(3.14159)).toBe("3.1");
  });
});

describe("formatOutcome", () => {
  const base = { at: "2026-09-24T00:00:00Z", outcome: "up", status: 200, reason: null, latency_ms: 120, samples: {} };
  it("joins outcome, status and latency", () => {
    expect(formatOutcome(base)).toBe("up - status 200 - 120 ms");
  });
  it("hides the placeholder status 0 and a missing latency", () => {
    expect(formatOutcome({ ...base, status: 0, latency_ms: null })).toBe("up");
  });
});

describe("formatValue", () => {
  it("reads ms as whole ms, and from 1000 ms as seconds to one decimal", () => {
    expect(formatValue(120.4, "ms")).toBe("120 ms");
    expect(formatValue(12.6, "ms")).toBe("13 ms");
    expect(formatValue(999, "ms")).toBe("999 ms");
    expect(formatValue(1000, "ms")).toBe("1.0 s");
    expect(formatValue(1234, "ms")).toBe("1.2 s");
  });
  it("reads seconds as a compact duration of its two largest parts", () => {
    expect(formatValue(45, "seconds")).toBe("45s");
    expect(formatValue(90, "seconds")).toBe("1m 30s");
    expect(formatValue(3600, "seconds")).toBe("1h");
    expect(formatValue(2 * 3600 + 14 * 60 + 9, "seconds")).toBe("2h 14m");
    expect(formatValue(3 * 86_400 + 4 * 3600 + 59 * 60, "seconds")).toBe("3d 4h");
    expect(formatValue(0, "seconds")).toBe("0s");
  });
  it("reads hours as the same duration", () => {
    expect(formatValue(3.67, "hours")).toBe("3h 40m");
    expect(formatValue(30.5, "hours")).toBe("1d 6h");
    expect(formatValue(0.25, "hours")).toBe("15m");
  });
  it("reads a duration as its two largest non-zero parts, past a zero part between them", () => {
    expect(formatValue(86_700, "seconds")).toBe("1d 5m");
    expect(formatValue(3630, "seconds")).toBe("1h 30s");
    expect(formatValue(86_430, "seconds")).toBe("1d 30s");
    expect(formatValue(86_400 + 5 * 60 + 30, "seconds")).toBe("1d 5m");
    expect(formatValue(86_400, "seconds")).toBe("1d");
    expect(formatValue(24.25, "hours")).toBe("1d 15m");
  });
  it("reads bytes in binary units, one decimal from KiB up", () => {
    expect(formatValue(512, "bytes")).toBe("512 B");
    expect(formatValue(1023, "bytes")).toBe("1023 B");
    expect(formatValue(1024, "bytes")).toBe("1.0 KiB");
    expect(formatValue(1.5 * 1024 ** 2, "bytes")).toBe("1.5 MiB");
    expect(formatValue(1.2 * 1024 ** 3, "bytes")).toBe("1.2 GiB");
    expect(formatValue(2 * 1024 ** 4, "bytes")).toBe("2.0 TiB");
  });
  it("reads a percent whole from 10 and to one decimal below", () => {
    expect(formatValue(54.4, "percent")).toBe("54%");
    expect(formatValue(2.5, "percent")).toBe("2.5%");
    expect(formatValue(0, "percent")).toBe("0.0%");
    expect(formatValue(100, "percent")).toBe("100%");
  });
  it("reads a rate per second to one decimal", () => {
    expect(formatValue(3.44, "per_second")).toBe("3.4/s");
    expect(formatValue(12, "per_second")).toBe("12.0/s");
  });
  it("reads days as a rounded count of days", () => {
    expect(formatValue(1, "days")).toBe("1 day");
    expect(formatValue(31.2, "days")).toBe("31 days");
    expect(formatValue(0, "days")).toBe("0 days");
  });
  it("reads a count as a whole number with thousands separators", () => {
    expect(formatValue(4, "count")).toBe("4");
    expect(formatValue(1204, "count")).toBe("1,204");
    expect(formatValue(1234567.4, "count")).toBe("1,234,567");
  });
  it("reads a check as pass or fail, and anything else as its number", () => {
    expect(formatValue(1, "check")).toBe("pass");
    expect(formatValue(0, "check")).toBe("fail");
    expect(formatValue(0.5, "check")).toBe("0.5");
  });
  it("boundaries_round_into_the_next_unit", () => {
    // Review Focus 2: a value that rounds up to the next unit's first step
    // reads in that unit, never "1024 B", "1000 ms", "10.0%" or "60s".
    expect(formatValue(1023.96, "bytes")).toBe("1.0 KiB");
    expect(formatValue(1024 ** 2 - 1, "bytes")).toBe("1.0 MiB");
    expect(formatValue(999.6, "ms")).toBe("1.0 s");
    expect(formatValue(9.96, "percent")).toBe("10%");
    expect(formatValue(59.6, "seconds")).toBe("1m");
    expect(formatValue(3599.6, "seconds")).toBe("1h");
  });
  it("non_finite_is_a_dash", () => {
    for (const unit of ["ms", "seconds", "hours", "bytes", "percent", "per_second", "days", "count", "check"] as const) {
      expect(formatValue(Number.NaN, unit), unit).toBe("-");
      expect(formatValue(Number.POSITIVE_INFINITY, unit), unit).toBe("-");
      expect(formatValue(Number.NEGATIVE_INFINITY, unit), unit).toBe("-");
    }
  });
});

describe("formatByName", () => {
  const declared: SampleView[] = [
    { name: "free_bytes", unit: "bytes", label: "Disk free" },
    { name: "used_pct", unit: "percent", label: "Disk used" },
  ];
  it("formats a declared sample by its declared unit", () => {
    expect(formatByName(1.2 * 1024 ** 3, "free_bytes", declared)).toBe("1.2 GiB");
    expect(formatByName(82.1, "used_pct", declared)).toBe("82%");
  });
  it("falls back to formatSampleValue for a sample the metric does not declare", () => {
    expect(formatByName(3.14159, "legacy_ms", declared)).toBe("3.1");
    expect(formatByName(42, "legacy_ms", [])).toBe("42");
  });
});

describe("uptimeText", () => {
  it("shows the empty text for null, never 0%", () => {
    expect(uptimeText(null, "–")).toBe("–");
    expect(uptimeText(null, "no data")).toBe("no data");
  });
  it("shows 100% only for exactly 100 and never rounds up to it", () => {
    expect(uptimeText(100, "–")).toBe("100%");
    expect(uptimeText(99.96, "–")).toBe("99.9%");
    expect(uptimeText(50, "–")).toBe("50.0%");
    expect(uptimeText(0, "–")).toBe("0.0%");
  });
});
