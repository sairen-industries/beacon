# Development

- `scripts/gate.sh` is the single definition of "passing": clean tree,
  commit messages, tooling tests, fmt, clippy, tests, the UI build,
  `docker build`, and the built image run against a real site.
  `scripts/gate.sh --quick` runs the fast subset. CI runs the full gate on
  every push (`.github/workflows/ci.yml`).
- The UI lives in `ui/`. `npm run build` there runs `tsc`, the Vitest unit
  tests (`npm test` runs them alone) and `vite build`, in that order, so a
  type error or a failing test fails the build. The built `ui/dist` is
  committed, and the gate's UI step runs the same build.
- Three files under `ui/src/generated/` are generated from Rust and never
  edited by hand: `api.ts`, the TypeScript types of every API request and
  response; `metrics.json`, every `(plugin, metric)` pair the configured
  plugins declare, with each metric's samples as `{name, unit, label}`;
  and `manifests.json`, every plugin's UI manifest as `/api/plugins`
  serves it, settings defaults included. A Rust test fails when any is
  stale. After changing an API type or a plugin's metrics, samples or
  settings, regenerate them, then rebuild `ui/` and commit the results:

  ```bash
  BEACON_WRITE_GENERATED=1 cargo test -p beacon-core --test generated_types_are_current
  BEACON_WRITE_GENERATED=1 cargo test -p beacon --test metric_ids_are_current
  ```

  `ui/src/panels/panels.test.ts` then checks that `metrics.json` and the
  metric view registry (`METRIC_VIEWS` in `ui/src/panels/registry.ts`) name
  the same metrics. A plugin's only UI contract is its metric views: how
  each of its metrics is drawn on a target's page. The home page is core's
  and names no plugin.
- Enable the commit-message hook once per clone:

  ```bash
  git config core.hooksPath .githooks
  ```
