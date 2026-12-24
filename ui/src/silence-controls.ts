// Silence controls (row 5.4): the Silence menus, the custom-window form, the
// error banner, the all-targets banner, the list of silences and a target's
// "Silenced until …" badge, with the API calls behind them.
//
// Rationale: the dashboard used to own all of this, so only its overview
// rows could silence a target. The spec splits it: the home page keeps
// "Silence all", the all-targets banner and the list, and each target's
// Silence menu and badge move to the target page. One module serves both
// screens so every message, safety rule and API call stays the same where
// it moves: the presets and "Custom…", the form's validation message,
// "Could not silence …", "Could not end the silence", an already-ended
// silence counting as ended, and a failed load keeping the last list and
// saying so, never showing an empty one as if nothing were silenced. The
// wording lives in ./lib/silences.ts, which has unit tests; this module is
// the DOM and the calls. The screen decides when to reload (each poll
// tick), since the module has no timer of its own.

import { api, ApiError, UnansweredWriteError, type SilenceView } from "./api";
import { withAuth } from "./auth";
import { banner as bannerEl } from "./components/banner";
import {
  alreadyEnded,
  badgeText,
  globalSilence,
  listLines,
  PRESETS,
  silenceBody,
  silenceFor,
  type SilenceChoice,
} from "./lib/silences";

/// The Silence menu's value for "Custom…".
const CUSTOM = "custom";

export interface SilenceControls {
  /// The Silence menu for one target, or "Silence all" for null.
  menu(target: string | null): HTMLSelectElement;
  /// The banner for errors, the custom-window form, the all-targets banner and the list (home only).
  strip(): HTMLElement;
  /// The error banner and custom-window form alone (the target page).
  inline(): HTMLElement;
  /// A "Silenced until …" badge with its End button for `target`, re-rendered on every load; empty when none.
  badge(target: string): HTMLElement;
  /// Reload now.
  refresh(): Promise<void>;
  /// Called after each successful load, until `stop`.
  onChange(fn: (silences: SilenceView[]) => void): void;
  /// Stop all work (the screen is leaving or a token prompt covers it).
  stop(): void;
}

/// A `datetime-local` input's value for `d`, in the browser's local time.
function localInputValue(d: Date): string {
  const pad = (n: number): string => String(n).padStart(2, "0");
  return (
    `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}` +
    `T${pad(d.getHours())}:${pad(d.getMinutes())}`
  );
}

/// An option reading `text` with value `value`, as `new Option(text,
/// value)` builds it; built by hand since not every DOM (happy-dom, which
/// the screens' tests run in) has the `Option` constructor.
function option(text: string, value: string): HTMLOptionElement {
  const el = document.createElement("option");
  el.text = text;
  el.value = value;
  return el;
}

/// `root` is where withAuth prompts; `onTokenEntered` rebuilds the screen once a token is entered after a 401.
/// `onTokenPrompt`, when given, is told that one of these calls put the
/// token prompt over the screen, so the screen can stop its other work.
export function createSilenceControls(
  root: HTMLElement,
  onTokenEntered: () => void,
  onTokenPrompt?: () => void,
): SilenceControls {
  let live = true;
  let awaitingToken = false;
  let silences: SilenceView[] = [];
  let silencesLoaded = false;
  let loadError: string | null = null;
  let actionError: string | null = null;
  const listeners = new Set<(silences: SilenceView[]) => void>();
  /// Every badge handed out, redrawn on each load.
  const badges: { target: string; element: HTMLElement }[] = [];
  /// The silences whose End is in flight: their End buttons stay off, even
  /// when a load redraws them, until the write ends or its 60 s pass.
  const ending = new Set<number>();

  // Its messages follow the operator's actions: announced.
  const errorBanner = bannerEl("error");
  errorBanner.setAttribute("role", "alert");

  const allBanner = document.createElement("div");
  allBanner.className = "silence-banner";
  allBanner.hidden = true;

  const customForm = buildCustomForm();

  const list = document.createElement("ul");
  list.className = "silence-list";
  list.setAttribute("aria-label", "Silences");
  list.hidden = true;

  /// A Silence menu for one target, or for every target when `target` is
  /// `null`: the presets, then "Custom…", which opens the window form.
  function menu(target: string | null): HTMLSelectElement {
    const select = document.createElement("select");
    select.className = "silence-menu";
    select.setAttribute("aria-label", target === null ? "Silence all targets" : `Silence ${target}`);
    select.add(option(target === null ? "Silence all" : "Silence", ""));
    for (const p of PRESETS) select.add(option(p, p));
    select.add(option("Custom…", CUSTOM));
    select.addEventListener("change", () => {
      const choice = select.value;
      select.value = "";
      if (choice === CUSTOM) customForm.open(target);
      else if (choice !== "") {
        // Off while the write is in flight, so a second choice sends nothing.
        select.disabled = true;
        void createSilence(target, { preset: choice }).finally(() => {
          select.disabled = false;
        });
      }
    });
    return select;
  }

  /// The custom-window form: start, end and reason, in local time. One form
  /// serves every menu; opening it for another target retargets it.
  function buildCustomForm(): { element: HTMLFormElement; open(target: string | null): void } {
    const form = document.createElement("form");
    form.className = "silence-form";
    form.hidden = true;

    const title = document.createElement("p");
    title.className = "silence-form-title";
    form.appendChild(title);

    function field(label: string, input: HTMLInputElement): HTMLInputElement {
      const wrap = document.createElement("label");
      wrap.className = "field";
      const span = document.createElement("span");
      span.textContent = label;
      wrap.append(span, input);
      form.appendChild(wrap);
      return input;
    }
    const input = (type: string): HTMLInputElement => {
      const el = document.createElement("input");
      el.type = type;
      return el;
    };
    const start = field("Start", input("datetime-local"));
    const end = field("End", input("datetime-local"));
    const reason = field("Reason (optional)", input("text"));
    reason.maxLength = 200;
    start.required = true;
    end.required = true;

    const buttons = document.createElement("div");
    buttons.className = "actions";
    const save = document.createElement("button");
    save.type = "submit";
    save.textContent = "Silence";
    const cancel = document.createElement("button");
    cancel.type = "button";
    cancel.textContent = "Cancel";
    buttons.append(save, cancel);
    form.appendChild(buttons);

    let target: string | null = null;
    cancel.addEventListener("click", () => {
      form.hidden = true;
    });
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      // A datetime-local value has no offset, so it parses as local time.
      const from = new Date(start.value);
      const to = new Date(end.value);
      if (Number.isNaN(from.getTime()) || Number.isNaN(to.getTime())) {
        showActionError("Give the silence a start and an end.");
        return;
      }
      save.disabled = true;
      void createSilence(target, { start: from, end: to, reason: reason.value }).then((ok) => {
        save.disabled = false;
        if (ok) form.hidden = true;
      });
    });

    return {
      element: form,
      open(next) {
        target = next;
        title.textContent = next === null ? "Silence every target" : `Silence ${next}`;
        const now = new Date();
        start.value = localInputValue(now);
        end.value = localInputValue(new Date(now.getTime() + 3_600_000));
        reason.value = "";
        form.hidden = false;
        start.focus();
      },
    };
  }

  function showActionError(message: string | null): void {
    actionError = message;
    renderErrorBanner();
  }

  function renderErrorBanner(): void {
    const lines = [actionError, loadError].filter((m): m is string => m !== null);
    errorBanner.hidden = lines.length === 0;
    // Written only when it changed, so a reload that fails the same way on
    // every tick is not announced again.
    const text = lines.join(" ");
    if (errorBanner.textContent !== text) errorBanner.textContent = text;
  }

  /// Draw one badge: the silence holding `target` that ends last, with its
  /// End button; empty and hidden when none holds it.
  function renderBadge(target: string, element: HTMLElement, now: Date): void {
    element.innerHTML = "";
    const held = silenceFor(target, silences);
    element.hidden = held === null;
    if (held === null) return;

    const badge = document.createElement("span");
    badge.className = "badge silence-badge";
    badge.textContent = badgeText(held, now);
    badge.title =
      (held.target === null ? "Every target is silenced." : `${target} is silenced.`) +
      " Alarms are held until then, not dropped." +
      (held.reason ? ` Reason: ${held.reason}` : "");

    const end = document.createElement("button");
    end.type = "button";
    end.className = "silence-end";
    end.textContent = "End";
    end.title = held.target === null ? "End the silence on every target" : `End the silence on ${target}`;
    end.disabled = ending.has(held.id);
    end.addEventListener("click", () => void endSilence(held.id));
    element.append(badge, end);
  }

  /// Draw the all-targets banner, the list and every badge from the last
  /// silences loaded.
  function render(): void {
    const now = new Date();
    const all = globalSilence(silences);
    allBanner.hidden = all === null;
    allBanner.textContent =
      all === null
        ? ""
        : `All targets: ${badgeText(all, now)}. Alarms are held, not dropped: ` +
          "a target still down when it ends alerts then." +
          (all.reason ? ` Reason: ${all.reason}` : "");

    list.innerHTML = "";
    for (const line of listLines(silences, now)) {
      const li = document.createElement("li");
      const text = document.createElement("span");
      text.textContent = line.text;
      const button = document.createElement("button");
      button.type = "button";
      button.textContent = line.action;
      button.disabled = ending.has(line.id);
      button.addEventListener("click", () => void endSilence(line.id));
      li.append(text, button);
      list.appendChild(li);
    }
    list.hidden = silences.length === 0;

    for (const b of badges) renderBadge(b.target, b.element, now);
  }

  /// A call put the token prompt over the screen: stop, and tell the screen.
  function tokenPrompted(): void {
    awaitingToken = true;
    onTokenPrompt?.();
  }

  /// Returns false when the call was refused, failed, or needs a token. A
  /// failure `done` accepts (by HTTP status) means the change had already
  /// happened, so it counts as success: no error, and the list refreshes.
  async function silenceCall(
    what: string,
    call: () => Promise<unknown>,
    done: (status: number) => boolean = () => false,
  ): Promise<boolean> {
    let result: unknown;
    try {
      result = await withAuth(root, call, onTokenEntered);
    } catch (e) {
      if (e instanceof UnansweredWriteError) {
        // No answer in time: it may have been applied, so not "Could not".
        showActionError(e.message);
        return false;
      }
      if (!(e instanceof ApiError && done(e.status))) {
        showActionError(`${what}: ${e instanceof ApiError ? e.message : "unknown error"}.`);
        return false;
      }
    }
    if (result === null) {
      tokenPrompted();
      return false;
    }
    showActionError(null);
    await refresh();
    return true;
  }

  function createSilence(target: string | null, choice: SilenceChoice): Promise<boolean> {
    return silenceCall(`Could not silence ${target ?? "every target"}`, () =>
      api.createSilence(silenceBody(target, choice)),
    );
  }

  async function endSilence(id: number): Promise<boolean> {
    if (ending.has(id)) return false;
    ending.add(id);
    render();
    try {
      return await silenceCall("Could not end the silence", () => api.endSilence(id), alreadyEnded);
    } finally {
      ending.delete(id);
      if (live) render();
    }
  }

  /// Refresh the silences. A failure keeps the last list and says so.
  async function refresh(): Promise<void> {
    if (awaitingToken || !live) return;

    let next: SilenceView[] | null;
    try {
      next = await withAuth(root, () => api.listSilences(), onTokenEntered);
    } catch (e) {
      if (!live) return;
      const message = e instanceof ApiError ? e.message : "unknown error";
      loadError =
        `Could not load silences: ${message}. ` +
        (silencesLoaded ? "Showing the last list loaded; retrying." : "Retrying.");
      renderErrorBanner();
      return;
    }
    if (!live) return;

    if (next === null) {
      tokenPrompted();
      return;
    }

    silences = next;
    silencesLoaded = true;
    loadError = null;
    renderErrorBanner();
    render();
    for (const fn of listeners) fn(silences);
  }

  return {
    menu,
    strip() {
      const section = document.createElement("section");
      section.className = "silences";
      section.append(errorBanner, allBanner, customForm.element, list);
      return section;
    },
    inline() {
      const section = document.createElement("section");
      section.className = "silences silences-inline";
      section.append(errorBanner, customForm.element);
      return section;
    },
    badge(target) {
      const element = document.createElement("span");
      element.className = "silence-held";
      badges.push({ target, element });
      renderBadge(target, element, new Date());
      return element;
    },
    refresh,
    onChange(fn) {
      listeners.add(fn);
    },
    stop() {
      live = false;
      listeners.clear();
    },
  };
}
