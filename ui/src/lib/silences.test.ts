import { describe, expect, it } from "vitest";
import type { SilenceView } from "../api";
import { PRESETS, alreadyEnded, badgeText, globalSilence, listLines, silenceBody, silenceFor } from "./silences";

// Every time is built in the machine's local zone and handed to the API
// helpers as UTC, as the API reports it, so each expectation reads the same
// in any time zone. The locale is passed explicitly for the same reason.
const at = (day: number, hour: number, minute = 0): Date => new Date(2026, 8, day, hour, minute);
const iso = (d: Date): string => d.toISOString();
const now = at(25, 12, 0);

function silence(
  id: number,
  target: string | null,
  start: Date,
  end: Date,
  status: "active" | "upcoming",
  reason: string | null = null,
): SilenceView {
  return { id, target, starts_at: iso(start), ends_at: iso(end), reason, status };
}

describe("PRESETS", () => {
  it("offers 30 minutes to 4 hours", () => {
    expect(PRESETS).toEqual(["30m", "1h", "2h", "4h"]);
  });
});

describe("silenceBody", () => {
  it("sends a preset as a duration from now", () => {
    expect(silenceBody("api", { preset: "1h" })).toEqual({ target: "api", duration: "1h" });
  });
  it("leaves the target out to silence every target", () => {
    expect(silenceBody(null, { preset: "30m" })).toEqual({ duration: "30m" });
  });
  it("sends a custom window as UTC instants, with its reason", () => {
    const start = at(25, 22, 0);
    const end = at(25, 23, 30);
    expect(silenceBody("api", { start, end, reason: " deploy " })).toEqual({
      target: "api",
      starts_at: start.toISOString(),
      ends_at: end.toISOString(),
      reason: "deploy",
    });
  });
  it("omits a blank reason", () => {
    const start = at(25, 22, 0);
    const end = at(25, 23, 30);
    expect(silenceBody(null, { start, end, reason: "  " })).toEqual({
      starts_at: start.toISOString(),
      ends_at: end.toISOString(),
    });
  });
});

describe("silenceFor", () => {
  const own = silence(1, "api", at(25, 11), at(25, 14, 30), "active");
  const all = silence(2, null, at(25, 11), at(25, 16), "active");
  const other = silence(3, "shop", at(25, 11), at(25, 18), "active");
  const upcoming = silence(4, "api", at(25, 13), at(25, 20), "upcoming");

  it("finds the target's own active silence", () => {
    expect(silenceFor("api", [own, other])).toEqual(own);
  });
  it("counts a silence on every target, taking whichever ends last", () => {
    expect(silenceFor("api", [own, all])).toEqual(all);
    expect(silenceFor("web", [own, all])).toEqual(all);
  });
  it("takes the target's own silence when it ends after the one on every target", () => {
    const ownLate = silence(5, "api", at(25, 11), at(25, 18), "active");
    expect(silenceFor("api", [all, ownLate])).toEqual(ownLate);
    expect(silenceFor("api", [ownLate, all])).toEqual(ownLate);
  });
  it("ignores upcoming silences and other targets' silences", () => {
    expect(silenceFor("api", [upcoming, other])).toBeNull();
  });
  it("is null with no silences", () => {
    expect(silenceFor("api", [])).toBeNull();
  });
});

describe("alreadyEnded", () => {
  it("reads a 404 as a silence that has already ended", () => {
    expect(alreadyEnded(404)).toBe(true);
  });
  it("reports every other failure", () => {
    for (const status of [0, 400, 500, 503]) expect(alreadyEnded(status)).toBe(false);
  });
});

describe("globalSilence", () => {
  it("finds the active silence on every target that ends last", () => {
    const early = silence(1, null, at(25, 11), at(25, 13), "active");
    const late = silence(2, null, at(25, 11), at(25, 15), "active");
    const own = silence(3, "api", at(25, 11), at(25, 18), "active");
    expect(globalSilence([early, own, late])).toEqual(late);
  });
  it("ignores upcoming ones and single-target ones", () => {
    const upcoming = silence(1, null, at(25, 13), at(25, 15), "upcoming");
    const own = silence(2, "api", at(25, 11), at(25, 18), "active");
    expect(globalSilence([upcoming, own])).toBeNull();
  });
});

describe("badgeText", () => {
  it("gives the local end time when it ends today", () => {
    const s = silence(1, "api", at(25, 11), at(25, 14, 30), "active");
    expect(badgeText(s, now, "en-GB")).toBe("Silenced until 14:30");
  });
  it("gives the day too when it ends on another day", () => {
    const s = silence(1, "api", at(25, 11), at(26, 2, 0), "active");
    expect(badgeText(s, now, "en-GB")).toMatch(/^Silenced until 26 Sept? 02:00$/);
  });
});

describe("listLines", () => {
  it("shows an active silence's end, its reason, and End", () => {
    const s = silence(7, "api", at(25, 11), at(25, 14, 30), "active", "deploy");
    expect(listLines([s], now, "en-GB")).toEqual([
      { id: 7, text: "api: until 14:30 (deploy)", action: "End" },
    ]);
  });
  it("shows an upcoming silence's window on every target, and Cancel", () => {
    const s = silence(8, null, at(25, 22), at(25, 23, 30), "upcoming");
    expect(listLines([s], now, "en-GB")).toEqual([
      { id: 8, text: "All targets: 22:00–23:30", action: "Cancel" },
    ]);
  });
  it("gives the day of a time that is not today", () => {
    const s = silence(9, "shop", at(26, 1), at(26, 3), "upcoming");
    expect(listLines([s], now, "en-GB").map((l) => l.text)).toEqual([
      expect.stringMatching(/^shop: 26 Sept? 01:00–03:00$/),
    ]);
  });
  it("an_upcoming_window_past_midnight_names_its_end_day", () => {
    // Positive control: silences keep their own wording (no "today"),
    // whatever local-time helper builds it.
    const s = silence(10, null, at(25, 23), at(26, 1, 30), "upcoming", "migration");
    expect(listLines([s], now, "en-GB").map((l) => l.text)).toEqual([
      expect.stringMatching(/^All targets: 23:00–26 Sept? 01:30 \(migration\)$/),
    ]);
    expect(badgeText(silence(11, "api", at(25, 11), at(24, 23, 0), "active"), now, "en-GB")).toMatch(
      /^Silenced until 24 Sept? 23:00$/,
    );
  });
  it("keeps the order it is given", () => {
    const a = silence(1, "api", at(25, 11), at(25, 13), "active");
    const b = silence(2, "shop", at(25, 13), at(25, 14), "upcoming");
    expect(listLines([a, b], now, "en-GB").map((l) => l.id)).toEqual([1, 2]);
  });
});
