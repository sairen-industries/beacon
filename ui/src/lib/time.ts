// Human-readable elapsed and local times, shared by every screen and
// metric view.
//
// Rationale: one definition keeps every elapsed-time caption in the GUI
// reading the same way -- a dashboard left open past 24h reads "1d 7h",
// never "31h" -- and one keeps every moment reading as a person says it,
// "today 14:02" or "yesterday 09:15" in the viewer's zone, never an
// RFC 3339 stamp. The incidents list, silences, signals and "BEACON fault
// since" all build on it. `now` is a parameter so a test can pin it.

/// Elapsed time since an RFC 3339 timestamp, e.g. "3m", "2h 14m", "1d 7h".
export function timeSince(iso: string | null, now: number = Date.now()): string {
  if (!iso) return "-";
  const then = Date.parse(iso);
  if (Number.isNaN(then)) return "-";
  const seconds = Math.max(0, Math.floor((now - then) / 1000));
  if (seconds < 60) return `${seconds}s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  const remMinutes = minutes % 60;
  if (hours < 24) return remMinutes > 0 ? `${hours}h ${remMinutes}m` : `${hours}h`;
  const days = Math.floor(hours / 24);
  const remHours = hours % 24;
  return remHours > 0 ? `${days}d ${remHours}h` : `${days}d`;
}

/// Whether `a` and `b` fall on the same day in the viewer's zone.
export function sameLocalDay(a: Date, b: Date): boolean {
  return a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
}

/// The local time of day, hours and minutes: "14:02" or "09:15" on a
/// 24-hour clock, "1:13 PM" on a 12-hour one. `hour: "2-digit"` alone would
/// print "01:13 PM", and `"numeric"` alone "9:15" on a 24-hour clock, so the
/// width follows the locale's own hour cycle.
export function localClock(d: Date, locale?: string): string {
  const cycle = new Intl.DateTimeFormat(locale, { hour: "numeric" }).resolvedOptions().hourCycle;
  const hour = cycle === "h11" || cycle === "h12" ? "numeric" : "2-digit";
  return d.toLocaleTimeString(locale, { hour, minute: "2-digit" });
}

/// The local date as a day and short month, "23 Sept", with the year when
/// it is not `now`'s: "31 Dec 2025".
export function localDate(d: Date, now: Date, locale?: string): string {
  const year = d.getFullYear() === now.getFullYear() ? undefined : "numeric";
  return d.toLocaleDateString(locale, { day: "numeric", month: "short", year });
}

/// "today", "yesterday", or the date, for the local day of `d`.
function localDay(d: Date, now: Date, locale?: string): string {
  if (sameLocalDay(d, now)) return "today";
  const yesterday = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1);
  if (sameLocalDay(d, yesterday)) return "yesterday";
  return localDate(d, now, locale);
}

/// A parsed time, or null when `iso` does not parse.
function parsed(iso: string): Date | null {
  const d = new Date(iso);
  return Number.isNaN(d.getTime()) ? null : d;
}

/// "today 14:02", "yesterday 09:15", or "23 Sept 22:05" (a year added when
/// not this year), in the viewer's zone; "-" for an unreadable time.
export function localWhen(iso: string, now: Date, locale?: string): string {
  const d = parsed(iso);
  if (d === null) return "-";
  return `${localDay(d, now, locale)} ${localClock(d, locale)}`;
}

/// "today 10:00–10:42"; the end repeats the day only when it differs.
/// "-" when either end is unreadable.
export function localSpan(fromIso: string, toIso: string, now: Date, locale?: string): string {
  const from = parsed(fromIso);
  const to = parsed(toIso);
  if (from === null || to === null) return "-";
  const end = sameLocalDay(from, to) ? localClock(to, locale) : localWhen(toIso, now, locale);
  return `${localWhen(fromIso, now, locale)}–${end}`;
}
