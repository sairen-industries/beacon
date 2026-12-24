// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus, SeriesResponse, TargetStatus } from "./api";
import { getToken, setToken } from "./api";
import { renderApp } from "./app";
import { STATUS_GLYPH, type StatusKind } from "./lib/status";
import { navigate } from "./test-hashchange";

/// A full `MetricStatus` whose kind is `kind`, every field of the generated
/// type set.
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

/// Named so alphabetical order differs from worst-first order.
const TARGETS: TargetStatus[] = [target("alpha", "up"), target("bravo", "unmeasured"), target("charlie", "down")];

const EMPTY_SERIES: SeriesResponse = { range: "24h", bucket_secs: 300, points: [] };

/// A fake BEACON API behind a stubbed global `fetch`: every path the app's
/// screens call answers with the real API's JSON shape. `status` decides
/// what `/api/status` does; `unauthorized` makes every call a 401, as a
/// missing token does. `refusedFor` makes every call the 429 BEACON answers
/// while it refuses an address: a number is its `Retry-After` in seconds,
/// and "unsaid" sends no such header. A path in `hang` never answers. Counts
/// calls per path and records each call's Authorization header and signal;
/// a call that never answers rejects, as a browser's does, once its signal
/// is aborted.
function fakeApi() {
  const calls: { path: string; auth: string | null; signal: AbortSignal | null }[] = [];
  const api = {
    status: "ok" as "ok" | "fail" | "hang",
    unauthorized: false,
    refusedFor: null as number | "unsaid" | null,
    hang: new Set<string>(),
    calls,
    count: (path: string) => calls.filter((c) => c.path === path).length,
  };

  const never = (signal: AbortSignal | null): Promise<Response> =>
    new Promise<Response>((_, reject) => {
      signal?.addEventListener("abort", () => reject(new DOMException("The operation was aborted.", "AbortError")));
    });

  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = input.split("?")[0];
    const headers = (init?.headers ?? {}) as Record<string, string>;
    const signal = init?.signal ?? null;
    calls.push({ path, auth: headers["Authorization"] ?? null, signal });
    if (api.hang.has(path)) return never(signal);

    if (api.unauthorized) return Promise.resolve(new Response(null, { status: 401 }));
    if (api.refusedFor !== null) {
      const secs = api.refusedFor === "unsaid" ? 60 : api.refusedFor;
      const headers: Record<string, string> = { "content-type": "text/plain; charset=utf-8" };
      if (api.refusedFor !== "unsaid") headers["retry-after"] = String(secs);
      return Promise.resolve(
        new Response(`too many wrong tokens from this address; retry in ${secs} seconds`, { status: 429, headers }),
      );
    }
    if (path === "/api/status") {
      if (api.status === "hang") return never(signal);
      if (api.status === "fail") return Promise.resolve(new Response("database is locked", { status: 500 }));
      return Promise.resolve(json(TARGETS));
    }
    if (path === "/api/plugins" || path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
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

/// The sidebar's target links, top to bottom.
function sidebarTargets(): HTMLAnchorElement[] {
  return Array.from(document.querySelectorAll<HTMLAnchorElement>("aside.sidebar a.sidebar-target"));
}

/// Each sidebar target as [name, icon label].
function sidebarRows(): [string, string | null][] {
  return sidebarTargets().map((a) => [
    a.querySelector(".sidebar-target-name")?.textContent ?? "",
    a.querySelector(".status-icon")?.getAttribute("aria-label") ?? null,
  ]);
}

/// happy-dom has no `Option` constructor, which the home screen's silence
/// menus use; this one behaves as the browser's `new Option(text, value)`.
function OptionShim(text = "", value?: string): HTMLOptionElement {
  const option = document.createElement("option");
  option.text = text;
  if (value !== undefined) option.value = value;
  return option;
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal("Option", OptionShim);
  localStorage.clear();
  window.location.hash = "";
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

/// The wait card's pieces: the ticking line (null when it is not shown),
/// the banner and the button.
function waitCard(): { time: string | null; banner: string | null; retry: HTMLButtonElement | null } {
  const card = document.querySelector<HTMLElement>(".token-wait");
  const time = card?.querySelector<HTMLElement>(".token-wait-time") ?? null;
  return {
    time: time === null || time.hidden ? null : time.textContent,
    banner: card?.querySelector(".banner")?.textContent ?? null,
    retry: Array.from(card?.querySelectorAll("button") ?? []).find((b) => b.textContent === "Try again") ?? null,
  };
}

describe("renderApp", () => {
  it("lists every target in the sidebar, by name, each with its icon", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(sidebarRows()).toEqual([
      ["alpha", STATUS_GLYPH.up.label],
      ["bravo", STATUS_GLYPH.unmeasured.label],
      ["charlie", STATUS_GLYPH.down.label],
    ]);
    expect(sidebarTargets().map((a) => a.getAttribute("href"))).toEqual([
      "#/targets/alpha",
      "#/targets/bravo",
      "#/targets/charlie",
    ]);
  });

  it("links Overview, Add target and Settings from the sidebar, and drops the old top nav", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const sidebar = document.querySelector("aside.sidebar");
    expect(sidebar).not.toBeNull();
    const hrefs = Array.from(sidebar!.querySelectorAll("a")).map((a) => a.getAttribute("href"));
    expect(hrefs).toEqual(expect.arrayContaining(["#/", "#/targets/new", "#/settings"]));
    expect(sidebar!.textContent).toContain("BEACON");
    expect(document.querySelector(".top-nav")).toBeNull();
  });

  it("the_home_route_and_an_unknown_route_render_the_home_page", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    expect(document.querySelector("#screen h1")?.textContent).toBe("Overview");
    expect(document.querySelector("#screen section.summary")).not.toBeNull();
    expect(document.querySelector("#screen section.problems")).not.toBeNull();

    // An unknown route falls back to home rather than a blank pane.
    navigate("#/nowhere");
    await flush();

    expect(document.querySelector("#screen h1")?.textContent).toBe("Overview");
    expect(document.querySelector("#screen section.summary")).not.toBeNull();
  });

  it("marks the target on screen as the current page", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    navigate("#/targets/alpha");
    await flush();

    const current = sidebarTargets().filter((a) => a.getAttribute("aria-current") === "page");
    expect(current.map((a) => a.getAttribute("href"))).toEqual(["#/targets/alpha"]);
  });

  it("the_sidebar_marks_reports_current", async () => {
    fakeApi();
    window.location.hash = "#/reports";
    teardown = renderApp(root);
    await flush();

    const links = Array.from(document.querySelectorAll<HTMLAnchorElement>("aside.sidebar a"));
    const reports = links.filter((a) => a.getAttribute("href") === "#/reports");
    expect(reports, "one Reports link in the sidebar").toHaveLength(1);
    expect(reports[0].textContent).toBe("Reports");
    // It sits right after Overview.
    const hrefs = links.map((a) => a.getAttribute("href"));
    expect(hrefs.indexOf("#/reports")).toBe(hrefs.indexOf("#/") + 1);

    const current = links.filter((a) => a.getAttribute("aria-current") === "page");
    expect(current.map((a) => a.getAttribute("href"))).toEqual(["#/reports"]);
    expect(document.querySelector("#screen h1")?.textContent).toBe("Reports");
  });

  it("has one skip link to one main pane, before the sidebar", async () => {
    fakeApi();
    teardown = renderApp(root);
    await flush();

    const skips = document.querySelectorAll('a[href="#main"]');
    expect(skips).toHaveLength(1);
    expect(document.querySelectorAll("main#main")).toHaveLength(1);
    const sidebar = document.querySelector("aside.sidebar");
    expect(sidebar).not.toBeNull();
    expect(skips[0].compareDocumentPosition(sidebar!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("keeps_the_last_entries_and_shows_the_notice_in_main_when_the_poll_fails", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();
    expect(sidebarTargets()).toHaveLength(3);

    api.status = "fail";
    await vi.advanceTimersByTimeAsync(5_000);

    expect(sidebarRows().map(([name]) => name)).toEqual(["alpha", "bravo", "charlie"]);
    const banner = document.querySelector<HTMLElement>("main .app-notices .banner");
    expect(banner).not.toBeNull();
    expect(banner!.hidden).toBe(false);
    expect(banner!.textContent).toContain("Can't reach BEACON: database is locked");
    expect(document.querySelector("aside.sidebar .banner")).toBeNull();
  });

  it("a_status_poll_that_hangs_says_it_cannot_reach_beacon_within_20_s", async () => {
    const api = fakeApi();
    teardown = renderApp(root);
    await flush();

    // BEACON freezes: the tick at 5 s never gets an answer.
    api.status = "hang";
    await vi.advanceTimersByTimeAsync(19_999);
    expect(root.textContent).not.toContain("Can't reach BEACON");

    await vi.advanceTimersByTimeAsync(1);
    expect(root.textContent).toContain("Can't reach BEACON: no answer within 15 s.");
    expect(root.textContent).toContain("Showing data from 20s ago.");
    expect(sidebarRows().map(([name]) => name)).toEqual(["alpha", "bravo", "charlie"]);
    const hung = api.calls.filter((c) => c.path === "/api/status")[1];
    expect(hung.signal?.aborted).toBe(true);
  });

  it("leaving_a_page_aborts_its_reads_and_leaves_no_request_or_timer_behind", async () => {
    const api = fakeApi();
    // The overview's timeline never answers.
    api.hang.add("/api/timeline");
    teardown = renderApp(root);
    await flush();
    const timeline = api.calls.find((c) => c.path === "/api/timeline");
    expect(timeline).toBeDefined();
    expect(timeline!.signal?.aborted ?? false).toBe(false);

    // A poll tick is waiting on BEACON when the page is left.
    api.status = "hang";
    await vi.advanceTimersByTimeAsync(5_000);
    const tick = api.calls.filter((c) => c.path === "/api/status")[1];
    expect(tick.signal?.aborted ?? false).toBe(false);

    navigate("#/reports");
    await flush();

    // The overview's read went with the overview, at once; the poll's
    // tick is the app's, not the page's, and runs to its own limit.
    expect(timeline!.signal?.aborted).toBe(true);
    expect(tick.signal?.aborted).toBe(false);
    await vi.advanceTimersByTimeAsync(15_000);
    expect(tick.signal?.aborted).toBe(true);

    // Once the app is gone, nothing it started is still waiting.
    teardown();
    teardown = undefined;
    await vi.advanceTimersByTimeAsync(15_000);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("shows Loading, never No targets, before the first poll answers", async () => {
    const api = fakeApi();
    api.status = "hang";
    teardown = renderApp(root);
    await flush();

    const sidebar = document.querySelector("aside.sidebar");
    expect(sidebar).not.toBeNull();
    expect(sidebar!.textContent).toContain("Loading…");
    expect(sidebar!.textContent).not.toMatch(/no targets/i);
  });

  it("a_401_shows_one_prompt_over_the_whole_app", async () => {
    const api = fakeApi();
    api.unauthorized = true;
    teardown = renderApp(root);
    await flush();

    expect(document.querySelectorAll("form.token-form")).toHaveLength(1);
    expect(document.querySelector("aside.sidebar")).toBeNull();
    expect(api.count("/api/status")).toBe(1);

    // Further ticks do not poll behind the prompt.
    await vi.advanceTimersByTimeAsync(15_000);
    expect(api.count("/api/status")).toBe(1);

    // A submitted token brings the app back and restarts the poll with it.
    api.unauthorized = false;
    const input = document.querySelector<HTMLInputElement>("#field-token");
    expect(input).not.toBeNull();
    input!.value = "s3cret";
    document.querySelector("form.token-form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(sidebarTargets()).toHaveLength(3);
    const statusCalls = api.calls.filter((c) => c.path === "/api/status");
    expect(statusCalls.length).toBeGreaterThan(1);
    expect(statusCalls.slice(1).every((c) => c.auth === "Bearer s3cret")).toBe(true);
  });

  it("a_429_shows_the_wait_card_and_keeps_the_token", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();

    // One card says to wait, in place of the app and of the token prompt.
    expect(document.querySelectorAll(".token-wait")).toHaveLength(1);
    const card = document.querySelector<HTMLElement>(".token-wait")!;
    expect(card.querySelector("h1")?.textContent).toBe("Too many wrong tokens");
    expect(card.textContent).toContain("Wait 42 seconds, then try again.");
    expect(document.querySelector("form.token-form")).toBeNull();
    expect(document.querySelector("aside.sidebar")).toBeNull();
    expect(api.count("/api/status")).toBe(1);

    // Further ticks do not poll behind the card.
    await vi.advanceTimersByTimeAsync(15_000);
    expect(api.count("/api/status")).toBe(1);

    // "Try again", once the wait is over, brings the app back.
    await vi.advanceTimersByTimeAsync(30_000);
    api.refusedFor = null;
    const retry = Array.from(card.querySelectorAll("button")).find((b) => b.textContent === "Try again");
    expect(retry).toBeDefined();
    retry!.click();
    await flush();

    expect(sidebarTargets()).toHaveLength(3);
    expect(document.querySelector(".token-wait")).toBeNull();

    // The stored token was never asked for again, cleared or replaced.
    expect(getToken()).toBe("s3cret");
    const statusCalls = api.calls.filter((c) => c.path === "/api/status");
    expect(statusCalls.length).toBeGreaterThan(1);
    expect(statusCalls.every((c) => c.auth === "Bearer s3cret")).toBe(true);
  });

  it("a_429_without_retry_after_shows_the_wait_card_from_60_seconds_and_keeps_the_token", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = "unsaid";
    teardown = renderApp(root);
    await flush();

    const card = document.querySelector<HTMLElement>(".token-wait");
    expect(card).not.toBeNull();
    expect(card!.textContent).toContain("Wait 60 seconds, then try again.");
    expect(document.querySelector("form.token-form")).toBeNull();
    expect(getToken()).toBe("s3cret");
  });

  it("the_wait_card_counts_down_to_zero_and_then_says_so", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    expect(waitCard().time).toBe("Wait 42 seconds, then try again.");

    await vi.advanceTimersByTimeAsync(10_000);
    expect(waitCard().time).toBe("Wait 32 seconds, then try again.");

    await vi.advanceTimersByTimeAsync(31_000);
    expect(waitCard().time).toBe("Wait 1 second, then try again.");

    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBeNull();
    expect(waitCard().banner).toBe("The wait is over. You can try again now.");
  });

  it("the_wait_card_sends_no_request_until_the_wait_is_over", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    expect(api.count("/api/status")).toBe(1);

    await vi.advanceTimersByTimeAsync(41_000);
    expect(api.count("/api/status")).toBe(1);
    expect(waitCard().retry?.disabled).toBe(true);
    waitCard().retry!.click();
    await flush();
    expect(api.count("/api/status")).toBe(1);

    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().retry?.disabled).toBe(false);
    api.refusedFor = null;
    waitCard().retry!.click();
    await flush();
    expect(sidebarTargets()).toHaveLength(3);
    expect(document.querySelector(".token-wait")).toBeNull();
  });

  it("a_429_without_retry_after_counts_from_a_minute", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = "unsaid";
    teardown = renderApp(root);
    await flush();
    expect(waitCard().time).toBe("Wait 60 seconds, then try again.");

    await vi.advanceTimersByTimeAsync(59_000);
    expect(waitCard().time).toBe("Wait 1 second, then try again.");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBeNull();
    expect(waitCard().retry?.disabled).toBe(false);
  });

  it("a_slowed_tab_shows_the_clock_and_a_clock_jump_never_opens_the_button_early", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();

    // A background tab's timers are slowed: the clock moves, no tick runs.
    // The card has shown nothing new, and Try again is still off.
    vi.setSystemTime(Date.now() + 30_000);
    expect(waitCard().retry?.disabled).toBe(true);
    waitCard().retry!.click();
    await flush();
    expect(api.count("/api/status")).toBe(1);

    // The next tick shows what the clock says, not 42 less one.
    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBe("Wait 11 seconds, then try again.");
    expect(waitCard().retry?.disabled).toBe(true);

    // The clock jumps past the end: the next tick turns the button on.
    vi.setSystemTime(Date.now() + 60_000);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBeNull();
    expect(waitCard().retry?.disabled).toBe(false);

    // The clock then jumps back: a press sends nothing and the card counts
    // again from what the clock now says.
    vi.setSystemTime(Date.now() - 70_000);
    waitCard().retry!.click();
    await flush();
    expect(api.count("/api/status")).toBe(1);
    expect(waitCard().retry?.disabled).toBe(true);
    expect(waitCard().time).toBe("Wait 20 seconds, then try again.");
  });

  it("the_wait_cards_status_notice_is_not_rewritten_each_second", async () => {
    // The notice is a live region (role="status"): writing its same words
    // every second would have a screen reader say them every second.
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    const notice = document.querySelector<HTMLElement>(".token-wait .banner")!;
    expect(notice.getAttribute("role")).toBe("status");
    const written: string[] = [];
    const observer = new MutationObserver(() => written.push(notice.textContent ?? ""));
    observer.observe(notice, { childList: true, characterData: true, subtree: true });

    await vi.advanceTimersByTimeAsync(10_000);
    expect(written).toEqual([]);
    await vi.advanceTimersByTimeAsync(32_000);
    observer.disconnect();
    expect(written).toEqual(["The wait is over. You can try again now."]);
  });

  it("the_end_of_the_wait_is_said_once", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    await vi.advanceTimersByTimeAsync(42_000);

    const card = document.querySelector<HTMLElement>(".token-wait")!;
    const visibleText = Array.from(card.querySelectorAll<HTMLElement>("*"))
      .filter((el) => el.children.length === 0 && el.closest("[hidden]") === null)
      .map((el) => el.textContent ?? "")
      .join(" ");
    expect(visibleText.split("You can try again now.").length - 1).toBe(1);
    expect(waitCard().banner).toBe("The wait is over. You can try again now.");
    expect(waitCard().retry?.disabled).toBe(false);
  });

  it("a_clock_that_jumps_back_never_shows_or_waits_more_than_the_whole_wait", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();

    // The clock jumps back an hour: the card does not grow to an hour.
    vi.setSystemTime(Date.now() - 3_600_000);
    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBe("Wait 42 seconds, then try again.");
    expect(waitCard().retry?.disabled).toBe(true);

    // And it waits no more than the whole wait from there.
    await vi.advanceTimersByTimeAsync(41_000);
    expect(waitCard().time).toBe("Wait 1 second, then try again.");
    await vi.advanceTimersByTimeAsync(1_000);
    expect(waitCard().time).toBeNull();
    expect(waitCard().retry?.disabled).toBe(false);
    expect(api.count("/api/status")).toBe(1);
  });

  it("the_countdown_leaves_no_timer_behind", async () => {
    setToken("s3cret");
    const api = fakeApi();
    api.refusedFor = 42;
    teardown = renderApp(root);
    await flush();
    expect(document.querySelector(".token-wait")).not.toBeNull();

    // The screen goes away (a re-render): the countdown must stop with it.
    root.innerHTML = "";
    await vi.advanceTimersByTimeAsync(2_000);
    teardown();
    teardown = undefined;
    expect(vi.getTimerCount()).toBe(0);
  });
});
