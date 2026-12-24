// The home page's incident rows: what each incident or BEACON fault from
// `/api/incidents` reads as, and their order.
//
// Rationale: the incident list is text a person scans under pressure, so
// how a row reads lives here as a pure function with tests, and home.ts
// only draws it. A BEACON fault is BEACON's own failure to measure, never
// the site's (monitoring semantics): it takes the "not measured" kind and
// reads "BEACON couldn't measure …". An incident is an outage (it opens
// on Down and stays open through Degraded), so it is always drawn as down.
// Ongoing rows come first, because they are what needs attention
// now. Links go through targetHref, so a target name with spaces, `/` or
// `#` still opens its page on the incident's metric. An incident the cause
// verifier diagnosed carries its cause line, worded by lib/cause.ts. Names
// no plugin or metric.

import type { IncidentView } from "../api";
import { type CauseLine, causeLine } from "./cause";
import { targetHref } from "./deeplink";
import type { StatusKind } from "./status";
import { localWhen, timeSince } from "./time";

export interface IncidentLine {
  kind: StatusKind; // "down" for an incident, "unmeasured" for a BEACON fault
  title: string; // "api · web-vitals / uptime", or "BEACON couldn't measure api · web-vitals / tls"
  started: string; // localWhen of started_at: "today 14:02", "yesterday 09:15", "23 Sept 22:05"
  startedAt: string; // started_at as the API reports it (RFC 3339): the full date and zone, for `title`
  duration: string; // timeSince-style length, "ongoing", or "-" when a time does not parse
  reason: string | null;
  ongoing: boolean;
  href: string; // targetHref(target, { plugin, metric })
  cause: CauseLine | null; // the cause verifier's finding (lib/cause.ts); null with no diagnosis
}

/// A BEACON fault reads as not measured; an incident is an outage, so it
/// reads as down (its `worst` is always down and stays for the API's shape).
function lineKind(v: IncidentView): StatusKind {
  return v.kind === "beacon_fault" ? "unmeasured" : "down";
}

/// A start time for sorting; one that does not parse sorts last.
function startMs(v: IncidentView): number {
  const t = Date.parse(v.started_at);
  return Number.isNaN(t) ? -Infinity : t;
}

/// "ongoing" with no end; "-" when the end does not parse, like the start.
function durationText(v: IncidentView): string {
  if (v.ended_at === null) return "ongoing";
  const end = Date.parse(v.ended_at);
  return Number.isNaN(end) ? "-" : timeSince(v.started_at, end);
}

/// Ongoing first (newest start first), then ended ones newest start first.
export function incidentLines(list: IncidentView[], now: number, locale?: string): IncidentLine[] {
  const sorted = [...list].sort((a, b) => {
    const ongoing = Number(b.ended_at === null) - Number(a.ended_at === null);
    // Two starts that do not parse subtract to NaN; they tie.
    return ongoing !== 0 ? ongoing : startMs(b) - startMs(a) || 0;
  });
  return sorted.map((v) => {
    const ongoing = v.ended_at === null;
    const subject = `${v.target} · ${v.plugin} / ${v.metric}`;
    return {
      kind: lineKind(v),
      title: v.kind === "beacon_fault" ? `BEACON couldn't measure ${subject}` : subject,
      started: localWhen(v.started_at, new Date(now), locale),
      startedAt: v.started_at,
      duration: durationText(v),
      reason: v.reason,
      ongoing,
      href: targetHref(v.target, { plugin: v.plugin, metric: v.metric }),
      cause: causeLine(v, now, locale),
    };
  });
}
