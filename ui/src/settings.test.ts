// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { SettingsResponse, TargetConfigView, TargetStatus, UiManifest } from "./api";
import { renderApp } from "./app";

/// Saved settings with a webhook and email configured, so every card has
/// its fields and Remove email is on the page.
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
  email: {
    host: "smtp.example.com",
    port: 587,
    security: "starttls",
    username: "beacon",
    from: "beacon@example.com",
    to: ["ops@example.com"],
    password_set: true,
  },
};

/// One target, so the sidebar has something to draw.
const TARGETS: TargetStatus[] = [
  {
    metrics: [],
    name: "shop",
    address: "https://shop.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "15m",
  },
];

/// shop's own section, as the edit form loads it.
const SHOP_CONFIG: TargetConfigView = {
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
};

/// A plugin with one duration setting, for the edit form's plugin section.
const MANIFESTS: UiManifest[] = [
  {
    plugin_id: "web-vitals",
    nav_label: "Web vitals",
    settings_schema: [
      { key: "degraded_above", label: "Degraded above", kind: "duration", help: null, metric_id: "uptime", default: null },
    ],
    target_kinds: ["url"],
  },
];

/// A fake BEACON API behind a stubbed global `fetch`, answering with the
/// real API's JSON shapes. `settings` is what `GET /api/settings` answers;
/// `putSettings` decides what `PUT /api/settings` answers, and an accepted
/// PUT with a `webhook_url` configures that webhook, as the server does;
/// `unauthorized` makes every call a bodyless 401, as `require_token`
/// answers. A `"<METHOD> <path>"` in `hang` never answers. Records every
/// call as `"<METHOD> <path>"`.
function fakeApi() {
  const api = {
    settings: SETTINGS,
    unauthorized: false,
    putSettings: { status: 200, body: "" },
    puts: [] as unknown[],
    hang: new Set<string>(),
    /// While set, every request fails with a 500 "connection refused".
    down: false,
    calls: [] as string[],
    /// How many times `"<METHOD> <path>"` was sent.
    sent(key: string): number {
      return api.calls.filter((c) => c === key).length;
    },
  };

  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });

  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    api.calls.push(`${method} ${path}`);
    if (api.hang.has(`${method} ${path}`)) return new Promise<Response>(() => {});
    if (api.unauthorized) return Promise.resolve(new Response(null, { status: 401 }));
    if (api.down) return Promise.resolve(new Response("connection refused", { status: 500 }));
    if (path === "/api/status") return Promise.resolve(json(TARGETS));
    if (path === "/api/plugins") return Promise.resolve(json(MANIFESTS));
    if (path === "/api/targets/shop/config") return Promise.resolve(json(SHOP_CONFIG));
    if (path === "/api/settings" && method === "GET") return Promise.resolve(json(api.settings));
    if (path === "/api/settings" && method === "PUT") {
      const body = JSON.parse(String(init?.body)) as { webhook_url?: string; webhook_follow_ups?: boolean };
      api.puts.push(body);
      if (api.putSettings.status === 200) {
        if (body.webhook_url) {
          api.settings = {
            ...api.settings,
            notifiers: [{ kind: "webhook", configured: true, host: new URL(body.webhook_url).hostname }],
          };
        }
        if (body.webhook_follow_ups !== undefined) {
          api.settings = { ...api.settings, webhook_follow_ups: body.webhook_follow_ups };
        }
      }
      return Promise.resolve(new Response(api.putSettings.body, { status: api.putSettings.status }));
    }
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return api;
}

/// Let every pending fetch settle and the screen render, without moving
/// the clock to the next poll.
async function flush(): Promise<void> {
  await vi.advanceTimersByTimeAsync(0);
}

/// The main pane's `h2` headings' texts.
function headings(): string[] {
  return Array.from(document.querySelectorAll("main h2")).map((h) => h.textContent ?? "");
}

/// Every form control on the page lacking a `label[for]` naming it, by id
/// (or tag when it has none).
function unlabelled(scope: ParentNode): string[] {
  return Array.from(scope.querySelectorAll<HTMLElement>("input, select, textarea"))
    .filter((el) => !el.id || document.querySelector(`label[for="${el.id}"]`) === null)
    .map((el) => el.id || el.tagName);
}

/// The `.field` wrapping the control with id `id`.
function fieldOf(id: string): HTMLElement {
  const input = document.getElementById(id);
  const wrapper = input?.closest<HTMLElement>(".field");
  if (!wrapper) throw new Error(`no field for #${id}`);
  return wrapper;
}

/// The visible field errors' texts.
function shownFieldErrors(): string[] {
  return Array.from(document.querySelectorAll<HTMLElement>(".field-error"))
    .filter((e) => !e.hidden)
    .map((e) => e.textContent ?? "");
}

let root: HTMLElement;
let teardown: (() => void) | undefined;

/// Mount the full app on `hash`.
async function open(hash: string): Promise<void> {
  window.location.hash = hash;
  vi.useFakeTimers();
  teardown = renderApp(root);
  await flush();
}

beforeEach(() => {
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

describe("settings", () => {
  it("groups the screen into four cards: Defaults, Notifiers, Email and Test alert", async () => {
    fakeApi();
    await open("#/settings");

    for (const name of ["Defaults", "Notifiers", "Email", "Test alert"]) {
      const heading = Array.from(document.querySelectorAll("main h2")).find((h) => h.textContent === name);
      expect(heading, name).toBeDefined();
      expect(heading!.closest(".card"), name).not.toBeNull();
    }
    // Each heading heads a card of its own.
    const cardsWithHeadings = new Set(
      ["Defaults", "Notifiers", "Email", "Test alert"].map((name) =>
        Array.from(document.querySelectorAll("main h2"))
          .find((h) => h.textContent === name)!
          .closest(".card"),
      ),
    );
    expect(cardsWithHeadings.size).toBe(4);
    expect(headings()).toEqual(expect.arrayContaining(["Defaults", "Notifiers", "Email", "Test alert"]));
    expect(document.querySelector("main .page-header h1")?.textContent).toBe("Settings");
  });

  it("labels every input, select and textarea", async () => {
    fakeApi();
    await open("#/settings");

    expect(document.querySelectorAll("main input, main select, main textarea").length).toBeGreaterThan(10);
    expect(unlabelled(document.querySelector("main")!)).toEqual([]);
  });

  it("saves with a primary Save button and keeps Remove email a two-click danger button", async () => {
    fakeApi();
    await open("#/settings");

    const save = Array.from(document.querySelectorAll<HTMLButtonElement>("main form button.btn-primary"));
    expect(save.map((b) => b.textContent)).toEqual(["Save"]);
    expect(save[0].type).toBe("submit");

    const remove = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Remove email",
    );
    expect(remove).toBeDefined();
    expect(remove!.classList.contains("btn-danger")).toBe(true);
    remove!.click();
    expect(remove!.textContent).toBe("Click again to remove");
  });

  it("settings_have_no_probe_interval_or_connect_timeout_and_save_without_them", async () => {
    // No ticker reads the default interval or connect_timeout, so the page
    // neither shows them nor sends them: Save and Remove email leave both out.
    const api = fakeApi();
    await open("#/settings");

    expect(document.querySelector("#settings-field-interval")).toBeNull();
    expect(document.querySelector("#settings-field-connect_timeout")).toBeNull();
    const labels = Array.from(document.querySelectorAll("main label")).map((l) => l.textContent ?? "");
    expect(labels).not.toContain("Probe interval");
    expect(labels).not.toContain("Connect timeout");

    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(api.puts).toHaveLength(1);
    expect(api.puts[0]).toMatchObject({ timeout: "10s", alert_cooldown: "15m", webhook_follow_ups: false });
    expect("interval" in (api.puts[0] as object), "Save sends no interval").toBe(false);
    expect("connect_timeout" in (api.puts[0] as object), "Save sends no connect_timeout").toBe(false);

    const remove = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Remove email",
    )!;
    remove.click();
    remove.click();
    await flush();
    expect(api.puts).toHaveLength(2);
    expect(api.puts[1]).toMatchObject({ timeout: "10s", email: null });
    expect("interval" in (api.puts[1] as object), "Remove email sends no interval").toBe(false);
    expect("connect_timeout" in (api.puts[1] as object), "Remove email sends no connect_timeout").toBe(false);
  });

  it("wires the webhook follow-ups toggle and disables it when no webhook is configured or typed", async () => {
    const api = fakeApi();
    api.settings = { ...SETTINGS, notifiers: [], webhook_follow_ups: false };
    await open("#/settings");

    const toggle = document.querySelector<HTMLInputElement>("#settings-field-webhook_follow_ups")!;
    expect(toggle).not.toBeNull();
    expect(toggle.disabled).toBe(true);
    expect(toggle.checked).toBe(false);

    // Typing a webhook URL enables the toggle and lets the operator turn it on.
    const webhookUrl = document.querySelector<HTMLInputElement>("#settings-field-webhook_url")!;
    webhookUrl.value = "https://hooks.example.com/beacon";
    webhookUrl.dispatchEvent(new Event("input", { bubbles: true }));
    expect(toggle.disabled).toBe(false);

    toggle.checked = true;
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(api.puts).toHaveLength(1);
    expect(api.puts[0]).toMatchObject({
      webhook_url: "https://hooks.example.com/beacon",
      webhook_follow_ups: true,
    });
    // After re-render, the saved webhook keeps the toggle enabled and checked.
    const rerendered = document.querySelector<HTMLInputElement>("#settings-field-webhook_follow_ups")!;
    expect(rerendered.disabled).toBe(false);
    expect(rerendered.checked).toBe(true);
  });

  it("shows a rejected save's error under the field the server names", async () => {
    // Named by Alert cooldown: the Probe interval this used to use is gone.
    const api = fakeApi();
    api.putSettings = { status: 400, body: "target 'alert_cooldown' is invalid: must be greater than zero" };
    await open("#/settings");

    const cooldown = document.querySelector<HTMLInputElement>("#settings-field-alert_cooldown")!;
    cooldown.value = "0s";
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(api.puts).toHaveLength(1);
    const error = fieldOf("settings-field-alert_cooldown").querySelector<HTMLElement>(".field-error");
    expect(error).not.toBeNull();
    expect(error!.hidden).toBe(false);
    expect(error!.getAttribute("role")).toBe("alert");
    expect(error!.textContent).toBe("must be greater than zero");
    expect(cooldown.getAttribute("aria-invalid")).toBe("true");
    // Only that field shows an error; the save's banner is kept.
    expect(shownFieldErrors()).toEqual(["must be greater than zero"]);
    expect(document.querySelector("main")!.textContent).toContain(
      "Could not save settings: target 'alert_cooldown' is invalid: must be greater than zero",
    );

    // A good save clears it.
    api.putSettings = { status: 200, body: "" };
    cooldown.value = "45m";
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(shownFieldErrors()).toEqual([]);
  });

  it("puts a shared duration rule's error under timeout when timeout is zero", async () => {
    const api = fakeApi();
    const reason = "timeout and connect_timeout must be greater than zero";
    api.putSettings = { status: 400, body: `target 'timeout' is invalid: ${reason}` };
    await open("#/settings");

    const timeout = document.querySelector<HTMLInputElement>("#settings-field-timeout")!;
    timeout.value = "0ms";
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(api.puts).toHaveLength(1);
    expect(timeout.getAttribute("aria-invalid")).toBe("true");
    expect(fieldOf(timeout.id).querySelector<HTMLElement>(".field-error")!.textContent).toBe(reason);
    expect(shownFieldErrors()).toEqual([reason]);
    expect(document.querySelector("main")!.textContent).toContain(
      `Could not save settings: target 'timeout' is invalid: ${reason}`,
    );
  });

  it("puts a shared threshold rule's error under each zero threshold, not under the field the server names", async () => {
    const api = fakeApi();
    const reason = "thresholds must be at least 1";
    api.putSettings = { status: 400, body: `target 'failure_threshold' is invalid: ${reason}` };
    await open("#/settings");

    const failure = document.querySelector<HTMLInputElement>("#settings-field-failure_threshold")!;
    const recovery = document.querySelector<HTMLInputElement>("#settings-field-recovery_threshold")!;
    const degraded = document.querySelector<HTMLInputElement>("#settings-field-degraded_threshold")!;
    recovery.value = "0";
    degraded.value = "0";
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(recovery.getAttribute("aria-invalid")).toBe("true");
    expect(degraded.getAttribute("aria-invalid")).toBe("true");
    expect(fieldOf(recovery.id).querySelector<HTMLElement>(".field-error")!.textContent).toBe(reason);
    expect(fieldOf(degraded.id).querySelector<HTMLElement>(".field-error")!.textContent).toBe(reason);
    expect(failure.hasAttribute("aria-invalid")).toBe(false);
    expect(shownFieldErrors()).toEqual([reason, reason]);
  });

  it("keeps a shared rule's error in the banner only when no field it covers breaks it", async () => {
    const api = fakeApi();
    api.putSettings = {
      status: 400,
      body: "target 'timeout' is invalid: timeout and connect_timeout must be greater than zero",
    };
    await open("#/settings");

    // Every duration as loaded (none zero): the page cannot tell which is wrong.
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(shownFieldErrors()).toEqual([]);
    expect(document.querySelectorAll("main [aria-invalid]")).toHaveLength(0);
    expect(document.querySelector("main")!.textContent).toContain(
      "Could not save settings: target 'timeout' is invalid: timeout and connect_timeout must be greater than zero",
    );
  });

  it("keeps an error naming no field in the banner only", async () => {
    const api = fakeApi();
    api.putSettings = { status: 409, body: "config file changed on disk since it was read; reload and retry" };
    await open("#/settings");

    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(shownFieldErrors()).toEqual([]);
    expect(document.querySelector("main")!.textContent).toContain(
      "Could not save settings: config file changed on disk since it was read; reload and retry",
    );
  });
});

describe("the alerts banner on settings", () => {
  it("settings_shows_the_banner_until_a_channel_is_saved", async () => {
    const api = fakeApi();
    api.settings = { ...SETTINGS, notifiers: [], email: null };
    await open("#/settings");

    const banner = (): HTMLElement | null => {
      const el = document.querySelector<HTMLElement>("#screen .banner-warning");
      return el !== null && el.closest("[hidden]") === null ? el : null;
    };
    expect(banner()).not.toBeNull();
    expect(banner()!.textContent).toBe("Alerts go nowhere: no email or webhook is set up. Add one below.");
    // The form is right here: no link away from it.
    expect(banner()!.querySelector("a")).toBeNull();
    // At the top, above the cards.
    const form = document.querySelector("main form.settings-form")!;
    expect(banner()!.compareDocumentPosition(form) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();

    document.querySelector<HTMLInputElement>("#settings-field-webhook_url")!.value = "https://hooks.example.com/beacon";
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    expect(api.puts).toHaveLength(1);
    expect(banner()).toBeNull();
    expect(document.querySelector("main .notifier-list")?.textContent).toContain("webhook: configured");
  });
});

describe("the target form", () => {
  it("is one card of labelled fields with a primary submit", async () => {
    fakeApi();
    await open("#/targets/new");

    const form = document.querySelector<HTMLFormElement>("main form.target-form")!;
    expect(form).not.toBeNull();
    expect(form.closest(".card")).not.toBeNull();
    expect(document.querySelector("main .page-header h1")?.textContent).toBe("Add target");
    expect(document.querySelectorAll("main .card")).toHaveLength(1);
    expect(unlabelled(form)).toEqual([]);
    const submit = form.querySelector<HTMLButtonElement>("button.btn-primary");
    expect(submit?.textContent).toBe("Add target");
    expect(submit?.type).toBe("submit");
    // Cancel still leads home.
    const cancel = Array.from(document.querySelectorAll<HTMLAnchorElement>("main a")).find(
      (a) => a.textContent === "Cancel",
    );
    expect(cancel?.getAttribute("href")).toBe("#/");
  });

  it("puts a plugin setting's error under its field", async () => {
    fakeApi();
    await open("#/targets/shop/edit");

    const form = document.querySelector<HTMLFormElement>("main form.target-form")!;
    expect(unlabelled(form)).toEqual([]);

    const input = document.querySelector<HTMLInputElement>("#settings-schema-field-uptime-degraded_above")!;
    expect(input).not.toBeNull();
    input.value = "soon";
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    const error = fieldOf(input.id).querySelector<HTMLElement>(".field-error");
    expect(error).not.toBeNull();
    expect(error!.hidden).toBe(false);
    expect(error!.getAttribute("role")).toBe("alert");
    expect(error!.textContent).toBe('Must be a duration such as "30s" or "1h".');
    expect(document.querySelector("main")!.textContent).toContain(
      "Fix the highlighted settings fields before saving.",
    );
    // The plugin section sits in the form's one card.
    expect(input.closest(".card")).toBe(form.closest(".card"));
    expect(form.closest(".card")).not.toBeNull();
  });
});

describe("the token prompt", () => {
  it("is a centred card holding the labelled token form", async () => {
    const api = fakeApi();
    api.unauthorized = true;
    await open("#/settings");

    const form = document.querySelector("form.token-form");
    expect(form).not.toBeNull();
    const card = form!.closest(".card");
    expect(card).not.toBeNull();
    expect(card!.classList.contains("token-card")).toBe(true);
    expect(card!.querySelector("h1")?.textContent).toBe("API token required");
    expect(unlabelled(card!)).toEqual([]);
  });

  it("keeps the not-accepted notice and the way out inside the card", async () => {
    localStorage.setItem("beacon.apiToken", "wrong");
    const api = fakeApi();
    api.unauthorized = true;
    await open("#/settings");

    const card = document.querySelector(".token-card")!;
    expect(card).not.toBeNull();
    expect(card.textContent).toContain("That token was not accepted.");
    const retry = Array.from(card.querySelectorAll("a")).find((a) => a.textContent === "Use a different token");
    expect(retry).toBeDefined();

    retry!.click();
    expect(localStorage.getItem("beacon.apiToken")).toBeNull();
    expect(document.querySelector(".token-card form.token-form")).not.toBeNull();
    expect(document.querySelector(".token-card")!.textContent).not.toContain("That token was not accepted.");
  });
});

/// Every banner now visible in the main pane.
function visibleBanners(): HTMLElement[] {
  return Array.from(document.querySelectorAll<HTMLElement>("main .banner")).filter((b) => !b.hidden);
}

describe("a Settings page opened while BEACON is not answering (trace)", () => {
  it("the_settings_are_read_again_once_beacon_answers", async () => {
    const api = fakeApi();
    api.down = true;
    await open("#/settings");
    expect(visibleBanners().map((b) => b.textContent)).toEqual([
      expect.stringMatching(/^Can't reach BEACON: /),
      "Could not load settings: connection refused",
    ]);

    api.down = false;
    await vi.advanceTimersByTimeAsync(5_000);
    await flush();
    expect(visibleBanners()).toEqual([]);
    expect(document.querySelector("main form.settings-form")).not.toBeNull();
    // One retry on recovery, then nothing more: no polling.
    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.sent("GET /api/settings")).toBe(2);
  });
});

describe("a failed settings save", () => {
  it("a_refused_settings_save_is_shown_beside_save_and_announced", async () => {
    const api = fakeApi();
    const reason = "config file changed on disk since it was read; reload and retry";
    api.putSettings = { status: 400, body: reason };
    await open("#/settings");
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([`Could not save settings: ${reason}`]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(banners[0].nextElementSibling?.classList.contains("form-actions")).toBe(true);
  });

  it("a_failed_remove_email_is_shown_under_its_button", async () => {
    const api = fakeApi();
    api.putSettings = { status: 500, body: "disk full" };
    await open("#/settings");
    const remove = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Remove email",
    )!;
    remove.click();
    remove.click();
    await flush();

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual(["Could not remove email: disk full"]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(remove.nextElementSibling).toBe(banners[0]);
  });

  it("a_new_attempt_leaves_no_older_settings_failure_on_the_page", async () => {
    const api = fakeApi();
    api.putSettings = { status: 500, body: "disk full" };
    await open("#/settings");
    const form = document.querySelector("main form")!;
    const remove = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Remove email",
    )!;

    // A failed save, then a failed removal: only the later one is shown.
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(visibleBanners().map((b) => b.textContent)).toEqual(["Could not save settings: disk full"]);
    remove.click();
    remove.click();
    await flush();
    expect(visibleBanners().map((b) => b.textContent)).toEqual(["Could not remove email: disk full"]);

    // A failed save again: the removal's message is gone.
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(visibleBanners().map((b) => b.textContent)).toEqual(["Could not save settings: disk full"]);

    // A good save leaves nothing behind.
    api.putSettings = { status: 200, body: "" };
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(visibleBanners().filter((b) => b.classList.contains("banner-error"))).toEqual([]);
    expect(visibleBanners().map((b) => b.textContent)).toContain("Settings saved.");
  });
});

const UNANSWERED =
  "BEACON did not answer within 60 s. The change may or may not have been applied: check before trying again.";

describe("a settings change BEACON does not answer", () => {
  it("a_settings_save_with_no_answer_says_it_may_have_been_applied", async () => {
    const api = fakeApi();
    api.hang.add("PUT /api/settings");
    await open("#/settings");
    document.querySelector("main form")!.dispatchEvent(new Event("submit", { cancelable: true }));
    await vi.advanceTimersByTimeAsync(60_000);

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([UNANSWERED]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    // No field is wrong: none is marked.
    expect(shownFieldErrors()).toEqual([]);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.sent("PUT /api/settings")).toBe(1);
  });

  it("save_is_off_while_its_write_is_in_flight", async () => {
    const api = fakeApi();
    api.hang.add("PUT /api/settings");
    await open("#/settings");
    const form = document.querySelector("main form")!;
    const save = form.querySelector<HTMLButtonElement>('button[type="submit"]')!;
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(save.disabled).toBe(true);
    // Enter in a field submits the form even so: nothing is sent again.
    form.dispatchEvent(new Event("submit", { cancelable: true }));
    await flush();
    expect(api.sent("PUT /api/settings")).toBe(1);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(save.disabled).toBe(false);
    expect(visibleBanners().map((b) => b.textContent)).toEqual([UNANSWERED]);
  });

  it("remove_email_and_send_test_alert_are_off_while_their_writes_are_in_flight", async () => {
    const api = fakeApi();
    api.hang.add("PUT /api/settings");
    api.hang.add("POST /api/notifiers/test");
    await open("#/settings");
    const named = (text: string): HTMLButtonElement =>
      Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find((b) => b.textContent === text)!;
    const send = named("Send test alert");
    send.click();
    await flush();
    expect(send.disabled).toBe(true);
    const remove = named("Remove email");
    remove.click();
    remove.click();
    await flush();
    expect(remove.disabled).toBe(true);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(send.disabled).toBe(false);
    expect(remove.disabled).toBe(false);
    expect(api.sent("PUT /api/settings")).toBe(1);
    expect(api.sent("POST /api/notifiers/test")).toBe(1);
  });

  it("removing_email_with_no_answer_says_it_may_have_been_applied", async () => {
    const api = fakeApi();
    api.hang.add("PUT /api/settings");
    await open("#/settings");
    const remove = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Remove email",
    )!;
    remove.click();
    remove.click();
    await vi.advanceTimersByTimeAsync(60_000);

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([UNANSWERED]);
    expect(banners[0].getAttribute("role")).toBe("alert");

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.sent("PUT /api/settings")).toBe(1);
  });

  it("a_test_alert_with_no_answer_says_it_may_have_been_sent", async () => {
    const api = fakeApi();
    api.hang.add("POST /api/notifiers/test");
    await open("#/settings");
    const send = Array.from(document.querySelectorAll<HTMLButtonElement>("main button")).find(
      (b) => b.textContent === "Send test alert",
    )!;
    send.click();
    await vi.advanceTimersByTimeAsync(60_000);

    const banners = visibleBanners();
    expect(banners.map((b) => b.textContent)).toEqual([
      "BEACON did not answer within 60 s. The test alert may or may not have been sent: check your channels before sending another.",
    ]);
    expect(banners[0].getAttribute("role")).toBe("alert");
    expect(send.disabled).toBe(false);
    expect(document.querySelectorAll("main .test-results li")).toHaveLength(0);

    await vi.advanceTimersByTimeAsync(60_000);
    expect(api.sent("POST /api/notifiers/test")).toBe(1);
  });
});
