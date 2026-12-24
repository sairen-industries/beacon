// The sidebar's target list, as data: every target's worst state, sorted
// by name, each with its link and whether it is the page on screen.
//
// Rationale: the sidebar is how an operator finds a target, so its order
// must hold still. Sorted worst first, a target jumped up the list on every
// state change and a click aimed at one name landed on another; sorted by
// name, case-insensitively, no state change moves a target. Overall health
// is still one glance away: each entry carries its state, and the topbar's
// icon is worstEntry (STATUS_ORDER from lib/status.ts, so a BEACON fault
// sorts below degraded, never with down; monitoring semantics). The home
// page's cards and timeline still list worst first, through worstFirst.
// Links are built by lib/deeplink.ts's targetHref, and `current` compares
// the decoded name the router hands over, so a name with spaces, `/` or `#`
// both links and highlights. Pure, with tests beside it; sidebar.ts draws it.

import type { TargetStatus } from "../api";
import { targetHref } from "./deeplink";
import { STATUS_ORDER, type StatusKind, worstKind } from "./status";

/// One target in the sidebar.
export interface SidebarEntry {
  name: string;
  href: string;
  kind: StatusKind;
  current: boolean;
}

/// Targets sorted by name only, each with its worstKind; href is
/// `#/targets/<encodeURIComponent(name)>`; `current` when `name` equals
/// `currentTarget` (decoded).
export function sidebarEntries(targets: TargetStatus[], currentTarget: string | null): SidebarEntry[] {
  return targets
    .map((t) => ({
      name: t.name,
      href: targetHref(t.name),
      kind: worstKind(t),
      current: currentTarget !== null && t.name === currentTarget,
    }))
    .sort((a, b) => byName(a.name, b.name));
}

/// A copy of `entries` sorted by STATUS_ORDER of kind, then by name.
export function worstFirst(entries: SidebarEntry[]): SidebarEntry[] {
  const rank = (k: StatusKind): number => STATUS_ORDER.indexOf(k);
  return [...entries].sort((a, b) => rank(a.kind) - rank(b.kind) || byName(a.name, b.name));
}

/// The entry in the worst state (STATUS_ORDER, then name), or null for none.
export function worstEntry(entries: SidebarEntry[]): SidebarEntry | null {
  return worstFirst(entries)[0] ?? null;
}

/// Names in reading order, with a code-point tiebreak so two names that
/// collate equal still sort the same way every time.
function byName(a: string, b: string): number {
  return a.localeCompare(b, "en") || (a < b ? -1 : a > b ? 1 : 0);
}
