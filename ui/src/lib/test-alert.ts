// The "Send test alert" result list.
//
// Rationale: one line per channel, named by kind and host so two webhooks
// can be told apart, and an empty list said out loud: "nothing happened"
// must not look like "everything passed". Pure here, the DOM in
// ../settings.ts.

import type { TestResult } from "../api";

/// One line per channel, `ok` for the tick or cross:
/// `"email (smtp.example.com): sent"`, `"webhook (hooks.example.com): failed:
/// <error>"`. No channel at all is one failing line, since no alert went
/// anywhere.
export function testResultLines(results: TestResult[]): { ok: boolean; text: string }[] {
  if (results.length === 0) return [{ ok: false, text: "No channels are configured." }];
  return results.map((r) => {
    const name = r.host ? `${r.kind} (${r.host})` : r.kind;
    if (r.ok) return { ok: true, text: `${name}: sent` };
    return { ok: false, text: r.error ? `${name}: failed: ${r.error}` : `${name}: failed` };
  });
}
