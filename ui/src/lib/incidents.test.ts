import { describe, expect, it } from "vitest";
import type { IncidentView } from "../api";
import { incidentLines } from "./incidents";

// Every time is built in the machine's local zone and handed to the helper
// as the API reports it (RFC 3339, UTC), so each expectation reads the same
// in any time zone. The locale is passed explicitly for the same reason.
const at = (day: number, hour: number, minute = 0): Date => new Date(2026, 8, day, hour, minute);
const iso = (d: Date): string => d.toISOString();
const NOW = at(25, 12, 0).getTime();

/// A full `IncidentView`, every field of the generated type set: a closed
/// Down on `api`'s uptime by default.
function incident(overrides: Partial<IncidentView> = {}): IncidentView {
  return {
    kind: "incident",
    target: "api",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: iso(at(25, 10, 0)),
    ended_at: iso(at(25, 10, 18)),
    worst: "down",
    reason: "connection refused",
    cause: null,
    ...overrides,
  };
}

describe("incidentLines", () => {
  it("ongoing_incidents_come_first", () => {
    const list = [
      incident({ target: "ended-new", started_at: iso(at(25, 11, 0)), ended_at: iso(at(25, 11, 30)) }),
      incident({ target: "ongoing-old", started_at: iso(at(24, 9, 0)), ended_at: null }),
      incident({ target: "ended-old", started_at: iso(at(23, 9, 0)), ended_at: iso(at(23, 10, 0)) }),
      incident({ target: "ongoing-new", started_at: iso(at(25, 8, 0)), ended_at: null }),
    ];
    const lines = incidentLines(list, NOW, "en-GB");
    expect(lines.map((l) => l.title.split(" · ")[0])).toEqual(["ongoing-new", "ongoing-old", "ended-new", "ended-old"]);
    expect(lines.map((l) => l.ongoing)).toEqual([true, true, false, false]);
    expect(lines.map((l) => l.duration).slice(0, 2)).toEqual(["ongoing", "ongoing"]);
  });

  it("an_ended_incident_shows_its_length", () => {
    const [down] = incidentLines([incident()], NOW, "en-GB");
    expect(down).toEqual({
      kind: "down",
      title: "api · web-vitals / uptime",
      started: "today 10:00",
      startedAt: iso(at(25, 10, 0)),
      duration: "18m",
      reason: "connection refused",
      ongoing: false,
      href: "#/targets/api?metric=web-vitals/uptime",
      cause: null,
    });

    // A long one, started on an earlier day, reads its date. An incident is
    // an outage, so it draws as down whatever `worst` holds.
    const [older] = incidentLines(
      [
        incident({
          metric: "lcp",
          started_at: iso(at(23, 22, 5)),
          ended_at: iso(at(24, 1, 20)),
          worst: "degraded",
          reason: null,
        }),
      ],
      NOW,
      "en-GB",
    );
    expect(older.kind).toBe("down");
    expect(older.started).toMatch(/^23 Sept? 22:05$/);
    expect(older.duration).toBe("3h 15m");
    expect(older.reason).toBeNull();
  });

  it("an_incident_from_yesterday_reads_yesterday", () => {
    // The one local-time helper's wording: "today" and a date stay as they
    // were (the cases above are the controls); the day before reads
    // "yesterday".
    const [line] = incidentLines(
      [incident({ started_at: iso(at(24, 9, 15)), ended_at: iso(at(24, 9, 45)) })],
      NOW,
      "en-GB",
    );
    expect(line.started).toBe("yesterday 09:15");
    expect(line.duration).toBe("30m");
  });

  it("an_end_time_that_does_not_parse_reads_as_a_dash", () => {
    // Like a start time that does not parse, never "NaNd".
    const [line] = incidentLines([incident({ ended_at: "garbage" })], NOW, "en-GB");
    expect(line.duration).toBe("-");
    expect(line.ongoing).toBe(false);
    expect(line.started).toBe("today 10:00");
  });

  it("a_beacon_fault_reads_as_beacon_not_the_site", () => {
    const [line] = incidentLines(
      [
        incident({
          kind: "beacon_fault",
          metric: "tls",
          worst: null,
          ended_at: null,
          reason: "DNS resolver unreachable from BEACON",
        }),
      ],
      NOW,
      "en-GB",
    );
    expect(line.kind).toBe("unmeasured");
    expect(line.title).toBe("BEACON couldn't measure api · web-vitals / tls");
    expect(line.title.startsWith("BEACON couldn't measure")).toBe(true);
    expect(line.reason).toBe("DNS resolver unreachable from BEACON");
    expect(line.ongoing).toBe(true);
    expect(line.duration).toBe("ongoing");
  });

  it("incident_links_encode_the_name", () => {
    const [line] = incidentLines([incident({ target: "a b/#c" })], NOW, "en-GB");
    expect(line.href).toBe("#/targets/a%20b%2F%23c?metric=web-vitals/uptime");
    expect(line.title).toBe("a b/#c · web-vitals / uptime");
  });

  it("an_incident_line_carries_its_cause", () => {
    // The cause verifier's finding rides on the row, worded by lib/cause.ts;
    // an incident without one (the control above) carries null.
    const [line] = incidentLines(
      [
        incident({
          cause: {
            cause: "crash",
            pending: false,
            evidence: ["docker: app02 exited 139"],
            changes: [],
            also_down: [],
            answer: null,
          },
        }),
      ],
      NOW,
      "en-GB",
    );
    expect(line.cause).toEqual({
      label: "Crash",
      evidence: ["docker: app02 exited 139"],
      changes: [],
      answered: null,
      ask: null,
      hint: null,
    });
  });
});
