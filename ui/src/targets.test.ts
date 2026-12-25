// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type {
  AnalystStatusEntry,
  HistoryEntry,
  MetricStatus,
  ScopeFields,
  SeriesResponse,
  SettingsResponse,
  SignalEntry,
  SilenceView,
  TargetConfigView,
  TargetStatus,
  TargetUptime,
  UiManifest,
  UptimeEntry,
} from "./api";
import { renderApp } from "./app";
import generatedManifests from "./generated/manifests.json";
import { badgeText } from "./lib/silences";
import type { TargetKind } from "./lib/target-kind";
import { METRIC_VIEWS } from "./panels/registry";
import styleCss from "./style.css?raw";
import tokensCss from "./tokens.css?raw";
import { navigate } from "./test-hashchange";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// A full web-vitals `MetricStatus` for `name`, every field of the
/// generated type set, up unless `overrides` say otherwise.
function metric(name: string, overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: name,
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: 172,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
    ...overrides,
  };
}

/// The target "shop" with every web-vitals metric, in registry order; perf,
/// the third, is degraded and the rest are up.
function shop(): TargetStatus {
  return {
    metrics: [
      metric("uptime", { declared_samples: [{ name: "latency_ms", unit: "ms", label: "Response time" }], samples: { latency_ms: 172 } }),
      metric("tls", { declared_samples: [{ name: "days_remaining", unit: "days", label: "Certificate expires in" }], samples: { days_remaining: 32.4 } }),
      metric("perf", {
        state: "degraded",
        last_outcome: "degraded",
        since: ago(180),
        declared_samples: [{ name: "ttfb_ms", unit: "ms", label: "First byte" }, { name: "dns_ms", unit: "ms", label: "DNS" }, { name: "connect_ms", unit: "ms", label: "Connect" }, { name: "tls_ms", unit: "ms", label: "TLS" }, { name: "transfer_ms", unit: "ms", label: "Transfer" }, { name: "total_ms", unit: "ms", label: "Total" }, { name: "bytes", unit: "bytes", label: "Page size" }, { name: "redirects", unit: "count", label: "Redirects" }],
        samples: { ttfb_ms: 65, dns_ms: 5, connect_ms: 10, tls_ms: 20, transfer_ms: 30, total_ms: 232, bytes: 512, redirects: 0 },
      }),
      metric("headers", {
        declared_samples: [{ name: "hsts", unit: "check", label: "Strict-Transport-Security" }, { name: "csp", unit: "check", label: "Content-Security-Policy" }, { name: "nosniff", unit: "check", label: "X-Content-Type-Options" }, { name: "referrer_policy", unit: "check", label: "Referrer-Policy" }, { name: "frame_options", unit: "check", label: "X-Frame-Options" }, { name: "secure_cookies", unit: "check", label: "Secure cookies" }, { name: "score", unit: "percent", label: "Score" }],
        samples: { hsts: 0, csp: 1, nosniff: 1, referrer_policy: 1, frame_options: 1, secure_cookies: 1, score: 83 },
      }),
      metric("dns", {
        declared_samples: [{ name: "resolve_ms", unit: "ms", label: "Lookup time" }, { name: "ttl_s", unit: "seconds", label: "TTL" }, { name: "address_count", unit: "count", label: "Addresses" }],
        samples: { resolve_ms: 28, ttl_s: 10, address_count: 4 },
      }),
    ],
    name: "shop",
    address: "https://shop.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// The heartbeat target "nightly", waiting on its check-ins.
function nightly(): TargetStatus {
  return {
    ...shop(),
    metrics: [
      metric("checkin", {
        plugin: "heartbeat",
        last_latency_ms: null,
        declared_samples: [{ name: "since_checkin_seconds", unit: "seconds", label: "Since last check-in" }, { name: "period_seconds", unit: "seconds", label: "Expected every" }],
        samples: { since_checkin_seconds: 3600, period_seconds: 86400 },
      }),
    ],
    name: "nightly",
    address: "heartbeat",
    kind: "heartbeat",
  };
}

/// The ping path `GET /api/targets/nightly/config` answers.
const NIGHTLY_PING_PATH = "/ping/q3M1x0y7Vb2dQeFhK9sTzA";

/// The heartbeat target "nightly" as `GET /api/targets/nightly/config`
/// answers it.
function nightlyConfig(): TargetConfigView {
  return {
    name: "nightly",
    url: "",
    url_redacted: false,
    kind: "heartbeat",
    host: null,
    port: null,
    ping_path: NIGHTLY_PING_PATH,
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

/// Two buckets of one sample, so the chart draws a line.
const SERIES: SeriesResponse = {
  range: "24h",
  bucket_secs: 300,
  points: [
    { at: ago(600), min: 60, avg: 65, max: 70, count: 10 },
    { at: ago(300), min: 61, avg: 66, max: 71, count: 10 },
  ],
};

const HISTORY: HistoryEntry[] = [
  { at: ago(8), outcome: "up", status: 200, reason: null, latency_ms: 172, samples: {} },
];

/// One row of each outcome, newest first.
const MIXED_HISTORY: HistoryEntry[] = [
  { at: ago(8), outcome: "up", status: 200, reason: null, latency_ms: 172, samples: {} },
  { at: ago(38), outcome: "degraded", status: 200, reason: "slow", latency_ms: 1900, samples: {} },
  { at: ago(68), outcome: "down", status: null, reason: "connection refused", latency_ms: null, samples: {} },
  { at: ago(98), outcome: "unmeasured", status: null, reason: "BEACON could not resolve DNS", latency_ms: null, samples: {} },
  { at: ago(128), outcome: "skipped", status: null, reason: "no response to measure", latency_ms: null, samples: {} },
];

/// `GET /api/targets/<t>/uptime`'s answer: one span per window, `pct`
/// straight from the three given (null for "nothing measured").
function targetUptime(day: number | null, week: number | null, month: number | null): TargetUptime {
  const span = (pct: number | null) => ({ pct, measured_secs: pct === null ? 0 : 86_400, down_secs: 0 });
  return { windows: { "24h": span(day), "7d": span(week), "30d": span(month) } };
}

/// One `/api/uptime` entry for shop's web-vitals `metricId`.
function checkUptime(metricId: string, day: number | null, week: number | null, month: number | null): UptimeEntry {
  const w = (pct: number | null) => ({ up: pct === null ? 0 : 100, counted: pct === null ? 0 : 100, pct });
  return { target: "shop", plugin: "web-vitals", metric: metricId, windows: { "24h": w(day), "7d": w(week), "30d": w(month) } };
}

/// A fake BEACON API behind a stubbed global `fetch`, answering every path
/// the target page calls with the real API's JSON shape. `targets` is what
/// `/api/status` returns now and `silences` what `/api/silences` lists; a
/// POST there adds one and a DELETE of `/api/silences/<id>` removes it.
/// `silencesError`, `createError` and `endError` make the list, a POST or a
/// DELETE fail with a 500 carrying that text; `endGone` answers a DELETE
/// with a 404, as the API does for a silence that has already ended.
/// `hold(metric)` holds that metric's series responses until the returned
/// release is called. A `"<METHOD> <path>"` in `hang` never answers.
/// Records every call's method, path, query and body.
function fakeApi() {
  const calls: { method: string; path: string; query: URLSearchParams; body: unknown }[] = [];
  const held = new Map<string, Array<() => void>>();
  const api = {
    hang: new Set<string>(),
    /// When set, BEACON answers nothing well: every request fails with a
    /// 500 carrying "connection refused".
    down: false,
    targets: [shop()] as TargetStatus[],
    /// When set, `/api/status` fails with a 500 carrying this text.
    statusError: null as string | null,
    history: HISTORY,
    /// When set, what `/history` answers for a "Load older" (a request
    /// with a `before` cursor); `history` answers the first page.
    historyOlder: null as HistoryEntry[] | null,
    /// What every `/series` answers.
    series: SERIES,
    /// What the target's `/signals` answers.
    signals: [] as SignalEntry[],
    /// What the target's `/analysts` answers.
    analysts: [] as AnalystStatusEntry[],
    silences: [] as SilenceView[],
    silencesError: null as string | null,
    createError: null as string | null,
    endError: null as string | null,
    endGone: false,
    /// What each target's `/config` answers, by name; a 404 for any other.
    configs: {} as Record<string, TargetConfigView>,
    /// When set, every `/config` fails with a 500 carrying this text.
    configError: null as string | null,
    /// What `/api/uptime` answers: one entry per check.
    uptime: [] as UptimeEntry[],
    /// What every target's `/uptime` answers.
    targetUptime: targetUptime(100, 100, 100),
    /// When set, every target's `/uptime` fails with a 500 carrying this text.
    targetUptimeError: null as string | null,
    calls,
    /// The calls to `path`, optionally only those for one metric.
    callsTo(path: string, metricId?: string) {
      return calls.filter((c) => c.path === path && (metricId === undefined || c.query.get("metric") === metricId));
    },
    hold(metricId: string): () => void {
      held.set(metricId, []);
      return () => {
        const waiting = held.get(metricId) ?? [];
        held.delete(metricId);
        for (const release of waiting) release();
      };
    },
  };

  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const url = new URL(input, "http://beacon.test");
    const path = url.pathname;
    const method = init?.method ?? "GET";
    const body: unknown = typeof init?.body === "string" ? JSON.parse(init.body) : undefined;
    calls.push({ method, path, query: url.searchParams, body });
    if (api.hang.has(`${method} ${path}`)) return new Promise<Response>(() => {});
    if (api.down) return Promise.resolve(new Response("connection refused", { status: 500 }));

    if (path === "/api/silences" && method === "GET") {
      if (api.silencesError !== null) return Promise.resolve(new Response(api.silencesError, { status: 500 }));
      return Promise.resolve(json(api.silences));
    }
    if (path === "/api/silences" && method === "POST") {
      if (api.createError !== null) return Promise.resolve(new Response(api.createError, { status: 500 }));
      const input = body as { target?: string; duration?: string };
      const created: SilenceView = {
        id: 100 + api.silences.length,
        target: input.target ?? null,
        starts_at: new Date(NOW).toISOString(),
        ends_at: new Date(NOW + 3_600_000).toISOString(),
        reason: null,
        status: "active",
      };
      api.silences = [...api.silences, created];
      return Promise.resolve(json(created));
    }
    const ending = /^\/api\/silences\/(\d+)$/.exec(path);
    if (ending && method === "DELETE") {
      if (api.endError !== null) return Promise.resolve(new Response(api.endError, { status: 500 }));
      if (api.endGone) {
        // It lapsed, or another tab ended it, before this End arrived.
        api.silences = api.silences.filter((s) => s.id !== Number(ending[1]));
        return Promise.resolve(new Response("no such silence", { status: 404 }));
      }
      api.silences = api.silences.filter((s) => s.id !== Number(ending[1]));
      return Promise.resolve(new Response(null, { status: 204 }));
    }

    if (path === "/api/status") {
      if (api.statusError !== null) return Promise.resolve(new Response(api.statusError, { status: 500 }));
      return Promise.resolve(json(api.targets));
    }
    if (path === "/api/uptime") return Promise.resolve(json(api.uptime));
    if (path === "/api/plugins") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/uptime$/.test(path)) {
      if (api.targetUptimeError !== null) return Promise.resolve(new Response(api.targetUptimeError, { status: 500 }));
      return Promise.resolve(json(api.targetUptime));
    }
    const configOf = /^\/api\/targets\/([^/]+)\/config$/.exec(path);
    if (configOf) {
      if (api.configError !== null) return Promise.resolve(new Response(api.configError, { status: 500 }));
      const config = api.configs[decodeURIComponent(configOf[1])];
      if (config) return Promise.resolve(json(config));
    }
    if (/^\/api\/targets\/[^/]+\/signals$/.test(path)) return Promise.resolve(json(api.signals));
    if (/^\/api\/targets\/[^/]+\/analysts$/.test(path)) return Promise.resolve(json(api.analysts));
    if (/^\/api\/targets\/[^/]+\/history$/.test(path)) {
      const older = url.searchParams.has("before") ? api.historyOlder : null;
      return Promise.resolve(json(older ?? api.history));
    }
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) {
      const waiting = held.get(url.searchParams.get("metric") ?? "");
      if (waiting) return new Promise((resolve) => waiting.push(() => resolve(json(api.series))));
      return Promise.resolve(json(api.series));
    }
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return api;
}

/// Let every pending fetch settle and the page render, without moving the
/// clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The target page's metric cards, in order.
function cards(): HTMLButtonElement[] {
  return Array.from(document.querySelectorAll<HTMLButtonElement>("main button.metric-card"));
}

/// The card for `web-vitals/<metric>`.
function cardFor(metricId: string): HTMLButtonElement {
  const found = cards().find((c) => c.dataset.metricKey === `web-vitals/${metricId}`);
  if (!found) throw new Error(`no metric card for web-vitals / ${metricId}`);
  return found;
}

function headline(card: HTMLElement): string | null {
  return card.querySelector(".metric-card-headline")?.textContent ?? null;
}

/// The main pane's visible banners' texts.
function mainBanners(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>("main .banner"))
    .filter((b) => !b.hidden)
    .map((b) => b.textContent ?? "");
}

/// The big chart's accessible label, or null when none is drawn.
function chartLabel(): string | null {
  const charts = document.querySelectorAll("main svg.chart");
  expect(charts.length).toBeLessThanOrEqual(1);
  return charts[0]?.getAttribute("aria-label") ?? null;
}

/// An active silence with id `id` on `target` (null for every target),
/// ending an hour after NOW.
function activeSilence(id: number, target: string | null, reason: string | null = null): SilenceView {
  return {
    id,
    target,
    starts_at: ago(600),
    ends_at: new Date(NOW + 3_600_000).toISOString(),
    reason,
    status: "active",
  };
}

/// The target page header's Silence menu.
function silenceMenu(): HTMLSelectElement | null {
  return document.querySelector<HTMLSelectElement>('main .page-header select[aria-label="Silence shop"]');
}

/// The target page header's visible silence badges.
function headerBadges(): HTMLElement[] {
  return Array.from(document.querySelectorAll<HTMLElement>("main .page-header .silence-badge")).filter(
    (b) => !b.hidden && b.closest("[hidden]") === null,
  );
}

/// The texts of the visible banners in the section right under the target
/// page's header, where the silences' errors show.
function underHeaderBanners(): string[] {
  const section = document.querySelector("main .page-header")?.nextElementSibling;
  return Array.from(section?.querySelectorAll<HTMLElement>(".banner") ?? [])
    .filter((b) => !b.hidden)
    .map((b) => b.textContent ?? "");
}

/// The silences' custom-window form, when it is showing.
function openSilenceForm(): HTMLFormElement | null {
  const form = document.querySelector<HTMLFormElement>("main form.silence-form");
  return form && !form.hidden ? form : null;
}

/// Choose `value` in the target page header's Silence menu.
function choose(value: string): void {
  const menu = silenceMenu()!;
  menu.value = value;
  menu.dispatchEvent(new Event("change"));
}

let root: HTMLElement;
let teardown: (() => void) | undefined;
/// `history.replaceState`, recorded and not applied: happy-dom dispatches a
/// hashchange for it, which a browser never does, and that would re-route
/// the page under the test.
let replaceState: ReturnType<typeof vi.spyOn>;

beforeEach(async () => {
  window.location.hash = "#/targets/shop";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  replaceState = vi.spyOn(window.history, "replaceState").mockImplementation(() => {});
  localStorage.clear();
  root = document.createElement("div");
  root.id = "app";
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = undefined;
  root.remove();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("the target page", () => {
  it("shows one card per metric with each view's headline, and no metric dropdown", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const target = shop();
    expect(cards()).toHaveLength(target.metrics.length);
    cards().forEach((card, i) => {
      const m = target.metrics[i];
      const expected = METRIC_VIEWS[`${m.plugin}/${m.metric}`]().card(m);
      expect(card.dataset.metricKey, m.metric).toBe(`${m.plugin}/${m.metric}`);
      expect(card.querySelector(".metric-card-plugin")?.textContent, m.metric).toBe(m.plugin);
      expect(headline(card), m.metric).toBe(expected.headline);
      if (expected.sub) expect(card.querySelector(".metric-card-sub")?.textContent, m.metric).toBe(expected.sub);
      expect(card.querySelector(".status-icon"), m.metric).not.toBeNull();
    });
    expect(headline(cardFor("perf"))).toBe("TTFB 65 ms");
    expect(headline(cardFor("tls"))).toBe("32 days left");
    expect(document.querySelector("#metric-select")).toBeNull();
  });

  it("highlights the degraded card and opens on it", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    const perf = cardFor("perf");
    expect(perf.classList.contains("card-highlight-degraded")).toBe(true);
    expect(perf.getAttribute("aria-pressed")).toBe("true");
    expect(perf.querySelector(".status-icon")?.getAttribute("aria-label")).toBe("degraded");
    for (const id of ["uptime", "tls", "headers", "dns"]) {
      const card = cardFor(id);
      expect(card.getAttribute("aria-pressed"), id).toBe("false");
      expect(Array.from(card.classList).some((c) => c.startsWith("card-highlight")), id).toBe(false);
    }
    expect(api.callsTo("/api/targets/shop/series", "perf")).toHaveLength(1);
    expect(api.callsTo("/api/targets/shop/history", "perf")).toHaveLength(1);
    expect(chartLabel()).toBe("First byte over 24 h");
    expect(document.querySelector("main .metric-detail .phase-bar")).not.toBeNull();
  });

  it("draws the chart at its box's width and redraws it on resize, without refetching", async () => {
    let width = 900;
    vi.spyOn(HTMLElement.prototype, "clientWidth", "get").mockImplementation(function (this: HTMLElement) {
      return this.classList.contains("chart-box") ? width : 0;
    });
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    const viewBox = (): string | null | undefined =>
      document.querySelector("main .chart-box svg")?.getAttribute("viewBox");
    expect(viewBox()).toBe("0 0 900 200");

    const fetched = api.callsTo("/api/targets/shop/series").length;
    width = 500;
    window.dispatchEvent(new Event("resize"));
    await vi.advanceTimersByTimeAsync(300);
    expect(viewBox()).toBe("0 0 500 200");
    expect(api.callsTo("/api/targets/shop/series")).toHaveLength(fetched);

    // Leaving the page stops listening.
    const removed = vi.spyOn(window, "removeEventListener");
    teardown();
    teardown = undefined;
    expect(removed.mock.calls.some(([type]) => type === "resize")).toBe(true);
  });

  it("heads the page with the name and a status pill: the worst state and for how long", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    const header = document.querySelector("main .page-header")!;
    expect(header.querySelector("h1")?.textContent).toBe("shop");
    let pills = header.querySelectorAll(".pill");
    expect(pills).toHaveLength(1);
    expect(pills[0].classList.contains("pill-degraded")).toBe(true);
    expect(pills[0].querySelector(".status-icon.status-degraded")).not.toBeNull();
    expect(pills[0].querySelector(".pill-text")?.textContent).toBe("degraded for 3m");

    // perf recovers: the next tick redraws the one pill as up.
    const next = shop();
    next.metrics[2].state = "up";
    next.metrics[2].last_outcome = "up";
    api.targets = [next];
    await vi.advanceTimersByTimeAsync(5_000);

    pills = header.querySelectorAll(".pill");
    expect(pills).toHaveLength(1);
    expect(pills[0].classList.contains("pill-up")).toBe(true);
    expect(pills[0].querySelector(".pill-text")?.textContent).toBe("up for 21m");
  });

  it("says in an info banner when a deep link names a metric the target lacks", async () => {
    // Route to the deep link before the app listens, as beforeEach does.
    vi.useRealTimers();
    window.location.hash = "#/targets/shop?metric=web-vitals/nope";
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const shown = (): string[] =>
      Array.from(document.querySelectorAll<HTMLElement>("main .banner.banner-info"))
        .filter((b) => !b.hidden)
        .map((b) => b.textContent ?? "");
    expect(shown()).toEqual(["web-vitals/nope is not monitored for this target; showing web-vitals/perf."]);
    expect(cardFor("perf").getAttribute("aria-pressed")).toBe("true");

    // Choosing a card answers it.
    cardFor("tls").click();
    await flush();
    expect(shown()).toEqual([]);
  });

  it("selects a clicked card: pressed, in the URL, charted, its history and its detail", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    cardFor("headers").click();
    await flush();

    expect(cardFor("headers").getAttribute("aria-pressed")).toBe("true");
    expect(cardFor("perf").getAttribute("aria-pressed")).toBe("false");
    expect(replaceState).toHaveBeenCalledWith(null, "", "#/targets/shop?metric=web-vitals/headers");
    const series = api.callsTo("/api/targets/shop/series", "headers");
    expect(series).toHaveLength(1);
    expect(series[0].query.get("sample")).toBe("hsts");
    expect(api.callsTo("/api/targets/shop/history", "headers")).toHaveLength(1);
    expect(chartLabel()).toBe("Strict-Transport-Security over 24 h");
    const failing = Array.from(document.querySelectorAll("main .metric-detail ul.failing-checks li"));
    expect(failing.map((li) => li.textContent)).toEqual(["Strict-Transport-Security"]);
    expect(document.querySelector("main .metric-detail .phase-bar")).toBeNull();
  });

  it("updates a card's headline on a poll tick without re-fetching the chart", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(headline(cardFor("dns"))).toBe("4 addresses");
    const seriesBefore = api.callsTo("/api/targets/shop/series").length;
    const historyBefore = api.callsTo("/api/targets/shop/history").length;

    const next = shop();
    next.metrics[4].samples = { resolve_ms: 30, ttl_s: 10, address_count: 6 };
    api.targets = [next];
    await vi.advanceTimersByTimeAsync(5_000);

    expect(headline(cardFor("dns"))).toBe("6 addresses");
    expect(cardFor("perf").getAttribute("aria-pressed")).toBe("true");
    expect(api.callsTo("/api/targets/shop/series")).toHaveLength(seriesBefore);
    expect(api.callsTo("/api/targets/shop/history")).toHaveLength(historyBefore);
  });

  it("a_slow_earlier_series_never_overwrites_the_selected_card", async () => {
    const api = fakeApi();
    // perf's series response is held; click tls, whose series answers at
    // once; then release perf's: the chart's label names tls's sample.
    const releasePerf = api.hold("perf");
    teardown = renderApp(root);
    await flush();
    expect(api.callsTo("/api/targets/shop/series", "perf")).toHaveLength(1);
    expect(chartLabel()).toBeNull();

    cardFor("tls").click();
    await flush();
    expect(chartLabel()).toBe("Certificate expires in over 24 h");

    releasePerf();
    await flush();
    expect(chartLabel()).toBe("Certificate expires in over 24 h");
  });

  it("never repeats a time label on 7 d or 30 d when the data covers less than the range", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    /// The x axis's labels and anchors, left to right.
    const xLabels = (): Array<{ label: string; anchor: string | null }> =>
      Array.from(document.querySelectorAll("main svg.chart text.chart-axis"))
        .filter((t) => !t.hasAttribute("dominant-baseline"))
        .map((t) => ({ label: t.textContent ?? "", anchor: t.getAttribute("text-anchor") }));
    const rangeButton = (label: string): HTMLButtonElement => {
      const b = Array.from(document.querySelectorAll<HTMLButtonElement>("main .range-buttons button")).find(
        (x) => x.textContent === label,
      );
      if (!b) throw new Error(`no range button ${label}`);
      return b;
    };
    const bucket = (secsAgo: number, v: number) => ({ at: ago(secsAgo), min: v, avg: v, max: v, count: 1 });

    // A young target: three hourly buckets on the 7 d range, which labels
    // by the hour.
    api.series = { range: "7d", bucket_secs: 3600, points: [bucket(10800, 5), bucket(7200, 6), bucket(3600, 7)] };
    rangeButton("7 d").click();
    await flush();
    const week = xLabels();
    expect(week.length).toBeGreaterThanOrEqual(2);
    expect(new Set(week.map((l) => l.label)).size, week.map((l) => l.label).join(" | ")).toBe(week.length);
    // The first tick is on the plot's left edge, with room to centre its
    // label under it.
    expect(week[0].anchor).toBe("middle");

    // One day of 4 h buckets on the 30 d range, which labels by the day.
    api.series = {
      range: "30d",
      bucket_secs: 14400,
      points: [86400, 72000, 57600, 43200, 28800, 14400].map((s, i) => bucket(s, i)),
    };
    rangeButton("30 d").click();
    await flush();
    const month = xLabels();
    expect(month.length).toBeGreaterThanOrEqual(1);
    expect(new Set(month.map((l) => l.label)).size, month.map((l) => l.label).join(" | ")).toBe(month.length);
  });

  it("draws the big chart as an accent line over a gradient fill of its own", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    /// The chart's gradient id, checking the fill path uses it.
    function fillOf(svg: Element): string {
      const gradient = svg.querySelector("defs linearGradient");
      expect(gradient).not.toBeNull();
      const id = gradient!.getAttribute("id") ?? "";
      expect(id).not.toBe("");
      expect(Array.from(gradient!.querySelectorAll("stop")).map((s) => s.getAttribute("class"))).toEqual([
        "chart-fill-top",
        "chart-fill-bottom",
      ]);
      const fill = svg.querySelector("path.chart-fill");
      expect(fill).not.toBeNull();
      expect(fill!.getAttribute("fill")).toBe(`url(#${id})`);
      expect(fill!.getAttribute("d")).toMatch(/Z$/);
      // Beneath the line: drawn before it.
      const paths = Array.from(svg.querySelectorAll("path"));
      expect(paths.indexOf(fill as SVGPathElement)).toBeLessThan(paths.findIndex((p) => p.classList.contains("chart-line")));
      // No inline style: the strict CSP would drop it.
      expect(svg.querySelector("[style]")).toBeNull();
      return id;
    }

    const first = fillOf(document.querySelector("main svg.chart")!);
    cardFor("tls").click();
    await flush();
    const second = fillOf(document.querySelector("main svg.chart")!);
    expect(second).not.toBe(first);
  });

  it("its_signal_list_takes_no_style_from_the_home_page", async () => {
    const api = fakeApi();
    api.signals = [
      {
        target: "shop",
        first_at: ago(900),
        last_at: ago(300),
        count: 3,
        plugin: "web-vitals",
        analyst: "latency-drift",
        severity: "warning",
        summary: "Latency has been rising for an hour",
        detail: null,
      },
    ];
    teardown = renderApp(root);
    await flush();
    const sheet = document.createElement("style");
    sheet.textContent = tokensCss + styleCss;
    document.head.appendChild(sheet);
    try {
      const list = document.querySelector<HTMLElement>("main .signals-card ul.signal-list");
      expect(list).not.toBeNull();
      // Slice 8's spaced list of left-ruled items, whatever the home page
      // styles under the same names.
      expect(getComputedStyle(list!).marginTop).toBe("8px");
      const item = list!.querySelector("li")!;
      expect(getComputedStyle(item).borderLeftWidth).toBe("3px");
      expect(getComputedStyle(item).borderLeftStyle).toBe("solid");
      // Its meta line is 0.85em of its row, as this engine resolves an em.
      const meta = item.querySelector<HTMLElement>(".signal-meta")!;
      const ruler = document.createElement("div");
      ruler.style.fontSize = "0.85em";
      item.appendChild(ruler);
      expect(getComputedStyle(meta).fontSize).toBe(getComputedStyle(ruler).fontSize);
      ruler.remove();
    } finally {
      sheet.remove();
    }
  });

  it("signal_times_read_in_local_time", async () => {
    const api = fakeApi();
    api.signals = [
      {
        target: "shop",
        first_at: ago(3600),
        last_at: ago(600),
        count: 5,
        plugin: "web-vitals",
        analyst: "latency-drift",
        severity: "warning",
        summary: "Latency has been rising for an hour",
        detail: null,
      },
      {
        target: "shop",
        first_at: ago(900),
        last_at: ago(900),
        count: 1,
        plugin: "web-vitals",
        analyst: "baseline",
        severity: "info",
        summary: "Response time changed",
        detail: null,
      },
    ];
    teardown = renderApp(root);
    await flush();

    const card = document.querySelector<HTMLElement>("main .signals-card")!;
    const items = Array.from(card.querySelectorAll<HTMLElement>("ul.signal-list > li"));
    expect(items).toHaveLength(2);
    // No RFC 3339 stamp anywhere in the card's text.
    expect(card.textContent).not.toMatch(/T\d\d:\d\d:\d\d/);
    const meta = (li: HTMLElement): string => li.querySelector(".signal-meta")?.textContent ?? "";
    // A repeat reads its local span and how many times; one reads its time.
    expect(meta(items[0])).toMatch(/^warning · (today|yesterday) \S.*–.* · 5 times$/);
    expect(meta(items[1])).toMatch(/^info · (today|yesterday) \S/);
    expect(meta(items[1])).not.toContain("times");
    // The exact stamps are on hover.
    const title = (li: HTMLElement): string => li.querySelector<HTMLElement>(".signal-meta [title]")?.title ?? "";
    expect(title(items[0])).toContain(ago(3600));
    expect(title(items[0])).toContain(ago(600));
    expect(title(items[1])).toContain(ago(900));
    // The analyst's id is not in the visible meta.
    expect(meta(items[0])).not.toContain("latency-drift");
    expect(meta(items[1])).not.toContain("web-vitals/baseline");
  });

  it("analyst_internals_sit_behind_details", async () => {
    const api = fakeApi();
    api.signals = [
      {
        target: "shop",
        first_at: ago(900),
        last_at: ago(900),
        count: 1,
        plugin: "web-vitals",
        analyst: "baseline",
        severity: "info",
        summary: "Response time changed",
        detail: null,
      },
    ];
    api.analysts = [
      { plugin: "web-vitals", analyst: "baseline", status: { state: "not_applicable", missing: ["latency_ms"] } },
      { plugin: "web-vitals", analyst: "latency-drift", status: { state: "learning", seen: 12, needed: 400 } },
    ];
    teardown = renderApp(root);
    await flush();

    const card = document.querySelector<HTMLElement>("main .signals-card")!;
    const details = card.querySelector<HTMLDetailsElement>("details.signal-details");
    expect(details).not.toBeNull();
    expect(details!.open, "closed by default").toBe(false);
    expect(card.lastElementChild, "it ends the card").toBe(details);
    expect(details!.querySelector("summary")?.textContent).toBe("Details");
    expect(details!.textContent).toContain("web-vitals/baseline");
    // Known analyst ids read with friendly labels; "missing" names samples by label.
    const lines = Array.from(details!.querySelectorAll(".analyst-status li")).map((li) => li.textContent);
    expect(lines).toEqual([
      "Latency baseline — Not applicable (needs Response time)",
      "latency-drift — Learning: 12 of 400 samples",
    ]);
    // Outside Details the card shows no ids and no analyst status.
    const outside = card.cloneNode(true) as HTMLElement;
    outside.querySelector("details")?.remove();
    expect(outside.textContent).not.toContain("web-vitals/");
    expect(outside.textContent).not.toContain("Not applicable");
    expect(outside.textContent).toContain("Response time changed");
  });

  it("the_chart_picker_lists_labels", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    // The page opens on perf (degraded): its samples by label, sent by name.
    const select = document.querySelector<HTMLSelectElement>("main #sample-select")!;
    const options = Array.from(select.options);
    expect(options.map((o) => o.textContent)).toEqual([
      "First byte",
      "DNS",
      "Connect",
      "TLS",
      "Transfer",
      "Total",
      "Page size",
      "Redirects",
    ]);
    expect(options.map((o) => o.value)).toEqual([
      "ttfb_ms",
      "dns_ms",
      "connect_ms",
      "tls_ms",
      "transfer_ms",
      "total_ms",
      "bytes",
      "redirects",
    ]);
    expect(chartLabel()).toBe("First byte over 24 h");

    select.value = "bytes";
    select.dispatchEvent(new Event("change"));
    await flush();
    expect(chartLabel()).toBe("Page size over 24 h");
  });

  it("a_fault_since_reads_in_local_time", async () => {
    const api = fakeApi();
    const t = shop();
    t.metrics[4].last_outcome = "unmeasured";
    t.metrics[4].last_reason = "BEACON could not resolve DNS";
    t.metrics[4].beacon_fault_since = ago(60);
    api.targets = [t];
    teardown = renderApp(root);
    await flush();

    const sub = cardFor("dns").querySelector(".metric-card-sub")?.textContent ?? "";
    expect(sub).toMatch(/BEACON fault since (today|yesterday) \S/);
    expect(sub).not.toContain(ago(60));
    expect(sub).not.toMatch(/T\d\d:\d\d:\d\d/);
    // The exact stamp is one hover away.
    expect(cardFor("dns").querySelector(".metric-card-sub")?.getAttribute("title")).toBe(ago(60));
  });

  it("shows each history row's outcome with its status icon", async () => {
    const api = fakeApi();
    api.history = MIXED_HISTORY;
    teardown = renderApp(root);
    await flush();

    const rows = Array.from(document.querySelectorAll("main table.target-table tbody tr"));
    expect(rows).toHaveLength(MIXED_HISTORY.length);
    const outcomes = rows.map((tr) => tr.querySelectorAll("td")[1]);
    expect(outcomes.map((td) => td.querySelector(".status-icon")?.getAttribute("aria-label"))).toEqual([
      "up",
      "degraded",
      "down",
      "not measured",
      "not measured",
    ]);
    // The outcome text stays beside the icon.
    expect(outcomes[2].textContent).toContain("down");
    expect(outcomes[4].textContent).toContain("skipped");
  });

  it("the_page_opens_on_the_down_card", async () => {
    // perf (third) is degraded; dns (fifth) goes down. The Down one opens.
    const api = fakeApi();
    const t = shop();
    t.metrics[4].state = "down";
    t.metrics[4].last_outcome = "down";
    t.metrics[4].last_reason = "NXDOMAIN";
    api.targets = [t];
    teardown = renderApp(root);
    await flush();

    expect(cardFor("dns").getAttribute("aria-pressed")).toBe("true");
    expect(cardFor("perf").getAttribute("aria-pressed")).toBe("false");
    expect(api.callsTo("/api/targets/shop/series", "dns")).toHaveLength(1);
    expect(api.callsTo("/api/targets/shop/series", "perf")).toHaveLength(0);
    expect(api.callsTo("/api/targets/shop/history", "dns")).toHaveLength(1);
    expect(chartLabel()).toBe("Lookup time over 24 h");
  });

  it("the_header_reads_the_targets_uptime_not_the_cards", async () => {
    const api = fakeApi();
    api.targetUptime = targetUptime(99.24, 99.86, 99.95);
    // The selected card's own uptime is all 100%: the header must not read it.
    api.uptime = [checkUptime("perf", 100, 100, 100)];
    teardown = renderApp(root);
    await flush();

    const line = (): HTMLElement | null => document.querySelector<HTMLElement>("main .page-header .page-uptime");
    expect(line()?.hidden).toBe(false);
    expect(line()?.textContent).toBe("Up 99.2% 24 h · 99.8% 7 d · 99.9% 30 d");
    expect(document.querySelector("main .page-header")?.textContent).not.toContain("This check");
    expect(api.callsTo("/api/targets/shop/uptime")).toHaveLength(1);

    // Each poll tick reads it again.
    api.targetUptime = targetUptime(50, 99.86, 99.95);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.callsTo("/api/targets/shop/uptime")).toHaveLength(2);
    expect(line()?.textContent).toBe("Up 50.0% 24 h · 99.8% 7 d · 99.9% 30 d");

    // A failed read hides the line and says so in the uptime banner.
    api.targetUptimeError = "store unavailable";
    await vi.advanceTimersByTimeAsync(5_000);
    expect(line()?.hidden).toBe(true);
    expect(mainBanners().some((b) => b.startsWith("Could not load uptime") && b.includes("store unavailable"))).toBe(
      true,
    );
    // The rest of the page stays.
    expect(cards()).toHaveLength(shop().metrics.length);

    // The next good read brings the line back and clears the banner.
    api.targetUptimeError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(line()?.hidden).toBe(false);
    expect(mainBanners().some((b) => b.startsWith("Could not load uptime"))).toBe(false);
  });

  it("a_null_window_reads_no_data", async () => {
    const api = fakeApi();
    api.targetUptime = targetUptime(null, 99.86, null);
    teardown = renderApp(root);
    await flush();

    expect(document.querySelector("main .page-header .page-uptime")?.textContent).toBe(
      "Up no data 24 h · 99.8% 7 d · no data 30 d",
    );
  });

  it("the_chart_card_shows_this_checks_uptime", async () => {
    const api = fakeApi();
    api.targetUptime = targetUptime(99.24, 99.86, 99.95);
    api.uptime = [checkUptime("perf", 100, 100, 100), checkUptime("tls", 98.76, null, 99.5)];
    teardown = renderApp(root);
    await flush();

    const checkLine = (): string | null => {
      const chartCard = document.querySelector("main .chart-card");
      const line = Array.from(chartCard?.querySelectorAll<HTMLElement>("p") ?? []).find((p) =>
        p.textContent?.startsWith("This check:"),
      );
      return line && !line.hidden ? (line.textContent ?? null) : null;
    };
    // perf, the degraded card, is selected.
    expect(checkLine()).toBe("This check: 24 h 100% · 7 d 100% · 30 d 100%");
    // It sits above the chart.
    const chartCard = document.querySelector("main .chart-card")!;
    const box = chartCard.querySelector(".chart-box")!;
    const lineEl = Array.from(chartCard.querySelectorAll("p")).find((p) => p.textContent?.startsWith("This check:"))!;
    expect(lineEl.compareDocumentPosition(box) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    cardFor("tls").click();
    await flush();
    expect(checkLine()).toBe("This check: 24 h 98.7% · 7 d no data · 30 d 99.5%");
  });

  it("history_reasons_are_coloured_by_outcome", async () => {
    const api = fakeApi();
    api.history = MIXED_HISTORY;
    teardown = renderApp(root);
    await flush();

    const reasonCells = Array.from(document.querySelectorAll("main table.target-table tbody tr")).map(
      (tr) => tr.querySelectorAll("td")[3],
    );
    const colour = (td: Element): string[] =>
      ["reason-down", "reason-degraded", "reason-muted"].filter((c) => td.classList.contains(c));
    // up, degraded, down, unmeasured, skipped
    expect(reasonCells.map(colour)).toEqual([
      ["reason-muted"],
      ["reason-degraded"],
      ["reason-down"],
      ["reason-muted"],
      ["reason-muted"],
    ]);

    // Each class takes its colour from the state tokens, and the old
    // everything-is-red rule is gone.
    const rule = (selector: string): string | null =>
      new RegExp(`(^|\\n)${selector.replace(".", "\\.")}\\s*\\{([^}]*)\\}`).exec(styleCss)?.[2] ?? null;
    expect(rule(".reason-down")).toContain("var(--down)");
    expect(rule(".reason-degraded")).toContain("var(--degraded)");
    expect(rule(".reason-muted")).toContain("var(--muted)");
    expect(rule(".reason-cell") ?? "").not.toContain("var(--down)");
  });

  it("card_reasons_are_coloured_by_outcome", async () => {
    const api = fakeApi();
    const t = shop();
    t.metrics[0].state = "down";
    t.metrics[0].last_outcome = "down";
    t.metrics[0].last_reason = "connection refused";
    // tls is degraded with no figure to show, so its sub line is its reason.
    t.metrics[1] = metric("tls", {
      state: "degraded",
      last_outcome: "degraded",
      last_reason: "certificate expires in 6 days",
      declared_samples: [{ name: "days_remaining", unit: "days", label: "Certificate expires in" }],
    });
    t.metrics[4].last_outcome = "unmeasured";
    t.metrics[4].last_reason = "BEACON could not resolve DNS";
    t.metrics[4].beacon_fault_since = ago(60);
    api.targets = [t];
    teardown = renderApp(root);
    await flush();

    const sub = (id: string): Element | null => cardFor(id).querySelector(".metric-card-sub");
    const colour = (id: string): string[] =>
      ["reason-down", "reason-degraded", "reason-muted"].filter((c) => sub(id)?.classList.contains(c));
    expect(sub("uptime")?.textContent).toBe("connection refused");
    expect(colour("uptime")).toEqual(["reason-down"]);
    expect(sub("tls")?.textContent).toBe("certificate expires in 6 days");
    expect(colour("tls")).toEqual(["reason-degraded"]);
    // BEACON's own fault: its reason is context, never red.
    expect(sub("dns")?.textContent).toContain("BEACON could not resolve");
    expect(colour("dns")).toEqual(["reason-muted"]);
    // perf is degraded, but its sub line is figures, not a reason: no state colour.
    expect(sub("perf")?.textContent).toBe("total 232 ms · 512 B");
    expect(colour("perf")).toEqual([]);
  });

  it("keeps_the_last_cards_on_a_failed_poll_under_the_cant_reach_notice", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(cards()).toHaveLength(5);
    expect(mainBanners()).toEqual([]);

    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    expect(mainBanners()).toContain("Can't reach BEACON: database is locked. Showing data from 5s ago.");
    expect(mainBanners().some((t) => t.startsWith("Could not load metrics"))).toBe(false);
    expect(mainBanners().some((t) => t.startsWith("No target named"))).toBe(false);
    expect(document.querySelector<HTMLElement>("main .target-body")?.hidden).toBe(false);
    expect(cards()).toHaveLength(5);
    expect(headline(cardFor("perf"))).toBe("TTFB 65 ms");
    expect(cardFor("perf").getAttribute("aria-pressed")).toBe("true");
    expect(chartLabel()).toBe("First byte over 24 h");

    // The next good tick clears the banner.
    api.statusError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(mainBanners()).toEqual([]);
    expect(cards()).toHaveLength(5);
  });

  it("says no target by that name only once a successful poll lacks it", async () => {
    const api = fakeApi();
    const blog = shop();
    blog.name = "blog";
    api.targets = [blog];
    // The first poll fails: not knowing is not "no such target".
    api.statusError = "connection refused";
    teardown = renderApp(root);
    await flush();

    expect(mainBanners()).toContain("Can't reach BEACON: connection refused.");
    expect(mainBanners().some((t) => t.startsWith("No target named"))).toBe(false);

    api.statusError = null;
    await vi.advanceTimersByTimeAsync(5_000);

    expect(mainBanners()).toContain('No target named "shop".');
    expect(mainBanners().some((t) => t.startsWith("Could not load metrics"))).toBe(false);
    expect(cards()).toHaveLength(0);
    expect(document.querySelector<HTMLElement>("main .target-body")?.hidden).toBe(true);
    expect(api.callsTo("/api/targets/shop/series")).toHaveLength(0);
    expect(api.callsTo("/api/targets/shop/history")).toHaveLength(0);
  });
});

/// The heartbeat target page's Ping URL card, or null when there is none.
function pingCard(): HTMLElement | null {
  return document.querySelector<HTMLElement>("main .ping-card");
}

/// The Ping URL card's Copy button; fails the test when there is none.
function copyButton(): HTMLButtonElement {
  const found = Array.from(pingCard()?.querySelectorAll("button") ?? []).find(
    (b) => b.textContent === "Copy URL" || b.textContent === "Copied",
  );
  expect(found, "a Copy URL button on the Ping URL card").toBeDefined();
  return found!;
}

/// What the Ping URL card says about the last copy.
function copyStatus(): string {
  return pingCard()?.querySelector('[role="status"]')?.textContent ?? "";
}

describe("the target page while BEACON cannot be reached", () => {
  it("no_reload_reports_a_failure_beside_the_notice_and_uptime_loads_on_the_first_good_tick", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    const uptimeReads = (): number => api.callsTo("/api/targets/shop/uptime").length;
    const read = uptimeReads();
    expect(read).toBeGreaterThan(0);

    // BEACON stops answering: the poll goes stale, and any other read
    // would fail too. "Can't reach BEACON" is the one thing said.
    api.statusError = "no answer within 15 s";
    api.targetUptimeError = "no answer within 15 s";
    await vi.advanceTimersByTimeAsync(60_000);
    expect(mainBanners()).toEqual([expect.stringMatching(/^Can't reach BEACON: /)]);
    expect(uptimeReads()).toBe(read);

    // The first good tick reads it again.
    api.statusError = null;
    api.targetUptimeError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(uptimeReads()).toBe(read + 1);
    expect(mainBanners()).toEqual([]);
    expect(document.querySelector<HTMLElement>("main .page-uptime")?.hidden).toBe(false);
  });
});

describe("a target page opened while BEACON is not answering (trace)", () => {
  it("every_failed_load_is_tried_again_when_beacon_answers_and_its_banner_goes", async () => {
    const api = fakeApi();
    api.signals = [
      {
        target: "shop",
        first_at: ago(900),
        last_at: ago(900),
        count: 1,
        plugin: "web-vitals",
        analyst: "baseline",
        severity: "info",
        summary: "Response time changed",
        detail: null,
      },
    ];
    api.analysts = [{ plugin: "web-vitals", analyst: "baseline", status: { state: "learning", seen: 12, needed: 400 } }];
    api.uptime = [checkUptime("tls", 99.5, 99.5, 99.5)];
    window.location.hash = "#/";
    teardown = renderApp(root);
    await flush();

    // BEACON stops answering; then the target's page is opened, from the
    // last list the poll had.
    api.down = true;
    await vi.advanceTimersByTimeAsync(5_000);
    navigate("#/targets/shop");
    await flush();
    const failed = mainBanners();
    expect(failed[0]).toMatch(/^Can't reach BEACON: /);
    for (const what of ["chart", "history", "analyst status", "signals", "uptime"]) {
      expect(failed.some((b) => b.startsWith(`Could not load ${what}:`)), what).toBe(true);
    }

    // BEACON answers again: one poll later every section is drawn and no
    // banner is left, though no new probe came.
    api.down = false;
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(mainBanners()).toEqual([]);
    expect(document.querySelector("main svg.chart")).not.toBeNull();
    expect(document.querySelector('main table[aria-label="History"]')).not.toBeNull();
    expect(document.querySelectorAll("main .signals-card ul.signal-list > li")).toHaveLength(1);
    expect(document.querySelectorAll("main .analyst-status li")).toHaveLength(1);
    expect(document.querySelector<HTMLElement>("main .page-uptime")?.hidden).toBe(false);
    expect(document.body.textContent).toContain("This check:");
  });
});

describe("a heartbeat target's page", () => {
  it("a_heartbeat_target_page_shows_its_ping_url_and_copies_it", async () => {
    const api = fakeApi();
    api.targets = [nightly()];
    api.configs = { nightly: nightlyConfig() };
    const writeText = vi.spyOn(navigator.clipboard, "writeText").mockResolvedValue(undefined);
    await openForm("#/targets/nightly");

    const card = pingCard();
    expect(card, "a Ping URL card").not.toBeNull();
    expect(card!.querySelector("h2")?.textContent).toBe("Ping URL");
    // Above the metric cards.
    const grid = document.querySelector("main .metric-cards")!;
    expect(card!.compareDocumentPosition(grid) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    // The page's own origin plus the path: BEACON may sit behind a proxy.
    const url = `${location.origin}${NIGHTLY_PING_PATH}`;
    const field = card!.querySelector<HTMLInputElement>("input");
    expect(field, "the URL in an input").not.toBeNull();
    expect(field!.value).toBe(url);
    expect(field!.readOnly).toBe(true);
    expect(card!.querySelector(`label[for="${field!.id}"]`)?.textContent?.trim() ?? "").not.toBe("");

    expect(card!.querySelector("pre")?.textContent).toBe(
      `curl -fsS -m 10 --retry 3 --retry-connrefused ${url}\n` +
        `./backup.sh && curl -fsS -m 10 --retry 3 --retry-connrefused ${url} || curl -fsS -m 10 --retry 3 --retry-connrefused ${url}/fail`,
    );
    expect(card!.textContent).toContain('Add --data-raw "$error" to the /fail call to send the reason.');

    const copy = copyButton();
    expect(copy.textContent).toBe("Copy URL");
    copy.click();
    await flush();
    expect(writeText).toHaveBeenCalledWith(url);
    expect(copy.textContent).toBe("Copied");
    expect(copyStatus()).toBe("Copied");
    await vi.advanceTimersByTimeAsync(2_000);
    expect(copy.textContent).toBe("Copy URL");
    expect(copyStatus()).toBe("");

    // Fetched once, not on every poll tick.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.callsTo("/api/targets/nightly/config")).toHaveLength(1);
    expect(pingCard()!.querySelector("input")!.value).toBe(url);
  });

  it("a_refused_clipboard_says_how_to_copy", async () => {
    const api = fakeApi();
    api.targets = [nightly()];
    api.configs = { nightly: nightlyConfig() };
    vi.spyOn(navigator.clipboard, "writeText").mockRejectedValue(new DOMException("denied", "NotAllowedError"));
    await openForm("#/targets/nightly");

    copyButton().click();
    await flush();
    expect(copyStatus()).toBe("Copy failed — select the URL and copy it");

    // No clipboard at all, as on a page served over plain HTTP.
    vi.spyOn(navigator, "clipboard", "get").mockReturnValue(undefined as unknown as Clipboard);
    copyButton().click();
    await flush();
    expect(copyStatus()).toBe("Copy failed — select the URL and copy it");
  });

  it("a_failed_ping_url_load_says_so", async () => {
    const api = fakeApi();
    api.targets = [nightly()];
    api.configError = "config file unreadable";
    await openForm("#/targets/nightly");

    expect(mainBanners().some((b) => b.startsWith("Could not load the ping URL"))).toBe(true);
    expect(pingCard()?.querySelector("input") ?? null).toBeNull();
    // The metric cards still show.
    expect(cards()).toHaveLength(1);
  });

  it("a_url_target_page_fetches_no_config_for_a_ping_card", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);

    expect(cards()).toHaveLength(shop().metrics.length);
    expect(api.calls.filter((c) => c.path.endsWith("/config"))).toEqual([]);
    expect(pingCard()).toBeNull();
  });
});

describe("the target page's Silence menu", () => {
  it("the_target_header_has_its_silence_menu", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const menu = silenceMenu();
    expect(menu).not.toBeNull();
    expect(menu!.tagName).toBe("SELECT");
    expect(menu!.closest(".page-actions")).not.toBeNull();
    expect(Array.from(menu!.options).map((o) => o.value)).toEqual(["", "30m", "1h", "2h", "4h", "custom"]);
  });

  it("choosing_a_preset_silences_this_target", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    const listsBefore = api.calls.filter((c) => c.path === "/api/silences" && c.method === "GET").length;

    const menu = silenceMenu()!;
    menu.value = "1h";
    menu.dispatchEvent(new Event("change"));
    await flush();

    const posts = api.calls.filter((c) => c.path === "/api/silences" && c.method === "POST");
    expect(posts).toHaveLength(1);
    expect(posts[0].body).toEqual({ target: "shop", duration: "1h" });
    // The list reloads, and the new silence badges the header.
    expect(api.calls.filter((c) => c.path === "/api/silences" && c.method === "GET").length).toBeGreaterThan(
      listsBefore,
    );
    expect(headerBadges()).toHaveLength(1);
    expect(menu.value).toBe("");
  });

  it("an_active_silence_shows_its_badge_and_end_button", async () => {
    const api = fakeApi();
    const held = activeSilence(7, "shop", "deploy");
    // Another target's silence badges nothing here.
    api.silences = [held, activeSilence(8, "blog")];
    teardown = renderApp(root);
    await flush();

    const badges = headerBadges();
    expect(badges).toHaveLength(1);
    expect(badges[0].textContent).toBe(badgeText(held, new Date(NOW)));
    expect(badges[0].title).toContain("shop is silenced.");
    expect(badges[0].title).toContain("Reason: deploy");

    const end = document.querySelector<HTMLButtonElement>("main .page-header button.silence-end");
    expect(end).not.toBeNull();
    end!.click();
    await flush();

    const deletes = api.calls.filter((c) => c.method === "DELETE");
    expect(deletes.map((c) => c.path)).toEqual(["/api/silences/7"]);
    // Re-rendered from the reloaded list: the badge is gone.
    expect(headerBadges()).toHaveLength(0);
  });

  it("an_all_targets_silence_badges_this_target_too", async () => {
    const api = fakeApi();
    const all = activeSilence(9, null);
    api.silences = [all];
    teardown = renderApp(root);
    await flush();

    const badges = headerBadges();
    expect(badges).toHaveLength(1);
    expect(badges[0].textContent).toBe(badgeText(all, new Date(NOW)));
    expect(badges[0].title).toContain("Every target is silenced.");
  });

  // Regression guards: the messages and rules that moved with the controls
  // from the dashboard into silence-controls.ts, driven on this page.
  it("a_failed_silence_says_so_under_the_header", async () => {
    const api = fakeApi();
    api.createError = "database is locked";
    teardown = renderApp(root);
    await flush();

    choose("1h");
    await flush();

    expect(underHeaderBanners()).toEqual(["Could not silence shop: database is locked."]);
    expect(headerBadges()).toHaveLength(0);

    // The next good call clears it.
    api.createError = null;
    choose("1h");
    await flush();
    expect(underHeaderBanners()).toEqual([]);
    expect(headerBadges()).toHaveLength(1);
  });

  it("custom_opens_the_window_form_for_this_target", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(openSilenceForm()).toBeNull();

    choose("custom");
    await flush();

    const form = openSilenceForm();
    expect(form).not.toBeNull();
    expect(form!.querySelector(".silence-form-title")?.textContent).toBe("Silence shop");
    expect(api.calls.filter((c) => c.method === "POST")).toHaveLength(0);

    const [start, end, reason] = Array.from(form!.querySelectorAll("input"));
    // An hour from now, in local time.
    expect(new Date(start.value).getTime()).toBe(NOW);
    expect(new Date(end.value).getTime()).toBe(NOW + 3_600_000);
    reason.value = "deploy";
    form!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    const posts = api.calls.filter((c) => c.path === "/api/silences" && c.method === "POST");
    expect(posts.map((c) => c.body)).toEqual([
      {
        target: "shop",
        starts_at: new Date(NOW).toISOString(),
        ends_at: new Date(NOW + 3_600_000).toISOString(),
        reason: "deploy",
      },
    ]);
    expect(openSilenceForm()).toBeNull();
    expect(headerBadges()).toHaveLength(1);
  });

  it("a_custom_window_without_a_start_says_so_and_sends_nothing", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    choose("custom");
    await flush();
    const form = openSilenceForm()!;
    form.querySelector("input")!.value = "";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(underHeaderBanners()).toEqual(["Give the silence a start and an end."]);
    expect(api.calls.filter((c) => c.method === "POST")).toHaveLength(0);
    expect(openSilenceForm()).not.toBeNull();
  });

  it("ending_a_silence_already_ended_counts_as_ended", async () => {
    const api = fakeApi();
    api.silences = [activeSilence(7, "shop")];
    api.endGone = true;
    teardown = renderApp(root);
    await flush();
    expect(headerBadges()).toHaveLength(1);

    document.querySelector<HTMLButtonElement>("main .page-header button.silence-end")!.click();
    await flush();

    expect(api.calls.filter((c) => c.method === "DELETE").map((c) => c.path)).toEqual(["/api/silences/7"]);
    expect(underHeaderBanners()).toEqual([]);
    expect(headerBadges()).toHaveLength(0);
  });

  it("a_failed_end_says_so_and_keeps_the_badge", async () => {
    const api = fakeApi();
    api.silences = [activeSilence(7, "shop")];
    api.endError = "database is locked";
    teardown = renderApp(root);
    await flush();

    document.querySelector<HTMLButtonElement>("main .page-header button.silence-end")!.click();
    await flush();

    expect(underHeaderBanners()).toEqual(["Could not end the silence: database is locked."]);
    expect(headerBadges()).toHaveLength(1);
  });

  it("a_failed_silences_load_keeps_the_last_badge_and_says_so", async () => {
    const api = fakeApi();
    api.silences = [activeSilence(7, "shop")];
    teardown = renderApp(root);
    await flush();
    expect(headerBadges()).toHaveLength(1);

    api.silencesError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    expect(underHeaderBanners()).toEqual([
      "Could not load silences: database is locked. Showing the last list loaded; retrying.",
    ]);
    // Never an empty list shown as if nothing were silenced.
    expect(headerBadges()).toHaveLength(1);

    api.silencesError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(underHeaderBanners()).toEqual([]);
    expect(headerBadges()).toHaveLength(1);
  });
});

/// The web-vitals and network manifests as /api/plugins serves them, one
/// setting each: web-vitals applies to URL targets and network to hosts.
const FORM_MANIFESTS: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web vitals",
    settings_schema: [
      { key: "warn_days", label: "TLS warn days", kind: { integer: { min: 1, max: 365 } }, help: null, metric_id: "tls", default: null },
    ],
    target_kinds: ["url"],
  },
  {
    plugin_id: "network",
    nav_label: "Network",
    settings_schema: [
      { key: "count", label: "Pings per check", kind: { integer: { min: 1, max: 20 } }, help: null, metric_id: "ping", default: null },
    ],
    target_kinds: ["host"],
  },
  {
    plugin_id: "heartbeat",
    nav_label: "Heartbeat",
    settings_schema: [
      { key: "period", label: "Expected every", kind: "duration", help: null, metric_id: "checkin", default: null },
    ],
    target_kinds: ["heartbeat"],
  },
];

/// The host target "db" as `GET /api/targets/db/config` answers it.
function dbConfig(): TargetConfigView {
  return {
    name: "db",
    url: "",
    url_redacted: false,
    kind: "host",
    host: "db.internal",
    port: 5432,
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
    settings: { network: { ping: { count: 3 } } },
  };
}

/// A fake BEACON API for the add/edit form behind a stubbed global `fetch`:
/// the poll's status, the plugin manifests, `config`'s own section, and a
/// create or edit that succeeds, or answers with `opts.save()` when given,
/// or never answers when `opts.hang` is set.
/// Returns the create and edit calls, in order.
function formApi(
  config: TargetConfigView | null = null,
  opts: { save?: () => Response; hang?: boolean } = {},
): { method: string; path: string; body: unknown }[] {
  const saves: { method: string; path: string; body: unknown }[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (path === "/api/status") return Promise.resolve(json([shop()]));
    if (path === "/api/plugins") return Promise.resolve(json(FORM_MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (config !== null && decodeURIComponent(path) === `/api/targets/${config.name}/config`) return Promise.resolve(json(config));
    if ((method === "POST" && path === "/api/targets") || (method === "PUT" && path.startsWith("/api/targets/"))) {
      saves.push({ method, path, body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined });
      if (opts.hang) return new Promise<Response>(() => {});
      return Promise.resolve(opts.save?.() ?? new Response(null, { status: 204 }));
    }
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return saves;
}

/// The target page header's Delete button.
function deleteButton(): HTMLButtonElement {
  const del = Array.from(document.querySelectorAll<HTMLButtonElement>("main .page-header button")).find(
    (b) => b.textContent === "Delete",
  );
  expect(del, "the Delete button").toBeDefined();
  return del!;
}

/// Mount the app on `hash` (the add or an edit form).
async function openForm(hash: string): Promise<void> {
  // A fresh fake clock for each mounted form.
  vi.useRealTimers();
  window.location.hash = hash;
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  teardown = renderApp(root);
  await flush();
}

/// The target form; fails the test when there is none.
function targetForm(): HTMLFormElement {
  const form = document.querySelector<HTMLFormElement>("main form.target-form");
  expect(form, "the target form").not.toBeNull();
  return form!;
}

/// The "What to check" radio for `kind`; fails the test when there is none.
function kindRadio(kind: TargetKind): HTMLInputElement {
  const radio = targetForm().querySelector<HTMLInputElement>(`input[type="radio"][value="${kind}"]`);
  expect(radio, `a ${kind} radio`).not.toBeNull();
  return radio!;
}

/// Choose `kind` as an operator does, by clicking its radio.
function chooseKind(kind: TargetKind): void {
  kindRadio(kind).click();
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

/// Submit the form and let the save land.
async function submitForm(): Promise<void> {
  targetForm().dispatchEvent(new Event("submit", { cancelable: true, bubbles: true }));
  await flush();
}

/// Save as an operator does, by clicking the form's submit button: the
/// browser's constraint validation runs first and can refuse the submit.
async function clickSave(): Promise<void> {
  const save = targetForm().querySelector<HTMLButtonElement>('button[type="submit"]');
  expect(save, "the form's submit button").not.toBeNull();
  save!.click();
  await flush();
}

/// The shown field error under the input with id `id`, or null.
function fieldErrorFor(id: string): string | null {
  const error = document.getElementById(`${id}-error`);
  return error !== null && shown(error) ? error.textContent : null;
}

/// The ids of the five "What stands behind it" inputs, in form order.
const SCOPE_IDS = [
  "field-scope-guest",
  "field-scope-node",
  "field-scope-exporter",
  "field-scope-units",
  "field-scope-containers",
];

/// What stands behind "db": a container on pve, and a unit and a container
/// its host target's exporter reports.
const DB_SCOPE: ScopeFields = {
  guest: "pve1/ct/101",
  node: null,
  exporter: "media-ct",
  units: ["media.service"],
  containers: ["media"],
};

/// The "What stands behind it" group; fails the test when there is none.
function scopeGroup(): HTMLElement {
  const heading = Array.from(targetForm().querySelectorAll("section.advanced-group > h3")).find(
    (h) => h.textContent === "What stands behind it",
  );
  expect(heading, 'a "What stands behind it" heading').toBeDefined();
  return heading!.parentElement!;
}

describe("the target form's What stands behind it", () => {
  it("the_group_sits_in_advanced_with_five_labelled_fields", async () => {
    formApi(dbConfig());
    await openForm("#/targets/db/edit");

    const group = scopeGroup();
    const details = targetForm().querySelector<HTMLDetailsElement>("details.advanced")!;
    expect(details.contains(group), "the group is inside Advanced").toBe(true);
    expect(Array.from(group.querySelectorAll("input")).map((i) => i.id)).toEqual(SCOPE_IDS);
    expect(SCOPE_IDS.map((id) => targetForm().querySelector(`label[for="${id}"]`)?.textContent)).toEqual([
      "Proxmox guest",
      "Proxmox node",
      "Host target with the exporter",
      "systemd units",
      "Docker containers",
    ]);
    // No field has a default: each placeholder says the kind of value.
    expect(SCOPE_IDS.map((id) => input(id).placeholder)).toEqual([
      "node/ct or vm/id, e.g. pve1/ct/101",
      "node name, e.g. pve1",
      "a host target's name, e.g. media-ct",
      "e.g. media.service, mosquitto.service",
      "e.g. media, mosquitto",
    ]);
    expect(SCOPE_IDS.map((id) => input(id).value)).toEqual(["", "", "", "", ""]);
    expect(SCOPE_IDS.every((id) => !input(id).disabled && shown(input(id)))).toBe(true);

    // First in Advanced, before the tuning fields.
    const follows = (a: Element, b: Element): boolean =>
      (a.compareDocumentPosition(b) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0;
    expect(details.firstElementChild?.nextElementSibling?.contains(group), "first in Advanced").toBe(true);
    expect(follows(group, input("field-timeout")), "before the tuning fields").toBe(true);

    // Nothing in Advanced is configured, so it stays closed.
    expect(details.open).toBe(false);
  });

  it("it_opens_on_the_configured_scope_and_advanced_opens_by_itself", async () => {
    formApi({ ...dbConfig(), scope: { ...DB_SCOPE, containers: ["media", "go2rtc"] } });
    await openForm("#/targets/db/edit");

    expect(SCOPE_IDS.map((id) => input(id).value)).toEqual([
      "pve1/ct/101",
      "",
      "media-ct",
      "media.service",
      "media, go2rtc",
    ]);
    // A configured scope is never tucked away.
    expect(targetForm().querySelector<HTMLDetailsElement>("details.advanced")?.open).toBe(true);
  });

  it("an_untouched_scope_is_left_out_of_the_save", async () => {
    const saves = formApi({ ...dbConfig(), scope: DB_SCOPE });
    await openForm("#/targets/db/edit");
    expect(input("field-scope-guest").value).toBe("pve1/ct/101");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal", port: 5432 }]);
  });

  it("a_typed_scope_is_saved", async () => {
    const saves = formApi(dbConfig());
    await openForm("#/targets/db/edit");
    typeInto("field-scope-guest", "pve1/ct/101");
    typeInto("field-scope-exporter", "media-ct");
    typeInto("field-scope-units", "media.service");
    typeInto("field-scope-containers", "media, go2rtc");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([
      {
        name: "db",
        host: "db.internal",
        port: 5432,
        scope: {
          guest: "pve1/ct/101",
          node: null,
          exporter: "media-ct",
          units: ["media.service"],
          containers: ["media", "go2rtc"],
        },
      },
    ]);
  });

  it("a_new_target_sends_a_scope_only_when_one_is_typed", async () => {
    const saves = formApi();
    await openForm("#/targets/new");
    chooseKind("host");
    typeInto("field-name", "cam");
    typeInto("field-host", "10.0.0.50");
    await submitForm();
    typeInto("field-scope-guest", "pve/vm/200");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([
      { name: "cam", host: "10.0.0.50" },
      {
        name: "cam",
        host: "10.0.0.50",
        scope: { guest: "pve/vm/200", node: null, exporter: null, units: [], containers: [] },
      },
    ]);
  });

  it("blanking_every_field_sends_null", async () => {
    const saves = formApi({ ...dbConfig(), scope: DB_SCOPE });
    await openForm("#/targets/db/edit");
    for (const id of SCOPE_IDS) typeInto(id, "");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal", port: 5432, scope: null }]);
  });

  it("a_heartbeat_hides_the_group_and_sends_no_scope", async () => {
    const saves = formApi({ ...dbConfig(), scope: DB_SCOPE });
    await openForm("#/targets/db/edit");
    typeInto("field-scope-guest", "pve/ct/999");
    chooseKind("heartbeat");

    // A heartbeat is never diagnosed. Hidden and disabled, the group is
    // not sent, so the configured scope is kept.
    expect(shown(scopeGroup())).toBe(false);
    expect(SCOPE_IDS.every((id) => input(id).disabled)).toBe(true);
    await submitForm();
    expect(saves).toHaveLength(1);
    expect(saves[0].body).not.toHaveProperty("scope");

    // Back on a host, the group is shown and sent again.
    chooseKind("host");
    expect(shown(scopeGroup())).toBe(true);
    expect(SCOPE_IDS.every((id) => !input(id).disabled)).toBe(true);
    await submitForm();
    expect(saves[1].body).toHaveProperty("scope", { ...DB_SCOPE, guest: "pve/ct/999" });
  });

  it("a_failed_config_load_never_sends_a_scope", async () => {
    const saves = realFormApi({ configError: true });
    await openForm("#/targets/db/edit");

    // The form never saw the configured scope: its four blank fields are
    // not "no scope", and cannot be typed in.
    expect(SCOPE_IDS.every((id) => input(id).disabled)).toBe(true);
    // Even a value put there some other way is not sent.
    input("field-scope-guest").value = "pve1/ct/101";
    await submitForm();

    expect(saves).toHaveLength(1);
    expect(saves[0].body).not.toHaveProperty("scope");
  });

  it("a_refused_scope_is_shown_under_its_field", async () => {
    // The server's own words: see `a_scope_the_daemon_would_report_or_ignore_is_refused`
    // in crates/core/tests/api_targets_say_what_stands_behind_them.rs.
    const refusal = `target 'db' is invalid: [target.scope] guest "pve/105" is not <node>/<ct|vm>/<vmid>, as in "pve1/ct/101"`;
    const saves = formApi(dbConfig(), { save: () => new Response(refusal, { status: 400 }) });
    await openForm("#/targets/db/edit");
    expect(targetForm().querySelector<HTMLDetailsElement>("details.advanced")?.open).toBe(false);
    typeInto("field-scope-guest", "pve/105");
    await submitForm();

    expect(saves).toHaveLength(1);
    expect(fieldErrorFor("field-scope-guest")).toBe(
      'guest "pve/105" is not <node>/<ct|vm>/<vmid>, as in "pve1/ct/101"',
    );
    expect(input("field-scope-guest").getAttribute("aria-invalid")).toBe("true");
    expect(input("field-scope-guest").getAttribute("aria-describedby")).toContain("field-scope-guest-error");
    expect(fieldErrorFor("field-scope-exporter")).toBeNull();
    // The field is in Advanced, which opens so the refusal is seen.
    expect(targetForm().querySelector<HTMLDetailsElement>("details.advanced")?.open).toBe(true);
    // The banner still carries the whole message.
    expect(mainBanners()).toEqual([`Could not save target: ${refusal}`]);

    // The next save clears it.
    await submitForm();
    expect(saves).toHaveLength(2);
  });

  it("a_refusal_about_the_exporter_or_the_lists_is_shown_under_the_exporter", async () => {
    const refusal = `target 'db' is invalid: [target.scope] exporter "app01" is not a running target`;
    formApi(dbConfig(), { save: () => new Response(refusal, { status: 400 }) });
    await openForm("#/targets/db/edit");
    typeInto("field-scope-exporter", "app01");
    typeInto("field-scope-units", "media.service");
    await submitForm();

    expect(fieldErrorFor("field-scope-exporter")).toBe('exporter "app01" is not a running target');
    expect(fieldErrorFor("field-scope-guest")).toBeNull();
  });
});

describe("the target form", () => {
  it("the_host_choice_shows_host_and_port_and_hides_web_settings", async () => {
    formApi();
    await openForm("#/targets/new");

    // A new target starts as a website.
    expect(kindRadio("url").checked).toBe(true);
    expect(shown(input("field-url"))).toBe(true);
    expect(input("field-url").required).toBe(true);
    expect(shown(input("field-host"))).toBe(false);
    expect(shown(input("field-port"))).toBe(false);
    expect(settingsShown("Web vitals")).toBe(true);
    expect(settingsShown("Network")).toBe(false);

    chooseKind("host");

    expect(kindRadio("host").checked).toBe(true);
    expect(shown(input("field-host"))).toBe(true);
    expect(shown(input("field-port"))).toBe(true);
    expect(input("field-port").getAttribute("inputmode")).toBe("numeric");
    expect(input("field-port").required, "the port is optional").toBe(false);
    expect(shown(input("field-url"))).toBe(false);
    expect(input("field-url").required, "a hidden URL never blocks the save").toBe(false);
    expect(settingsShown("Web vitals")).toBe(false);
    expect(settingsShown("Network")).toBe(true);

    chooseKind("url");
    expect(shown(input("field-url"))).toBe(true);
    expect(shown(input("field-host"))).toBe(false);
    expect(settingsShown("Web vitals")).toBe(true);
    expect(settingsShown("Network")).toBe(false);
  });

  it("editing_a_host_target_opens_on_host_with_its_values", async () => {
    formApi(dbConfig());
    await openForm("#/targets/db/edit");

    expect(kindRadio("host").checked).toBe(true);
    expect(kindRadio("url").checked).toBe(false);
    expect(input("field-host").value).toBe("db.internal");
    expect(input("field-port").value).toBe("5432");
    expect(shown(input("field-host"))).toBe(true);
    expect(shown(input("field-url"))).toBe(false);
    expect(settingsShown("Network")).toBe(true);
    expect(settingsShown("Web vitals")).toBe(false);
    expect(input("settings-schema-field-ping-count").value).toBe("3");
  });

  it("clearing_a_host_port_on_edit_sends_null", async () => {
    // An absent port keeps the configured one, so a Port emptied on an
    // edit must say so with `null` to remove it.
    const saves = formApi(dbConfig());
    await openForm("#/targets/db/edit");

    typeInto("field-port", "");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal", port: null }]);
  });

  it("saving_a_host_sends_host_and_port_and_no_url", async () => {
    const saves = formApi();
    await openForm("#/targets/new");

    // Typed while a website, then abandoned: none of it is sent.
    typeInto("field-url", "https://db.example.com/");
    typeInto("settings-schema-field-tls-warn_days", "30");

    chooseKind("host");
    typeInto("field-name", "db");
    typeInto("field-host", " db.internal ");
    typeInto("field-port", "5432");
    typeInto("settings-schema-field-ping-count", "3");
    await submitForm();

    expect(saves).toEqual([
      {
        method: "POST",
        path: "/api/targets",
        body: { name: "db", host: "db.internal", port: 5432, settings: { network: { ping: { count: 3 } } } },
      },
    ]);
  });

  it("saving_a_website_sends_no_host", async () => {
    const saves = formApi();
    await openForm("#/targets/new");

    // Typed while a host, then abandoned: none of it is sent.
    chooseKind("host");
    typeInto("field-host", "db.internal");
    typeInto("field-port", "5432");
    typeInto("settings-schema-field-ping-count", "3");

    chooseKind("url");
    typeInto("field-name", "shop2");
    typeInto("field-url", "https://example.com/");
    await submitForm();

    expect(saves).toEqual([{ method: "POST", path: "/api/targets", body: { name: "shop2", url: "https://example.com/" } }]);

    // A host with no port sends no port.
    const again = formApi();
    teardown?.();
    root.replaceChildren();
    await openForm("#/targets/new");
    chooseKind("host");
    typeInto("field-name", "db");
    typeInto("field-host", "10.0.0.5");
    await submitForm();
    expect(again.map((s) => s.body)).toEqual([{ name: "db", host: "10.0.0.5" }]);
  });

  it("a_port_in_the_host_field_shows_an_error_and_does_not_submit", async () => {
    const saves = formApi();
    await openForm("#/targets/new");
    chooseKind("host");
    typeInto("field-name", "db");

    typeInto("field-host", "db.internal:5432");
    await submitForm();
    expect(saves).toEqual([]);
    expect(fieldErrorFor("field-host")).toMatch(/Port/);
    expect(input("field-host").getAttribute("aria-invalid")).toBe("true");

    typeInto("field-host", "db.internal");
    typeInto("field-port", "70000");
    await submitForm();
    expect(saves).toEqual([]);
    expect(fieldErrorFor("field-host")).toBeNull();
    expect(fieldErrorFor("field-port")).toMatch(/1-65535/);

    typeInto("field-port", "5432");
    await submitForm();
    expect(fieldErrorFor("field-port")).toBeNull();
    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal", port: 5432 }]);
  });

  it("an_invalid_value_in_the_hidden_kinds_settings_never_blocks_the_save", async () => {
    const saves = formApi();
    await openForm("#/targets/new");

    // Out of range while a website, then abandoned for a host: the hidden
    // field is not checked by the browser, so the save still goes through.
    // The form is checked before the save: a saved target navigates to its
    // page, and the form is gone once that hashchange is delivered.
    typeInto("settings-schema-field-tls-warn_days", "500");
    chooseKind("host");
    typeInto("field-name", "db");
    typeInto("field-host", "db.internal");
    expect(targetForm().checkValidity()).toBe(true);
    expect(input("settings-schema-field-tls-warn_days").disabled, "a hidden setting is out of the form").toBe(true);
    expect(input("settings-schema-field-ping-count").disabled).toBe(false);
    await clickSave();
    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal" }]);

    // The other way round: a host's out-of-range setting, then a website.
    const again = formApi();
    teardown?.();
    root.replaceChildren();
    await openForm("#/targets/new");
    chooseKind("host");
    typeInto("settings-schema-field-ping-count", "500");
    chooseKind("url");
    typeInto("field-name", "shop2");
    typeInto("field-url", "https://example.com/");
    expect(targetForm().checkValidity()).toBe(true);
    expect(input("settings-schema-field-ping-count").disabled).toBe(true);
    expect(input("settings-schema-field-tls-warn_days").disabled).toBe(false);
    await clickSave();
    expect(again.map((s) => s.body)).toEqual([{ name: "shop2", url: "https://example.com/" }]);
  });

  it("a_blanked_setting_stays_blank_across_a_kind_switch", async () => {
    // Clear is gone: emptying a configured setting removes it on save, and
    // a detour through another kind neither refills nor drops it.
    const saves = formApi(dbConfig());
    await openForm("#/targets/db/edit");

    typeInto("settings-schema-field-ping-count", "");

    chooseKind("url");
    chooseKind("host");
    expect(input("settings-schema-field-ping-count").value).toBe("");
    expect(input("settings-schema-field-ping-count").disabled).toBe(false);
    await clickSave();
    expect(saves.map((s) => s.body)).toEqual([
      { name: "db", host: "db.internal", port: 5432, settings: { network: { ping: { count: null } } } },
    ]);
  });

  it("switching_a_host_target_to_a_website_requires_a_url", async () => {
    const saves = formApi(dbConfig());
    await openForm("#/targets/db/edit");

    chooseKind("url");
    expect(input("field-url").required).toBe(true);
    await submitForm();
    // A blank URL would keep the configured host: never saved as a website.
    expect(saves).toEqual([]);
    expect(fieldErrorFor("field-url")).not.toBeNull();

    typeInto("field-url", "https://db.example.com/");
    await submitForm();
    expect(fieldErrorFor("field-url")).toBeNull();
    expect(saves).toEqual([
      { method: "PUT", path: "/api/targets/db", body: { name: "db", url: "https://db.example.com/" } },
    ]);
  });

  it("the_heartbeat_choice_hides_address_fields_and_shows_its_settings", async () => {
    formApi();
    await openForm("#/targets/new");
    const note = (): HTMLElement | undefined =>
      Array.from(targetForm().querySelectorAll<HTMLElement>(".note")).find(
        (n) => n.textContent === "BEACON makes a secret check-in URL for this target when you save.",
      );
    expect(note() === undefined || !shown(note()!), "no check-in note for a website").toBe(true);

    chooseKind("heartbeat");

    expect(kindRadio("heartbeat").checked).toBe(true);
    expect(kindRadio("url").checked).toBe(false);
    for (const id of ["field-url", "field-host", "field-port"]) {
      expect(shown(input(id)), id).toBe(false);
      expect(input(id).required, `a hidden ${id} never blocks the save`).toBe(false);
    }
    expect(note(), "the check-in note").toBeDefined();
    expect(shown(note()!)).toBe(true);
    expect(settingsShown("Heartbeat")).toBe(true);
    expect(settingsShown("Web vitals")).toBe(false);
    expect(settingsShown("Network")).toBe(false);

    chooseKind("url");
    expect(shown(input("field-url"))).toBe(true);
    expect(shown(note()!)).toBe(false);
    expect(settingsShown("Heartbeat")).toBe(false);
    expect(settingsShown("Web vitals")).toBe(true);
  });

  it("saving_a_heartbeat_sends_heartbeat_true_and_no_address", async () => {
    const saves = formApi();
    await openForm("#/targets/new");

    // Typed while a website and a host, then abandoned: none of it is sent.
    typeInto("field-url", "https://db.example.com/");
    typeInto("settings-schema-field-tls-warn_days", "30");
    chooseKind("host");
    typeInto("field-host", "db.internal");
    typeInto("field-port", "5432");

    chooseKind("heartbeat");
    typeInto("field-name", "nightly");
    typeInto("settings-schema-field-checkin-period", "1d");
    expect(targetForm().checkValidity()).toBe(true);
    await clickSave();

    expect(saves).toEqual([
      {
        method: "POST",
        path: "/api/targets",
        body: { name: "nightly", heartbeat: true, settings: { heartbeat: { checkin: { period: "1d" } } } },
      },
    ]);
  });

  it("editing_a_heartbeat_target_opens_on_heartbeat", async () => {
    const saves = formApi(nightlyConfig());
    await openForm("#/targets/nightly/edit");

    expect(kindRadio("heartbeat").checked).toBe(true);
    expect(kindRadio("url").checked).toBe(false);
    expect(shown(input("field-url"))).toBe(false);
    expect(shown(input("field-host"))).toBe(false);
    expect(settingsShown("Heartbeat")).toBe(true);
    expect(settingsShown("Web vitals")).toBe(false);
    expect(input("settings-schema-field-checkin-period").value).toBe("1d");

    // Saved unchanged, it stays a heartbeat (and keeps its token).
    await clickSave();
    expect(saves).toEqual([{ method: "PUT", path: "/api/targets/nightly", body: { name: "nightly", heartbeat: true } }]);
  });

  it("switching_a_heartbeat_target_to_a_website_requires_a_url", async () => {
    const saves = formApi(nightlyConfig());
    await openForm("#/targets/nightly/edit");

    chooseKind("url");
    expect(input("field-url").required).toBe(true);
    await submitForm();
    // A blank URL would keep the heartbeat: never saved as a website.
    expect(saves).toEqual([]);
    expect(fieldErrorFor("field-url")).not.toBeNull();
  });
});

/// The real plugins' manifests, as `/api/plugins` serves them.
const MANIFESTS = generatedManifests as unknown as UiManifest[];

/// `GET /api/settings` as a daemon with the stock defaults answers it.
function defaultSettings(): SettingsResponse {
  return {
    defaults: {
      interval: "30s",
      timeout: "10s",
      connect_timeout: "5s",
      failure_threshold: 3,
      recovery_threshold: 2,
      degraded_threshold: 3,
      alert_cooldown: "15m",
    },
    notifiers: [],
    webhook_follow_ups: false,
    email: null,
  };
}

/// A fake BEACON API for the form with the real manifests: the poll's
/// status, `/api/plugins`, `/api/settings` (`settings` answers, or a 401 or
/// 500 when so named), `config`'s own section (or a 500 for every config
/// when `configError`), and a save that succeeds. Returns the saves.
function realFormApi(
  opts: {
    config?: TargetConfigView | null;
    configError?: boolean;
    settings?: SettingsResponse | 401 | 500;
    manifests?: UiManifest[];
  } = {},
): { method: string; path: string; body: unknown }[] {
  const saves: { method: string; path: string; body: unknown }[] = [];
  const settings = opts.settings ?? defaultSettings();
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (path === "/api/status") return Promise.resolve(json([shop()]));
    if (path === "/api/plugins") return Promise.resolve(json(opts.manifests ?? MANIFESTS));
    if (path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    if (path === "/api/settings" && method === "GET") {
      if (settings === 401) return Promise.resolve(new Response(null, { status: 401 }));
      if (settings === 500) return Promise.resolve(new Response("store unavailable", { status: 500 }));
      return Promise.resolve(json(settings));
    }
    if (method === "GET" && /^\/api\/targets\/[^/]+\/config$/.test(path)) {
      if (opts.configError) return Promise.resolve(new Response("store unavailable", { status: 500 }));
      if (opts.config && path === `/api/targets/${opts.config.name}/config`) return Promise.resolve(json(opts.config));
    }
    if ((method === "POST" && path === "/api/targets") || (method === "PUT" && path.startsWith("/api/targets/"))) {
      saves.push({ method, path, body: typeof init?.body === "string" ? JSON.parse(init.body) : undefined });
      return Promise.resolve(new Response(null, { status: 204 }));
    }
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return saves;
}

/// The form's Advanced disclosure; fails the test when there is none.
function advanced(): HTMLDetailsElement {
  const details = targetForm().querySelector<HTMLDetailsElement>("details.advanced");
  expect(details, "an Advanced disclosure").not.toBeNull();
  return details!;
}

/// The URL target "shop" as `GET /api/targets/shop/config` answers it.
const SHOP_FORM_CONFIG: TargetConfigView = {
  ...dbConfig(),
  name: "shop",
  url: "https://shop.example.com/",
  kind: "url",
  host: null,
  port: null,
  settings: {},
};

/// The core tuning fields' input ids.
const CORE_IDS = [
  "field-timeout",
  "field-failure_threshold",
  "field-recovery_threshold",
  "field-degraded_threshold",
  "field-alert_cooldown",
];

/// The input ids of every `interval` field in `plugin`'s manifest.
function intervalIds(plugin: string): string[] {
  const manifest = MANIFESTS.find((m) => m.plugin_id === plugin)!;
  return manifest.settings_schema
    .filter((f) => f.key === "interval")
    .map((f) => `settings-schema-field-${f.metric_id}-${f.key}`);
}

describe("the target form's defaults and blank fields", () => {
  it("placeholders_show_the_real_defaults", async () => {
    realFormApi();
    await openForm("#/targets/new");
    chooseKind("host");

    // Core fields: from /api/settings's defaults.
    expect(input("field-timeout").placeholder).toBe("10s (default)");
    expect(input("field-failure_threshold").placeholder).toBe("3 (default)");
    expect(input("field-recovery_threshold").placeholder).toBe("2 (default)");
    expect(input("field-alert_cooldown").placeholder).toBe("15m (default)");
    // Plugin fields: from the manifest's own default.
    expect(input("settings-schema-field-cpu-interval").placeholder).toBe("30s (default)");
    expect(input("settings-schema-field-ping-count").placeholder).toBe("5 (default)");
    // A field with no default keeps its kind hint.
    expect(input("settings-schema-field-cpu-down_above").placeholder).not.toMatch(/default/);

    // One note says what a blank field does.
    const notes = Array.from(targetForm().querySelectorAll(".note")).map((n) => n.textContent);
    expect(notes.filter((n) => n === "A blank field uses the default shown.")).toHaveLength(1);
  });

  it("blanking_a_configured_field_sends_null", async () => {
    const saves = realFormApi({
      config: { ...dbConfig(), timeout: "20s", settings: { network: { ping: { count: 3 } } } },
    });
    await openForm("#/targets/db/edit");
    expect(input("field-timeout").value).toBe("20s");

    typeInto("field-timeout", "");
    typeInto("field-port", "");
    typeInto("settings-schema-field-ping-count", "");
    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([
      { name: "db", host: "db.internal", port: null, timeout: null, settings: { network: { ping: { count: null } } } },
    ]);
  });

  it("an_unconfigured_blank_field_is_omitted", async () => {
    // Nothing configured but the port and one ping count: every blank field
    // is left out, and the untouched configured ones are not resent.
    const saves = realFormApi({ config: dbConfig() });
    await openForm("#/targets/db/edit");

    await submitForm();

    expect(saves.map((s) => s.body)).toEqual([{ name: "db", host: "db.internal", port: 5432 }]);
  });

  it("a_failed_config_load_sends_no_nulls", async () => {
    // The edit form could not read db's section: every field is blank, and
    // a blank field must never remove a value the form never saw.
    const saves = realFormApi({ configError: true });
    await openForm("#/targets/db/edit");
    expect(mainBanners().join(" ")).toContain("Could not load this target's configuration");

    chooseKind("host");
    typeInto("field-host", "db.internal");
    await submitForm();

    expect(saves).toHaveLength(1);
    expect(saves[0]!.body).toEqual({ name: "db", host: "db.internal" });
    expect(JSON.stringify(saves[0]!.body)).not.toContain("null");
  });

  it("defaults_unavailable_still_saves", async () => {
    for (const failure of [401, 500] as const) {
      const saves = realFormApi({ settings: failure });
      teardown?.();
      root.replaceChildren();
      await openForm("#/targets/new");

      // No token prompt and no error: the core fields fall back to hints.
      expect(document.querySelector(".token-card"), `${failure}: no token prompt`).toBeNull();
      expect(input("field-timeout").placeholder, `${failure}`).toBe("duration, e.g. 30s");
      expect(input("field-failure_threshold").placeholder, `${failure}`).toBe("whole number, e.g. 3");
      // Plugin defaults do not depend on /api/settings.
      expect(input("settings-schema-field-tls-interval").placeholder).toBe("1h (default)");

      typeInto("field-name", "shop2");
      typeInto("field-url", "https://example.com/");
      await submitForm();
      expect(saves.map((s) => s.body), `${failure}`).toEqual([{ name: "shop2", url: "https://example.com/" }]);
    }
  });

  it("advanced_holds_tuning_and_intervals", async () => {
    realFormApi();
    await openForm("#/targets/new");
    chooseKind("host");

    const details = advanced();
    expect(details.open, "closed on the add form").toBe(false);
    expect(details.querySelector(":scope > summary")?.textContent).toBe("Advanced");
    // The form ends with it, then the save banner, then the Save button.
    expect(details.nextElementSibling?.classList.contains("form-save-banner")).toBe(true);
    expect(details.nextElementSibling?.nextElementSibling?.classList.contains("form-actions")).toBe(true);

    for (const id of [...CORE_IDS, ...intervalIds("network"), ...intervalIds("host")]) {
      expect(details.contains(input(id)), `${id} is in Advanced`).toBe(true);
    }
    // Grouped by plugin, under its nav label.
    for (const [plugin, label] of [
      ["network", "Network"],
      ["host", "Host"],
    ]) {
      for (const id of intervalIds(plugin)) {
        const group = input(id).closest(".advanced-group");
        expect(group, `${id}'s group`).not.toBeNull();
        expect(group!.querySelector("h3")?.textContent, id).toBe(label);
      }
    }
    // Every other plugin field stays in its plugin's section.
    for (const id of ["settings-schema-field-ping-count", "settings-schema-field-cpu-degraded_above"]) {
      expect(details.contains(input(id)), `${id} is not in Advanced`).toBe(false);
    }
    // Another kind's intervals are hidden with it.
    for (const id of intervalIds("web-vitals")) expect(shown(input(id)), id).toBe(false);
  });

  it("advanced_opens_when_an_override_is_set", async () => {
    realFormApi({ config: dbConfig() });
    await openForm("#/targets/db/edit");
    expect(advanced().open, "nothing inside is configured").toBe(false);

    for (const config of [
      { ...dbConfig(), alert_cooldown: "1h" },
      { ...dbConfig(), settings: { host: { cpu: { interval: "1m" } } } },
    ]) {
      realFormApi({ config });
      teardown?.();
      root.replaceChildren();
      await openForm("#/targets/db/edit");
      expect(advanced().open, JSON.stringify(config.settings)).toBe(true);
    }

    // Re-checked on a kind change: web-vitals' TLS interval is only in
    // view, so only counts, once the target is a website.
    realFormApi({ config: { ...dbConfig(), settings: { "web-vitals": { tls: { interval: "2h" } } } } });
    teardown?.();
    root.replaceChildren();
    await openForm("#/targets/db/edit");
    expect(advanced().open).toBe(false);
    chooseKind("url");
    expect(advanced().open).toBe(true);
  });

  it("no_probe_interval_field", async () => {
    // No ticker reads a target's own interval: the form neither shows it
    // nor sends it, so a configured one is kept as it is.
    const saves = realFormApi({ config: { ...dbConfig(), interval: "45s" } });
    await openForm("#/targets/db/edit");

    expect(targetForm().querySelector("#field-interval")).toBeNull();
    const labels = Array.from(targetForm().querySelectorAll("label")).map((l) => l.textContent);
    expect(labels).not.toContain("Probe interval");
    await submitForm();
    expect(saves).toHaveLength(1);
    expect("interval" in (saves[0]!.body as object)).toBe(false);
  });

  it("no_clear_buttons", async () => {
    realFormApi({ config: { ...dbConfig(), timeout: "20s" } });
    await openForm("#/targets/db/edit");

    const buttons = Array.from(targetForm().querySelectorAll("button")).map((b) => b.textContent);
    expect(buttons).not.toContain("Clear");
    expect(targetForm().textContent).not.toContain("will be removed on save");
  });

  it("a_bool_is_a_three_way_choice", async () => {
    const demo: UiManifest = {
      plugin_id: "demo",
      nav_label: "Demo",
      settings_schema: [
        { key: "verify", label: "Verify", kind: "bool", help: null, metric_id: "check", default: "true" },
        { key: "strict", label: "Strict", kind: "bool", help: null, metric_id: "check", default: null },
      ],
      target_kinds: ["url"],
    };
    const select = (id: string): HTMLSelectElement => {
      const el = targetForm().querySelector<HTMLSelectElement>(`select#${id}`);
      expect(el, `a select #${id}`).not.toBeNull();
      return el!;
    };
    const options = (el: HTMLSelectElement): string[][] =>
      Array.from(el.options).map((o) => [o.value, o.textContent ?? ""]);

    const saves = realFormApi({ manifests: [demo] });
    await openForm("#/targets/new");
    expect(options(select("settings-schema-field-check-verify"))).toEqual([
      ["", "Default (on)"],
      ["true", "On"],
      ["false", "Off"],
    ]);
    expect(options(select("settings-schema-field-check-strict"))[0]).toEqual(["", "Default"]);
    expect(select("settings-schema-field-check-verify").value, "starts on the default").toBe("");

    select("settings-schema-field-check-verify").value = "false";
    typeInto("field-name", "shop2");
    typeInto("field-url", "https://example.com/");
    await submitForm();
    expect(saves.map((s) => s.body)).toEqual([
      { name: "shop2", url: "https://example.com/", settings: { demo: { check: { verify: false } } } },
    ]);

    // An edit opens on the configured choice, and Default removes it.
    const edits = realFormApi({
      manifests: [demo],
      config: { ...SHOP_FORM_CONFIG, settings: { demo: { check: { verify: false, strict: true } } } },
    });
    teardown?.();
    root.replaceChildren();
    await openForm("#/targets/shop/edit");
    expect(select("settings-schema-field-check-verify").value).toBe("false");
    expect(select("settings-schema-field-check-strict").value).toBe("true");
    select("settings-schema-field-check-verify").value = "";
    await submitForm();
    expect(edits.map((s) => s.body)).toEqual([{ name: "shop", settings: { demo: { check: { verify: null } } } }]);
  });

  it("a_host_form_shows_at_most_29_fields_outside_advanced", async () => {
    // The kind radios, name, host and port, then the host and network
    // plugins' 23 non-interval settings. The core tuning fields and the
    // nine intervals sit in Advanced, and Probe interval is gone: 44
    // controls before. The plan's 20 cannot hold while every non-interval
    // setting stays in view (spec §5, see the ledger's Task 9 entry).
    realFormApi({ config: dbConfig() });
    await openForm("#/targets/db/edit");

    const outside = Array.from(targetForm().querySelectorAll<HTMLElement>("input, select")).filter(
      (el) => shown(el) && el.closest(".advanced") === null,
    );
    expect(outside.length, outside.map((el) => el.id).join(", ")).toBeLessThanOrEqual(29);
  });
});

/// The target "shop" as a host with one memory metric, so its history is
/// host memory's.
function memoryHost(): TargetStatus {
  return {
    ...shop(),
    kind: "host",
    address: "shop.internal",
    metrics: [
      metric("memory", {
        plugin: "host",
        last_latency_ms: 3,
        declared_samples: [
          { name: "used_pct", unit: "percent", label: "Memory used" },
          { name: "available_bytes", unit: "bytes", label: "Memory available" },
        ],
        samples: { used_pct: 60, available_bytes: 1073741824 },
      }),
    ],
  };
}

/// Seconds between two history rows.
const SPACING = 10;

/// `count` identical host memory rows (54% used, 1.2 GiB available),
/// newest first, every `SPACING` seconds from `from` seconds before NOW.
function steadyMemory(from: number, count: number): HistoryEntry[] {
  return Array.from({ length: count }, (_, i) => ({
    at: ago(from + i * SPACING),
    outcome: "up",
    status: null,
    reason: null,
    latency_ms: 3,
    samples: { used_pct: 54, available_bytes: 1288490188.8 },
  }));
}

/// The newest row: memory moved to 60% used and 1 GiB available.
const CHANGED_MEMORY: HistoryEntry = {
  at: ago(0),
  outcome: "up",
  status: null,
  reason: null,
  latency_ms: 3,
  samples: { used_pct: 60, available_bytes: 1073741824 },
};

/// A row `at` seconds before NOW that differs from the steady ones: 50% used.
function olderMemory(at: number): HistoryEntry {
  return { ...steadyMemory(at, 1)[0], samples: { used_pct: 50, available_bytes: 1288490188.8 } };
}

/// The local "HH:MM" a run's span shows for `iso`.
function hm(iso: string): string {
  return new Date(iso).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
}

/// The history table's body rows.
function historyRows(): HTMLTableRowElement[] {
  return Array.from(document.querySelectorAll<HTMLTableRowElement>("main table.target-table tbody tr"));
}

/// One history row's cell texts, without the outcome icon's glyph.
function cellTexts(tr: HTMLTableRowElement): string[] {
  return Array.from(tr.querySelectorAll("td")).map((td) => {
    const copy = td.cloneNode(true) as HTMLElement;
    for (const icon of Array.from(copy.querySelectorAll(".status-icon"))) icon.remove();
    return copy.textContent ?? "";
  });
}

/// The history's run toggles, in order.
function runToggles(): HTMLButtonElement[] {
  return Array.from(document.querySelectorAll<HTMLButtonElement>("main table.target-table tbody button[aria-expanded]"));
}

/// The history card's "Load older" button.
function loadOlderButton(): HTMLButtonElement {
  const found = Array.from(document.querySelectorAll<HTMLButtonElement>("main .history-card button")).find(
    (b) => b.textContent === "Load older",
  );
  if (!found) throw new Error("no Load older button");
  return found;
}

describe("a target's history", () => {
  it("a_run_shows_as_one_row_with_its_count_and_span", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    const steady = steadyMemory(SPACING, 42);
    api.history = [CHANGED_MEMORY, ...steady];
    teardown = renderApp(root);
    await flush();

    const rows = historyRows();
    expect(rows).toHaveLength(2);
    // The changed row reads as today's row, its samples by label and unit.
    expect(cellTexts(rows[0]).slice(1)).toEqual(["up - 3 ms", "Memory used 60% · Memory available 1.0 GiB", "-"]);
    expect(rows[0].querySelector("button")).toBeNull();

    // The 42 identical rows are one row: a count and a local span.
    const toggles = runToggles();
    expect(toggles).toHaveLength(1);
    expect(rows[1].querySelector("td")?.contains(toggles[0])).toBe(true);
    expect(toggles[0].textContent).toBe(`×42 · ${hm(steady[41].at)}–${hm(steady[0].at)}`);
    expect(toggles[0].getAttribute("aria-expanded")).toBe("false");
    expect(cellTexts(rows[1]).slice(1)).toEqual(["up - 3 ms", "Memory used 54% · Memory available 1.2 GiB", "-"]);
  });

  it("a_folded_failure_run_reads_down_with_no_latency_and_its_rows_keep_theirs", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    const reason = "could not connect: No route to host (os error 113)";
    const downs: HistoryEntry[] = [3107, 3104, 3110].map((ms, i) => ({
      at: ago(10 + i * SPACING),
      outcome: "down",
      status: null,
      reason,
      latency_ms: ms,
      samples: {},
    }));
    api.history = downs;
    teardown = renderApp(root);
    await flush();

    const rows = historyRows();
    expect(rows).toHaveLength(1);
    expect(cellTexts(rows[0])[1]).toBe("down");
    expect(cellTexts(rows[0])[3]).toBe(reason);
    expect(rows[0].querySelector(".status-icon")?.getAttribute("aria-label")).toBe("down");

    runToggles()[0].click();
    await flush();
    const opened = historyRows();
    expect(opened).toHaveLength(4);
    expect(opened.slice(1).map((tr) => cellTexts(tr)[1])).toEqual(["down - 3107 ms", "down - 3104 ms", "down - 3110 ms"]);
  });

  it("a_folded_failure_run_head_shows_no_samples_and_its_rows_keep_theirs", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    api.history = [0, 1].map((i) => ({
      at: ago(10 + i * SPACING),
      outcome: "down",
      status: null,
      reason: "no route",
      latency_ms: 3000 + i,
      samples: { used_pct: 50 + i },
    }));
    teardown = renderApp(root);
    await flush();
    expect(cellTexts(historyRows()[0])[2]).toBe("-");
    runToggles()[0].click();
    await flush();
    expect(historyRows().slice(1).map((tr) => cellTexts(tr)[2])).toEqual(["Memory used 50%", "Memory used 51%"]);
  });

  it("expanding_a_run_shows_its_rows", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    const steady = steadyMemory(SPACING, 42);
    api.history = [CHANGED_MEMORY, ...steady];
    teardown = renderApp(root);
    await flush();

    expect(historyRows()).toHaveLength(2);
    runToggles()[0].click();
    await flush();
    let rows = historyRows();
    expect(rows).toHaveLength(2 + 42);
    expect(runToggles()[0].getAttribute("aria-expanded")).toBe("true");
    // Under the run's row, each of its rows at its own time, newest first.
    expect(rows.slice(2).map((tr) => tr.querySelector("td")?.getAttribute("title"))).toEqual(steady.map((r) => r.at));
    for (const tr of rows.slice(2)) expect(cellTexts(tr)[2]).toBe("Memory used 54% · Memory available 1.2 GiB");

    runToggles()[0].click();
    await flush();
    rows = historyRows();
    expect(rows).toHaveLength(2);
    expect(runToggles()[0].getAttribute("aria-expanded")).toBe("false");
  });

  it("an_expanded_run_stays_expanded_after_load_older", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    // A full first page: the changed row and 99 steady ones.
    const steady = steadyMemory(SPACING, 99);
    api.history = [CHANGED_MEMORY, ...steady];
    // The older page re-includes the oldest held row, then 20 more steady
    // rows and one that differs.
    const more = steadyMemory(SPACING * 100, 20);
    api.historyOlder = [steady[98], ...more, olderMemory(SPACING * 120)];
    teardown = renderApp(root);
    await flush();

    expect(historyRows()).toHaveLength(2);
    runToggles()[0].click();
    await flush();
    expect(historyRows()).toHaveLength(2 + 99);

    // A poll tick repaints the page; the run stays open.
    await vi.advanceTimersByTimeAsync(5_000);
    expect(runToggles()[0].getAttribute("aria-expanded")).toBe("true");

    loadOlderButton().click();
    await flush();
    const toggles = runToggles();
    expect(toggles).toHaveLength(1);
    expect(toggles[0].getAttribute("aria-expanded")).toBe("true");
    expect(toggles[0].textContent).toBe(`×119 · ${hm(more[19].at)}–${hm(steady[0].at)}`);
    // The changed row, the run's row, its 119 rows, then the older row.
    expect(historyRows()).toHaveLength(1 + 1 + 119 + 1);
  });

  it("a_run_split_by_a_page_joins_after_load_older", async () => {
    const api = fakeApi();
    api.targets = [memoryHost()];
    const steady = steadyMemory(SPACING, 99);
    api.history = [CHANGED_MEMORY, ...steady];
    const more = steadyMemory(SPACING * 100, 20);
    api.historyOlder = [steady[98], ...more, olderMemory(SPACING * 120)];
    teardown = renderApp(root);
    await flush();

    expect(runToggles().map((b) => b.textContent)).toEqual([`×99 · ${hm(steady[98].at)}–${hm(steady[0].at)}`]);

    loadOlderButton().click();
    await flush();
    // One run of 119, never a run of 99 beside a run of 20.
    expect(runToggles().map((b) => b.textContent)).toEqual([`×119 · ${hm(more[19].at)}–${hm(steady[0].at)}`]);
    const rows = historyRows();
    expect(rows).toHaveLength(3);
    expect(cellTexts(rows[2])[2]).toBe("Memory used 50% · Memory available 1.2 GiB");
  });
});

/// The server's refusal for the lead's walk: a host target whose exporter
/// URL has no scheme.
const BROKEN_PING_REFUSAL =
  "target 'Broken ping' is invalid: could not prepare host/exporter for target Broken ping: exporter url must start with http:// or https://";

/// The host target "Broken ping" as its config answers.
function brokenPingConfig(): TargetConfigView {
  return { ...dbConfig(), name: "Broken ping", host: "ping.internal", port: null };
}

/// Every banner now visible in the main pane, with its text.
function visibleBanners(): HTMLElement[] {
  return Array.from(document.querySelectorAll<HTMLElement>("main .banner")).filter((b) => !b.hidden);
}

describe("a refused save", () => {
  it("a_refused_target_save_is_shown_beside_save_and_announced", async () => {
    formApi(brokenPingConfig(), { save: () => new Response(BROKEN_PING_REFUSAL, { status: 400 }) });
    await openForm("#/targets/Broken%20ping/edit");
    await submitForm();

    // One message, not two: the server's reason, word for word, above Save.
    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([`Could not save target: ${BROKEN_PING_REFUSAL}`]);
    const [saveError] = banners;
    expect(saveError.getAttribute("role")).toBe("alert");
    expect(targetForm().contains(saveError)).toBe(true);
    expect(saveError.nextElementSibling?.classList.contains("form-actions")).toBe(true);
  });

  it("a_second_identical_refusal_is_announced_again", async () => {
    const seenAtRequest: string[][] = [];
    formApi(brokenPingConfig(), {
      save: () => {
        seenAtRequest.push(visibleBanners().map((b) => b.textContent ?? ""));
        return new Response(BROKEN_PING_REFUSAL, { status: 400 });
      },
    });
    await openForm("#/targets/Broken%20ping/edit");
    await submitForm();
    await submitForm();

    // Cleared before each request left, so the second identical text is a
    // change of content, which a screen reader announces again.
    expect(seenAtRequest).toEqual([[], []]);
    expect(visibleBanners().map((b) => b.textContent)).toEqual([`Could not save target: ${BROKEN_PING_REFUSAL}`]);
  });

  it("a_repeated_settings_field_failure_is_announced_again", async () => {
    // The same invalid field, Save pressed twice: the second press must
    // empty the banner where a screen reader sees it before the same words
    // come back, or nothing is announced the second time.
    const saves = realFormApi({ config: SHOP_FORM_CONFIG });
    await openForm("#/targets/shop/edit");
    typeInto("settings-schema-field-tls-interval", "soon");
    const banner = targetForm().querySelector<HTMLElement>(".form-save-banner")!;
    const seen: string[] = [];
    const observer = new MutationObserver(() => seen.push(banner.textContent ?? ""));
    observer.observe(banner, { childList: true, characterData: true, subtree: true });
    await submitForm();
    await submitForm();
    observer.disconnect();

    const text = "Fix the highlighted settings fields before saving.";
    expect(saves).toEqual([]);
    expect(banner.textContent).toBe(text);
    const first = seen.indexOf(text);
    const last = seen.lastIndexOf(text);
    expect(first).toBeGreaterThan(-1);
    expect(last).toBeGreaterThan(first);
    expect(seen.slice(first + 1, last), "the banner between the two presses' texts").toContain("");
  });

  it("a_settings_field_failure_is_shown_beside_save_and_cleared_by_the_next_try", async () => {
    const saves = realFormApi({ config: SHOP_FORM_CONFIG });
    await openForm("#/targets/shop/edit");
    typeInto("settings-schema-field-tls-interval", "soon");
    await submitForm();

    expect(saves).toEqual([]);
    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual(["Fix the highlighted settings fields before saving."]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(targetForm().contains(banners[0])).toBe(true);
    expect(banners[0].nextElementSibling?.classList.contains("form-actions")).toBe(true);

    typeInto("settings-schema-field-tls-interval", "6h");
    await submitForm();
    expect(saves).toHaveLength(1);
    expect(visibleBanners()).toEqual([]);
  });

  it("no_stale_failure_message_is_left_after_a_new_attempt", async () => {
    // A server refusal, then a pre-request refusal, then a good save: the
    // page never holds the earlier message beside the later one.
    let refuse = true;
    const saves = formApi(brokenPingConfig(), {
      save: () => (refuse ? new Response(BROKEN_PING_REFUSAL, { status: 400 }) : new Response(null, { status: 204 })),
    });
    await openForm("#/targets/Broken%20ping/edit");
    await submitForm();
    expect(visibleBanners().map((b) => b.textContent)).toEqual([`Could not save target: ${BROKEN_PING_REFUSAL}`]);

    typeInto("settings-schema-field-ping-count", "99");
    await submitForm();
    expect(visibleBanners().map((b) => b.textContent)).toEqual(["Fix the highlighted settings fields before saving."]);
    expect(document.querySelector("main")!.textContent).not.toContain("Could not save target");

    typeInto("settings-schema-field-ping-count", "3");
    refuse = false;
    await submitForm();
    expect(saves).toHaveLength(2);
    expect(visibleBanners()).toEqual([]);
    expect(document.querySelector("main")!.textContent ?? "").not.toContain("Could not save target");
    expect(document.querySelector("main")!.textContent ?? "").not.toContain("Fix the highlighted");
  });
});

/// The form's "<label> settings" section; fails the test when there is none.
function pluginSection(label: string): HTMLElement {
  const heading = Array.from(targetForm().querySelectorAll("h2")).find((h) => h.textContent === `${label} settings`);
  expect(heading, `a "${label} settings" heading`).toBeDefined();
  return heading!.closest<HTMLElement>("section.plugin-settings")!;
}

/// The name of the metric group that holds the input with id `id`: the text
/// of the heading its nearest [role=group] is labelled by.
function groupNameOf(id: string): string | null {
  const group = input(id).closest<HTMLElement>('[role="group"]');
  if (group === null) return null;
  const heading = document.getElementById(group.getAttribute("aria-labelledby") ?? "");
  return heading?.textContent ?? null;
}

describe("a target form's metric groups", () => {
  it("each_metrics_settings_sit_under_that_metrics_name", async () => {
    realFormApi();
    await openForm("#/targets/new");

    const section = pluginSection("Web Vitals");
    expect(Array.from(section.querySelectorAll(":scope h3")).map((h) => h.textContent)).toEqual([
      "web-vitals / tls",
      "web-vitals / uptime",
      "web-vitals / perf",
      "web-vitals / headers",
      "web-vitals / dns",
      "web-vitals / content",
      "web-vitals / domain_expiry",
    ]);
    // A label two metrics share is told apart by its group.
    expect(groupNameOf("settings-schema-field-tls-warn_days")).toBe("web-vitals / tls");
    expect(groupNameOf("settings-schema-field-domain_expiry-warn_days")).toBe("web-vitals / domain_expiry");
    expect(groupNameOf("settings-schema-field-uptime-follow_redirects")).toBe("web-vitals / uptime");
    expect(groupNameOf("settings-schema-field-perf-follow_redirects")).toBe("web-vitals / perf");
  });

  it("the_advanced_intervals_are_told_apart_by_metric", async () => {
    realFormApi();
    await openForm("#/targets/new");

    const group = Array.from(targetForm().querySelectorAll<HTMLElement>("section.advanced-group")).find(
      (g) => g.querySelector(":scope > h3")?.textContent === "Web Vitals",
    );
    expect(group, "the Web Vitals group in Advanced").toBeDefined();
    expect(Array.from(group!.querySelectorAll("h4")).map((h) => h.textContent)).toEqual([
      "web-vitals / tls",
      "web-vitals / content",
      "web-vitals / domain_expiry",
    ]);
    expect(groupNameOf("settings-schema-field-tls-interval")).toBe("web-vitals / tls");
    expect(groupNameOf("settings-schema-field-content-interval")).toBe("web-vitals / content");
    expect(groupNameOf("settings-schema-field-domain_expiry-interval")).toBe("web-vitals / domain_expiry");
  });

  it("a_host_forms_metrics_have_their_own_headings", async () => {
    realFormApi();
    await openForm("#/targets/new");
    chooseKind("host");

    const section = pluginSection("Network");
    expect(Array.from(section.querySelectorAll(":scope h3")).map((h) => h.textContent)).toEqual([
      "network / port",
      "network / ping",
    ]);
    expect(groupNameOf("settings-schema-field-ping-count")).toBe("network / ping");
    expect(groupNameOf("settings-schema-field-port-degraded_above")).toBe("network / port");
  });

  it("the_heading_is_the_name_the_target_page_cards_use", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();
    const card = cardFor("tls");
    expect(card.querySelector(".metric-card-plugin")?.textContent).toBe("web-vitals");
    expect(card.querySelector(".metric-card-name")?.textContent).toBe("TLS certificate");
    teardown();
    teardown = undefined;

    realFormApi();
    await openForm("#/targets/new");
    expect(groupNameOf("settings-schema-field-tls-warn_days")).toBe("web-vitals / tls");
  });
});

const UNANSWERED =
  "BEACON did not answer within 60 s. The change may or may not have been applied: check before trying again.";

describe("a target change BEACON does not answer", () => {
  it("a_target_save_with_no_answer_says_it_may_have_been_applied", async () => {
    const saves = formApi(brokenPingConfig(), { hang: true });
    await openForm("#/targets/Broken%20ping/edit");
    await submitForm();
    await vi.advanceTimersByTimeAsync(60_000);

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([UNANSWERED]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(window.location.hash).toBe("#/targets/Broken%20ping/edit");

    await vi.advanceTimersByTimeAsync(60_000);
    expect(saves).toHaveLength(1);
  });

  it("the_save_is_off_while_its_write_is_in_flight", async () => {
    const saves = formApi(brokenPingConfig(), { hang: true });
    await openForm("#/targets/Broken%20ping/edit");
    const save = targetForm().querySelector<HTMLButtonElement>('button[type="submit"]')!;
    await submitForm();
    expect(save.disabled).toBe(true);
    // Enter in a field submits the form even so: nothing is sent again.
    await submitForm();
    expect(saves).toHaveLength(1);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(save.disabled).toBe(false);
    expect(visibleBanners().map((b) => b.textContent)).toEqual([UNANSWERED]);
  });

  it("a_delete_with_no_answer_says_it_may_have_been_applied_in_the_page", async () => {
    const api = fakeApi();
    api.hang.add("DELETE /api/targets/shop");
    const alerted: string[] = [];
    vi.stubGlobal("alert", (message: string) => alerted.push(message));
    teardown = renderApp(root);
    await flush();

    const del = deleteButton();
    // First click arms inline confirmation; second click sends DELETE.
    del.click();
    expect(del.textContent).toBe("Click again to delete");
    expect(api.calls.filter((c) => c.method === "DELETE")).toHaveLength(0);
    del.click();
    await flush();
    expect(del.disabled).toBe(true);
    await vi.advanceTimersByTimeAsync(60_000);

    // In the page, as other failures are, naming the target: no dialog.
    expect(alerted).toEqual([]);
    expect(mainBanners()).toEqual([`Deleting shop: ${UNANSWERED}`]);
    expect(window.location.hash).toBe("#/targets/shop");
    expect(del.disabled).toBe(false);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.calls.filter((c) => c.method === "DELETE" && c.path === "/api/targets/shop")).toHaveLength(1);
  });

  it("a_refused_delete_says_so_in_the_page_naming_the_target", async () => {
    const api = fakeApi();
    const alerted: string[] = [];
    vi.stubGlobal("alert", (message: string) => alerted.push(message));
    teardown = renderApp(root);
    await flush();

    const del = deleteButton();
    del.click();
    del.click();
    await flush();
    expect(alerted).toEqual([]);
    const banners = Array.from(document.querySelectorAll<HTMLElement>("main .banner")).filter((b) => !b.hidden);
    expect(banners.map((b) => b.textContent)).toEqual(["Could not delete shop: not found"]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(api.calls.filter((c) => c.method === "DELETE")).toHaveLength(1);

    // The next press starts clean.
    api.hang.add("DELETE /api/targets/shop");
    del.click();
    del.click();
    await flush();
    expect(mainBanners()).toEqual([]);
  });

  it("a_delete_answered_after_the_page_has_gone_says_nothing", async () => {
    const api = fakeApi();
    api.hang.add("DELETE /api/targets/shop");
    const alerted: string[] = [];
    vi.stubGlobal("alert", (message: string) => alerted.push(message));
    teardown = renderApp(root);
    await flush();

    const del = deleteButton();
    del.click();
    del.click();
    await flush();
    navigate("#/");
    await flush();
    await vi.advanceTimersByTimeAsync(60_000);

    expect(alerted).toEqual([]);
    expect(document.body.textContent ?? "").not.toContain("Deleting shop");
  });
});

describe("plain-HTTP security headers hint and smooth target rename", () => {
  it("shows the plain-HTTP headers hint only for http:// website URLs", async () => {
    const api = fakeApi();
    const origFetch = globalThis.fetch;
    vi.stubGlobal("fetch", (input: string, init?: RequestInit) => {
      const path = new URL(input, "http://beacon.test").pathname;
      if (path === "/api/plugins") {
        return Promise.resolve(
          new Response(
            JSON.stringify([
              {
                plugin_id: "web-vitals",
                nav_label: "Web Vitals",
                target_kinds: ["url"],
                settings_schema: [
                  { key: "down_below", label: "Down below", kind: { integer: { min: 0, max: 100 } }, help: null, metric_id: "headers", default: "0" },
                ],
              },
            ]),
            { status: 200, headers: { "content-type": "application/json" } },
          ),
        );
      }
      return origFetch(input, init);
    });
    void api;
    await openForm("#/targets/new");

    const hint = document.querySelector<HTMLElement>("main .plain-http-hint");
    expect(hint, "plain-http hint element").not.toBeNull();
    expect(hint!.hidden).toBe(true);
    // Placed right inside the web-vitals / headers section when present.
    expect(hint!.closest(".metric-settings")?.querySelector("h3")?.textContent).toBe("web-vitals / headers");

    typeInto("field-url", "http://10.0.0.12:8080/health");
    expect(hint!.hidden).toBe(false);

    typeInto("field-url", "https://example.com");
    expect(hint!.hidden).toBe(true);
  });

  it("refreshes status on target rename so #/targets/<new> renders cleanly without a 404 flash", async () => {
    const api = fakeApi();
    const origFetch = globalThis.fetch;
    vi.stubGlobal("fetch", (input: string, init?: RequestInit) => {
      const path = new URL(input, "http://beacon.test").pathname;
      if (path === "/api/targets/shop" && init?.method === "PUT") {
        const body = JSON.parse(String(init.body)) as { name: string };
        api.targets = api.targets.map((t) => (t.name === "shop" ? { ...t, name: body.name } : t));
        return Promise.resolve(new Response(null, { status: 204 }));
      }
      return origFetch(input, init);
    });
    api.configs = {
      shop: {
        name: "shop",
        url: "https://shop.example.com",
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
      },
    };
    window.location.hash = "#/targets/shop/edit";
    teardown = renderApp(root);
    await flush();

    typeInto("field-name", "storefront");
    submitForm();
    await flush();

    expect(window.location.hash).toBe("#/targets/storefront");
    navigate("#/targets/storefront");
    await flush();
    expect(mainBanners()).toEqual([]);
    expect(document.querySelector("main .page-header h1")?.textContent).toBe("storefront");
    const active = document.querySelector<HTMLAnchorElement>('.sidebar-target[aria-current="page"]');
    expect(active?.textContent).toContain("storefront");
  });
});
