// Entry point: load the styles and render the app into #app.
//
// Rationale: the app shell (app.ts) owns the layout, the shared status poll
// and the router; this module only finds the mount point and fails loudly
// if it is missing. The screens draw each plugin's metrics through the
// metric views in src/panels/registry.ts and read each plugin's settings
// form from GET /api/plugins, so nothing here knows what any plugin renders.

// fonts.css loads self-hosted SAIREN typefaces; tokens.css defines custom properties style.css reads.
import "./fonts.css";
import "./tokens.css";
import "./style.css";
import { renderApp } from "./app";

const root = document.getElementById("app");

if (!root) {
  // There is no sane recovery from a missing mount point; fail loudly rather
  // than leaving whatever index.html shipped (a static "Loading..." message)
  // on screen forever with no explanation.
  document.body.textContent =
    "BEACON UI failed to start: missing #app element. This is a packaging bug.";
  throw new Error("missing #app root element");
}

renderApp(root);
