// The banner: one line of news above what it is about, an error, a warning
// or a note.
//
// Rationale: screens each built their own `.error-banner` div and toggled
// `hidden`; one builder keeps the classes and the "hidden when empty" rule
// the same everywhere. Callers update it by setting `textContent` and
// `hidden`, as before. A warning (nothing has failed, but something is set
// up so that it will, such as alerts with nowhere to go) is a live region,
// role="status", so a screen reader hears it without it cutting in. A
// message after an action is announced, and a form's failure sits beside
// its Save: `saveBanner` is that one, an alert.

/// A div.banner.banner-<kind> holding `text`, hidden when `text` is empty.
export function banner(kind: "error" | "warning" | "info", text = ""): HTMLDivElement {
  const el = document.createElement("div");
  el.className = `banner banner-${kind}`;
  if (kind === "warning") el.setAttribute("role", "status");
  el.textContent = text;
  el.hidden = text === "";
  return el;
}

/// A form's save failure, beside its Save button: an error banner that is an
/// alert, so a screen reader announces the text when it is set. Hidden and
/// empty until a save fails; the form clears it when the next attempt starts.
export function saveBanner(): HTMLDivElement {
  const el = banner("error");
  el.classList.add("form-save-banner");
  el.setAttribute("role", "alert");
  return el;
}

/// The failure each save banner is waiting to show.
const pending = new WeakMap<HTMLElement, ReturnType<typeof setTimeout>>();
/// The save banners emptied in the task now running.
const justCleared = new WeakSet<HTMLElement>();

/// Empty and hide a save banner for a new attempt, dropping a failure
/// still waiting to be shown.
export function clearSaveBanner(el: HTMLElement): void {
  clearTimeout(pending.get(el));
  pending.delete(el);
  el.textContent = "";
  el.hidden = true;
  justCleared.add(el);
  setTimeout(() => justCleared.delete(el), 0);
}

/// Show `text` in a save banner at least a task after it was emptied, so
/// the empty banner is rendered first and the same words said twice in a
/// row are a change a screen reader announces again. A failure the form
/// finds itself (a field it refuses) comes in the same task as the press
/// and waits a task; one that follows a request is already later.
export function showSaveFailure(el: HTMLElement, text: string): void {
  const show = (): void => {
    pending.delete(el);
    el.textContent = text;
    el.hidden = false;
    el.scrollIntoView?.({ block: "nearest" });
  };
  clearTimeout(pending.get(el));
  if (justCleared.has(el)) pending.set(el, setTimeout(show, 0));
  else show();
}
