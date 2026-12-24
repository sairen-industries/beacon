// Silences as the dashboard shows and submits them.
//
// Rationale (row 5.4): a planned deploy should not page anyone, so the
// operator silences a target, or all of them, from the dashboard. The API
// speaks UTC; everything shown here is the browser's local time, and a time
// on another day says which day, so "until 02:00" is never read as tonight
// when it means tomorrow. Pure here, the DOM in ../silence-controls.ts and
// ../home.ts, so the wording has unit tests.

import type { SilenceInput, SilenceView } from "../api";
import { localClock, localDate, sameLocalDay } from "./time";

/// The Silence menu's fixed lengths, as `duration` strings the API parses.
export const PRESETS: string[] = ["30m", "1h", "2h", "4h"];

/// A menu choice: a preset length from now, or a custom window.
export type SilenceChoice = { preset: string } | { start: Date; end: Date; reason: string };

/// The `POST /api/silences` body for `target` (`null` for every target).
/// A preset is a duration from now; a custom window is two UTC instants,
/// with its reason when one is given. A `null` target is left out, which
/// the API reads as every target.
export function silenceBody(target: string | null, choice: SilenceChoice): SilenceInput {
  const body: SilenceInput = target === null ? {} : { target };
  if ("preset" in choice) return { ...body, duration: choice.preset };
  body.starts_at = choice.start.toISOString();
  body.ends_at = choice.end.toISOString();
  const reason = choice.reason.trim();
  if (reason !== "") body.reason = reason;
  return body;
}

/// The one of `silences` that ends last, or `null` for none.
function endsLast(silences: SilenceView[]): SilenceView | null {
  let last: SilenceView | null = null;
  for (const s of silences) {
    if (last === null || Date.parse(s.ends_at) > Date.parse(last.ends_at)) last = s;
  }
  return last;
}

/// The active silence covering `target`, its own or one on every target,
/// that ends last; `null` when none does.
export function silenceFor(target: string, silences: SilenceView[]): SilenceView | null {
  return endsLast(
    silences.filter((s) => s.status === "active" && (s.target === null || s.target === target)),
  );
}

/// Whether a failed End or Cancel, answered with HTTP `status`, means the
/// silence is already gone. The API answers 404 for a silence that has
/// ended (it lapsed between polls, or another tab ended it) or never
/// existed; either way there is nothing left to end, so the dashboard
/// refreshes the list and reports nothing.
export function alreadyEnded(status: number): boolean {
  return status === 404;
}

/// The active silence on every target that ends last; `null` when none.
export function globalSilence(silences: SilenceView[]): SilenceView | null {
  return endsLast(silences.filter((s) => s.status === "active" && s.target === null));
}

/// A local time, with its date when that is not `today`. Silences keep
/// their own wording: "until 14:30", never "until today 14:30".
function when(d: Date, today: Date, locale?: string): string {
  if (sameLocalDay(d, today)) return localClock(d, locale);
  return `${localDate(d, today, locale)} ${localClock(d, locale)}`;
}

/// A silenced target's badge: "Silenced until 14:30", with the day when it
/// does not end today.
export function badgeText(s: SilenceView, now: Date, locale?: string): string {
  return `Silenced until ${when(new Date(s.ends_at), now, locale)}`;
}

/// One line per silence for the list above the overview, in the order
/// given: "api: until 14:30 (deploy)" and End for an active one,
/// "All targets: 22:00–23:30" and Cancel for an upcoming one.
export function listLines(
  silences: SilenceView[],
  now: Date,
  locale?: string,
): { id: number; text: string; action: "End" | "Cancel" }[] {
  return silences.map((s) => {
    const name = s.target ?? "All targets";
    const start = new Date(s.starts_at);
    const end = new Date(s.ends_at);
    const reason = s.reason ? ` (${s.reason})` : "";
    if (s.status === "active") {
      return { id: s.id, text: `${name}: until ${when(end, now, locale)}${reason}`, action: "End" };
    }
    const until = sameLocalDay(start, end) ? localClock(end, locale) : when(end, now, locale);
    return {
      id: s.id,
      text: `${name}: ${when(start, now, locale)}–${until}${reason}`,
      action: "Cancel",
    };
  });
}
