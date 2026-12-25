// The app shell: a skip link, the topbar (the sidebar's stand-in on a
// phone), the persistent sidebar and the main pane, and the hash router
// that fills the main pane. The main pane opens with the notices about all
// of BEACON (app-notices.ts), above whichever screen is routed there.
//
// Rationale: the sidebar shows every target's health on every screen, so
// the app is a fixed frame and only the main pane changes on navigation:
// the sidebar keeps its scroll position and never flickers. The shell owns
// the one `/api/status` poll (lib/poll.ts) the sidebar and the screens
// subscribe to. The poll's 401 goes through withAuth with the *app root*,
// so a missing or rejected token shows one prompt covering the whole app,
// not one per subscriber; the screen underneath is stopped so it does not
// keep polling behind the prompt, and a submitted token rebuilds the frame
// and restarts the poll. The poll also reads `/api/ready` (with no token,
// and not while a wait card is up) for the notices above the screen.
// Stopping a screen also ends the reads it is still
// waiting on (api.ts's endScreenReads); the poll's are the app's. A hash
// router needs no server-side routes: the daemon serves index.html for any
// unmatched path (serve_asset in crates/core/src/api/mod.rs). Routes are unchanged: `#/`, `#/settings`,
// `#/targets/new`, `#/targets/<name>`, `#/targets/<name>/edit` and the
// `?metric=` deep link, plus `#/reports`.

import { api, endScreenReads } from "./api";
import { createAppNotices } from "./app-notices";
import { withAuth } from "./auth";
import { renderDisplay } from "./display";
import { renderHome } from "./home";
import { parseHash } from "./lib/deeplink";
import { createPoller, type Poller, type PollState } from "./lib/poll";
import { renderReports } from "./reports";
import { renderSettings } from "./settings";
import { createSidebar, type Route } from "./sidebar";
import { renderTargetDetail, renderTargetForm } from "./targets";

/// The poll state before any tick has finished.
const NOT_YET: PollState = { targets: null, stale: false, error: null, lastOk: null, ready: null, storeFailures: 0 };

let current: Poller | null = null;

/// The app's poller, for screens to subscribe to. Set by renderApp.
export function appPoller(): Poller {
  if (current === null) throw new Error("appPoller() called before renderApp()");
  return current;
}

/// The app's shared poll, or null when no app is mounted (a screen's own
/// unit test).
export function appPollerIfAny(): Poller | null {
  return current;
}

/// Render the persistent shell into `root`: a skip link, the topbar, the
/// sidebar and a main pane (`<main id="main">`), then route the hash into
/// the main pane.
/// Owns the one Poller; returns a teardown for tests.
export function renderApp(root: HTMLElement): () => void {
  const shell = document.createElement("div");
  shell.className = "app-shell";

  const skip = document.createElement("a");
  skip.className = "skip-link";
  skip.href = "#main";
  skip.textContent = "Skip to content";
  // Following the link would change the hash and so the route; move focus
  // to the main pane instead.
  skip.addEventListener("click", (event) => {
    event.preventDefault();
    main.focus();
  });

  const sidebar = createSidebar();
  // Kept across routes: the router replaces the screen, never these.
  const notices = createAppNotices();

  const main = document.createElement("main");
  main.id = "main";
  main.tabIndex = -1;

  shell.append(skip, sidebar.topbar, sidebar.scrim, sidebar.element, main);

  let state: PollState = NOT_YET;
  let route: Route = "overview";
  let currentTarget: string | null = null;
  let stopScreen: (() => void) | undefined;
  /// True while the poll's token prompt covers the app.
  let prompting = false;

  /// Stop the screen in the main pane: its own teardown, then every read
  /// it is still waiting on, so a screen that is gone leaves no request.
  function stopCurrentScreen(): void {
    stopScreen?.();
    stopScreen = undefined;
    endScreenReads();
  }

  const poller = createPoller(
    async () => {
      const targets = await withAuth(root, () => api.status(), restart);
      if (targets === null) {
        // The prompt replaced the app: stop the screen it covers.
        prompting = true;
        stopCurrentScreen();
      }
      return targets;
    },
    5000,
    // BEACON's readiness, beside each status read. It carries no token,
    // and none is sent while the wait card is up anywhere on the page: no
    // new request goes out while BEACON is refusing this address. A read
    // not sent is a failed read to the poll, which keeps the last answer.
    () =>
      document.querySelector(".token-wait") === null
        ? api.ready()
        : Promise.reject(new Error("the wait card is up")),
  );
  current = poller;

  /// Route the hash into a fresh screen in the main pane.
  function renderMain(): void {
    stopCurrentScreen();

    // Segments arrive decoded; `metric` is the deep link's `?metric=` request.
    const { segments, metric } = parseHash(window.location.hash);
    const screen = document.createElement("div");
    screen.id = "screen";
    main.replaceChildren(notices.element, screen);

    route = "overview";
    currentTarget = null;
    if (segments[0] === "display" || segments[0] === "wall") {
      route = "display";
      shell.classList.add("app-shell--display");
      stopScreen = renderDisplay(screen, poller);
    } else {
      shell.classList.remove("app-shell--display");
      if (segments[0] === "settings") {
        route = "settings";
        renderSettings(screen);
      } else if (segments[0] === "reports") {
        route = "reports";
        stopScreen = renderReports(screen);
      } else if (segments[0] === "targets" && segments[1] === "new") {
        route = "new";
        renderTargetForm(screen);
      } else if (segments[0] === "targets" && segments.length >= 2) {
        route = "target";
        currentTarget = segments[1];
        if (segments[2] === "edit") renderTargetForm(screen, segments[1]);
        else stopScreen = renderTargetDetail(screen, segments[1], metric);
      } else {
        // The home screen, and the fallback for an unknown route rather than
        // a blank pane.
        stopScreen = renderHome(screen, poller);
      }
    }
    main.dataset.route = route;
    sidebar.update(state, currentTarget, route);
  }

  /// Put the frame (back) into the root, route, and (re)start the poll.
  function restart(): void {
    prompting = false;
    root.innerHTML = "";
    root.appendChild(shell);
    renderMain();
    poller.start();
  }

  function onHashChange(): void {
    // The prompt covers the app; the screen is routed once a token is in.
    if (prompting) return;
    renderMain();
  }

  const unsubscribe = poller.subscribe((s) => {
    state = s;
    sidebar.update(s, currentTarget, route);
    notices.update(s);
  });

  window.addEventListener("hashchange", onHashChange);
  restart();

  return () => {
    window.removeEventListener("hashchange", onHashChange);
    unsubscribe();
    poller.stop();
    stopCurrentScreen();
    sidebar.dispose();
    if (current === poller) current = null;
  };
}
