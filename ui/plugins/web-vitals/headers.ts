// The security header checks the headers metric reports, and which fail.
//
// Rationale: the metric emits one 0/1 sample per applicable check, so
// "failing" names exactly the checks whose sample is 0, instead of leaving
// the operator to guess from a score. A check that does not apply (hsts on
// plain http) has no sample and is never listed. Each check is shown by the
// label its sample declares (the header it checks), falling back to the name
// for a metric that declares none. Kept apart from views.ts so the check list
// has one definition.

import type { MetricStatus } from "../../src/api";
import { sampleLabel } from "../../src/lib/metrics";

/// Every check's sample name, in the order the metric lists them.
export const CHECKS = ["hsts", "csp", "nosniff", "referrer_policy", "frame_options", "secure_cookies"];

/// The checks whose sample is 0, in CHECKS order. A check with no sample
/// did not apply and is never listed. Used by the target page's headers
/// card and detail (views.ts).
export function failingChecks(m: MetricStatus): string[] {
  return CHECKS.filter((c) => m.samples[c] === 0);
}

/// The label `m` declares for the check `name` (its header, e.g.
/// "Strict-Transport-Security"), or `name` itself when none is declared:
/// the shared `sampleLabel` lookup over this one metric.
export function checkLabel(m: MetricStatus, name: string): string {
  return sampleLabel(name, [m]);
}
