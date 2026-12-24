// Shared token prompt, rendered by auth.ts's `withAuth` whenever an API call
// comes back 401.
//
// Rationale: a bodyless 401 from `require_token` (src/api/mod.rs) is
// indistinguishable from a real outage unless it is caught and routed here
// instead of a screen's normal error banner. This module owns the form
// itself; auth.ts owns the one place that decides when to show it, so the
// "never appear when no token is configured" correctness rule is defined
// once, not once per screen. The prompt is one centred card
// (div.token-prompt > .card.token-card): the heading, the explanation, the
// form, and in the rejected state the notice and the way out.
//
// A 429 gets the wait card instead, in the same place: BEACON is refusing
// every token from this address for a while, the right one included, so
// asking for the token again would be asking for the wrong thing. The card
// counts the seconds down and offers one button, "Try again", which stays
// off until the wait is over: a request sent during the back-off is refused
// again, and one more refused request is what that address must not send.
// The card never sends a request itself. What it shows is worked out from a
// deadline and the clock each time, not by counting ticks, so a background
// tab whose timers were slowed shows the truth, and a press that comes
// while the clock says there is time left sends nothing.

import { setToken, clearToken } from "./api";
import { secsLeft, waitLeftText } from "./lib/retry-after";
import { banner } from "./components/banner";
import { brandLockup } from "./components/brand-mark";
import { button } from "./components/button";
import { card } from "./components/card";

/// Render a token-entry form into `root`, replacing whatever was there.
/// `onSubmit` is called with the entered token once the operator submits it;
/// the caller is responsible for retrying its request and re-rendering on
/// success. This module does not retry anything itself -- it only collects
/// the token, since only the caller knows what "success" means for its
/// screen.
export function renderTokenPrompt(root: HTMLElement, onSubmit: () => void): void {
  promptCard(root, onSubmit);
}

/// Render the prompt into `root` and return its card and form, so the
/// rejected state can add to the same card.
function promptCard(root: HTMLElement, onSubmit: () => void): { card: HTMLElement; form: HTMLFormElement } {
  root.innerHTML = "";

  const prompt = document.createElement("div");
  prompt.className = "token-prompt";
  const box = card({ className: "token-card" });
  prompt.appendChild(box);
  root.appendChild(prompt);

  const brand = document.createElement("p");
  brand.className = "token-brand";
  brand.appendChild(brandLockup(26, true));
  box.appendChild(brand);

  const heading = document.createElement("h1");
  heading.textContent = "API token required";
  box.appendChild(heading);

  const explanation = document.createElement("p");
  explanation.textContent =
    "This BEACON requires an API token. Paste the value of BEACON_API_TOKEN from your daemon's environment.";
  box.appendChild(explanation);

  const form = document.createElement("form");
  form.className = "token-form";

  const wrapper = document.createElement("div");
  wrapper.className = "field";

  const label = document.createElement("label");
  label.textContent = "API token";
  label.htmlFor = "field-token";
  wrapper.appendChild(label);

  const input = document.createElement("input");
  input.id = "field-token";
  input.name = "token";
  input.type = "password";
  input.autocomplete = "off";
  input.required = true;
  wrapper.appendChild(input);

  form.appendChild(wrapper);

  // The form's own submit button: Enter in the field saves.
  const submit = button("Save", "primary");
  submit.type = "submit";
  form.appendChild(submit);

  box.appendChild(form);

  form.addEventListener("submit", (event) => {
    event.preventDefault();
    const value = input.value.trim();
    if (!value) return;
    setToken(value);
    onSubmit();
  });

  return { card: box, form };
}

/// Render the "wrong token" state: the same prompt, plus a way to discard a
/// bad token rather than being stuck resubmitting it. Reuses
/// `renderTokenPrompt`'s card for the form itself so there is one form
/// definition.
export function renderTokenRejected(root: HTMLElement, onSubmit: () => void): void {
  const { card: box, form } = promptCard(root, onSubmit);

  box.insertBefore(banner("error", "That token was not accepted."), form);

  const retryLink = document.createElement("a");
  retryLink.href = "#";
  retryLink.textContent = "Use a different token";
  retryLink.addEventListener("click", (event) => {
    event.preventDefault();
    clearToken();
    renderTokenPrompt(root, onSubmit);
  });
  box.appendChild(retryLink);
}

/// The wait card's banner: fixed while the back-off runs, so a screen reader
/// is not told the time every second, and changed once when it is over.
const REFUSING =
  "BEACON is refusing tokens from this address because too many wrong ones were sent from it.";
const WAIT_OVER = "The wait is over. You can try again now.";

/// Render the wait card into `root`, replacing whatever was there. It counts
/// down from `secs` (a minute when the 429 gave none), turns "Try again" on
/// at zero and never sends a request itself; `onRetry` runs when the
/// operator presses "Try again" once the wait is over. The stored token is
/// untouched.
export function renderTokenWait(root: HTMLElement, secs: number | null, onRetry: () => void): void {
  root.innerHTML = "";

  const prompt = document.createElement("div");
  prompt.className = "token-prompt";
  const box = card({ className: "token-card token-wait" });
  prompt.appendChild(box);
  root.appendChild(prompt);

  const brand = document.createElement("p");
  brand.className = "token-brand";
  brand.appendChild(brandLockup(26, true));
  box.appendChild(brand);

  const heading = document.createElement("h1");
  heading.textContent = "Too many wrong tokens";
  box.appendChild(heading);

  const notice = banner("warning", REFUSING);
  box.appendChild(notice);

  const time = document.createElement("p");
  time.className = "token-wait-time";
  box.appendChild(time);

  const explanation = document.createElement("p");
  explanation.textContent =
    "The token saved in this browser has not been checked. If this address is shared, for example behind a reverse proxy, the wrong tokens may have come from someone else.";
  box.appendChild(explanation);

  const retry = button("Try again", "primary");
  box.appendChild(retry);

  const totalMs = (secs ?? 60) * 1000;
  let deadline = Date.now() + totalMs;
  let timer: ReturnType<typeof setInterval> | null = null;
  const stop = (): void => {
    if (timer !== null) clearInterval(timer);
    timer = null;
  };

  /// Show what the clock says; returns the seconds left. A clock moved
  /// back would push the end out without bound: the wait is never more
  /// than the whole wait from now. Text is written only when it changes,
  /// so the notice, a live region, is not announced again each second.
  const update = (): number => {
    const now = Date.now();
    if (deadline - now > totalMs) deadline = now + totalMs;
    const left = secsLeft(deadline, now);
    // At zero the banner says it; the line goes rather than say it again.
    const shown = left > 0 ? waitLeftText(left) : "";
    if (time.textContent !== shown) time.textContent = shown;
    time.hidden = left <= 0;
    const said = left > 0 ? REFUSING : WAIT_OVER;
    if (notice.textContent !== said) notice.textContent = said;
    retry.disabled = left > 0;
    return left;
  };
  const start = (): void => {
    if (timer === null) timer = setInterval(tick, 1000);
  };
  function tick(): void {
    // The card is gone (another screen, a re-render): leave nothing running.
    if (!box.isConnected) return stop();
    if (update() <= 0) stop();
  }

  update();
  start();

  retry.addEventListener("click", () => {
    // A disabled button cannot be pressed; this covers a clock that moved
    // back since the button was turned on.
    if (update() > 0) return start();
    onRetry();
  });
}
