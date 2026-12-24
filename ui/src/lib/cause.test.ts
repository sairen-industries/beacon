import { describe, expect, it } from "vitest";
import type { IncidentCauseView, IncidentView, TargetStatus } from "../api";
import { alsoDownBadge, answerBody, causeLabel, causeLine, NO_SCOPE_EVIDENCE } from "./cause";

// Times are built in the machine's local zone and handed over as the API
// reports them (RFC 3339, UTC), and the locale is passed explicitly, so
// every expectation reads the same in any time zone.
const at = (day: number, hour: number, minute = 0): Date => new Date(2026, 8, day, hour, minute);
const iso = (d: Date): string => d.toISOString();
const NOW = at(25, 12, 0).getTime();

/// A full `IncidentCauseView`: a finished, unanswered clean stop by default.
function cause(overrides: Partial<IncidentCauseView> = {}): IncidentCauseView {
  return {
    cause: "clean_stop",
    pending: false,
    evidence: ["proxmox: CT 105 was shut down by root@pam", "proxmox: CT 105 is stopped"],
    changes: [
      {
        at: iso(at(25, 9, 45)),
        source: "proxmox",
        action: "shutdown",
        actor: "root@pam",
        summary: "CT 105 shut down by root@pam",
      },
    ],
    also_down: [],
    answer: null,
    ...overrides,
  };
}

/// A full `IncidentView` on app02's uptime, with `c` as its cause.
function incident(c: IncidentCauseView | null): IncidentView {
  return {
    kind: "incident",
    target: "app02",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: "2026-09-25T08:46:00Z",
    ended_at: null,
    worst: "down",
    reason: "connection refused",
    cause: c,
  };
}

describe("causeLabel", () => {
  it("every_cause_has_its_label", () => {
    const planned = { answer: "planned", by: "ops, mobile", at: iso(at(25, 10, 0)) };
    const notPlanned = { ...planned, answer: "not_planned" };
    expect(causeLabel(cause({ cause: "crash" }))).toBe("Crash");
    expect(causeLabel(cause({ answer: planned }))).toBe("Clean stop, planned");
    expect(causeLabel(cause({ answer: notPlanned }))).toBe("Clean stop, not planned");
    expect(causeLabel(cause())).toBe("Unconfirmed clean stop");
    expect(causeLabel(cause({ cause: "planned" }))).toBe("Planned");
    expect(causeLabel(cause({ cause: "unknown" }))).toBe("Cause unknown");
    expect(causeLabel(cause({ cause: "unknown", pending: true }))).toBe("Checking…");
  });

  it("a_category_the_gui_does_not_know_reads_as_cause_unknown", () => {
    // Never guessed into one it knows: a newer daemon's category is still
    // only "unknown" to this GUI.
    expect(causeLabel(cause({ cause: "something_new" }))).toBe("Cause unknown");
  });
});

describe("answerBody", () => {
  it("names_the_incident_the_way_the_alert_does_and_the_gui_as_who_answered", () => {
    const i = incident(cause());
    expect(answerBody(i, "planned")).toEqual({
      target_id: "app02",
      plugin: "web-vitals",
      metric: "uptime",
      started_at: "2026-09-25T08:46:00Z",
      answer: "planned",
      answered_by: "BEACON GUI",
    });
    expect(answerBody(i, "not_planned").answer).toBe("not_planned");
  });
});

describe("causeLine", () => {
  it("an_incident_without_a_diagnosis_has_no_cause_line", () => {
    expect(causeLine(incident(null), NOW, "en-GB")).toBeNull();
  });

  it("only_a_finished_unanswered_clean_stop_asks", () => {
    const asks = (c: IncidentCauseView): boolean => causeLine(incident(c), NOW, "en-GB")?.ask != null;
    const answer = { answer: "planned", by: "BEACON GUI", at: iso(at(25, 10, 0)) };
    expect(asks(cause())).toBe(true);
    expect(asks(cause({ answer }))).toBe(false);
    expect(asks(cause({ cause: "crash" }))).toBe(false);
    expect(asks(cause({ cause: "planned" }))).toBe(false);
    expect(asks(cause({ cause: "unknown" }))).toBe(false);
    // A diagnosis still being made is never asked about, whatever it says.
    expect(asks(cause({ pending: true }))).toBe(false);

    const line = causeLine(incident(cause()), NOW, "en-GB");
    expect(line?.ask?.planned).toEqual(answerBody(incident(cause()), "planned"));
    expect(line?.ask?.not_planned).toEqual(answerBody(incident(cause()), "not_planned"));
  });

  it("the_details_are_the_evidence_the_others_down_the_changes_and_the_answer", () => {
    const line = causeLine(
      incident(
        cause({
          also_down: ["home-automation", "automation-agent"],
          answer: { answer: "not_planned", by: "ops, mobile", at: iso(at(25, 10, 5)) },
        }),
      ),
      NOW,
      "en-GB",
    );
    expect(line).toEqual({
      label: "Clean stop, not planned",
      evidence: [
        "proxmox: CT 105 was shut down by root@pam",
        "proxmox: CT 105 is stopped",
        "Also down: home-automation, automation-agent",
      ],
      changes: ["today 09:45 · proxmox: CT 105 shut down by root@pam"],
      answered: "Marked not planned by ops, mobile (today 10:05)",
      ask: null,
      hint: null,
    });
  });

  it("a_pending_diagnosis_shows_nothing_but_its_label", () => {
    const line = causeLine(incident(cause({ cause: "unknown", pending: true, evidence: [], changes: [] })), NOW, "en-GB");
    expect(line).toEqual({ label: "Checking…", evidence: [], changes: [], answered: null, ask: null, hint: null });
  });
});

/// The evidence line of a target that named nothing behind it, whole, as
/// `classify` writes it (crates/core/src/cause.rs, pinned there by
/// `an_unscoped_targets_evidence_opens_with_the_words_the_gui_matches`).
const NO_SCOPE_LINE =
  "scope: the target names nothing behind it, so nothing could be checked for the incident that began at 2026-09-25 08:46:00 UTC";

describe("the hint on a cause nothing could be checked for", () => {
  it("an_unknown_cause_with_no_scope_hints_at_the_form", () => {
    expect(NO_SCOPE_LINE.startsWith(NO_SCOPE_EVIDENCE)).toBe(true);
    const unscoped = cause({ cause: "unknown", evidence: [NO_SCOPE_LINE], changes: [] });
    expect(causeLine(incident(unscoped), NOW, "en-GB")?.hint).toEqual({
      text: "Nothing was checked: app02 did not say what stands behind it. ",
      link: "Set that under Advanced on its edit form",
      href: "#/targets/app02/edit",
    });
    // The link is to the target by name, encoded as the router reads it.
    const named = { ...incident(unscoped), target: "front door/cam" };
    const hint = causeLine(named, NOW, "en-GB")?.hint;
    expect(hint?.href).toBe("#/targets/front%20door%2Fcam/edit");
    expect(hint?.text).toBe("Nothing was checked: front door/cam did not say what stands behind it. ");
    // The evidence line itself stays where it was, behind Details.
    expect(causeLine(incident(unscoped), NOW, "en-GB")?.evidence).toEqual([NO_SCOPE_LINE]);
  });

  it("no_hint_while_pending_for_another_cause_or_for_missing_evidence", () => {
    const hint = (c: IncidentCauseView) => causeLine(incident(c), NOW, "en-GB")?.hint;
    // Still being diagnosed: nothing is known yet.
    expect(hint(cause({ cause: "unknown", pending: true, evidence: [NO_SCOPE_LINE] }))).toBeNull();
    // A cause that was found needs no remedy.
    expect(hint(cause({ cause: "crash", evidence: [NO_SCOPE_LINE] }))).toBeNull();
    // A scope that was declared but could not be read is fixed in
    // beacon.toml and the environment, not in the form.
    expect(
      hint(cause({ cause: "unknown", evidence: ["proxmox:pve1/ct/101: no evidence source covers it"], changes: [] })),
    ).toBeNull();
    expect(hint(cause({ cause: "unknown", evidence: [], changes: [] }))).toBeNull();
  });
});

describe("alsoDownBadge", () => {
  const targetWith = (name: string, state: string): TargetStatus => ({
    name,
    address: `https://${name}.example.com`,
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
    metrics: [
      {
        plugin: "web-vitals",
        metric: "uptime",
        state,
        since: null,
        last_probe_at: null,
        last_outcome: state,
        last_latency_ms: null,
        samples: {},
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [],
      },
    ],
  });

  it("distinguishes active vs recovered correlated targets against live status", () => {
    expect(alsoDownBadge([], [])).toBeNull();
    // Fallback when status map is absent or doesn't contain the target.
    expect(alsoDownBadge(["home-automation"], null)).toEqual({
      text: "Also down: home-automation",
      recovered: false,
    });
    expect(alsoDownBadge(["home-automation"], [targetWith("other", "up")])).toEqual({
      text: "Also down: home-automation",
      recovered: false,
    });
    // Still down: active emphasis.
    expect(alsoDownBadge(["home-automation"], [targetWith("home-automation", "down")])).toEqual({
      text: "Also down: home-automation",
      recovered: false,
    });
    // All recovered: muted recovered pill.
    expect(alsoDownBadge(["home-automation"], [targetWith("home-automation", "up")])).toEqual({
      text: "Also affected: home-automation (recovered)",
      recovered: true,
    });
    // Mixed: shows both active and recovered clearly.
    expect(
      alsoDownBadge(["home-automation", "media-app"], [
        targetWith("home-automation", "up"),
        targetWith("media-app", "down"),
      ]),
    ).toEqual({
      text: "Also down: media-app · recovered: home-automation",
      recovered: false,
    });
  });
});
