// The persistent sidebar: the wordmark, Overview, Reports,
// every target with its health, Add target and Settings.
//
// Rationale: the sidebar is the app's overall-health view and its
// navigation at once, so it stays on screen while the main pane changes
// and is fed by the one shared status poll (lib/poll.ts), never a poll of
// its own. Its order and links come from lib/sidebar.ts; this module only
// draws them. A failed poll keeps the last list (app-notices.ts says, at
// the top of the main pane, that BEACON cannot be reached and how old the
// list is), and before the first answer the list says "Loading…": an
// empty list there would read as "no targets", a false all-clear. The
// list is rebuilt only when an entry changed, so a poll tick never steals
// keyboard focus from a link the operator is on.
//
// Below 720 px (row 4.9) the sidebar hides and a topbar stands in for it:
// the wordmark, the worst state across every target and a menu button that
// opens the sidebar as an overlay. The topbar and the button exist at every
// width and only CSS hides them on a wide screen, so the behaviour never
// depends on a media query. Choosing an entry, Escape or a click outside
// closes the overlay and puts focus back on the button, where a keyboard
// user left it. The list is by name, so the topbar's icon is worstEntry's
// kind, computed apart from the order: a BEACON fault shows grey there too,
// never down.

import { brandLockup } from "./components/brand-mark";
import { emptyState } from "./components/empty-state";
import { statusIcon } from "./components/status-icon";
import type { PollState } from "./lib/poll";
import { sidebarEntries, worstEntry } from "./lib/sidebar";
import { STATUS_GLYPH } from "./lib/status";

/// Which top-level screen is in the main pane.
export type Route = "overview" | "reports" | "display" | "target" | "settings" | "new";

const SVG_NS = "http://www.w3.org/2000/svg";

type NavIconKind = "overview" | "reports" | "display" | "add" | "settings";

/// Minimal 16px stroke icon built via createElementNS (CSP-safe, aria-hidden).
function navIcon(kind: NavIconKind): SVGSVGElement {
  const svg = document.createElementNS(SVG_NS, "svg");
  svg.setAttribute("class", "sidebar-icon");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("width", "15");
  svg.setAttribute("height", "15");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const paths: Record<NavIconKind, string[]> = {
    overview: ["M2 3h5v4H2z", "M9 3h5v6H9z", "M2 9h5v4H2z", "M9 11h5v2H9z"],
    reports: ["M3 13V7", "M8 13V3", "M13 13V9", "M1.5 13.5h13"],
    display: ["M1.8 2.8h12.4v8.2H1.8z", "M5.5 13.5h5", "M8 11v2.5", "M4.2 7h2l1-2 1.6 4 1-2h2"],
    add: ["M8 3v10", "M3 8h10"],
    settings: ["M8 5.5a2.5 2.5 0 1 0 0 5 2.5 2.5 0 0 0 0-5z", "M8 1.8v1.7", "M8 12.5v1.7", "M1.8 8h1.7", "M12.5 8h1.7", "M3.6 3.6l1.2 1.2", "M11.2 11.2l1.2 1.2", "M12.4 3.6l-1.2 1.2", "M4.8 11.2l-1.2 1.2"],
  };
  for (const d of paths[kind]) {
    const p = document.createElementNS(SVG_NS, "path");
    p.setAttribute("d", d);
    p.setAttribute("fill", "none");
    p.setAttribute("stroke", "currentColor");
    p.setAttribute("stroke-width", "1.4");
    p.setAttribute("stroke-linecap", "round");
    p.setAttribute("stroke-linejoin", "round");
    svg.appendChild(p);
  }
  return svg;
}

/// A sidebar link to a fixed page.
function pageLink(href: string, text: string, icon: NavIconKind): HTMLAnchorElement {
  const a = document.createElement("a");
  a.className = "sidebar-link";
  a.href = href;
  a.append(navIcon(icon), document.createTextNode(text));
  return a;
}

/// Mark `a` as the page on screen, or not.
function setCurrent(a: HTMLAnchorElement, current: boolean): void {
  if (current) a.setAttribute("aria-current", "page");
  else a.removeAttribute("aria-current");
}

/// The topbar icon's kind and label for a poll state: the worst target's
/// kind, "not yet known" before the first answer, and none with no targets.
function topbarIcon(s: PollState): HTMLSpanElement | null {
  if (s.targets === null) return statusIcon("unknown");
  const worst = worstEntry(sidebarEntries(s.targets, null));
  if (!worst) return null;
  const label = STATUS_GLYPH[worst.kind].label;
  return statusIcon(worst.kind, s.stale ? `${label} (last known, can't reach BEACON)` : label);
}

export function createSidebar(): {
  element: HTMLElement;
  topbar: HTMLElement;
  scrim: HTMLElement;
  update(s: PollState, currentTarget: string | null, route: Route): void;
  /// Remove the document listeners the overlay uses.
  dispose(): void;
} {
  const element = document.createElement("aside");
  element.className = "sidebar";
  element.id = "sidebar";

  const scrim = document.createElement("div");
  scrim.className = "sidebar-scrim";
  scrim.setAttribute("aria-hidden", "true");
  scrim.hidden = true;

  const wordmark = document.createElement("p");
  wordmark.className = "sidebar-wordmark";
  wordmark.appendChild(brandLockup(26, true));
  element.appendChild(wordmark);

  const nav = document.createElement("nav");
  nav.className = "sidebar-nav";
  nav.setAttribute("aria-label", "BEACON");
  element.appendChild(nav);

  const overview = pageLink("#/", "Overview", "overview");
  nav.appendChild(overview);

  const reports = pageLink("#/reports", "Reports", "reports");
  nav.appendChild(reports);

  const display = pageLink("#/display", "Display", "display");
  nav.appendChild(display);

  const headingRow = document.createElement("div");
  headingRow.className = "sidebar-heading-row";
  const heading = document.createElement("h2");
  heading.className = "sidebar-heading";
  heading.id = "sidebar-targets-heading";
  heading.textContent = "Targets";
  const targetCount = document.createElement("span");
  targetCount.className = "sidebar-count";
  targetCount.hidden = true;
  headingRow.append(heading, targetCount);
  nav.appendChild(headingRow);

  const list = document.createElement("ul");
  list.className = "sidebar-targets";
  list.setAttribute("aria-labelledby", heading.id);
  nav.appendChild(list);

  const note = emptyState("Loading…");
  note.classList.add("sidebar-note");
  nav.appendChild(note);

  const add = pageLink("#/targets/new", "Add target", "add");
  add.classList.add("sidebar-add");
  nav.appendChild(add);

  const settings = pageLink("#/settings", "Settings", "settings");
  settings.classList.add("sidebar-settings");
  nav.appendChild(settings);

  // --- The topbar: the sidebar's stand-in below 720 px. ---
  const topbar = document.createElement("header");
  topbar.className = "topbar";

  const topWordmark = document.createElement("p");
  topWordmark.className = "topbar-wordmark";
  topWordmark.appendChild(brandLockup(22, false));

  const topState = document.createElement("span");
  topState.className = "topbar-state";

  const menu = document.createElement("button");
  menu.type = "button";
  menu.className = "menu-button";
  menu.textContent = "Menu";
  menu.setAttribute("aria-controls", element.id);
  menu.setAttribute("aria-expanded", "false");

  topbar.append(topWordmark, topState, menu);

  function setOpen(open: boolean): void {
    element.classList.toggle("open", open);
    scrim.hidden = !open;
    menu.setAttribute("aria-expanded", String(open));
  }

  function isOpen(): boolean {
    return element.classList.contains("open");
  }

  /// Close the overlay and return focus to the button that opened it.
  function close(): void {
    if (!isOpen()) return;
    setOpen(false);
    menu.focus();
  }

  menu.addEventListener("click", () => {
    if (isOpen()) close();
    else setOpen(true);
  });

  // Choosing an entry: any link in the sidebar navigates, so close.
  element.addEventListener("click", (event) => {
    if (event.target instanceof Element && event.target.closest("a")) close();
  });

  function onKeydown(event: KeyboardEvent): void {
    if (event.key === "Escape") close();
  }

  function onDocumentClick(event: MouseEvent): void {
    const target = event.target;
    if (!(target instanceof Node)) return;
    if (element.contains(target) || menu.contains(target)) return;
    close();
  }

  scrim.addEventListener("click", close);
  document.addEventListener("keydown", onKeydown);
  document.addEventListener("click", onDocumentClick);

  function dispose(): void {
    document.removeEventListener("keydown", onKeydown);
    document.removeEventListener("click", onDocumentClick);
  }

  /// What the topbar icon last drew, so an unchanged tick leaves it alone.
  let drawnIcon: string | null = null;

  function updateTopbar(s: PollState): void {
    const icon = topbarIcon(s);
    const key = icon ? `${icon.className}|${icon.getAttribute("aria-label")}` : "";
    if (key === drawnIcon) return;
    drawnIcon = key;
    topState.replaceChildren(...(icon ? [icon] : []));
  }

  /// What the list last drew, so an unchanged tick leaves the DOM alone.
  let drawn: string | null = null;

  function update(s: PollState, currentTarget: string | null, route: Route): void {
    updateTopbar(s);
    setCurrent(overview, route === "overview");
    setCurrent(reports, route === "reports");
    setCurrent(display, route === "display");
    setCurrent(add, route === "new");
    setCurrent(settings, route === "settings");

    if (s.targets === null) {
      // Nothing has answered yet (or only failures): never "No targets".
      note.textContent = "Loading…";
      note.hidden = false;
      targetCount.hidden = true;
      return;
    }
    note.textContent = "No targets yet.";
    note.hidden = s.targets.length > 0;
    targetCount.textContent = String(s.targets.length);
    targetCount.hidden = s.targets.length === 0;

    const kindByName = new Map(s.targets.map((t) => [t.name, t.kind]));
    const entries = sidebarEntries(s.targets, currentTarget);
    const key = JSON.stringify([entries, [...kindByName.entries()]]);
    if (key === drawn) return;
    drawn = key;

    // Keep focus on the same target across a rebuild.
    const focused = document.activeElement;
    const focusedHref =
      focused instanceof HTMLAnchorElement && list.contains(focused) ? focused.getAttribute("href") : null;

    list.innerHTML = "";
    for (const entry of entries) {
      const li = document.createElement("li");
      const a = document.createElement("a");
      a.className = "sidebar-target";
      a.href = entry.href;
      setCurrent(a, entry.current);
      const name = document.createElement("span");
      name.className = "sidebar-target-name";
      name.textContent = entry.name;
      a.append(statusIcon(entry.kind), name);
      const tKind = kindByName.get(entry.name);
      if (tKind) {
        const tag = document.createElement("span");
        tag.className = "sidebar-target-kind";
        tag.setAttribute("aria-hidden", "true");
        tag.textContent = tKind === "heartbeat" ? "hb" : tKind;
        a.appendChild(tag);
      }
      li.appendChild(a);
      list.appendChild(li);
      if (entry.href === focusedHref) a.focus();
    }
  }

  return { element, topbar, scrim, update, dispose };
}
