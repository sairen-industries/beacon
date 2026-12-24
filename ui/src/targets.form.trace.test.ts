// @vitest-environment happy-dom
// Trace: the add form's Host choice reaches the body the real API client
// POSTs to `/api/targets`.
//
// Rationale: `target-kind.ts`'s tests check the host and port rules alone,
// and the form's own tests drive it against small hand-made manifests.
// Neither follows one operator's choice the whole way: `/api/plugins`
// answered with the real manifests' JSON shape, fetched by `renderApp`'s
// form, filtered by each manifest's `target_kinds`, and the typed host and
// port packed by the submit handler into the body `api.ts` sends. A body
// that carries the wrong field (a URL as the host), a stray `url` key, or
// the hidden website plugin's settings would reach the server's config
// writer and still look plausible in the form. This test clicks through
// the form as an operator does and reads the one POST that leaves.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TargetConfigView, UiManifest } from "./api";
import { renderApp } from "./app";
import generatedManifests from "./generated/manifests.json";
import { deliverHashChange } from "./test-hashchange";

const NOW = Date.parse("2026-09-26T12:00:00Z");

/// The web-vitals and network manifests as `/api/plugins` serves them: the
/// real plugin ids, nav labels, `target_kinds` and field shapes (a subset of
/// each plugin's fields, keys and bounds as in its `ui/manifest.rs`).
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
      {
        key: "interval",
        label: "Check interval",
        kind: "duration",
        help: 'How often to check the certificate, e.g. "1h".',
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
        key: "interval",
        label: "Port check interval",
        kind: "duration",
        help: 'How often to connect to the port, e.g. "30s".',
        metric_id: "port",
        default: null,
      },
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
];

type Call = { method: string; path: string; contentType: string | null; body: unknown };

/// A fake BEACON API behind a stubbed global `fetch`: no targets yet, the
/// two manifests, and a create that succeeds. Records every non-GET call.
function fakeApi(): Call[] {
  const writes: Call[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (method !== "GET") {
      const headers = new Headers(init?.headers);
      writes.push({
        method,
        path,
        contentType: headers.get("content-type"),
        body: typeof init?.body === "string" ? JSON.parse(init.body) : init?.body,
      });
      if (method === "POST" && path === "/api/targets") return Promise.resolve(new Response(null, { status: 204 }));
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json([]));
    if (path === "/api/plugins") return Promise.resolve(json(MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return writes;
}

/// Let every pending fetch settle and the app render, without moving the
/// clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The target form; fails the test when there is none.
function targetForm(): HTMLFormElement {
  const form = document.querySelector<HTMLFormElement>("main form.target-form");
  expect(form, "the target form").not.toBeNull();
  return form!;
}

/// The form's input with id `id`; fails the test when there is none.
function input(id: string): HTMLInputElement {
  const el = targetForm().querySelector<HTMLInputElement>(`#${id}`);
  expect(el, `an input #${id}`).not.toBeNull();
  return el!;
}

/// Type `value` into the input with id `id`.
function typeInto(id: string, value: string): void {
  const el = input(id);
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

/// Choose "What to check" as an operator does, by clicking its radio.
function chooseKind(kind: "url" | "host"): void {
  const radio = targetForm().querySelector<HTMLInputElement>(`input[type="radio"][value="${kind}"]`);
  expect(radio, `a ${kind} radio`).not.toBeNull();
  radio!.click();
}

/// Save by clicking the submit button, so the browser's constraint
/// validation runs first, and let the save land.
async function clickSave(): Promise<void> {
  const save = targetForm().querySelector<HTMLButtonElement>('button[type="submit"]');
  expect(save, "the form's submit button").not.toBeNull();
  save!.click();
  await flush();
}

let root: HTMLElement;
let teardown: (() => void) | null = null;

beforeEach(async () => {
  root = document.createElement("div");
  document.body.appendChild(root);
  window.location.hash = "#/targets/new";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
});

afterEach(() => {
  teardown?.();
  teardown = null;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the add form's Host choice", () => {
  it("reaches the API body as host and port, with no url and no website settings", async () => {
    const writes = fakeApi();
    teardown = renderApp(root);
    await flush();

    // Started as a website: typed, then abandoned for a host.
    typeInto("field-url", "https://db.example.com/");
    typeInto("settings-schema-field-tls-warn_days", "30");

    chooseKind("host");
    expect(settingsShown("Network"), "the host's plugin settings").toBe(true);
    expect(settingsShown("Web Vitals"), "the website plugin's settings").toBe(false);
    expect(shown(input("field-host"))).toBe(true);
    expect(shown(input("field-url"))).toBe(false);

    typeInto("field-name", "db");
    typeInto("field-host", "db.internal");
    typeInto("field-port", "5432");
    typeInto("settings-schema-field-ping-count", "3");
    await clickSave();

    expect(writes.map((w) => [w.method, w.path, w.contentType])).toEqual([
      ["POST", "/api/targets", "application/json"],
    ]);
    const body = writes[0]!.body as Record<string, unknown>;
    expect(body).toEqual({
      name: "db",
      host: "db.internal",
      port: 5432,
      settings: { network: { ping: { count: 3 } } },
    });
    expect("url" in body, "no url key").toBe(false);
    expect(Object.keys(body.settings as object)).not.toContain("web-vitals");
    // The save landed: the app moved on to the new target's page. The
    // form stays until the test delivers that hashchange (test-hashchange.ts).
    expect(window.location.hash).toBe("#/targets/db");
    expect(document.querySelector("main form.target-form")).not.toBeNull();
    deliverHashChange();
    await flush();
    expect(document.querySelector("main form.target-form")).toBeNull();
    expect(document.querySelector<HTMLElement>("main")?.dataset.route).toBe("target");
  });
});

// Grouping each metric's fields under its name must change nothing that is
// saved. These three cases edit a target against the real manifests (every
// field the plugins declare) and compare the raw request body, character
// for character, with the string the form produced before the grouping
// existed.

const REAL_MANIFESTS = generatedManifests as unknown as UiManifest[];

/// A target's config as `GET /api/targets/<name>/config` answers it.
function configOf(overrides: Partial<TargetConfigView>): TargetConfigView {
  return {
    name: "t",
    url: "",
    url_redacted: false,
    kind: "url",
    host: null,
    port: null,
    ping_path: null,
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
    settings: {},
    ...overrides,
  };
}

/// Open the edit form of `config`'s target against the real manifests; the
/// returned function reads the raw body of the one PUT the save sends.
async function openEdit(config: TargetConfigView): Promise<() => string> {
  const puts: string[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (method === "PUT" && path === `/api/targets/${config.name}`) {
      puts.push(String(init?.body));
      return Promise.resolve(new Response(null, { status: 204 }));
    }
    if (path === "/api/status") return Promise.resolve(json([]));
    if (path === "/api/plugins") return Promise.resolve(json(REAL_MANIFESTS));
    if (path === "/api/targets") return Promise.resolve(json([]));
    if (path === `/api/targets/${config.name}/config`) return Promise.resolve(json(config));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  vi.useRealTimers();
  window.location.hash = `#/targets/${config.name}/edit`;
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  teardown = renderApp(root);
  await flush();
  return () => {
    expect(puts, "one save").toHaveLength(1);
    return puts[0]!;
  };
}

/// Recorded by running these three edits against the form at base commit
/// 29f3f19 (before any grouping, and before this branch changed the form),
/// printing the raw request body, and pasting it here.
const GOLDEN_WEBSITE =
  `{"name":"shop","settings":{"web-vitals":{"perf":{"ttfb_budget":"800ms","follow_redirects":3},"headers":{"down_below":40},"content":{"expect":"Welcome","interval":"6h"},"domain_expiry":{"critical_days":5,"domain":"example.com"},"tls":{"warn_days":null}}}}`;
const GOLDEN_HOST =
  `{"name":"db","host":"db.internal","port":5432,"settings":{"network":{"ping":{"loss_degraded_pct":20,"count":null},"port":{"interval":"10s"}},"host":{"exporter":{"url":"http://db.internal:9100/metrics"},"cpu":{"down_above":95},"disk_space":{"mounts":"/"},"service":{"names":"nginx"},"traffic":{"min_requests":50}}}}`;
const GOLDEN_HEARTBEAT =
  `{"name":"nightly","heartbeat":true,"settings":{"heartbeat":{"checkin":{"grace":"5m","interval":"1m"}}}}`;

describe("grouping changes nothing that is saved", () => {
  it("the_save_body_is_byte_for_byte_what_it_was_before_grouping_for_a_website", async () => {
    const rawBody = await openEdit(
      configOf({
        name: "shop",
        url: "https://shop.example.com/",
        settings: {
          "web-vitals": {
            tls: { warn_days: 21, critical_days: 7 },
            uptime: { follow_redirects: 2 },
            domain_expiry: { warn_days: 45 },
          },
        },
      }),
    );
    typeInto("settings-schema-field-tls-warn_days", "");
    typeInto("settings-schema-field-perf-follow_redirects", "3");
    typeInto("settings-schema-field-perf-ttfb_budget", "800ms");
    typeInto("settings-schema-field-headers-down_below", "40");
    typeInto("settings-schema-field-content-expect", "Welcome");
    typeInto("settings-schema-field-content-interval", "6h");
    typeInto("settings-schema-field-domain_expiry-domain", "example.com");
    typeInto("settings-schema-field-domain_expiry-critical_days", "5");
    await clickSave();
    expect(rawBody()).toBe(GOLDEN_WEBSITE);
  });

  it("the_save_body_is_byte_for_byte_what_it_was_before_grouping_for_a_host", async () => {
    const rawBody = await openEdit(
      configOf({
        name: "db",
        kind: "host",
        host: "db.internal",
        port: 5432,
        settings: { network: { ping: { count: 3 } }, host: { cpu: { degraded_above: 70 } } },
      }),
    );
    typeInto("settings-schema-field-ping-count", "");
    typeInto("settings-schema-field-port-interval", "10s");
    typeInto("settings-schema-field-ping-loss_degraded_pct", "20");
    typeInto("settings-schema-field-cpu-down_above", "95");
    typeInto("settings-schema-field-exporter-url", "http://db.internal:9100/metrics");
    typeInto("settings-schema-field-disk_space-mounts", "/");
    typeInto("settings-schema-field-service-names", "nginx");
    typeInto("settings-schema-field-traffic-min_requests", "50");
    await clickSave();
    expect(rawBody()).toBe(GOLDEN_HOST);
  });

  it("the_save_body_is_byte_for_byte_what_it_was_before_grouping_for_a_heartbeat", async () => {
    const rawBody = await openEdit(
      configOf({
        name: "nightly",
        kind: "heartbeat",
        settings: { heartbeat: { checkin: { period: "1d" } } },
      }),
    );
    typeInto("settings-schema-field-checkin-grace", "5m");
    typeInto("settings-schema-field-checkin-interval", "1m");
    await clickSave();
    expect(rawBody()).toBe(GOLDEN_HEARTBEAT);
  });
});
