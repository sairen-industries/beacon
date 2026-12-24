import { describe, expect, it } from "vitest";
import { localSpan, localWhen, timeSince } from "./time";

// localWhen and localSpan read the viewer's time zone. It is pinned to UTC
// here, before any date is built, so "today", "yesterday" and every clock
// reading below are the same on any machine. The locale is passed
// explicitly for the same reason.
process.env.TZ = "UTC";

const now = Date.parse("2026-09-24T12:00:00Z");
const ago = (s: number) => new Date(now - s * 1000).toISOString();

describe("timeSince", () => {
  it("handles missing and malformed input", () => {
    expect(timeSince(null, now)).toBe("-");
    expect(timeSince("not a date", now)).toBe("-");
  });
  it("reads seconds, minutes, hours and days", () => {
    expect(timeSince(ago(5), now)).toBe("5s");
    expect(timeSince(ago(180), now)).toBe("3m");
    expect(timeSince(ago(2 * 3600 + 14 * 60), now)).toBe("2h 14m");
    expect(timeSince(ago(3600), now)).toBe("1h");
    expect(timeSince(ago(31 * 3600), now)).toBe("1d 7h");
    expect(timeSince(ago(48 * 3600), now)).toBe("2d");
  });
  it("never goes negative for a future time", () => {
    expect(timeSince(ago(-30), now)).toBe("0s");
  });
});

/// Noon on 25 September 2026, UTC (the pinned zone).
const NOON = new Date("2026-09-25T12:00:00Z");

describe("localWhen", () => {
  it("today_yesterday_and_earlier", () => {
    expect(localWhen("2026-09-25T09:30:00Z", NOON, "en-GB")).toBe("today 09:30");
    expect(localWhen("2026-09-25T00:00:00Z", NOON, "en-GB")).toBe("today 00:00");
    expect(localWhen("2026-09-24T23:59:00Z", NOON, "en-GB")).toBe("yesterday 23:59");
    expect(localWhen("2026-09-24T09:15:00Z", NOON, "en-GB")).toBe("yesterday 09:15");
    expect(localWhen("2026-09-23T22:05:00Z", NOON, "en-GB")).toMatch(/^23 Sept? 22:05$/);
    // Another year says which.
    expect(localWhen("2025-12-31T23:59:00Z", NOON, "en-GB")).toBe("31 Dec 2025 23:59");
    // "Yesterday" on the first of a month is the last day of the one before.
    expect(localWhen("2026-08-31T20:00:00Z", new Date("2026-09-01T08:00:00Z"), "en-GB")).toBe("yesterday 20:00");
  });
  it("a_12_hour_clock_has_no_leading_zero", () => {
    // en-US reads "1:13 PM", never "01:13 PM"; a 24-hour locale keeps its
    // own two-digit hours (the en-GB cases above).
    expect(localWhen("2026-09-25T13:13:00Z", new Date("2026-09-25T14:00:00Z"), "en-US")).toBe("today 1:13 PM");
    expect(localWhen("2026-09-25T09:05:00Z", NOON, "en-US")).toBe("today 9:05 AM");
  });
  it("unreadable_is_a_dash", () => {
    expect(localWhen("garbage", NOON, "en-GB")).toBe("-");
    expect(localWhen("", NOON, "en-GB")).toBe("-");
    expect(localSpan("garbage", "2026-09-25T10:00:00Z", NOON, "en-GB")).toBe("-");
    expect(localSpan("2026-09-25T10:00:00Z", "garbage", NOON, "en-GB")).toBe("-");
  });
});

describe("localSpan", () => {
  it("a_span_repeats_the_day_only_when_it_changes", () => {
    expect(localSpan("2026-09-25T10:00:00Z", "2026-09-25T10:42:00Z", NOON, "en-GB")).toBe("today 10:00–10:42");
    expect(localSpan("2026-09-24T23:50:00Z", "2026-09-25T00:10:00Z", NOON, "en-GB")).toBe(
      "yesterday 23:50–today 00:10",
    );
    expect(localSpan("2026-09-22T08:00:00Z", "2026-09-23T09:00:00Z", NOON, "en-GB")).toMatch(
      /^22 Sept? 08:00–23 Sept? 09:00$/,
    );
    expect(localSpan("2026-09-22T08:00:00Z", "2026-09-22T09:00:00Z", NOON, "en-GB")).toMatch(/^22 Sept? 08:00–09:00$/);
  });
});
