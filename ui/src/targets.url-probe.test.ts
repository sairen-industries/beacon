// @vitest-environment happy-dom
// Website URL redirect discovery in the add/edit target form: probing on
// blur, presenting the three explicit operator choices, invalidating stale
// in-flight probes on edit, and never silently mutating fields on save.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { UiManifest, UrlProbeResponse } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-12-25T12:00:00Z");

const WEB_VITALS_MANIFEST: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web Vitals",
    settings_schema: [
      {
        key: "follow_redirects",
        label: "Follow redirects",
        kind: { integer: { min: 0, max: 10 } },
        help: "Redirects to follow before judging the response. Default 0.",
        metric_id: "uptime",
        default: "0",
      },
      {
        key: "follow_redirects",
        label: "Follow redirects",
        kind: { integer: { min: 0, max: 10 } },
        help: "Redirects to follow before measuring the final response. Default 0.",
        metric_id: "perf",
        default: "0",
      },
      {
        key: "required",
        label: "Required checks",
        kind: "text",
        help: "Comma-separated checks; advisory-only on plain HTTP unless set.",
        metric_id: "headers",
        default: null,
      },
    ],
    target_kinds: ["url"],
  },
];

type Call = { method: string; path: string; body: unknown };
type ProbeHandler = UrlProbeResponse | ((url: string) => UrlProbeResponse | Promise<UrlProbeResponse>);

function fakeApi(probe?: ProbeHandler): Call[] {
  const calls: Call[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", async (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    const parsedBody = typeof init?.body === "string" ? JSON.parse(init.body) : init?.body;
    calls.push({ method, path, body: parsedBody });

    if (method === "POST" && path === "/api/targets/probe-url") {
      const url = ((parsedBody as { url?: string } | undefined)?.url ?? "").trim();
      const answer =
        typeof probe === "function"
          ? await probe(url)
          : (probe ?? { status: 200, redirected: false, location: null, scheme_upgrade: false });
      return json(answer);
    }
    if (method === "POST" && path === "/api/targets") {
      return new Response(null, { status: 204 });
    }
    if (path === "/api/status") return json([]);
    if (path === "/api/plugins") return json(WEB_VITALS_MANIFEST);
    if (path === "/api/settings") {
      return json({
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
      });
    }
    if (path === "/api/uptime" || path === "/api/silences") return json([]);
    if (/^\/api\/targets\/[^/]+\/(signals|analysts|history)$/.test(path)) return json([]);
    if (/^\/api\/targets\/[^/]+\/series$/.test(path)) {
      return json({ range: "24h", bucket_secs: 300, points: [] });
    }
    return new Response("not found", { status: 404 });
  });
  return calls;
}

async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

function targetForm(): HTMLFormElement {
  const form = document.querySelector<HTMLFormElement>("main form.target-form");
  expect(form, "the target form").not.toBeNull();
  return form!;
}

function inputById(id: string): HTMLInputElement {
  const el = targetForm().querySelector<HTMLInputElement>(`#${id}`);
  expect(el, `input #${id}`).not.toBeNull();
  return el!;
}

function typeInto(el: HTMLInputElement, value: string): void {
  el.value = value;
  el.dispatchEvent(new Event("input", { bubbles: true }));
}

function redirectNotice(): HTMLElement {
  const el = targetForm().querySelector<HTMLElement>(".url-redirect-notice");
  expect(el, "redirect approval callout").not.toBeNull();
  return el!;
}

function noticeButton(text: string): HTMLButtonElement {
  const found = Array.from(redirectNotice().querySelectorAll<HTMLButtonElement>("button")).find(
    (b) => b.textContent === text,
  );
  expect(found, `callout button "${text}"`).toBeDefined();
  return found!;
}

let root: HTMLElement;
let teardown: (() => void) | null = null;

beforeEach(() => {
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

async function openNewUrlForm(): Promise<void> {
  window.location.hash = "#/targets/new";
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  teardown = renderApp(root);
  await flush();
}

describe("website URL redirect discovery", () => {
  it("probes once on blur and renders the approval callout with all three actions", async () => {
    const calls = fakeApi({
      status: 301,
      redirected: true,
      location: "https://example.com/",
      scheme_upgrade: true,
    });
    await openNewUrlForm();

    const urlInput = inputById("field-url");
    typeInto(urlInput, "http://example.com");
    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    // A second blur on the same URL does not re-probe.
    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    const probes = calls.filter((c) => c.path === "/api/targets/probe-url");
    expect(probes).toHaveLength(1);
    expect(probes[0]!.body).toEqual({ url: "http://example.com" });

    const notice = redirectNotice();
    expect(notice.hidden).toBe(false);
    expect(notice.getAttribute("aria-live")).toBe("polite");
    expect(notice.querySelector(".url-redirect-message")?.textContent).toContain(
      "This URL redirects (HTTP 301) to https://example.com/.",
    );
    expect(noticeButton("Use https://example.com/").classList.contains("btn-primary")).toBe(true);
    expect(noticeButton("Follow redirects instead")).toBeDefined();
    expect(noticeButton("Keep as-is")).toBeDefined();
  });

  it("updates the URL and hides plainHttpHint when clicking Use <location> for an HTTP -> HTTPS upgrade", async () => {
    fakeApi({
      status: 301,
      redirected: true,
      location: "https://example.com/",
      scheme_upgrade: true,
    });
    await openNewUrlForm();

    const urlInput = inputById("field-url");
    const plainHint = targetForm().querySelector<HTMLElement>(".plain-http-hint");
    expect(plainHint, "plain-http hint").not.toBeNull();
    expect(plainHint!.textContent).toBe(
      "Plain-HTTP target: TLS checks are skipped and security headers are advisory-only unless you explicitly require headers below.",
    );

    typeInto(urlInput, "http://example.com");
    expect(plainHint!.hidden).toBe(false);

    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    noticeButton("Use https://example.com/").click();

    expect(urlInput.value).toBe("https://example.com/");
    expect(plainHint!.hidden).toBe(true);
    expect(redirectNotice().hidden).toBe(true);
    const status = targetForm().querySelector<HTMLElement>(".url-probe-status");
    expect(status!.hidden).toBe(false);
    expect(status!.textContent).toBe("Updated URL to https://example.com/");
  });

  it("sets uptime and perf follow_redirects to 5 while preserving the original URL when clicking Follow redirects instead", async () => {
    const calls = fakeApi({
      status: 302,
      redirected: true,
      location: "https://example.com/app",
      scheme_upgrade: true,
    });
    await openNewUrlForm();

    typeInto(inputById("field-name"), "app");
    const urlInput = inputById("field-url");
    typeInto(urlInput, "http://example.com");
    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    noticeButton("Follow redirects instead").click();

    expect(urlInput.value).toBe("http://example.com");
    expect(inputById("settings-schema-field-uptime-follow_redirects").value).toBe("5");
    expect(inputById("settings-schema-field-perf-follow_redirects").value).toBe("5");
    expect(redirectNotice().hidden).toBe(true);
    const status = targetForm().querySelector<HTMLElement>(".url-probe-status");
    expect(status!.hidden).toBe(false);
    expect(status!.textContent).toBe("Set follow_redirects to 5 — keeping original URL");

    targetForm().querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
    await flush();

    const save = calls.find((c) => c.method === "POST" && c.path === "/api/targets");
    expect(save?.body).toEqual({
      name: "app",
      url: "http://example.com",
      settings: {
        "web-vitals": {
          uptime: { follow_redirects: 5 },
          perf: { follow_redirects: 5 },
        },
      },
    });
  });

  it("dismisses the callout without mutating URL or settings when clicking Keep as-is", async () => {
    fakeApi({
      status: 308,
      redirected: true,
      location: "https://example.com/new",
      scheme_upgrade: false,
    });
    await openNewUrlForm();

    const urlInput = inputById("field-url");
    typeInto(urlInput, "https://example.com/old");
    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    noticeButton("Keep as-is").click();

    expect(redirectNotice().hidden).toBe(true);
    expect(urlInput.value).toBe("https://example.com/old");
    expect(inputById("settings-schema-field-uptime-follow_redirects").value).toBe("");
    expect(inputById("settings-schema-field-perf-follow_redirects").value).toBe("");
  });

  it("invalidates an in-flight probe response when the user edits the URL", async () => {
    let resolveProbe!: (res: UrlProbeResponse) => void;
    fakeApi(
      () =>
        new Promise<UrlProbeResponse>((resolve) => {
          resolveProbe = resolve;
        }),
    );
    await openNewUrlForm();

    const urlInput = inputById("field-url");
    typeInto(urlInput, "http://stale.example.com");
    urlInput.dispatchEvent(new Event("blur"));
    await flush();

    // User edits the URL before the earlier probe answers.
    typeInto(urlInput, "https://fresh.example.com");

    resolveProbe({
      status: 301,
      redirected: true,
      location: "https://stale.example.com/",
      scheme_upgrade: true,
    });
    await flush();

    expect(redirectNotice().hidden).toBe(true);
  });

  it("shows no callout for 200 OK or unreachable responses and never blocks submitting", async () => {
    for (const answer of [
      { status: 200, redirected: false, location: null, scheme_upgrade: false },
      { status: null, redirected: false, location: null, scheme_upgrade: false },
    ] satisfies UrlProbeResponse[]) {
      const calls = fakeApi(answer);
      await openNewUrlForm();

      typeInto(inputById("field-name"), "site");
      const urlInput = inputById("field-url");
      typeInto(urlInput, "https://ok.example.com");
      urlInput.dispatchEvent(new Event("blur"));
      await flush();

      expect(redirectNotice().hidden).toBe(true);

      targetForm().querySelector<HTMLButtonElement>('button[type="submit"]')!.click();
      await flush();

      const save = calls.find((c) => c.method === "POST" && c.path === "/api/targets");
      expect(save?.body).toEqual({ name: "site", url: "https://ok.example.com" });

      teardown?.();
      teardown = null;
      vi.useRealTimers();
    }
  });
});
