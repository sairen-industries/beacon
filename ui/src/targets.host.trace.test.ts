// @vitest-environment happy-dom
// Trace: the add form's Host settings reach the body the real API client
// POSTs to `/api/targets`, and a host target's resource metrics reach its
// page as the host plugin's own cards.
//
// Rationale: the host views' tests call each view directly, and the form's
// tests drive it against small hand-made manifests. Neither follows the
// whole way: `/api/plugins` answered with the web-vitals, network and host
// manifests' real JSON shape, filtered by each manifest's `target_kinds`,
// the Exporter URL and Services typed into the generic settings section and
// packed by the submit handler under each field's `metric_id`; then
// `/api/status` listing the host metrics, and the page's key finding each
// view through `METRIC_VIEWS`. A body with the URL under the wrong metric
// never turns the host checks on, and a disk card without its view shows
// core's fallback (a raw first sample, no forecast), which still looks
// plausible. This test clicks through the form as an operator does, reads
// the one POST that leaves, then opens a host target's page.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ExporterProbeResponse, MetricStatus, SampleView, TargetStatus, UiManifest } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-09-27T12:00:00Z");

const EXPORTER_URL = "http://db.internal:9100/metrics";
const CPU_PCT = 43;

/// The web-vitals, network and host manifests as `/api/plugins` serves
/// them: the real plugin ids, nav labels, `target_kinds` and field shapes
/// (a subset of each plugin's fields, keys, labels, kinds and `metric_id`s
/// as in its `ui/manifest.rs`).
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
    plugin_id: "host",
    nav_label: "Host",
    settings_schema: [
      {
        key: "url",
        label: "Exporter URL",
        kind: "text",
        help:
          "e.g. http://db.internal:9100/metrics (node_exporter) or :9182/metrics " +
          "(windows_exporter). Setting it turns on the host checks.",
        metric_id: "exporter",
        default: null,
      },
      {
        key: "interval",
        label: "Scrape interval",
        kind: "duration",
        help:
          "How often the exporter check scrapes and reports. The other checks keep their own intervals and scrape again when the latest scrape is older than half of theirs, so raising this alone does not scrape less. Default 30s.",
        metric_id: "exporter",
        default: null,
      },
      {
        key: "degraded_above",
        label: "Degraded at CPU %",
        kind: { integer: { min: 1, max: 100 } },
        help: "Degraded when the CPUs are at least this busy between two scrapes. Default 90.",
        metric_id: "cpu",
        default: null,
      },
      {
        key: "fill_warning",
        label: "Fill warning",
        kind: "duration",
        help: "Degraded when a disk is forecast to fill within this. Default 24h; 0s turns the forecast off.",
        metric_id: "disk_space",
        default: null,
      },
      {
        key: "names",
        label: "Services",
        kind: "text",
        help:
          "Comma-separated names, e.g. postgresql, nginx. Linux needs node_exporter's " +
          "--collector.systemd; Windows uses windows_exporter's service collector.",
        metric_id: "service",
        default: null,
      },
      {
        key: "url",
        label: "Metrics URL",
        kind: "text",
        help: "The app's or nginx exporter's /metrics URL; setting it turns traffic on. May be the exporter URL.",
        metric_id: "traffic",
        default: null,
      },
    ],
    target_kinds: ["host"],
  },
];

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// Each metric's declared samples as `/api/status` lists them.
const DECLARED: Record<string, SampleView[]> = {
  "network/ping": [
    { name: "rtt_ms", unit: "ms", label: "Round trip" },
    { name: "rtt_max_ms", unit: "ms", label: "Slowest round trip" },
    { name: "loss_pct", unit: "percent", label: "Packet loss" },
  ],
  "host/exporter": [
    { name: "scrape_ms", unit: "ms", label: "Scrape time" },
    { name: "series", unit: "count", label: "Series" },
  ],
  "host/cpu": [{ name: "cpu_pct", unit: "percent", label: "CPU busy" }],
  "host/memory": [
    { name: "used_pct", unit: "percent", label: "Memory used" },
    { name: "available_bytes", unit: "bytes", label: "Memory available" },
  ],
  "host/disk_space": [
    { name: "used_pct", unit: "percent", label: "Disk used" },
    { name: "free_bytes", unit: "bytes", label: "Disk free" },
    { name: "hours_to_full", unit: "hours", label: "Full in" },
  ],
  "host/disk_io": [{ name: "busy_pct", unit: "percent", label: "Disk busy" }],
  "host/service": [
    { name: "running", unit: "count", label: "Running" },
    { name: "expected", unit: "count", label: "Expected" },
  ],
};

/// One of db's metrics as `/api/status` lists it: probed 8 s ago, up
/// unless `rest` says otherwise.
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
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: DECLARED[`${plugin}/${name}`] ?? [],
    samples,
    last_latency_ms: null,
    ...rest,
  };
}

/// "db" as `/api/status` lists it once saved: network's ping and the host
/// metrics its exporter serves, with a disk forecast to fill in 3h 40m.
function dbStatus(): TargetStatus {
  return {
    metrics: [
      metric("network", "ping", { rtt_ms: 18, rtt_max_ms: 25, loss_pct: 0 }, { last_latency_ms: 18 }),
      metric("host", "exporter", { scrape_ms: 40, series: 1204 }, { last_latency_ms: 40 }),
      metric("host", "cpu", { cpu_pct: CPU_PCT }),
      metric("host", "memory", { used_pct: 71.4, available_bytes: 1288490189 }),
      metric(
        "host",
        "disk_space",
        { used_pct: 82.1, free_bytes: 9663676416, hours_to_full: 3.67 },
        {
          state: "degraded",
          last_outcome: "degraded",
          // The store keeps no reason for a Degraded probe.
          last_reason: null,
        },
      ),
      metric("host", "disk_io", { busy_pct: 12.3 }),
      metric("host", "service", { running: 2, expected: 2 }),
    ],
    name: "db",
    address: "db.internal",
    kind: "host",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

type Call = { method: string; path: string; contentType: string | null; body: unknown };

/// A fake BEACON API behind a stubbed global `fetch`: `targets` for
/// `/api/status`, the three manifests, a create that succeeds, and an
/// exporter probe answer. Records every call.
function fakeApi(
  targets: TargetStatus[],
  probe?: ExporterProbeResponse | ((host: string) => ExporterProbeResponse),
): Call[] {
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
    if (method === "POST" && path === "/api/targets/probe-exporter") {
      const body = typeof init?.body === "string" ? (JSON.parse(init.body) as { host?: string }) : {};
      const host = body.host ?? "";
      const answer =
        typeof probe === "function"
          ? probe(host)
          : probe ?? { found: false, url: null, platform: null, has_services: false };
      return Promise.resolve(json(answer));
    }
    if (method !== "GET") {
      if (method === "POST" && path === "/api/targets") return Promise.resolve(new Response(null, { status: 204 }));
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json(targets));
    if (path === "/api/plugins") return Promise.resolve(json(MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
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

/// The form's text input labelled `text`, found as an operator finds it.
/// The "What to check" radios are skipped: the Host choice and the Host
/// field share a label.
function inputLabelled(text: string): HTMLInputElement {
  const inputs = Array.from(targetForm().querySelectorAll("label"))
    .filter((l) => l.textContent === text)
    .map((l) => targetForm().querySelector<HTMLInputElement>(`#${l.htmlFor}`))
    .filter((el): el is HTMLInputElement => el !== null && el.type !== "radio");
  expect(inputs, `one input labelled "${text}"`).toHaveLength(1);
  return inputs[0]!;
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

/// The target page's card for `key` ("host/disk_space"), found by its metric key.
function cardNamed(key: string): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll<HTMLButtonElement>("main button.metric-card")).find(
    (c) => c.dataset.metricKey === key,
  );
  expect(found, `a metric card for ${key}`).toBeDefined();
  return found!;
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

describe("a host target, from the form's Host settings to its cards", () => {
  it("the Exporter URL and Services reach the API body under settings.host, with no website settings", async () => {
    await routeTo("#/targets/new");
    const calls = fakeApi([]);
    teardown = renderApp(root);
    await flush();

    const radio = targetForm().querySelector<HTMLInputElement>('input[type="radio"][value="host"]');
    expect(radio, "a host radio").not.toBeNull();
    radio!.click();
    expect(settingsShown("Host"), "the host plugin's settings").toBe(true);
    expect(settingsShown("Network"), "the network plugin's settings").toBe(true);
    expect(settingsShown("Web Vitals"), "the website plugin's settings").toBe(false);

    typeInto(inputLabelled("Name"), "db");
    typeInto(inputLabelled("Host"), "db.internal");
    typeInto(inputLabelled("Exporter URL"), EXPORTER_URL);
    typeInto(inputLabelled("Services"), "postgresql, nginx");
    const save = targetForm().querySelector<HTMLButtonElement>('button[type="submit"]');
    expect(save, "the form's submit button").not.toBeNull();
    save!.click();
    await flush();

    const writes = calls.filter((c) => c.method !== "GET");
    expect(writes.map((w) => [w.method, w.path, w.contentType])).toEqual([
      ["POST", "/api/targets", "application/json"],
    ]);
    const body = writes[0]!.body as Record<string, unknown>;
    // settings.host holds each field under its metric_id, and nothing of
    // the hidden website plugin's.
    expect(body).toEqual({
      name: "db",
      host: "db.internal",
      settings: { host: { exporter: { url: EXPORTER_URL }, service: { names: "postgresql, nginx" } } },
    });
    expect("url" in body, "no url key").toBe(false);
    // The save landed: the app moved on to the new target's page.
    expect(window.location.hash).toBe("#/targets/db");
  });

  it("the host metrics reach db's page as the host plugin's cards, with the disk's forecast", async () => {
    await routeTo("#/targets/db");
    fakeApi([dbStatus()]);
    teardown = renderApp(root);
    await flush();

    const disk = cardNamed("host/disk_space");
    expect(disk.querySelector(".metric-card-sub")?.textContent).toBe("fills in 3h 40m");
    expect(disk.querySelector(".metric-card-headline")?.textContent).toBe("82% full");
    expect(cardNamed("host/cpu").querySelector(".metric-card-headline")?.textContent).toBe(`${CPU_PCT}% busy`);
    expect(cardNamed("host/service").querySelector(".metric-card-headline")?.textContent).toBe("2 of 2 running");
  });
});


/// Open the add-target form on the Host kind.
async function openHostForm(): Promise<void> {
  await routeTo("#/targets/new");
  teardown = renderApp(root);
  await flush();
  const radio = targetForm().querySelector<HTMLInputElement>('input[type="radio"][value="host"]');
  expect(radio, "a host radio").not.toBeNull();
  radio!.click();
}

/// A button in the target form whose text is `text`.
function formButton(text: string): HTMLButtonElement {
  const found = Array.from(targetForm().querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent === text,
  );
  expect(found, `a "${text}" button`).toBeDefined();
  return found!;
}

describe("host exporter auto-detection", () => {
  it("auto-detects on host blur and fills an empty Exporter URL", async () => {
    fakeApi([], {
      found: true,
      url: "http://db.internal:9100/metrics",
      platform: "node_exporter",
      has_services: true,
    });
    await openHostForm();

    typeInto(inputLabelled("Host"), "db.internal");
    inputLabelled("Host").dispatchEvent(new Event("blur"));
    await flush();

    expect(inputLabelled("Exporter URL").value).toBe("http://db.internal:9100/metrics");
    const status = targetForm().querySelector<HTMLElement>(".exporter-status");
    expect(status, "a detection status note").not.toBeNull();
    expect(status!.getAttribute("aria-live")).toBe("polite");
    expect(status!.hidden).toBe(false);
    expect(status!.textContent).toBe("Detected node_exporter on :9100 (systemd collector active)");
  });

  it("shows the inline install hint when no exporter answers", async () => {
    fakeApi([], { found: false, url: null, platform: null, has_services: false });
    await openHostForm();

    typeInto(inputLabelled("Host"), "db.internal");
    inputLabelled("Host").dispatchEvent(new Event("blur"));
    await flush();

    expect(inputLabelled("Exporter URL").value).toBe("");
    const hint = targetForm().querySelector<HTMLDetailsElement>("details.exporter-hint");
    expect(hint, "an exporter install hint").not.toBeNull();
    expect(hint!.hidden).toBe(false);
    expect(hint!.querySelector("summary")?.textContent).toContain(
      "No exporter found on :9100 or :9182",
    );
    expect(hint!.textContent).toContain("sudo apt install prometheus-node-exporter");
    expect(hint!.textContent).toContain("docker compose --profile host-metrics up -d");
  });

  it("handles explicit Detect exporter and Re-check clicks", async () => {
    let probes = 0;
    fakeApi([], () => {
      probes += 1;
      return probes === 1
        ? { found: false, url: null, platform: null, has_services: false }
        : {
            found: true,
            url: "http://db.internal:9100/metrics",
            platform: "node_exporter",
            has_services: false,
          };
    });
    await openHostForm();

    typeInto(inputLabelled("Host"), "db.internal");
    formButton("Detect exporter").click();
    await flush();

    const hint = targetForm().querySelector<HTMLDetailsElement>("details.exporter-hint");
    expect(hint!.hidden).toBe(false);
    expect(inputLabelled("Exporter URL").value).toBe("");

    formButton("Re-check").click();
    await flush();

    expect(inputLabelled("Exporter URL").value).toBe("http://db.internal:9100/metrics");
    expect(hint!.hidden).toBe(true);
    const status = targetForm().querySelector<HTMLElement>(".exporter-status");
    expect(status!.textContent).toBe(
      "Detected node_exporter on :9100 (add --collector.systemd for service checks)",
    );
  });

  it("never overwrites an already-filled custom Exporter URL on blur", async () => {
    const calls = fakeApi([], {
      found: true,
      url: "http://db.internal:9100/metrics",
      platform: "node_exporter",
      has_services: true,
    });
    await openHostForm();

    typeInto(inputLabelled("Host"), "db.internal");
    typeInto(inputLabelled("Exporter URL"), "http://custom.internal:9999/metrics");
    inputLabelled("Host").dispatchEvent(new Event("blur"));
    await flush();

    expect(inputLabelled("Exporter URL").value).toBe("http://custom.internal:9999/metrics");
    expect(calls.filter((c) => c.path === "/api/targets/probe-exporter")).toHaveLength(0);
  });
});
