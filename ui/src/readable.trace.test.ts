// @vitest-environment happy-dom
// Trace: the real plugins' declared samples and settings defaults reach the
// target page and the target form, read as a person reads them.
//
// Rationale: each piece has its own unit test. `samplesText`,
// `defaultSample` and `blankRule` are tested alone against hand-made
// declarations, and the page's own tests use small fixtures. None follows
// the real data the whole way: `generated/metrics.json` (every metric's
// samples with the unit and label its plugin declares) served as
// `/api/status`'s `declared_samples`, and `generated/manifests.json` (every
// plugin's settings with its real default) served as `/api/plugins`, then
// drawn by `renderApp`. A history that reads raw names, a headers chart
// that opens on an empty series, or a blanked override that is left out of
// the save instead of removed would each still look plausible. These tests
// open a host's memory history, a plain-http site's headers and a host's
// edit form, and read what an operator reads and what the one save sends.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  HistoryEntry,
  MetricStatus,
  SampleView,
  SettingsResponse,
  TargetConfigView,
  TargetStatus,
  UiManifest,
} from "./api";
import { renderApp } from "./app";
import declaredMetrics from "./generated/metrics.json";
import generatedManifests from "./generated/manifests.json";

const NOW = Date.parse("2026-09-28T12:00:00Z");

/// 1.2 GiB, as the memory metric stores `available_bytes`.
const AVAILABLE = 1288490189;

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// The samples `plugin`/`metric` declares in `generated/metrics.json`, as
/// `/api/status` lists them; fails the test when the metric is not there.
function declared(plugin: string, metric: string): SampleView[] {
  const found = declaredMetrics.find((m) => m.plugin === plugin && m.metric === metric);
  expect(found, `${plugin}/${metric} in generated/metrics.json`).toBeDefined();
  return found!.samples as SampleView[];
}

/// One metric as `/api/status` lists it: up, probed 8 s ago, its declared
/// samples from `generated/metrics.json`, unless `rest` says otherwise.
function metric(
  plugin: string,
  name: string,
  samples: Record<string, number>,
  rest: Partial<MetricStatus> = {},
): MetricStatus {
  return {
    plugin,
    metric: name,
    state: "up",
    since: ago(3600),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: declared(plugin, name),
    samples,
    last_latency_ms: null,
    ...rest,
  };
}

/// A target as `/api/status` lists it, with the daemon's default tuning.
function target(name: string, kind: string, address: string, metrics: MetricStatus[]): TargetStatus {
  return {
    metrics,
    name,
    address,
    kind,
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// "db", a host whose exporter serves its memory.
function dbStatus(): TargetStatus {
  return target("db", "host", "db.internal", [
    metric("host", "memory", { used_pct: 71.4, available_bytes: AVAILABLE }),
  ]);
}

/// "shop", a plain-http site: no `hsts` sample (the check does not apply),
/// and X-Frame-Options missing.
function shopStatus(): TargetStatus {
  return target("shop", "url", "http://shop.example/", [
    metric(
      "web-vitals",
      "headers",
      { csp: 1, nosniff: 1, referrer_policy: 1, frame_options: 0, secure_cookies: 1, score: 80 },
      { state: "degraded", last_outcome: "degraded", last_reason: "missing X-Frame-Options" },
    ),
  ]);
}

/// db's memory history, newest first: 30 identical probes 10 s apart, then
/// one older probe with more memory free.
function memoryHistory(): HistoryEntry[] {
  const row = (secondsAgo: number, available: number): HistoryEntry => ({
    at: ago(secondsAgo),
    outcome: "up",
    status: null,
    reason: null,
    latency_ms: null,
    samples: { used_pct: 71.4, available_bytes: available },
  });
  const same = Array.from({ length: 30 }, (_, i) => row(10 + i * 10, AVAILABLE));
  return [...same, row(310, 2147483648)];
}

/// `/api/settings` as the daemon serves it with its built-in defaults.
const SETTINGS: SettingsResponse = {
  defaults: {
    interval: "30s",
    timeout: "10s",
    connect_timeout: "5s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  },
  notifiers: [],
  webhook_follow_ups: false,
  email: null,
};

/// db's own section in beacon.toml, as `/api/targets/db/config` serves it:
/// a timeout and the CPU check's interval overridden, nothing else.
const DB_CONFIG: TargetConfigView = {
  name: "db",
  url: "",
  url_redacted: false,
  kind: "host",
  host: "db.internal",
  port: null,
  ping_path: null,
  interval: null,
  timeout: "3s",
  connect_timeout: null,
  degraded_above: null,
  expect_status: null,
  failure_threshold: null,
  recovery_threshold: null,
  degraded_threshold: null,
  alert_cooldown: null,
  scope: null,
  settings: { host: { cpu: { interval: "1m" } } },
};

type Call = { method: string; path: string; body: unknown };

/// A fake BEACON API behind a stubbed global `fetch`: `targets` for
/// `/api/status`, the real manifests for `/api/plugins`, db's history and
/// config, and an update that succeeds. Records every call.
function fakeApi(targets: TargetStatus[]): Call[] {
  const calls: Call[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    calls.push({ method, path, body: typeof init?.body === "string" ? JSON.parse(init.body) : init?.body });
    if (method !== "GET") {
      if (method === "PUT" && path === "/api/targets/db") return Promise.resolve(new Response(null, { status: 204 }));
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json(targets));
    if (path === "/api/plugins") return Promise.resolve(json(generatedManifests as UiManifest[]));
    if (path === "/api/settings") return Promise.resolve(json(SETTINGS));
    if (path === "/api/targets/db/config") return Promise.resolve(json(DB_CONFIG));
    if (path === "/api/targets/db/history") return Promise.resolve(json(memoryHistory()));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/uptime$/.test(path)) return Promise.resolve(json({ windows: {} }));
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

/// The element matching `selector` under `main`; fails the test when there
/// is none.
function one<T extends Element>(selector: string): T {
  const el = document.querySelector<T>(`main ${selector}`);
  expect(el, selector).not.toBeNull();
  return el!;
}

/// Empty `el` as an operator does.
function clear(el: HTMLInputElement): void {
  el.value = "";
  el.dispatchEvent(new Event("input", { bubbles: true }));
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

describe("the target page and form read the real plugins' units, labels and defaults", () => {
  it("a_host_memory_history_folds_and_reads_in_gib", async () => {
    await routeTo("#/targets/db?metric=host/memory");
    fakeApi([dbStatus()]);
    teardown = renderApp(root);
    await flush();

    const rows = Array.from(document.querySelectorAll<HTMLTableRowElement>('main table[aria-label="History"] tbody tr'));
    expect(rows, "one row for the 30 identical probes, one for the changed one").toHaveLength(2);
    const run = rows[0]!;
    expect(run.cells[0]!.textContent).toMatch(/^×30 · /);
    expect(run.cells[2]!.textContent).toContain("Memory available 1.2 GiB");
    expect(run.cells[2]!.textContent).toContain("Memory used 71%");
    expect(rows[1]!.cells[2]!.textContent).toContain("Memory available 2.0 GiB");
  });

  it("a_plain_http_sites_headers_open_on_a_header_with_data_and_name_it", async () => {
    await routeTo("#/targets/shop?metric=web-vitals/headers");
    fakeApi([shopStatus()]);
    teardown = renderApp(root);
    await flush();

    const select = one<HTMLSelectElement>("#sample-select");
    expect(select.selectedOptions[0]?.textContent, "the chart's sample").toBe("Content-Security-Policy");
    const failing = Array.from(document.querySelectorAll("main ul.failing-checks li")).map((li) => li.textContent);
    expect(failing).toEqual(["X-Frame-Options"]);
  });

  it("the_host_form_shows_real_defaults_and_sends_null_for_a_blanked_override", async () => {
    await routeTo("#/targets/db/edit");
    const calls = fakeApi([dbStatus()]);
    teardown = renderApp(root);
    await flush();

    const timeout = one<HTMLInputElement>("form.target-form #field-timeout");
    const cpuInterval = one<HTMLInputElement>("form.target-form #settings-schema-field-cpu-interval");
    expect(timeout.value, "db's own timeout").toBe("3s");
    expect(cpuInterval.value, "db's own CPU interval").toBe("1m");
    expect(timeout.placeholder).toBe("10s (default)");
    expect(cpuInterval.placeholder).toBe("30s (default)");
    expect(one<HTMLDetailsElement>("form.target-form details.advanced").open, "Advanced shows the overrides").toBe(
      true,
    );

    clear(timeout);
    clear(cpuInterval);
    one<HTMLButtonElement>('form.target-form button[type="submit"]').click();
    await flush();

    const writes = calls.filter((c) => c.method !== "GET");
    expect(writes.map((w) => [w.method, w.path])).toEqual([["PUT", "/api/targets/db"]]);
    const body = writes[0]!.body as Record<string, unknown>;
    expect(body.timeout, "the blanked timeout is removed").toBeNull();
    expect(body.settings, "the blanked CPU interval is removed").toEqual({ host: { cpu: { interval: null } } });
    // Nothing the form did not load is removed.
    expect(Object.entries(body).filter(([, v]) => v === null).map(([k]) => k)).toEqual(["timeout"]);
    expect(window.location.hash).toBe("#/targets/db");
  });
});
