// What an incident's cause reads as on the home page, and the answer the
// GUI posts to a clean stop's "Planned?".
//
// Rationale: the cause verifier's category is advice about an outage, read
// by a person deciding what to do, so its wording lives here as pure
// functions with tests and home.ts only draws it. The label is what a
// person scans; the evidence lines, the other targets down with it, the
// change events and who answered sit behind a Details disclosure. Only a
// finished, unanswered clean stop asks "Planned?": a crash, a diagnosis
// still being made, or one already answered never offers the buttons (the
// API refuses those answers anyway). A category this GUI does not know
// reads "Cause unknown", never one it does. BEACON has one shared token,
// so the GUI names itself as who answered.
//
// One unknown has a remedy the GUI can point at: the target declared
// nothing behind it, so nothing was checked. The verifier says so in an
// evidence line, and `causeLine` turns that line into a hint with a link
// to the target's edit form, where the scope is set. It is matched as
// text (`NO_SCOPE_EVIDENCE`), so no API field is needed; a Rust test pins
// the words. The hint is in the past tense because the evidence is
// stored: an old incident keeps it after the scope is set.

import type { AnswerInput, IncidentCauseView, IncidentView, TargetStatus } from "../api";
import { worstKind } from "./status";
import { localWhen } from "./time";

/// An answer to "Planned?", as `/api/incidents/answer` takes it.
export type Answer = "planned" | "not_planned";

/// Who answered, as the GUI tells the API.
const ANSWERED_BY = "BEACON GUI";

/// The opening words of the evidence line for a target that named nothing
/// behind it, as `classify` writes them (crates/core/src/cause.rs).
export const NO_SCOPE_EVIDENCE = "scope: the target names nothing behind it";

/// One line telling the operator what to do, with a link.
export interface CauseHint {
  text: string;
  link: string;
  href: string;
}

/// One incident's cause as a row draws it.
export interface CauseLine {
  label: string; // causeLabel: "Crash", "Unconfirmed clean stop", "Checking…"
  evidence: string[]; // the verifier's lines as given, then "Also down: A, B"
  changes: string[]; // "today 09:45 · proxmox: CT 105 shut down by root@pam", oldest first
  answered: string | null; // "Marked planned by ops, mobile (today 10:05)"
  ask: Record<Answer, AnswerInput> | null; // the two bodies to post, or null when nothing is asked
  hint: CauseHint | null; // what to do about a cause nothing could be checked for, or null
}

/// The words for a cause: one of seven, "Checking…" while pending.
export function causeLabel(c: IncidentCauseView): string {
  if (c.pending) return "Checking…";
  switch (c.cause) {
    case "crash":
      return "Crash";
    case "clean_stop":
      if (c.answer?.answer === "planned") return "Clean stop, planned";
      if (c.answer?.answer === "not_planned") return "Clean stop, not planned";
      return "Unconfirmed clean stop";
    case "planned":
      return "Planned";
    default:
      return "Cause unknown";
  }
}

/// The answer to `i`'s "Planned?", naming the incident the way the alert's
/// `incident` object does.
export function answerBody(i: IncidentView, answer: Answer): AnswerInput {
  return {
    target_id: i.target,
    plugin: i.plugin,
    metric: i.metric,
    started_at: i.started_at,
    answer,
    answered_by: ANSWERED_BY,
  };
}

/// "planned" or "not planned"; anything else as given.
function answerWords(answer: string): string {
  return answer === "not_planned" ? "not planned" : answer;
}

/// `i`'s cause as its row draws it, or null when it has no diagnosis.
export function causeLine(i: IncidentView, now: number, locale?: string): CauseLine | null {
  const c = i.cause;
  if (c === null) return null;
  const at = new Date(now);
  const evidence = [...c.evidence];
  if (c.also_down.length > 0) evidence.push(`Also down: ${c.also_down.join(", ")}`);
  const asks = !c.pending && c.cause === "clean_stop" && c.answer === null;
  const unscoped = !c.pending && c.cause === "unknown" && c.evidence.some((line) => line.startsWith(NO_SCOPE_EVIDENCE));
  return {
    label: causeLabel(c),
    evidence,
    changes: c.changes.map((e) => `${localWhen(e.at, at, locale)} · ${e.source}: ${e.summary}`),
    answered:
      c.answer === null
        ? null
        : `Marked ${answerWords(c.answer.answer)} by ${c.answer.by} (${localWhen(c.answer.at, at, locale)})`,
    ask: asks ? { planned: answerBody(i, "planned"), not_planned: answerBody(i, "not_planned") } : null,
    hint: unscoped
      ? {
          text: `Nothing was checked: ${i.target} did not say what stands behind it. `,
          link: "Set that under Advanced on its edit form",
          href: `#/targets/${encodeURIComponent(i.target)}/edit`,
        }
      : null,
  };
}

/// The "Also down: …" correlation line from a CauseLine, if any.
export function alsoDownText(c: CauseLine): string | null {
  return c.evidence.find((line) => line.startsWith("Also down: ")) ?? null;
}

/// Format correlated `also_down` target names against the live `/api/status`
/// list so already-recovered targets are clearly distinguished from still-down
/// ones. Falls back to "Also down: ..." when `liveTargets` is absent or does
/// not contain a target.
export function alsoDownBadge(
  names: string[],
  liveTargets?: TargetStatus[] | null,
): { text: string; recovered: boolean } | null {
  if (names.length === 0) return null;
  if (!liveTargets || liveTargets.length === 0) {
    return { text: `Also down: ${names.join(", ")}`, recovered: false };
  }
  const byName = new Map(liveTargets.map((t) => [t.name, worstKind(t)]));
  const active: string[] = [];
  const recovered: string[] = [];
  for (const name of names) {
    const kind = byName.get(name);
    if (kind === "up" || kind === "degraded") recovered.push(name);
    else active.push(name);
  }
  if (active.length === 0) {
    return { text: `Also affected: ${recovered.join(", ")} (recovered)`, recovered: true };
  }
  if (recovered.length === 0) {
    return { text: `Also down: ${active.join(", ")}`, recovered: false };
  }
  return {
    text: `Also down: ${active.join(", ")} · recovered: ${recovered.join(", ")}`,
    recovered: false,
  };
}

/// The first actionable evidence line to preview directly on a card or row
/// (skipping "Also down:" which gets its own tag and NO_SCOPE_EVIDENCE which
/// already renders as a dedicated hint).
export function primaryEvidence(c: CauseLine): string | null {
  return (
    c.evidence.find((line) => !line.startsWith("Also down: ") && !line.startsWith(NO_SCOPE_EVIDENCE)) ?? null
  );
}
