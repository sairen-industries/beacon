// The words of the notice for BEACON's own trouble, from `/api/ready`.
//
// Rationale: `/api/status` keeps answering with each check's last saved
// state when BEACON cannot write its database, when a probe task has
// stopped, or when a configured target could not be started, so the
// dashboard would show those states as current. `/api/ready` says which of
// these is wrong. Each is BEACON's own trouble, never a target's: the words
// name BEACON as the cause, carry no state and never say "down", and the
// notice is drawn apart from every target's icon (app-notices.ts). Nothing
// is said before an answer or when BEACON is ready, and a failed read of
// `/api/ready` keeps the last answer (lib/poll.ts), so it adds nothing:
// "Can't reach BEACON" already covers it. Where each figure comes from:
// the database's state is `store`, told only after `STORE_CONFIRM` non-ok
// answers in a row (lib/poll.ts counts them), as BEACON's own watch
// (crates/core/src/store/watch.rs) waits for three failed checks so that a
// slow prune or one busy write is not announced; one ok answer ends it.
// The other troubles do not flap and show at once. Stopped probe tasks are a count only
// (`tasks.stopped`; null while a reload holds the supervisor, which is not
// a fault), since `/api/ready` needs no token and names nothing; the
// targets not running are counted by `targets_not_running` and named from
// the status list, where each reads "not running: <why>".

import type { Readiness, TargetStatus } from "../api";
import { targetHref } from "./deeplink";

/// One trouble's words. `links` are appended after `text`, comma-separated,
/// then `after`; empty when none.
export interface NoticeLine {
  text: string;
  links: { name: string; href: string }[];
  after: string;
}

/// What the status list says of a metric BEACON could not start.
const NOT_RUNNING = "not running: ";

/// Non-ok `store` answers in a row before the database paragraph shows.
export const STORE_CONFIRM = 3;

/// The paragraphs of the readiness notice, in order (database, tasks,
/// targets not running), or null when there is nothing to say: no answer
/// yet, "ready", or a store not yet `STORE_CONFIRM` answers in a row not
/// ok with nothing else wrong. `storeFailures` is that run (PollState).
export function readinessNotice(
  ready: Readiness | null,
  targets: TargetStatus[] | null,
  storeFailures: number,
): NoticeLine[] | null {
  if (ready === null || ready.status !== "not_ready") return null;
  const lines: NoticeLine[] = [];
  const plain = (text: string): NoticeLine => ({ text, links: [], after: "" });

  if (ready.store !== "ok" && storeFailures >= STORE_CONFIRM) {
    lines.push(
      plain(
        `BEACON cannot write its database (${ready.store}). Alerts are still sent, but nothing new is being ` +
          "recorded: what the dashboard shows is each check's last saved state, not what the probes see now. " +
          "This is BEACON's own problem, not any target's: check the disk and the data volume.",
      ),
    );
  }

  const stopped = ready.tasks?.stopped ?? 0;
  if (stopped === 1) {
    lines.push(
      plain(
        "1 of BEACON's probe tasks has stopped, so one check is not being watched and its last state stays " +
          "on screen. A target or settings save, or a restart of BEACON, starts it again.",
      ),
    );
  } else if (stopped > 1) {
    lines.push(
      plain(
        `${stopped} of BEACON's probe tasks have stopped, so ${stopped} checks are not being watched and ` +
          "their last states stay on screen. A target or settings save, or a restart of BEACON, starts them again.",
      ),
    );
  }

  const count = ready.targets_not_running;
  if (count > 0) {
    const one = count === 1;
    const first = one
      ? "1 configured target is not running: BEACON could not start its checks, so nothing is watching it. "
      : `${count} configured targets are not running: BEACON could not start their checks, so nothing is ` +
        "watching them. ";
    // The two answers can be a tick apart: name only what the list shows.
    const names = targets === null ? [] : notRunningTargets(targets);
    if (names.length > 0) {
      lines.push({
        text: first + (one ? "Its page says why: " : "Each one's page says why: "),
        links: names.map((name) => ({ name, href: targetHref(name) })),
        after: ".",
      });
    } else {
      lines.push(plain(first + (one ? "BEACON's log names it and says why." : "BEACON's log names them and says why.")));
    }
  }

  if (lines.length === 0) {
    // The store's failure, not yet told, is the reason it is not ready.
    if (ready.store !== "ok") return null;
    lines.push(plain("BEACON reports that it is not ready. Its log says why."));
  }
  return lines;
}

/// The targets the status list reads as not running: a metric whose
/// last_reason starts "not running: ", in list order.
export function notRunningTargets(targets: TargetStatus[]): string[] {
  return targets
    .filter((t) => t.metrics.some((m) => m.last_reason?.startsWith(NOT_RUNNING) ?? false))
    .map((t) => t.name);
}
