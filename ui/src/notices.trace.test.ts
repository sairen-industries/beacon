// @vitest-environment happy-dom
// Trace: the notices about all of BEACON, from the poll to the top of
// every page.
//
// Rationale: the poll (lib/poll.ts) knows when BEACON cannot be reached;
// app-notices.ts draws that once, at the top of the main pane, above
// whichever screen the router put there. These tests mount the real app
// on each route with a fake API and check what a person sees: one notice,
// in `main`, before the screen, at every width (a phone hides the
// sidebar), and no screen of its own repeating it. The poll also reads
// `/api/ready`; BEACON's own trouble there is one more notice in the same
// place, worded as BEACON's problem and never as a target being down.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setToken, type MetricStatus, type Readiness, type SeriesResponse, type SettingsResponse, type TargetStatus } from "./api";
import { renderApp } from "./app";
import { STATUS_GLYPH, type StatusKind } from "./lib/status";
import styleCss from "./style.css?raw";
import { navigate } from "./test-hashchange";

/// A full `MetricStatus` whose kind is `kind`.
function metric(kind: StatusKind): MetricStatus {
  const unmeasured = kind === "unmeasured";
  return {
    plugin: "uptime",
    metric: "http",
    state: unmeasured ? "up" : kind,
    since: "2026-09-24T00:00:00Z",
    last_probe_at: "2026-09-24T12:00:00Z",
    last_outcome: unmeasured ? "unmeasured" : kind,
    last_latency_ms: unmeasured ? null : 120,
    samples: {},
    last_reason: unmeasured ? "BEACON could not resolve DNS" : null,
    beacon_fault_since: unmeasured ? "2026-09-24T11:00:00Z" : null,
    declared_samples: [],
  };
}

/// A full `TargetStatus` named `name` with one metric of `kind`.
function target(name: string, kind: StatusKind): TargetStatus {
  return {
    metrics: [metric(kind)],
    name,
    address: `https://${name}.example.com`,
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

const TARGETS: TargetStatus[] = [target("alpha", "up"), target("bravo", "unmeasured"), target("charlie", "down")];

const EMPTY_SERIES: SeriesResponse = { range: "24h", bucket_secs: 300, points: [] };

const SETTINGS: SettingsResponse = {
  defaults: {
    interval: "30s",
    timeout: "10s",
    connect_timeout: "5s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
  },
  notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
  webhook_follow_ups: false,
  email: null,
};

/// A fake BEACON API behind a stubbed global `fetch`. `/api/status`
/// answers `targets`, or a 500 carrying `statusError` when it is set;
/// `/api/ready` answers `ready` with 200 or 503 by its status, rejects as
/// a network error does for "fail", and is a 404 for null, as an older
/// fake's catch-all is. `refusedFor` makes every call that carries a token
/// the 429 BEACON answers while it refuses an address, and `refused` makes
/// only that path do so. The screens' other reads answer empty. Records
/// every call's method, path and Authorization header.
function fakeApi() {
  const calls: { method: string; path: string; auth: string | null }[] = [];
  const api = {
    targets: TARGETS,
    statusError: null as string | null,
    ready: null as Readiness | "fail" | null,
    refusedFor: null as number | null,
    refused: null as string | null,
    calls,
    /// The GET calls to `path`.
    count: (path: string) => calls.filter((c) => c.path === path && c.method === "GET").length,
  };

  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = input.split("?")[0];
    const method = init?.method ?? "GET";
    const auth = ((init?.headers ?? {}) as Record<string, string>)["Authorization"] ?? null;
    calls.push({ method, path, auth });
    if (path === "/api/ready") {
      if (api.ready === "fail") return Promise.reject(new TypeError("Failed to fetch"));
      if (api.ready === null) return Promise.resolve(new Response("not found", { status: 404 }));
      return Promise.resolve(
        new Response(JSON.stringify(api.ready), {
          status: api.ready.status === "ready" ? 200 : 503,
          headers: { "content-type": "application/json" },
        }),
      );
    }
    if (api.refusedFor !== null && (api.refused === null || api.refused === path)) {
      return Promise.resolve(
        new Response("too many wrong tokens from this address", {
          status: 429,
          headers: { "retry-after": String(api.refusedFor) },
        }),
      );
    }
    if (path === "/api/status") {
      if (api.statusError !== null) return Promise.resolve(new Response(api.statusError, { status: 500 }));
      return Promise.resolve(json(api.targets));
    }
    if (path === "/api/settings") return Promise.resolve(json(SETTINGS));
    if (["/api/plugins", "/api/uptime", "/api/silences", "/api/signals"].includes(path)) {
      return Promise.resolve(json([]));
    }
    if (path === "/api/incidents") return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return Promise.resolve(json([]));
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) return Promise.resolve(json(EMPTY_SERIES));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return api;
}

/// Let every pending fetch settle and its screens render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// happy-dom has no `Option` constructor, which the silence menus use.
function OptionShim(text = "", value?: string): HTMLOptionElement {
  const option = document.createElement("option");
  option.text = text;
  if (value !== undefined) option.value = value;
  return option;
}

/// Whether nothing hides `el`.
function visible(el: Element): boolean {
  return el.closest("[hidden]") === null;
}

/// Every visible banner in the document, as [where, text, element]: where
/// is "main" or "aside".
function notices(): [string, string, HTMLElement][] {
  return Array.from(document.querySelectorAll<HTMLElement>(".banner"))
    .filter(visible)
    .map((b) => [b.closest("aside") ? "aside" : b.closest("main") ? "main" : "elsewhere", b.textContent ?? "", b]);
}

/// The visible banners whose text starts with `start`.
function noticesStarting(start: string): [string, string, HTMLElement][] {
  return notices().filter(([, text]) => text.startsWith(start));
}

/// All the text a person can see on the page.
function visibleText(): string {
  const out: string[] = [];
  const walker = document.createTreeWalker(document.body, NodeFilter.SHOW_TEXT);
  for (let node = walker.nextNode(); node !== null; node = walker.nextNode()) {
    const parent = node.parentElement;
    if (parent && visible(parent)) out.push(node.textContent ?? "");
  }
  return out.join(" ");
}

/// Route the app to `hash`, as a click on a link does.
async function go(hash: string): Promise<void> {
  navigate(hash);
  await flush();
}

const ROUTES = ["#/", "#/targets/alpha", "#/reports", "#/settings"];

/// What the per-screen messages that the one notice replaces said.
const REPEATS = /Could not reach the BEACON API|Last updated|Could not load metrics|Could not load silences/;

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(async () => {
  window.location.hash = "#/";
  vi.useFakeTimers();
  vi.stubGlobal("Option", OptionShim);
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

describe("Can't reach BEACON", () => {
  it("one_cant_reach_notice_shows_in_main_on_every_page", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    for (const route of ROUTES) {
      await go(route);
      const found = noticesStarting("Can't reach BEACON: database is locked.");
      expect(found.map(([where]) => where), route).toEqual(["main"]);
      const screen = document.querySelector("#screen");
      expect(screen, route).not.toBeNull();
      const before = found[0][2].compareDocumentPosition(screen!) & Node.DOCUMENT_POSITION_FOLLOWING;
      expect(before, `${route}: the notice comes before the screen`).toBeTruthy();
      expect(visibleText(), route).not.toMatch(REPEATS);
    }
  });

  it("the_notice_goes_with_the_next_good_poll_and_stays_put_across_pages", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    const [[where, , notice]] = noticesStarting("Can't reach BEACON");
    expect(where).toBe("main");
    await go("#/targets/alpha");
    const [[, , after]] = noticesStarting("Can't reach BEACON");
    expect(after).toBe(notice);

    api.statusError = null;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(visibleText()).not.toContain("Can't reach BEACON");
  });

  it("silences_are_not_reloaded_while_the_poll_fails", async () => {
    for (const route of ["#/", "#/targets/alpha"]) {
      const api = fakeApi();
      teardown?.();
      teardown = renderApp(root);
      await go(route);
      await flush();

      api.statusError = "database is locked";
      // The tick that fails, then two more.
      await vi.advanceTimersByTimeAsync(5_000);
      const failing = api.count("/api/silences");
      await vi.advanceTimersByTimeAsync(10_000);
      expect(api.count("/api/silences"), route).toBe(failing);

      api.statusError = null;
      await vi.advanceTimersByTimeAsync(5_000);
      expect(api.count("/api/silences"), route).toBeGreaterThan(failing);
    }
  });

  it("the_notice_shows_at_phone_width_on_every_page", async () => {
    // happy-dom does not apply media queries, so read the phone rules from
    // the stylesheets themselves (as style.test.ts does) and check that
    // none of the rules that hide something at phone width hides the
    // notice or anything around it.
    const hiding = phoneHidingSelectors(styleCss);
    expect(hiding, "the sidebar is one of them").toContain(".sidebar");

    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    api.statusError = "database is locked";
    await vi.advanceTimersByTimeAsync(5_000);

    for (const route of ROUTES) {
      await go(route);
      const found = noticesStarting("Can't reach BEACON: database is locked.");
      expect(found, route).toHaveLength(1);
      const notice = found[0][2];
      const hiddenBy = hiding.filter((selector) => notice.closest(selector) !== null);
      expect(hiddenBy, `${route}: rules that hide the notice on a phone`).toEqual([]);
    }
  });
});

/// The selectors that `@media (max-width: …)` blocks in `css` hide with
/// `display: none` or `visibility: hidden`.
function phoneHidingSelectors(css: string): string[] {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "");
  const out: string[] = [];
  const media = /@media\s*\(max-width:[^)]*\)\s*\{/g;
  for (let m = media.exec(text); m !== null; m = media.exec(text)) {
    // The block's body, up to its matching brace.
    let depth = 1;
    let i = m.index + m[0].length;
    const start = i;
    while (i < text.length && depth > 0) {
      if (text[i] === "{") depth += 1;
      else if (text[i] === "}") depth -= 1;
      i += 1;
    }
    const body = text.slice(start, i - 1);
    for (const rule of body.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
      const declarations = rule[2].replace(/\s+/g, " ");
      if (!/display:\s*none|visibility:\s*hidden/.test(declarations)) continue;
      for (const selector of rule[1].split(",").map((s) => s.trim())) {
        if (selector && !selector.includes("::")) out.push(selector);
      }
    }
  }
  return out;
}

/// A readiness answer: everything fine, with `overrides` on top.
function ready(overrides: Partial<Readiness> = {}): Readiness {
  return { status: "ready", store: "ok", tasks: { running: 3, stopped: 0 }, targets_not_running: 0, ...overrides };
}

const WRITE_FAILED = ready({ status: "not_ready", store: "write failed" });

/// A target whose one metric BEACON could not start: `/api/status` reads it
/// unmeasured, "not running: <why>".
function notRunning(name: string): TargetStatus {
  const t = target(name, "unmeasured");
  t.metrics[0].last_reason = "not running: ping count 500 is above 100";
  t.metrics[0].beacon_fault_since = null;
  return t;
}

/// The visible readiness notices in the document.
function readinessNotices(): HTMLElement[] {
  return Array.from(document.querySelectorAll<HTMLElement>(".readiness-notice")).filter(visible);
}

/// Each sidebar target as [name, icon label].
function sidebarRows(): [string, string | null][] {
  return Array.from(document.querySelectorAll<HTMLAnchorElement>("aside.sidebar a.sidebar-target")).map((a) => [
    a.querySelector(".sidebar-target-name")?.textContent ?? "",
    a.querySelector(".status-icon")?.getAttribute("aria-label") ?? null,
  ]);
}

/// The visible notices about all of BEACON, top to bottom.
function appNotices(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>("main .app-notices .banner"))
    .filter(visible)
    .map((b) => b.textContent ?? "");
}

/// The overview's all-clear card and "No target is down" line, when shown.
function healthyClaims(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>("#screen .all-clear, #screen .quiet"))
    .filter(visible)
    .map((e) => e.querySelector("strong")?.textContent ?? e.textContent ?? "");
}

describe("BEACON's own trouble", () => {
  it("beacon_trouble_shows_one_notice_on_every_page", async () => {
    const api = fakeApi();
    api.ready = WRITE_FAILED;
    teardown = renderApp(root);
    await flush();
    // The third answer in a row that the database cannot be written.
    await vi.advanceTimersByTimeAsync(30_000);

    for (const route of ROUTES) {
      await go(route);
      const found = readinessNotices();
      expect(found, route).toHaveLength(1);
      const [notice] = found;
      expect(notice.closest("main"), route).not.toBeNull();
      expect(notice.closest("#screen"), route).toBeNull();
      expect(notice.getAttribute("role"), route).toBe("status");
      expect(notice.classList.contains("banner-warning"), route).toBe(true);
      expect(notice.textContent, route).toMatch(/^BEACON cannot write its database \(write failed\)\./);
      expect(notice.textContent, route).not.toMatch(/\bdown\b/i);
      expect(notice.querySelector(".status-icon"), route).toBeNull();
    }
    // The sidebar's rows are the status list's alone: the notice changes
    // no target's state.
    expect(sidebarRows()).toEqual([
      ["alpha", STATUS_GLYPH.up.label],
      ["bravo", STATUS_GLYPH.unmeasured.label],
      ["charlie", STATUS_GLYPH.down.label],
    ]);
  });

  it("the_readiness_notice_shows_at_phone_width_on_every_page", async () => {
    const hiding = phoneHidingSelectors(styleCss);
    const api = fakeApi();
    api.ready = WRITE_FAILED;
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(30_000);

    for (const route of ROUTES) {
      await go(route);
      const [notice] = readinessNotices();
      expect(notice, route).toBeDefined();
      expect(
        hiding.filter((selector) => notice.closest(selector) !== null),
        `${route}: rules that hide the notice on a phone`,
      ).toEqual([]);
    }
  });

  it("no_notice_when_ready_or_during_a_reload", async () => {
    const api = fakeApi();
    api.ready = ready();
    teardown = renderApp(root);
    await flush();
    expect(readinessNotices()).toEqual([]);

    // A reload holds the probe tasks past the 2 s budget: counts unknown,
    // still ready.
    api.ready = ready({ tasks: null });
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toEqual([]);
    expect(Array.from(document.querySelectorAll<HTMLElement>("main .app-notices .banner")).filter(visible)).toEqual([]);
  });

  it("a_failed_readiness_read_adds_nothing", async () => {
    const api = fakeApi();
    api.ready = "fail";
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toEqual([]);
    expect(Array.from(document.querySelectorAll<HTMLElement>("main .app-notices .banner")).filter(visible)).toEqual([]);

    // Three answers in a row that the database cannot be written.
    api.ready = WRITE_FAILED;
    await vi.advanceTimersByTimeAsync(45_000);
    const [notice] = readinessNotices();
    expect(notice).toBeDefined();
    const text = notice.textContent;

    api.ready = "fail";
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toEqual([notice]);
    expect(notice.textContent).toBe(text);
  });

  it("while_beacon_cannot_be_reached_one_alarm_and_no_claim_of_health", async () => {
    const api = fakeApi();
    api.targets = [target("alpha", "up"), target("delta", "up")];
    api.ready = ready();
    teardown = renderApp(root);
    await flush();
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);

    // BEACON stops answering anything: one alarm, Can't reach BEACON, and
    // no claim of health; the failed readiness read adds nothing.
    api.statusError = "connection refused";
    api.ready = "fail";
    await vi.advanceTimersByTimeAsync(5_000);
    expect(appNotices().map((text) => text.split(":")[0])).toEqual(["Can't reach BEACON"]);
    expect(healthyClaims()).toEqual([]);
  });

  it("the_last_trouble_stays_under_cant_reach_beacon_unchanged", async () => {
    const api = fakeApi();
    api.ready = WRITE_FAILED;
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(30_000);
    const [notice] = readinessNotices();
    expect(notice).toBeDefined();
    const text = notice.textContent;

    // Dropping it now would read as "fixed"; it stays as it was, below
    // the notice that says everything shown is last known.
    api.statusError = "connection refused";
    api.ready = "fail";
    await vi.advanceTimersByTimeAsync(5_000);
    const shown = appNotices();
    expect(shown).toHaveLength(2);
    expect(shown[0]).toMatch(/^Can't reach BEACON: connection refused\./);
    expect(shown[1]).toMatch(/^BEACON cannot write its database \(write failed\)\./);
    expect(readinessNotices()).toEqual([notice]);
    expect(notice.textContent).toBe(text);
  });

  it("the_notice_is_not_redrawn_while_unchanged", async () => {
    const api = fakeApi();
    api.targets = [target("alpha", "up"), notRunning("shop"), notRunning("blog")];
    api.ready = ready({ status: "not_ready", targets_not_running: 2 });
    teardown = renderApp(root);
    await flush();

    const [notice] = readinessNotices();
    expect(notice, "the readiness notice").toBeDefined();
    const paragraph = notice.querySelector("p");
    const link = notice.querySelector<HTMLAnchorElement>("a")!;
    expect(paragraph).not.toBeNull();
    link.focus();
    expect(document.activeElement).toBe(link);

    await vi.advanceTimersByTimeAsync(15_000);
    expect(document.activeElement).toBe(link);
    expect(notice.querySelector("p")).toBe(paragraph);
  });

  it("not_running_targets_link_to_their_pages", async () => {
    const api = fakeApi();
    api.targets = [target("alpha", "up"), notRunning("shop"), notRunning("blog")];
    api.ready = ready({ status: "not_ready", targets_not_running: 2 });
    teardown = renderApp(root);
    await flush();

    const [notice] = readinessNotices();
    expect(notice, "the readiness notice").toBeDefined();
    expect(notice.textContent).toBe(
      "2 configured targets are not running: BEACON could not start their checks, so nothing is watching them. " +
        "Each one's page says why: shop, blog.",
    );
    const links = Array.from(notice.querySelectorAll("a"));
    expect(links.map((a) => a.getAttribute("href"))).toEqual(["#/targets/shop", "#/targets/blog"]);

    await go(links[0].getAttribute("href")!);
    expect(document.querySelector("#screen h1")?.textContent).toBe("shop");
    expect(readinessNotices()).toEqual([notice]);
  });

  it("the_all_clear_waits_while_beacon_reports_trouble", async () => {
    const api = fakeApi();
    api.targets = [target("alpha", "up"), target("delta", "up")];
    api.ready = ready();
    teardown = renderApp(root);
    await flush();
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);

    api.ready = ready({ status: "not_ready", tasks: { running: 1, stopped: 1 } });
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toHaveLength(1);
    expect(healthyClaims()).toEqual([]);
    expect(visibleText()).not.toContain("No target is down");

    api.ready = ready();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);
  });

  it("the_database_notice_waits_for_three_answers_in_a_row_and_goes_after_one_ok", async () => {
    // BEACON's own watch waits for three failed checks in a row, so a
    // slow prune or one busy write is not announced; so does the page.
    const api = fakeApi();
    api.targets = [target("alpha", "up"), target("delta", "up")];
    api.ready = WRITE_FAILED;
    teardown = renderApp(root);
    await flush();
    expect(readinessNotices()).toEqual([]);
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);

    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toEqual([]);
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);

    // The third answer in a row: told, and the all-clear goes.
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices().map((n) => n.textContent)).toEqual([
      expect.stringMatching(/^BEACON cannot write its database \(write failed\)\./),
    ]);
    expect(healthyClaims()).toEqual([]);

    // One ok answer ends it.
    api.ready = ready();
    await vi.advanceTimersByTimeAsync(15_000);
    expect(readinessNotices()).toEqual([]);
    expect(healthyClaims()).toEqual(["All 2 targets are up"]);
  });
});

describe("the readiness read and the wrong-token back-off", () => {
  it("readiness_is_read_at_once_then_every_15_s", async () => {
    // Each read writes a heartbeat row to BEACON's database, and every
    // open tab polls: every third status poll, the first one included.
    const api = fakeApi();
    api.ready = ready();
    teardown = renderApp(root);
    await flush();
    expect(api.count("/api/ready")).toBe(1);

    await vi.advanceTimersByTimeAsync(10_000);
    expect(api.count("/api/ready")).toBe(1);
    await vi.advanceTimersByTimeAsync(5_000);
    expect(api.count("/api/ready")).toBe(2);
    await vi.advanceTimersByTimeAsync(30_000);
    expect(api.count("/api/ready")).toBe(4);
    expect(api.count("/api/status")).toBe(10);
  });

  it("the_readiness_read_carries_no_token", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.ready = ready();
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(5_000);

    const reads = api.calls.filter((c) => c.path === "/api/ready");
    expect(reads.length).toBeGreaterThan(0);
    expect(reads.every((c) => c.auth === null)).toBe(true);
    expect(api.calls.filter((c) => c.path === "/api/status").every((c) => c.auth === "Bearer s3cret")).toBe(true);
  });

  it("no_readiness_read_while_the_wait_card_covers_the_app", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.ready = ready();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    expect(document.querySelector(".token-wait")).not.toBeNull();
    const before = api.calls.length;

    await vi.advanceTimersByTimeAsync(41_000);
    expect(api.calls.slice(before)).toEqual([]);
  });

  it("no_readiness_read_while_a_screen_shows_the_wait_card", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.ready = ready();
    teardown = renderApp(root);
    await flush();

    // Only the Reports page's read is refused, so the card covers that
    // screen and the poll goes on beside it.
    api.refusedFor = 42;
    api.refused = "/api/reports";
    await go("#/reports");
    expect(document.querySelector("#screen .token-wait")).not.toBeNull();
    const before = api.count("/api/ready");

    await vi.advanceTimersByTimeAsync(15_000);
    expect(api.count("/api/ready")).toBe(before);
  });
});
