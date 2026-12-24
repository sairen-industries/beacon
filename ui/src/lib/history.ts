// Paging for a metric's probe history: "Load older" cursors and merges.
//
// Rationale: history rows carry whole-second times, and several probes can
// complete in one second. A cursor at the oldest row's own second would
// skip that second's rows the page boundary cut off, because the API's
// `before` is strictly older. So the cursor is one second later: the next
// page re-includes the oldest second, and the merge drops the rows already
// held. Rows have no id in the API, so a repeat is a row equal on every
// field, and equal rows are counted so two identical probes stay two.
// Pure functions here, the button in ../targets.ts, so the boundary case
// has a unit test.
//
// History also reads as a story: a host probed every 10 s writes hundreds
// of identical rows an hour, and a change hides among them. So consecutive
// rows whose shown text is identical fold into one run, and a run's text
// is exactly what a row shows (outcome, status, latency, reason and
// samples), so a run never hides a difference a person could read. The
// exception is a failure (down, not measured, skipped): its latency is
// noise, so a run of identical failures folds whatever its latency or
// samples, and a change of outcome, status or reason still starts a row.
// Folding
// runs over every loaded row, so a run a page boundary split joins once
// the older page arrives.

import type { HistoryEntry, SampleView } from "../api";
import { formatByName, formatOutcome, formatSampleValue } from "./format";
import { localClock, localDate, sameLocalDay } from "./time";

/// Rows per history page, as `api.history` asks for them.
export const PAGE = 100;

/// The `before` cursor for the page older than `rows`: the oldest row's
/// time plus one second, as an ISO string, or `null` with no rows (or no
/// readable times) to page from.
export function olderCursor(rows: HistoryEntry[]): string | null {
  let oldest = Infinity;
  for (const r of rows) {
    const ms = Date.parse(r.at);
    if (Number.isFinite(ms) && ms < oldest) oldest = ms;
  }
  return Number.isFinite(oldest) ? new Date(oldest + 1000).toISOString() : null;
}

/// A row's identity for de-duplication: every field, with the samples as
/// JSON sorted by name so key order cannot make one row look like two.
function rowKey(r: HistoryEntry): string {
  const samples = Object.keys(r.samples)
    .sort()
    .map((k) => [k, r.samples[k]]);
  return JSON.stringify([r.at, r.outcome, r.status, r.reason, r.latency_ms, samples]);
}

/// `held` followed by the rows of `page` that `held` does not already
/// contain, and how many were added. Equal rows are counted, not merged:
/// two identical probes in one second are two probes, so a page drops only
/// as many copies of a row as `held` already has.
export function mergeOlder(
  held: HistoryEntry[],
  page: HistoryEntry[],
): { rows: HistoryEntry[]; added: number } {
  const heldCount = new Map<string, number>();
  for (const r of held) {
    const k = rowKey(r);
    heldCount.set(k, (heldCount.get(k) ?? 0) + 1);
  }
  const fresh = page.filter((r) => {
    const k = rowKey(r);
    const n = heldCount.get(k) ?? 0;
    if (n === 0) return true;
    heldCount.set(k, n - 1);
    return false;
  });
  return { rows: [...held, ...fresh], added: fresh.length };
}

/// Whether a page this long may have older rows behind it: only a full
/// page does.
export function hasMore(pageLength: number): boolean {
  return pageLength === PAGE;
}

/// A row's samples as "Label value" pairs: the declared ones first, in
/// declared order, each in its declared unit; then any sample the metric
/// no longer declares (a row stored by an older version), by raw name in
/// name order; "-" when there are none. Joined with " · ".
export function samplesText(samples: Record<string, number>, declared: SampleView[]): string {
  const parts: string[] = [];
  for (const s of declared) {
    if (samples[s.name] !== undefined) parts.push(`${s.label} ${formatByName(samples[s.name], s.name, declared)}`);
  }
  const known = new Set(declared.map((s) => s.name));
  for (const name of Object.keys(samples).sort()) {
    if (!known.has(name)) parts.push(`${name} ${formatSampleValue(samples[name])}`);
  }
  return parts.length === 0 ? "-" : parts.join(" · ");
}

/// A run of consecutive rows (newest first, as the API returns them) whose
/// shown text is identical.
export interface HistoryRun {
  rows: HistoryEntry[];
  /// The newest row's time plus the run's shown text. A "Load older" can
  /// only extend a run at its oldest end, so the key survives it.
  key: string;
}

/// Whether `outcome` is a probe that measured nothing good: down, not
/// measured or skipped. The latency of a refused connection or a timeout is
/// noise, so such rows fold on outcome, status and reason alone.
export function isFailure(outcome: string): boolean {
  return outcome === "down" || outcome === "unmeasured" || outcome === "skipped";
}

/// What a row shows, as one string. A success (up or degraded): outcome,
/// status and latency, reason, and samples; the raw status is included too,
/// so two rows that print alike but differ in status (0 and none) never
/// fold. A failure: outcome, status and reason only.
function shownText(r: HistoryEntry, declared: SampleView[]): string {
  if (isFailure(r.outcome)) return JSON.stringify([r.outcome, r.status, r.reason]);
  return JSON.stringify([r.outcome, r.status, formatOutcome(r), r.reason, samplesText(r.samples, declared)]);
}

/// Folds consecutive rows that show the same text: for a success its
/// outcome, status, reason, latency text and samplesText; for a failure its
/// outcome, status and reason. Every row is in exactly one run, in order.
export function foldHistory(rows: HistoryEntry[], declared: SampleView[]): HistoryRun[] {
  const runs: HistoryRun[] = [];
  let text: string | null = null;
  for (const r of rows) {
    const shown = shownText(r, declared);
    const last = runs[runs.length - 1];
    if (last && shown === text) {
      last.rows.push(r);
    } else {
      runs.push({ rows: [r], key: `${r.at} ${shown}` });
      text = shown;
    }
  }
  return runs;
}

/// A run's span in local time without seconds, oldest first:
/// "00:35–00:42", or with each end's date when the run spans days,
/// "23 Sept 23:50–24 Sept 00:10" (a year added to an end not in `now`'s
/// year). Built on time.ts, so it reads like every other local time.
export function runSpan(run: HistoryRun, now: Date = new Date()): string {
  const oldest = new Date(run.rows[run.rows.length - 1].at);
  const newest = new Date(run.rows[0].at);
  if (sameLocalDay(oldest, newest)) return `${localClock(oldest)}–${localClock(newest)}`;
  return `${localDate(oldest, now)} ${localClock(oldest)}–${localDate(newest, now)} ${localClock(newest)}`;
}

/// `page` (the newest rows, as a refresh reads them) followed by the rows
/// of `held` that `page` does not contain. Equal rows are counted, as in
/// `mergeOlder`. `overlap` is true when `held` is empty or at least one
/// page row was already held: otherwise more than a page of probes landed
/// since the last read, rows between are missing, and the caller must load
/// the history afresh.
export function mergeNewer(
  held: HistoryEntry[],
  page: HistoryEntry[],
): { rows: HistoryEntry[]; overlap: boolean } {
  const pageCount = new Map<string, number>();
  for (const r of page) {
    const k = rowKey(r);
    pageCount.set(k, (pageCount.get(k) ?? 0) + 1);
  }
  let overlap = held.length === 0;
  const rest = held.filter((r) => {
    const k = rowKey(r);
    const n = pageCount.get(k) ?? 0;
    if (n === 0) return true;
    pageCount.set(k, n - 1);
    overlap = true;
    return false;
  });
  return { rows: [...page, ...rest], overlap };
}

/// The keys of the runs in `after` that hold the oldest row of each run of
/// `before` named in `open`. A run's key is its newest row's, so a probe
/// joining it at the newest end renames it; the oldest row does not move,
/// so an open run stays open. A run no longer found is dropped.
export function rekeyOpen(open: Set<string>, before: HistoryRun[], after: HistoryRun[]): Set<string> {
  const next = new Set<string>();
  for (const run of before) {
    if (!open.has(run.key)) continue;
    const oldest = rowKey(run.rows[run.rows.length - 1]);
    const found = after.find((a) => a.rows.some((r) => rowKey(r) === oldest));
    if (found) next.add(found.key);
  }
  return next;
}
