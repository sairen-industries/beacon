// @vitest-environment happy-dom
// Trace: the add form's Heartbeat choice reaches the body the real API
// client POSTs to `/api/targets`, and a heartbeat target's ping path
// reaches its page as a full, copyable URL.
//
// Rationale: `ping-url.ts`'s tests check the URL join alone, and the form's
// and page's own tests drive them against small hand-made fixtures. Neither
// follows the whole way: `/api/plugins` answered with the three real
// manifests' JSON shape, filtered by each manifest's `target_kinds`, and the
// submit handler's body sent by `api.ts`; then `/api/status` naming the
// target a heartbeat, the page's one `/api/targets/{id}/config` fetch (with
// the name percent-encoded), and its `ping_path` joined to the page's own
// origin. A body with a stray `url`, the hidden plugins' settings, or a card
// showing a bare path would still look plausible, and a job given a bare
// path never checks in. This test clicks through the form as an operator
// does, reads the one POST that leaves, then opens the saved target's page.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TargetConfigView, TargetStatus, UiManifest } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-27T12:00:00Z");

const NAME = "nightly backup";
const PING_PATH = "/ping/q3M1x0y7Vb2dQeFhK9sTzA";

/// The web-vitals, network and heartbeat manifests as `/api/plugins` serves
/// them: the real plugin ids, nav labels, `target_kinds` and field shapes
/// (a subset of web-vitals' and network's fields, and all of heartbeat's,
/// keys, labels and kinds as in each plugin's `ui/manifest.rs`).
const MANIFESTS: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web Vitals",
    settings_schema: [
      {
        key: "warn_days",
        label: "Warn at (days remaining)",
        kind: { integer: { min: 0, max: 365 } },
        help: "Certificate is marked Degraded at or below this many days remaining.",
        metric_id: "tls",
        default: null,
      },
    ],
    target_kinds: ["url"],
  },
  {
    plugin_id: "network",
    nav_label: "Network",
    settings_schema: [
      {
        key: "count",
        label: "Pings per check",
        kind: { integer: { min: 1, max: 20 } },
        help: "Echo requests sent each check, 200 ms apart. Default 5.",
        metric_id: "ping",
        default: null,
      },
    ],
    target_kinds: ["host"],
  },
  {
    plugin_id: "heartbeat",
    nav_label: "Heartbeat",
    settings_schema: [
      {
        key: "period",
        label: "Expected every",
        kind: "duration",
        help: 'How often the job runs, e.g. "1d" or "15m".',
        metric_id: "checkin",
        default: null,
      },
      {
        key: "grace",
        label: "Grace",
        kind: "duration",
        help: "How late a check-in may be before the heartbeat is Down. Default 1h.",
        metric_id: "checkin",
        default: null,
      },
      {
        key: "interval",
        label: "Check interval",
        kind: "duration",
        help: "How often BEACON looks for a missed check-in. Default 30s.",
        metric_id: "checkin",
        default: null,
      },
    ],
    target_kinds: ["heartbeat"],
  },
];

/// "nightly backup" as `/api/status` lists it once saved: a heartbeat with
/// one measured `checkin`. Its address is the kind, never the token.
function nightlyStatus(): TargetStatus {
  return {
    metrics: [
      {
        plugin: "heartbeat",
        metric: "checkin",
        state: "up",
        since: new Date(NOW - 3600_000).toISOString(),
        last_probe_at: new Date(NOW - 8_000).toISOString(),
        last_outcome: "up",
        last_reason: null,
        beacon_fault_since: null,
        declared_samples: [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }],
        samples: { since_checkin_seconds: 3600, period_seconds: 86400 },
        last_latency_ms: null,
      },
    ],
    name: NAME,
    address: "heartbeat",
    kind: "heartbeat",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// "nightly backup" as `GET /api/targets/nightly%20backup/config` answers.
function nightlyConfig(): TargetConfigView {
  return {
    name: NAME,
    url: "",
    url_redacted: false,
    kind: "heartbeat",
    host: null,
    port: null,
    ping_path: PING_PATH,
    interval: null,
    timeout: null,
    connect_timeout: null,
    degraded_above: null,
    expect_status: null,
    failure_threshold: null,
    recovery_threshold: null,
    degraded_threshold: null,
    alert_cooldown: null,
    scope: null,
    settings: { heartbeat: { checkin: { period: "1d" } } },
  };
}

type Call = { method: string; path: string; contentType: string | null; body: unknown };

/// A fake BEACON API behind a stubbed global `fetch`: `targets` for
/// `/api/status`, the three manifests, the target's config view, and a
/// create that succeeds. Records every call, with the raw (still encoded)
/// path, so the config fetch's encoding is checked too.
function fakeApi(targets: TargetStatus[]): Call[] {
  const calls: Call[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    const headers = new Headers(init?.headers);
    calls.push({
      method,
      path,
      contentType: headers.get("content-type"),
      body: typeof init?.body === "string" ? JSON.parse(init.body) : init?.body,
    });
    if (method !== "GET") {
      if (method === "POST" && path === "/api/targets") return Promise.resolve(new Response(null, { status: 204 }));
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json(targets));
    if (path === "/api/plugins") return Promise.resolve(json(MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (path === "/api/targets/nightly%20backup/config") return Promise.resolve(json(nightlyConfig()));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path))
      return Promise.resolve(json({ range: "24h", bucket_secs: 300, points: [] }));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return calls;
}

/// Let every pending fetch settle and the app render, without moving the
/// clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// Route to `hash` before the app mounts.
async function routeTo(hash: string): Promise<void> {
  window.location.hash = hash;
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
}

/// The target form; fails the test when there is none.
function targetForm(): HTMLFormElement {
  const form = document.querySelector<HTMLFormElement>("main form.target-form");
  expect(form, "the target form").not.toBeNull();
  return form!;
}

/// The form's input labelled `text`, found as an operator finds it.
function inputLabelled(text: string): HTMLInputElement {
  const label = Array.from(targetForm().querySelectorAll("label")).find((l) => l.textContent === text);
  expect(label, `a "${text}" label`).toBeDefined();
  const el = targetForm().querySelector<HTMLInputElement>(`#${label!.htmlFor}`);
  expect(el, `the input labelled "${text}"`).not.toBeNull();
  return el!;
}

/// Type `value` into `el`.
function typeInto(el: HTMLInputElement, value: string): void {
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

/// Whether `el` is shown: neither it nor an ancestor is hidden.
function shown(el: Element): boolean {
  return el.closest("[hidden]") === null;
}

/// Whether the "<label> settings" section is shown; fails the test when
/// the form has no such heading.
function settingsShown(label: string): boolean {
  const heading = Array.from(targetForm().querySelectorAll("h2")).find((h) => h.textContent === `${label} settings`);
  expect(heading, `a "${label} settings" heading`).toBeDefined();
  return shown(heading!);
}

let root: HTMLElement;
let teardown: (() => void) | null = null;

beforeEach(() => {
  // Recorded, not applied: happy-dom dispatches a hashchange for it, which a
  // browser never does.
  vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  root = document.createElement("div");
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = null;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("a heartbeat target, from the form to its page", () => {
  it("the Heartbeat choice reaches the API body as heartbeat: true, with no address and no other plugin's settings", async () => {
    await routeTo("#/targets/new");
    const calls = fakeApi([]);
    teardown = renderApp(root);
    await flush();

    const radio = targetForm().querySelector<HTMLInputElement>('input[type="radio"][value="heartbeat"]');
    expect(radio, "a heartbeat radio").not.toBeNull();
    radio!.click();
    expect(settingsShown("Heartbeat"), "the heartbeat plugin's settings").toBe(true);
    expect(settingsShown("Web Vitals"), "the website plugin's settings").toBe(false);
    expect(settingsShown("Network"), "the host plugin's settings").toBe(false);

    typeInto(inputLabelled("Name"), NAME);
    typeInto(inputLabelled("Expected every"), "1d");
    const save = targetForm().querySelector<HTMLButtonElement>('button[type="submit"]');
    expect(save, "the form's submit button").not.toBeNull();
    save!.click();
    await flush();

    const writes = calls.filter((c) => c.method !== "GET");
    expect(writes.map((w) => [w.method, w.path, w.contentType])).toEqual([
      ["POST", "/api/targets", "application/json"],
    ]);
    const body = writes[0]!.body as Record<string, unknown>;
    expect(body).toEqual({ name: NAME, heartbeat: true, settings: { heartbeat: { checkin: { period: "1d" } } } });
    for (const key of ["url", "host", "port"]) expect(key in body, `no ${key} key`).toBe(false);
    // The save landed: the app moved on to the new target's page.
    expect(window.location.hash).toBe("#/targets/nightly%20backup");
  });

  it("the ping path reaches the target's page as the page's origin plus the path", async () => {
    await routeTo("#/targets/nightly%20backup");
    const calls = fakeApi([nightlyStatus()]);
    teardown = renderApp(root);
    await flush();

    expect(calls.filter((c) => c.path.endsWith("/config")).map((c) => c.path)).toEqual([
      "/api/targets/nightly%20backup/config",
    ]);
    const field = document.querySelector<HTMLInputElement>("main .ping-card input");
    expect(field, "the Ping URL input").not.toBeNull();
    expect(field!.value).toBe(location.origin + PING_PATH);
  });
});
