// @vitest-environment happy-dom
// Trace: an incident's cause reaches its row, and a clean stop's answer
// reaches the API.
//
// Rationale: lib/cause.test.ts checks the wording, and the Rust tests check
// that `/api/incidents` carries the cause and `/api/incidents/answer` takes
// an answer. This test is the link between them: one mount of the real app
// (`renderApp`, the real `api.ts` client) against a stubbed `fetch`
// answering with the generated `IncidentView` shape must draw the cause on
// the incident's row, keep the evidence and change events behind Details,
// offer Planned and Not planned only on an unanswered clean stop, POST the
// one pressed, and draw the row again from the API's answer. Asserted
// through the DOM only.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { IncidentCauseView, IncidentView, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// app02, down on its uptime check for the last 15 minutes.
const STATUS: TargetStatus[] = [
  {
    metrics: [
      {
        plugin: "web-vitals",
        metric: "uptime",
        state: "down",
        since: ago(900),
        last_probe_at: ago(8),
        last_outcome: "down",
        last_latency_ms: null,
        samples: {},
        last_reason: "connection refused",
        beacon_fault_since: null,
        declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }],
      },
    ],
    name: "app02",
    address: "https://app02.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  },
];

/// A clean stop of CT 105 by root@pam, as the cause verifier stores it.
function cleanStop(overrides: Partial<IncidentCauseView> = {}): IncidentCauseView {
  return {
    cause: "clean_stop",
    pending: false,
    evidence: ["proxmox: CT 105 was shut down by root@pam", "proxmox: CT 105 is stopped"],
    changes: [
      {
        at: ago(960),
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

/// app02's ongoing outage, with `cause` as its diagnosis.
function incident(cause: IncidentCauseView | null): IncidentView {
  return {
    kind: "incident",
    target: "app02",
    plugin: "web-vitals",
    metric: "uptime",
    started_at: ago(900),
    ended_at: null,
    worst: "down",
    reason: "connection refused",
    cause,
  };
}

/// A fake BEACON API behind a stubbed global `fetch`: the home page's
/// calls answered with `incidents` and nothing else of note, and
/// `/api/incidents/answer` answered with `answered`. Once it has answered,
/// `/api/incidents` carries `answered` as every incident's cause, as the
/// server stores it. Records every POST.
function fakeApi(incidents: IncidentView[], answered?: IncidentCauseView) {
  const posts: { path: string; body: unknown }[] = [];
  let current = incidents;
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if ((init?.method ?? "GET") === "POST") {
      posts.push({ path, body: JSON.parse(String(init?.body)) });
      if (path === "/api/incidents/answer" && answered !== undefined) {
        current = incidents.map((i) => ({ ...i, cause: answered }));
        return Promise.resolve(json(answered));
      }
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json(STATUS));
    if (path === "/api/incidents") return Promise.resolve(json(current));
    if (path === "/api/timeline") return Promise.resolve(json({ range: "24h", from: ago(86_400), to: ago(0), targets: [] }));
    if (path === "/api/silences" || path === "/api/signals") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) {
      return Promise.resolve(json({ range: "24h", bucket_secs: 300, points: [] }));
    }
    if (path === "/api/uptime" || path === "/api/plugins") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return { posts };
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The one incident row.
function row(): HTMLElement {
  const rows = Array.from(document.querySelectorAll<HTMLElement>("#screen section.incidents li.incident-row"));
  expect(rows).toHaveLength(1);
  return rows[0];
}

/// The row's cause label.
function label(): string | null | undefined {
  return row().querySelector(".incident-cause-label")?.textContent;
}

/// The row's buttons, by their text.
function buttons(): string[] {
  return Array.from(row().querySelectorAll("button")).map((b) => b.textContent ?? "");
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("an incident's cause", () => {
  it("an_unconfirmed_clean_stop_offers_both_answers_and_posts_one", async () => {
    const answered = cleanStop({ answer: { answer: "planned", by: "BEACON GUI", at: ago(0) } });
    const api = fakeApi([incident(cleanStop())], answered);
    teardown = renderApp(root);
    await flush();

    expect(label()).toBe("Unconfirmed clean stop");
    expect(buttons()).toEqual(["Planned", "Not planned"]);

    const planned = Array.from(row().querySelectorAll("button")).find((b) => b.textContent === "Planned");
    planned?.click();
    await flush();

    expect(api.posts).toEqual([
      {
        path: "/api/incidents/answer",
        body: {
          target_id: "app02",
          plugin: "web-vitals",
          metric: "uptime",
          started_at: ago(900),
          answer: "planned",
          answered_by: "BEACON GUI",
        },
      },
    ]);
    // Drawn again from the API's answer: the question is gone.
    expect(label()).toBe("Clean stop, planned");
    expect(buttons()).toEqual([]);
  });

  it("an_answered_stop_shows_its_answer_and_no_buttons", async () => {
    const api = fakeApi([
      incident(cleanStop({ answer: { answer: "not_planned", by: "ops, mobile", at: ago(300) } })),
    ]);
    teardown = renderApp(root);
    await flush();

    expect(label()).toBe("Clean stop, not planned");
    expect(buttons()).toEqual([]);
    expect(row().querySelector("details")?.textContent).toContain("Marked not planned by ops, mobile");
    expect(api.posts).toEqual([]);
  });

  it("a_crash_shows_its_evidence_under_details", async () => {
    fakeApi([
      incident({
        cause: "crash",
        pending: false,
        evidence: ["docker: app02 exited 139 at 11:44:51, no stop requested"],
        changes: [
          { at: ago(3_600), source: "docker", action: "start", actor: null, summary: "app02 started" },
        ],
        also_down: ["home-automation"],
        answer: null,
      }),
    ]);
    teardown = renderApp(root);
    await flush();

    expect(label()).toBe("Crash");
    expect(buttons()).toEqual([]);
    const details = row().querySelector("details");
    expect(details).toBeInstanceOf(HTMLElement);
    // Closed until asked for: the label is what a person scans.
    expect(details?.open).toBe(false);
    expect(details?.querySelector("summary")?.textContent).toBe("Details");
    const lines = Array.from(details?.querySelectorAll("li") ?? []).map((li) => li.textContent);
    expect(lines).toContain("docker: app02 exited 139 at 11:44:51, no stop requested");
    expect(lines).toContain("Also down: home-automation");
    expect(lines.some((l) => l?.endsWith("docker: app02 started"))).toBe(true);
  });
});

describe("a cause nothing could be checked for", () => {
  it("an_unscoped_targets_incident_links_to_its_edit_form", async () => {
    // The evidence line as the cause verifier stores it for a target with
    // no [target.scope] (`classify`, crates/core/src/cause.rs).
    const line =
      "scope: the target names nothing behind it, so nothing could be checked for the incident that began at 2026-09-24 11:45:00 UTC";
    fakeApi([incident({ cause: "unknown", pending: false, evidence: [line], changes: [], also_down: [], answer: null })]);
    teardown = renderApp(root);
    await flush();

    expect(label()).toBe("Cause unknown");
    const hint = row().querySelector<HTMLElement>(".incident-cause-hint");
    expect(hint, "a hint on the row").not.toBeNull();
    // Read without opening anything: the hint is not inside Details.
    expect(hint!.closest("details")).toBeNull();
    expect(hint!.textContent).toBe(
      "Nothing was checked: app02 did not say what stands behind it. Set that under Advanced on its edit form",
    );
    const link = hint!.querySelector("a");
    expect(link?.textContent).toBe("Set that under Advanced on its edit form");
    expect(link?.getAttribute("href")).toBe("#/targets/app02/edit");
    // After the label, before Details, where the evidence line still is.
    const children = Array.from(row().querySelector(".incident-cause")!.children);
    const details = row().querySelector("details");
    expect(children.indexOf(hint!)).toBeGreaterThan(children.indexOf(row().querySelector(".incident-cause-label")!));
    expect(children.indexOf(hint!)).toBeLessThan(children.indexOf(details!));
    expect(Array.from(details?.querySelectorAll("li") ?? []).map((li) => li.textContent)).toEqual([line]);
  });

  it("a_cause_that_was_found_shows_no_hint", async () => {
    fakeApi([incident(cleanStop())]);
    teardown = renderApp(root);
    await flush();

    expect(label()).toBe("Unconfirmed clean stop");
    expect(row().querySelector(".incident-cause-hint")).toBeNull();
  });
});

/// erp, down on the same check since the same stop: CT 105 runs both, so
/// Task 15 keeps their incidents in one follow-up group.
function siblingIncident(cause: IncidentCauseView | null): IncidentView {
  return { ...incident(cause), target: "erp" };
}

/// A fake BEACON API whose incidents follow one stop's answer, the way
/// Task 15 stores it: every incident `group` returns is unanswered until an
/// answer is posted, then answered by it. `hold()` makes the next
/// `/api/incidents` call wait until its `release()` is called, and the
/// held call answers with the incidents as they were when it was made.
function groupApi(group: (cause: IncidentCauseView) => IncidentView[]) {
  let answer: IncidentCauseView["answer"] = null;
  let held: (() => void) | null = null;
  let holdNext = false;
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    if ((init?.method ?? "GET") === "POST") {
      if (path !== "/api/incidents/answer") return Promise.resolve(new Response("not found", { status: 404 }));
      const body = JSON.parse(String(init?.body)) as { answer: string; answered_by: string };
      answer = { answer: body.answer, by: body.answered_by, at: ago(0) };
      return Promise.resolve(json(cleanStop({ answer })));
    }
    if (path === "/api/status") return Promise.resolve(json(STATUS));
    if (path === "/api/incidents") {
      const now = group(cleanStop({ answer }));
      if (holdNext) {
        holdNext = false;
        return new Promise((resolve) => {
          held = () => resolve(json(now));
        });
      }
      return Promise.resolve(json(now));
    }
    if (path === "/api/timeline") return Promise.resolve(json({ range: "24h", from: ago(86_400), to: ago(0), targets: [] }));
    if (path === "/api/silences" || path === "/api/signals") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) {
      return Promise.resolve(json({ range: "24h", bucket_secs: 300, points: [] }));
    }
    if (path === "/api/uptime" || path === "/api/plugins") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return {
    hold(): void {
      holdNext = true;
    },
    release(): void {
      held?.();
      held = null;
    },
  };
}

/// Every incident row, as its cause label and its buttons.
function rowsShown(): { label: string | null | undefined; buttons: string[] }[] {
  return Array.from(document.querySelectorAll<HTMLElement>("#screen section.incidents li.incident-row")).map((li) => ({
    label: li.querySelector(".incident-cause-label")?.textContent,
    buttons: Array.from(li.querySelectorAll("button")).map((b) => b.textContent ?? ""),
  }));
}

/// Press `name` on the first incident row.
function pressOnFirstRow(name: string): void {
  const first = document.querySelector<HTMLElement>("#screen section.incidents li.incident-row");
  Array.from(first?.querySelectorAll("button") ?? [])
    .find((b) => b.textContent === name)
    ?.click();
}

describe("one stop, one question", () => {
  it("answering_one_incident_of_a_stop_takes_the_question_off_all_of_them", async () => {
    groupApi((cause) => [incident(cause), siblingIncident(cause)]);
    teardown = renderApp(root);
    await flush();

    expect(rowsShown()).toEqual([
      { label: "Unconfirmed clean stop", buttons: ["Planned", "Not planned"] },
      { label: "Unconfirmed clean stop", buttons: ["Planned", "Not planned"] },
    ]);

    pressOnFirstRow("Planned");
    await flush();

    // Task 15 answered the whole group: erp's row must not ask again
    // while it waits for the minute's refresh.
    expect(rowsShown()).toEqual([
      { label: "Clean stop, planned", buttons: [] },
      { label: "Clean stop, planned", buttons: [] },
    ]);
  });

  it("an_incidents_load_in_flight_when_the_answer_lands_does_not_bring_the_question_back", async () => {
    const api = groupApi((cause) => [incident(cause)]);
    teardown = renderApp(root);
    await flush();
    expect(rowsShown()).toEqual([{ label: "Unconfirmed clean stop", buttons: ["Planned", "Not planned"] }]);

    // The minute's refresh asks for the incidents before the answer and
    // is still waiting when the answer lands.
    api.hold();
    await vi.advanceTimersByTimeAsync(60_000);
    pressOnFirstRow("Planned");
    await flush();
    expect(rowsShown()).toEqual([{ label: "Clean stop, planned", buttons: [] }]);

    api.release();
    await flush();
    expect(rowsShown()).toEqual([{ label: "Clean stop, planned", buttons: [] }]);
  });
});

describe("pending indicator and recovered correlation pills", () => {
  it("marks pending diagnoses with cause-pill-pending and aria-busy", async () => {
    fakeApi([
      incident({
        cause: "unknown",
        pending: true,
        evidence: [],
        changes: [],
        also_down: [],
        answer: null,
      }),
    ]);
    teardown = renderApp(root);
    await flush();

    const incidentPill = row().querySelector<HTMLElement>(".incident-cause-label");
    expect(incidentPill?.textContent).toBe("Checking…");
    expect(incidentPill?.classList.contains("cause-pill-pending")).toBe(true);
    expect(incidentPill?.getAttribute("aria-busy")).toBe("true");

    const cardPill = document.querySelector<HTMLElement>(".problem-card .cause-pill");
    expect(cardPill?.textContent).toBe("Checking…");
    expect(cardPill?.classList.contains("cause-pill-pending")).toBe(true);
    expect(cardPill?.getAttribute("aria-busy")).toBe("true");
  });

  it("renders recovered correlated targets as muted 'Also affected ... (recovered)' pills", async () => {
    const recoveredPeer: TargetStatus = {
      ...STATUS[0],
      name: "home-automation",
      metrics: [{ ...STATUS[0].metrics[0], state: "up", last_outcome: "up", last_reason: null }],
    };
    const origFetch = globalThis.fetch;
    fakeApi([
      incident({
        cause: "crash",
        pending: false,
        evidence: ["docker: app02 exited 137"],
        changes: [],
        also_down: ["home-automation"],
        answer: null,
      }),
    ]);
    const stubbed = globalThis.fetch;
    vi.stubGlobal("fetch", (input: string, init?: RequestInit) => {
      const path = new URL(input, "http://beacon.test").pathname;
      if (path === "/api/status") {
        return Promise.resolve(
          new Response(JSON.stringify([...STATUS, recoveredPeer]), {
            status: 200,
            headers: { "content-type": "application/json" },
          }),
        );
      }
      return stubbed(input, init);
    });
    void origFetch;

    teardown = renderApp(root);
    await flush();

    const tag = row().querySelector<HTMLElement>(".cause-also-down");
    expect(tag?.textContent).toBe("Also affected: home-automation (recovered)");
    expect(tag?.classList.contains("cause-also-recovered")).toBe(true);
  });
});
