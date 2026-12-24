// Every test's hashchange, delivered when the test says and never by the
// machine's timing.
//
// Rationale: happy-dom turns a change of `location.hash` (or a
// `history.replaceState`) into a hashchange it dispatches from a real
// timer, outside vitest's fake clock. That timer can land inside any later
// `await`, so a test that goes on using a form after a good save (the app
// sets `#/targets/<name>`) sometimes finds the target page instead, and a
// test that asserts "no banner" sometimes sees that page's banners. Here,
// once per test and before the app listens, one window listener stops
// every hashchange that `deliverHashChange()` did not send, before any
// other listener sees it. A test that wants the navigation to land calls
// `deliverHashChange()` (or `navigate()`); one that does not, never sees
// it. Registered for every test file by vite.config.ts (`setupFiles`).

import { afterEach, beforeEach } from "vitest";

/// The hashchange events a test sent on purpose.
const delivered = new WeakSet<Event>();

/// Stop happy-dom's own hashchange before the app's listener runs.
function hold(e: Event): void {
  if (!delivered.has(e)) e.stopImmediatePropagation();
}

/// Let the app see a hashchange now, for the hash `location` holds.
export function deliverHashChange(): void {
  const e = new HashChangeEvent("hashchange");
  delivered.add(e);
  window.dispatchEvent(e);
}

/// Go to `hash` as the browser would: set it, and deliver the hashchange.
export function navigate(hash: string): void {
  window.location.hash = hash;
  deliverHashChange();
}

// Registered first in each test, so it runs before any listener the test
// or the app adds. A file that runs without a DOM has nothing to hold.
beforeEach(() => {
  if (typeof window !== "undefined") window.addEventListener("hashchange", hold);
});

afterEach(() => {
  if (typeof window !== "undefined") window.removeEventListener("hashchange", hold);
});
