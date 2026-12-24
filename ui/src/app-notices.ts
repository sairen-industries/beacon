// The notices about all of BEACON, at the top of the main pane, above
// every screen.
//
// Rationale: "Can't reach BEACON" is about everything on the page, so it
// is drawn once, by the app, from the shared poll, and not by each screen.
// It lives in <main> rather than the sidebar because a phone hides the
// sidebar: there the old sidebar banner was never seen, and the map, which
// had no notice of its own, showed its last topology as current. One
// notice replaces the sidebar's, the overview's ("Could not reach the
// BEACON API", "Last updated") and the target page's ("Could not load
// metrics"), which said the same thing three times. The area sits outside
// the screen the router replaces, so it stays put across navigation, and
// it touches the DOM only when its text changes. It has no live role: its
// age changes every tick, and a live region would repeat it every 5 s.
//
// Below it, BEACON's own trouble from `/api/ready` (lib/readiness.ts has
// the words): a warning, as "Alerts go nowhere" is, since it is BEACON's
// own setup or health and never a target being down, so it has no status
// icon and changes no target's state. It is redrawn only when its words
// change, so a tick neither announces it again nor takes the keyboard
// focus from one of its links.

import { banner } from "./components/banner";
import type { PollState } from "./lib/poll";
import { readinessNotice } from "./lib/readiness";
import { timeSince } from "./lib/time";

/// The notices area: a div.app-notices holding "Can't reach BEACON" (a
/// banner("error"), no live role, as the sidebar's was), then BEACON's own
/// trouble (a banner("warning"), role="status", class readiness-notice,
/// one paragraph per trouble; hidden when there is none).
export interface AppNotices {
  element: HTMLElement;
  /// Draw from the poll's state. Touches the DOM only when the text changed.
  update(s: PollState): void;
}

/// The stale notice's text: "Can't reach BEACON: <error>." plus
/// " Showing data from <age> ago." once anything has loaded.
export function staleText(s: PollState): string {
  const since = s.lastOk ? ` Showing data from ${timeSince(s.lastOk.toISOString())} ago.` : "";
  return `Can't reach BEACON: ${s.error ?? "unknown error"}.${since}`;
}

export function createAppNotices(): AppNotices {
  const element = document.createElement("div");
  element.className = "app-notices";

  const stale = banner("error");
  element.appendChild(stale);

  const trouble = banner("warning");
  trouble.classList.add("readiness-notice");
  element.appendChild(trouble);
  /// What the trouble notice last drew.
  let drawn = "";

  function update(s: PollState): void {
    const text = s.stale ? staleText(s) : "";
    if (stale.textContent !== text) stale.textContent = text;
    stale.hidden = text === "";

    const lines = readinessNotice(s.ready, s.targets, s.storeFailures);
    const key = lines === null ? "" : JSON.stringify(lines);
    if (key === drawn) return;
    drawn = key;
    const paragraphs = (lines ?? []).map((line) => {
      const p = document.createElement("p");
      p.append(line.text);
      line.links.forEach((link, i) => {
        if (i > 0) p.append(", ");
        const a = document.createElement("a");
        a.href = link.href;
        a.textContent = link.name;
        p.append(a);
      });
      p.append(line.after);
      return p;
    });
    trouble.replaceChildren(...paragraphs);
    trouble.hidden = paragraphs.length === 0;
  }

  return { element, update };
}
