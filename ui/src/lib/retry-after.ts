// A 429's `Retry-After` header, read as whole seconds and said in words.
//
// Rationale: after too many wrong tokens from one address BEACON refuses
// every token from it for a while (crates/core/src/api/backoff.rs), and says
// for how long in `Retry-After`, as whole seconds. The header can also be
// missing or an HTTP date, for example on a reverse proxy's own 429. Those
// are not converted: the dashboard then says "a minute", which is BEACON's
// longest refusal, which the wait card counts down from. Reading the header,
// wording the wait and working out the seconds left are pure, so they live
// here with unit tests; api.ts and token-prompt.ts only use them.

/// The whole seconds a `Retry-After` header asks for. Null when the header is
/// absent or is not a non-negative whole number (an HTTP date, a fraction, text).
export function retryAfterSecs(header: string | null): number | null {
  if (header === null) return null;
  const text = header.trim();
  if (!/^\d+$/.test(text)) return null;
  const secs = Number(text);
  return Number.isSafeInteger(secs) ? secs : null;
}

/// "Wait 42 seconds, then try again." / "Wait 1 second, then try again." /
/// "Wait a minute, then try again." when `secs` is null.
export function waitText(secs: number | null): string {
  if (secs === null) return "Wait a minute, then try again.";
  return `Wait ${secs} ${secs === 1 ? "second" : "seconds"}, then try again.`;
}

/// Whole seconds left until `deadlineMs` at `nowMs`, rounded up and never
/// below zero. The wait card reads the clock each time rather than counting
/// ticks, so a slowed background tab still shows the truth.
export function secsLeft(deadlineMs: number, nowMs: number): number {
  return Math.max(0, Math.ceil((deadlineMs - nowMs) / 1000));
}

/// `waitText(left)` while there is time left, "You can try again now." at zero.
export function waitLeftText(left: number): string {
  return left <= 0 ? "You can try again now." : waitText(left);
}
