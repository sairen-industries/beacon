// @vitest-environment happy-dom
// Trace: what the operator types under "What stands behind it" reaches the
// body the real API client PUTs, and the server's refusal reaches the field
// it is about.
//
// Rationale: lib/target-form.test.ts checks what the four fields send and
// where a refusal belongs, and targets.test.ts drives the form against a
// hand-made save. Neither follows the whole way through the real `api.ts`
// client: the config view's `scope` filling the fields, the edited fields
// packed into `TargetInput.scope`, the one PUT that leaves, and the 400's
// text read back under a field. The Rust half is
// `the_forms_body_is_saved_and_its_refusal_reads_as_the_form_expects` in
// crates/core/tests/api_targets_say_what_stands_behind_them.rs, which sends
// this test's exact body to the real API and gets this test's exact
// refusal. BODY and REFUSAL below are the two strings they share.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { TargetConfigView, TargetStatus } from "./api";
import { renderApp } from "./app";

const NOW = Date.parse("2026-11-11T12:00:00Z");

/// The one PUT body the form sends. The same string is in the Rust test.
const BODY = `{"name":"app02","scope":{"guest":"pve1/ct/101","node":null,"exporter":"media-ct","units":["media.service"],"containers":[]}}`;

/// The server's answer when no target is named media-ct. The same string
/// is in the Rust test.
const REFUSAL = `target 'app02' is invalid: [target.scope] exporter "media-ct" is not a running target`;

/// app02 as `/api/status` lists it.
function app02Status(): TargetStatus {
  return {
    metrics: [],
    name: "app02",
    address: "https://app02.example.com",
    kind: "url",
    interval: "30s",
    timeout: "10s",
    failure_threshold: 3,
    recovery_threshold: 2,
    degraded_threshold: 3,
    alert_cooldown: "5m",
  };
}

/// app02 as `GET /api/targets/app02/config` answers: a website whose scope
/// names its Proxmox container and nothing else.
function app02Config(): TargetConfigView {
  return {
    name: "app02",
    url: "https://app02.example.com/",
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
    scope: { guest: "pve1/ct/101", node: null, exporter: null, units: [], containers: [] },
    settings: {},
  };
}

type Call = { method: string; path: string; body: string | null };

/// A fake BEACON API behind a stubbed global `fetch`: app02's status and
/// config view, no plugins, and a save refused with REFUSAL. Records every
/// call that is not a GET, with the body as the text that left.
function fakeApi(): Call[] {
  const calls: Call[] = [];
  const json = (body: unknown): Response =>
    new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  vi.stubGlobal("fetch", (input: string, init?: RequestInit): Promise<Response> => {
    const path = new URL(input, "http://beacon.test").pathname;
    const method = init?.method ?? "GET";
    if (method !== "GET") {
      calls.push({ method, path, body: typeof init?.body === "string" ? init.body : null });
      if (method === "PUT" && path === "/api/targets/app02") {
        return Promise.resolve(new Response(REFUSAL, { status: 400 }));
      }
      return Promise.resolve(new Response("not found", { status: 404 }));
    }
    if (path === "/api/status") return Promise.resolve(json([app02Status()]));
    if (path === "/api/targets") return Promise.resolve(json([{ ...app02Status(), metrics: undefined }]));
    if (path === "/api/targets/app02/config") return Promise.resolve(json(app02Config()));
    if (path === "/api/plugins" || path === "/api/uptime" || path === "/api/silences") return Promise.resolve(json([]));
    return Promise.resolve(new Response("not found", { status: 404 }));
  });
  return calls;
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

let root: HTMLElement;
let teardown: (() => void) | null = null;

beforeEach(() => {
  localStorage.clear();
  root = document.createElement("div");
  document.body.appendChild(root);
});

afterEach(() => {
  teardown?.();
  teardown = null;
  root.remove();
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe("what stands behind a target, from the form to the API and back", () => {
  it("the_typed_scope_is_the_put_body_and_the_servers_refusal_lands_under_its_field", async () => {
    const calls = fakeApi();
    window.location.hash = "#/targets/app02/edit";
    vi.useFakeTimers();
    vi.setSystemTime(NOW);
    teardown = renderApp(root);
    await flush();

    // The form opens on what the file says.
    expect(inputLabelled("Proxmox guest").value).toBe("pve1/ct/101");
    expect(inputLabelled("Host target with the exporter").value).toBe("");

    typeInto(inputLabelled("Host target with the exporter"), "media-ct");
    typeInto(inputLabelled("systemd units"), "media.service");
    targetForm().dispatchEvent(new Event("submit", { cancelable: true, bubbles: true }));
    await flush();

    // One PUT, and its body is the string the Rust test sends.
    expect(calls).toEqual([{ method: "PUT", path: "/api/targets/app02", body: BODY }]);

    // The server's words, after its `[target.scope] ` marker, under the
    // field they are about.
    const exporter = inputLabelled("Host target with the exporter");
    const error = document.getElementById(`${exporter.id}-error`);
    expect(error, "an error line under the exporter field").not.toBeNull();
    expect(error!.hidden).toBe(false);
    expect(error!.textContent).toBe('exporter "media-ct" is not a running target');
    expect(exporter.getAttribute("aria-invalid")).toBe("true");
    expect(targetForm().querySelector<HTMLDetailsElement>("details.advanced")?.open).toBe(true);
    // The form stays where it is: a refused save does not navigate away.
    expect(window.location.hash).toBe("#/targets/app02/edit");
  });
});
