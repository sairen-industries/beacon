# Adding a plugin

Copy this directory to `crates/plugin-<name>/`, rename the package, and work
through the checklist. Copy-and-rename rather than codegen: a `match` arm in
`crates/beacon/src/wiring.rs` is clearer, compile-time checked and greppable
than a registry framework — see `docs/adding-a-collector.md`'s "Registry: a
match, not a codegen system" for why that lesson from v0 still applies.

This directory is itself a real, compiling, tested crate (`beacon-plugin-template`),
not documentation about a plugin. It is a workspace member in the root
`Cargo.toml`, so CI builds it and runs its tests on every change. That is
what stops it rotting into something that no longer compiles — a template
that does not build teaches the wrong shape with a straight face.

## Checklist

- [ ] Rename the package in `Cargo.toml` and add it to the workspace members
      (and remove the `docs/plugin-template` entry there if you are not
      keeping the template itself around — most repos should keep it).
- [ ] Rename `TemplatePlugin` and its `id()` (`"template"`) to your plugin's
      real, stable id. Update every `config_for("template", ...)` call in
      your metrics and `manifest()`'s `plugin_id` to match.
- [ ] Add a match arm to `plugin_for` in `crates/beacon/src/wiring.rs`.
      If your plugin needs a service only the binary can build (as the
      heartbeat plugin needs check-ins from the store), hand it over
      through `wiring::PluginDeps` — see "A core service: `PluginDeps`"
      below.
- [ ] Give every metric a unique `id()` within the plugin.
- [ ] If a metric says whether the target is there at all (it answers, a
      port opens, it replies to ping, its services run), override
      `Metric::is_availability` to return `true`. Only an availability
      metric's confirmed Down is diagnosed by the cause verifier, and only
      availability outcomes open the window that keeps an outage out of
      what the analysts learn. Leave it `false` (the default) for a check
      of how well the target is doing (TLS, latency, disk, content): a
      certificate that expired is not a crash or a stop.
- [ ] Declare every sample your metrics emit in `samples()`, most useful
      first, each as `Sample::new(name, unit, label)` with its `Unit` and
      the name a person reads: the dashboard formats and labels every
      value from it, and the first declared sample is the metric's default
      chart on the target page (see "Samples, charts and settings in the
      dashboard" below).
- [ ] Give every settings field its `default`, as a person would type it
      (`Some("30s")`), or `None` for a setting with none, such as an
      opt-in URL: the target form shows it as a blank field's placeholder.
- [ ] Every analyst input must be emitted by one of your metrics, or startup
      fails (`beacon_core::plugin::validate_inputs`).
- [ ] If a metric needs something expensive or fallible to set up (an HTTP
      client, a parsed credentials file), do it in `Metric::prepare` — see
      "What each seam must NOT do", item 1 — never lazily inside `probe`.
- [ ] If a metric does not measure every target, override
      `Metric::applies_to` (see `TlsMetric::applies_to`).
- [ ] `Address` has three kinds: `Url`, `Host { host, port }` and
      `Heartbeat { token }` (a job that calls BEACON's `/ping` URL, with
      nothing to probe). Every `applies_to`, and every other `match` on
      `target.address`, names all three, `Address::Heartbeat` included,
      with no `_ =>` arm, so the next kind is a compile error at each site
      instead of a silent guess. `ExampleMetric::applies_to` in
      `src/metrics/example.rs` is the pattern. Never read or log a
      heartbeat's token: `HeartbeatToken`'s `Debug` hides it, and nothing
      outside core's ping lookup and config writer needs it.
- [ ] Declare `UiManifest.target_kinds` in `src/ui/manifest.rs` to match
      what `applies_to` accepts: every address kind (`"url"`, `"host"`,
      `"heartbeat"`) at least one of your metrics applies to, and no other. The target form
      hides your settings for a kind not listed, while a metric that
      applies to it still runs. `target_kinds_are_the_kinds_some_metric_applies_to`
      in `src/lib.rs` checks it.
- [ ] Report a failure on BEACON's side inside `probe` as
      `Outcome::Unmeasured { reason }`, never `Down` or `Up`.
- [ ] Give every metric a view for its card on the target page, registered
      in `METRIC_VIEWS` in `ui/src/panels/registry.ts` under
      `"<plugin-id>/<metric-id>"`: start from `ui/view-example.ts` and move it
      into `ui/plugins/<name>/`, beside the real `web-vitals` views, reading
      your samples by the names declared in `samples()` — see "Metric views:
      your plugin's UI" below.
- [ ] Write the five mandatory tests below (copies already exist in
      `tests/` for the template's own example metric/analyst — adapt them,
      don't skip them).
- [ ] Run `cargo test -p beacon-plugin-<name> --all-features` and
      `cargo clippy -p beacon-plugin-<name> --all-targets --all-features`.
- [ ] Run `BEACON_WRITE_GENERATED=1 cargo test -p beacon --test
      metric_ids_are_current`, then `npm run build` in `ui/` — its
      `panels.test.ts` is the step that actually fails the build if a
      declared metric has no view in `METRIC_VIEWS`, or a view has no
      declared metric.

## Metric views: your plugin's UI

A **metric view** is a plugin's only UI contract: how one metric of one
target is drawn on that target's page (`#/targets/<name>`). The page shows
a card for every metric the target has, in the order `/api/status` lists
them, above one big chart of the selected metric; under the chart it shows
the selected metric's detail, if its view has one. `ui/view-example.ts` is
the worked example, and `ui/plugins/web-vitals/views.ts` holds the five
real ones.

The home page (`#/`) is core's: its health summary, problem cards,
timeline, incidents and signals are built from every metric's state, its
declared samples and the recorded state changes, and name no plugin. A
plugin contributes nothing to it but its metrics, so there is nothing to
register for it. Your metric reaches it by reporting honest states and
declaring its samples in a useful order: a problem card's sparkline is the
worst metric's first declared sample (see "Samples, charts and settings in
the dashboard" below).

The contract is `MetricView` in `ui/src/panels/types.ts`:

    export interface MetricCard { headline: string; sub?: string }
    export interface MetricView {
      card(m: MetricStatus): MetricCard;          // pure: no DOM, no fetches
      detail?(m: MetricStatus): HTMLElement;      // optional, under the chart
    }

Register a factory for it in `METRIC_VIEWS` in `ui/src/panels/registry.ts`,
keyed `"<plugin-id>/<metric-id>"` (`Plugin::id()` and `Metric::id()`), for
example `"template/example": exampleView`.

**What the card is for.** The card is the one line that says the most about
the metric on this target: `headline` is that line ("TTFB 65 ms", "32 days
left", "5 of 6 present") and `sub` an optional second line ("total 232 ms ·
0.5 KB"). The page adds the metric's title (`<plugin> / <metric>`) and its
status icon, gives a card whose metric is down, degraded or not measured a
highlight edge in that state's colour, and makes the card a button that
selects the metric for the chart. So the headline carries a value and the
icon carries the verdict: do not repeat the state beside a value. `card` is
called on every poll tick (every 5 s) with the metric's latest
`MetricStatus`, so it must be pure and cheap, and it reads only the
`MetricStatus` it is handed.

**Reading your metric's data.** The page hands each view the metric's own
`MetricStatus`, from the one shared `GET /api/status` poll:

    m.state                   // "up" | "degraded" | "down" | "unknown"
    m.samples["connect_ms"]   // a name from Metric::samples()
    m.last_reason             // why the latest probe was down, unmeasured or skipped

A view never fetches and never polls. Never put a plugin or metric id in
`ui/src/` outside the registry: only in your plugin's own views under
`ui/plugins/<name>/`.

A card must read well before the first probe and when BEACON could not
measure. When `last_probe_at` is `null`, or `last_outcome` is
`"unmeasured"` or `"skipped"`, return core's `fallbackCard(m)` from
`ui/src/lib/metric-card.ts`, as every web-vitals view does: it reads "not
measured yet", or "not measured" / "no response" with the reason, in grey,
never a number or a verdict. When a measured probe lacks the sample your
headline reads (a refused connection), there is no value to show, so the
state and `last_reason` stand in for it; never show `undefined ms`.

**The fallback.** A metric with no registered view still gets a card, from
core's `fallbackCard`: "not measured yet" before the first probe, the "not
measured" or "no response" label and its reason for an unmeasured or
skipped probe, else the first declared sample with its chart unit ("172
ms"), or the state when there is no such sample. A view whose `card`
returns an empty `headline` gets the fallback card too, so a card is never
blank. The fallback is a safety net, not a way to skip writing a view: the
build check below requires a view for every metric of a configured plugin.

**The build check.** `crates/beacon/tests/metric_ids_are_current.rs` writes
`ui/src/generated/metrics.json`, every `(plugin, metric)` pair the plugins
in `CONFIGURED_PLUGIN_IDS` (`crates/beacon/src/wiring.rs`) declare, and
fails when the committed file is stale. Your plugin's id must be in that
list for its metrics to be checked. `ui/src/panels/panels.test.ts` checks
`METRIC_VIEWS` against it both ways, so `npm run build` fails for a declared
metric with no view and for a view whose key no plugin declares. After
adding, renaming or removing a metric, regenerate the file with
`BEACON_WRITE_GENERATED=1 cargo test -p beacon --test metric_ids_are_current`,
update `METRIC_VIEWS`, and run `npm run build` in `ui/`. Without the
regeneration step, `metric_ids_are_current` fails instead, naming the
command.

**`detail` and the CSP.** `detail` returns one element, which the page puts
under the chart when the metric is selected and rebuilds from the latest
`MetricStatus` on every poll tick, so keep it cheap and never fetch in it
(it is handed no API client). It runs under a strict
Content-Security-Policy: BEACON sends `default-src 'self'; script-src
'self'; style-src 'self'; img-src 'self'; connect-src 'self'` (and more;
see `SECURITY_HEADERS` in `crates/core/src/api/mod.rs`) on every response.
Build it with `document.createElement` and `textContent`; never assign
`innerHTML` anything but `""`, and never use `insertAdjacentHTML`,
`outerHTML`, a `style` attribute or a `<style>` element. Style it with
classes, whose
rules in `ui/src/style.css` take their colours as `var(--token)` from
`ui/src/tokens.css` (the only file that holds colours, for both themes),
and set a computed size through CSSOM (`el.style.width = ...`), as
`phaseBar` in `ui/plugins/web-vitals/perf.ts` does.
`the_gui_runs_under_a_strict_csp` checks the rebuilt `ui/dist` for
markup assignments and style attributes; nothing checks a `detail` that
fetches or loads an image from elsewhere, which only the browser blocks,
so check a new view in a real tab.
Leave `detail` out when the card and the chart say it all: `uptime`, `tls`
and `dns` have none.

## Samples, charts and settings in the dashboard

**Every sample declares its unit and label.** `samples()` returns
`&[Sample]`, each `Sample::new(name, unit, label)` (a `const fn`, so
declare them in a module-level `const SAMPLES: &[Sample]`, as
`src/metrics/example.rs` does). `name` is the stored name, which never
changes once shipped. `unit` is one of `Unit::Ms`, `Seconds`, `Hours`,
`Bytes`, `Percent`, `PerSecond`, `Days`, `Count` and `Check` (a pass/fail,
1 or 0), and the dashboard prints every value, in cards, charts and
history, by it ("120 ms", "1.2 GiB", "54%", "2h 14m", "pass"). `label` is
what the dashboard shows in place of the name ("Connect time"). They
reach the UI in order as `/api/status`'s `declared_samples`,
`{name, unit, label}` each.

**The first declared sample is the default chart.** The target page charts
one sample of the selected metric at a time, from
`GET /api/targets/{id}/series`, and starts on the first declared sample
the metric's latest probe reported, else on the first one `samples()`
returns.
Order `samples()` with the most useful series first, the one an operator
wants to see without touching the sample picker. `web-vitals`' `perf` puts
`ttfb_ms` first for this reason, ahead of `dns_ms` and the other phases.
The home page leans on the order too: a problem card's 24 h sparkline is
the first declared sample of the target's worst metric.
Only a declared sample can be charted: `series` answers a name `samples()`
does not return with a `400`.

**Settings values round-trip.** `GET /api/targets/{id}/config` returns a
target's `[target.settings.<plugin>.<metric>]` tables as configured,
converted from TOML to JSON, and the edit form pre-fills your
`settings_schema` fields from it. A field the operator leaves as loaded is
not sent back, so an array or number shown as text keeps its TOML type. On
`PUT /api/targets/{id}`, a key sent as JSON `null` is removed from
`beacon.toml` (what the form sends for a field the target set and the
operator emptied: a blank field uses the default), and a metric or
plugin block that leaves empty is removed too. Your metric then sees the key as absent
and falls back to its default. A key the submission omits is unchanged.
Nothing in a settings table is redacted, so a setting must never hold a
secret. If one ever has to, it needs a new field kind that the config view
redacts, as `/api/settings` hides webhook URLs.

## Sharing one fetch between metrics

When two of your metrics judge the same response, fetch it once, not once
per metric: every extra request per cycle is load on a customer's site.
`web-vitals`'s `Fetcher` (`crates/plugin-web-vitals/src/metrics/fetch.rs`)
is the worked example. `perf` times one fetch per cycle, and `headers`
judges that same fetch's response instead of making its own request.

Build the shared resource once in `Plugin::metrics()` and hand each metric
an `Arc` of it, as `WebVitalsPlugin::metrics()` does:

    fn metrics(&self) -> Vec<Arc<dyn Metric>> {
        let fetcher = Arc::new(Fetcher::default());
        vec![
            Arc::new(PerfMetric::new(fetcher.clone())),
            Arc::new(HeadersMetric::new(fetcher)),
        ]
    }

The metric factory in `crates/beacon/src/wiring.rs` calls `metrics()` once
(`beacon_core::plugin::build_registry`) and schedules those same instances
for every target, so the two metrics keep the same resource for the
daemon's life. Never create the resource inside a metric's
constructor or `probe`: each metric would get its own, and the sharing would
silently stop. Key any cached state by `TargetId`, so it stays bounded by
the target count, and let a metric that can run first (here `headers`, if
`perf` has not fetched yet) fetch for itself rather than report stale or
missing data. `crates/beacon/tests/perf_and_headers_share_one_fetch.rs`
proves the sharing by counting requests at a loopback server.

## A core service: `PluginDeps`

A plugin is built by `plugin_for(id, &PluginDeps)` in
`crates/beacon/src/wiring.rs`, and `PluginDeps` is everything the binary
may hand a plugin at construction. Most plugins take nothing from it. The
heartbeat plugin is the worked example of one that does: its `checkin`
metric judges check-ins that core's `/ping` endpoint records in the store,
but a plugin must never hold the store itself (it could then read or
write anything) or the router. So:

1. **Core defines a narrow seam**: a small trait for exactly what the
   plugin needs, beside its implementation over the store.
   `beacon_core::checkins::CheckIns` has one method,
   `read(token, now) -> Result<CheckInFacts, CheckInError>`, and
   `StoreCheckIns` implements it over `Arc<dyn Store>`. The facts carry
   the job's first-seen, last check-in and last `/fail` times, plus
   `listening_since`, the daemon's start time for this run, since a
   check-in sent while BEACON was down was lost. The trait names no
   plugin, so core still knows nobody.
2. **`PluginDeps` gains a field** holding the seam as an `Arc<dyn …>`
   (`pub checkins: Arc<dyn CheckIns>`).
3. **`main.rs` fills it** once the real service exists (after the store
   opens: `StoreCheckIns::new(Arc::clone(&store), started)`, with
   `started` the daemon's start time, taken once).
   `PluginDeps::detached()` fills it for callers that load plugins but
   never probe (`beacon replay`, the generated-file checks) with a stand-in
   whose every call fails (`DetachedCheckIns`), so a probe through it by
   mistake reads as Unmeasured, never as a verdict about the customer.
4. **`plugin_for` passes it to your constructor**:
   `"heartbeat" => Some(Arc::new(HeartbeatPlugin::new(Arc::clone(&deps.checkins))))`,
   and the plugin hands its `Arc` to the metric that uses it.

A failure through the seam is BEACON's own: report it from `probe` as
`Outcome::Unmeasured { reason }`, never `Down`. Tests hand the plugin a
hand-rolled fake of the trait, never the store.

## Analysts

An analyst is advisory: it reads samples and returns `Signal`s, and nothing
it returns can change a verdict (see "What each seam must NOT do", item 2).
This section is how the core runs one.

**One host per target.** The core runs one `AnalystHost`
(`beacon_core::analyst_host`) per target, fed by every applicable metric of
that target, whatever its schedule. Each analyst gets a `SampleBus` over the
sample names in `inputs()`: it holds the latest value of each and, once all
have one, hands `observe` the full vector, in `inputs()` order, once per
probe result that updates any of them (a result carrying two inputs is one
`observe`, with the vector as of that result), with `dt` the time since the
previous vector. The exception is that two-input result: the bus emits once
per input, so the `dt` passed is the gap between those two emissions,
which is zero. Treat a zero `dt` as "same instant", carrying time forward
if your analyst needs it. So an analyst can take inputs from several metrics
(`web-vitals`' `baseline` reads `uptime`'s `latency_ms`).
`Plugin::intelligence()` is called for each target's host, so each target
has its own instances; keying any learned state by `TargetId` inside the
analyst, as `baseline` does, keeps one instance correct if it ever
serves several. Editing a target keeps an analyst that still applies running with
everything it has learned. The host's queue is bounded, and a full queue
drops results rather than making a probe wait on a slow analyst.

**Applicability.** An analyst runs on a target only where every input it
declares is emitted by a metric of its own plugin that applies to that
target (`Metric::applies_to`). Otherwise it is not run for that target, and
its status shows `NotApplicable` with the missing inputs: a runner whose
bus could never fill would look exactly like an analyst with nothing to
say. `baseline` on a host or heartbeat target is the example: no metric
emits `latency_ms`, so it is missing. An edit that removes an input drops
the analyst for that target the same way. This is
separate from the startup check that every input is emitted by *some*
metric of the plugin (`validate_inputs`), which fails startup.

**Defaulted methods.** `Analyst` has four methods with defaults, so an
analyst with no warm-up needs none of them:

- `checkpoint(&self, target) -> Option<Checkpoint>` -- the learned state for
  `target` to save, as `Checkpoint { format, bytes }`, where `format`
  versions your own encoding. Default `None`: nothing is saved.
- `restore(&mut self, target, &Checkpoint) -> Result<(), String>` -- resume
  from a checkpoint you saved earlier. Return `Err` naming why for one you
  cannot use (an unknown `format`, bytes that do not decode, a shape that no
  longer matches your config), leaving your state unchanged: the host logs
  the reason and the analyst starts fresh. Default `Ok(())`, ignoring it.
- `steps(&self, target) -> u64` -- how many samples it has learned from,
  stored with the checkpoint. Default `0`.
- `status(&self, target) -> AnalystStatus` -- `Learning { seen, needed }`
  while warming up, then `Ready`. Called after every `observe`, so keep it
  cheap. Default `Ready`. (`NotApplicable` and `Disabled` are set by the
  host, not by you.)

Implement `checkpoint`, `restore` and `steps` for any analyst whose warm-up
is expensive: the host restores before the first `observe`, saves every 10
minutes and on stop, and without a checkpoint the analyst relearns from zero,
silent, after every restart. Implement `status` for any analyst with a
warm-up at all, so an operator can tell "still learning" from "nothing
unusual". `restore` and `checkpoint` run with the same panic and timeout
isolation as `observe`, and a panic or hang disables the analyst. `status`
runs on the host's own task: a panic in it disables the analyst too, but
there is no timeout, so a `status` that blocks stalls every analyst of that
target. Keep it to reading fields you already hold. See `beacon-core`'s
`Analyst` trait docs for checkpointing; `baseline` in
`crates/plugin-web-vitals/src/intelligence/baseline.rs` implements only
`status`, since relearning 50 samples is cheap.

**Repeats become episodes automatically.** Return a signal on every
observation that is unusual, even if you said the same thing a minute ago.
The core folds repeats from one analyst about one target into one episode
until the analyst has been quiet for 15 minutes (`beacon_core::episode`),
and `beacon replay` uses the same rule. Do not deduplicate or rate-limit
inside the analyst: the episode's count is how an operator sees how long
the unusual spell lasted.

## What each seam must NOT do

Every one of these cost a review round somewhere in this plan. They are not
style preferences — each is a specific customer-visible failure mode that
already happened once.

1. **A `Metric` must not return `Result` from `probe`.** `probe` returns a
   `Measurement` (outcome, latency, samples); the scheduler adds the
   `TargetKey` and the time, so a metric never stamps either itself. A
   failed measurement is a successful measurement of a failing thing —
   `Outcome::Down { reason }` *is* the successful result of probing a
   service that happens to be down.

   A failure on BEACON's side inside `probe` (its own client, trust store or
   configuration, not the target) is `Outcome::Unmeasured { reason }`, never
   `Down` and never `Up`. Never `Down`, because that pages someone about a
   site that may be perfectly healthy. Never `Up` (or `Degraded`), because
   that reassures everyone during what may be a real outage: a *missed*
   alarm, strictly worse for a monitoring product than a false one. An
   unmeasured probe never moves a target's state, and a run of them raises a
   `beacon_fault` alert to whoever runs BEACON. Build its `reason` from your
   own component's error, never from a request error, whose text can echo
   the target URL (item 3).

   A metric that judges a response rather than reachability (its speed,
   its headers) reports `Outcome::Skipped { reason }` when the site gives
   no response at all: the name does not resolve, the connection is
   refused, reset or times out, or the certificate fails verification. The
   metric that owns reachability (`uptime`, and `tls` for a certificate)
   already reports that outage as `Down`, and one cause pages once:
   reporting it `Down` again pages a second time for the same outage. A
   skipped probe raises no alert of its own, never moves a target's state
   and is not a BEACON fault. It still resolves an open BEACON fault, and
   a Down alarm the metric already owes is still retried on it. Use `Skipped` only for "no response to judge", never for
   BEACON's own failure (that is `Unmeasured`) and never for a response
   your metric dislikes (that is `Down` or `Degraded`). `PerfMetric::probe`
   in `crates/plugin-web-vitals/src/metrics/perf.rs` is the example.

   Expensive or fallible per-target setup (building an HTTP client, parsing
   a credentials file, validating a hostname) belongs in `Metric::prepare`,
   never lazily inside `probe`. The metric factory in
   `crates/beacon/src/wiring.rs` runs `prepare` for every metric that applies
   to a target before that target's task starts. At start or on a reload, a
   failure there fails the target loudly (`ApplyFailure::MetricBuild`: the
   target is reported as configured but not running) instead of being
   misreported on every probe.

   `prepare` also runs on every target save from the dashboard or the API,
   as a dry run before anything is written (`Supervisor::check_build`).
   That run is for a target that may never start, under a scratch id (the
   target's id with a suffix, its name unchanged), with its log lines
   muted, and `forget` on the scratch id undoes it afterwards. A failure
   there refuses the save with a 400 and the plugin's message, and
   `beacon.toml` is left as it was. So key anything `prepare` caches by
   `target.id` only, never by name; do no network or disk I/O that has an
   effect (no request, no connection, no file written); and make `forget`
   remove whatever `prepare` set up. `UptimeMetric::prepare` in
   `crates/plugin-web-vitals/src/metrics/uptime.rs` is the worked example: it
   builds and caches the target's client there, and its `probe` reports
   `Unmeasured` only on the defensive path that a skipped `prepare` would
   reach. `ExampleMetric` in this template needs no such setup, so it keeps
   the default `prepare` — override it only if your metric actually holds an
   expensive resource or can reject a target up front.

   `Metric::applies_to` says which targets a metric measures. A metric that
   does not apply to a target is neither probed nor shown for it: no task,
   no `unknown` row in `/api/status`. `TlsMetric::applies_to` in
   `crates/plugin-web-vitals/src/metrics/tls.rs` is the example: a
   plain-http target has no certificate, so it has no TLS metric. Say "does
   not apply" there rather than reporting a verdict for something that does
   not exist.

2. **An `Analyst` must never be able to reach a `HealthState` or an
   `Outcome`.** The trait already makes this structurally impossible —
   `observe` returns `Vec<Signal>` and `Signal` has no field that could
   carry either. If you find yourself wanting a convenience method on
   `Analyst`, or a context object handed to it, that would let it see or
   influence a verdict, **that is a new trait and a deliberate decision**,
   not a quiet addition to this one. An immature or misbehaving model must
   never be able to tell a customer their site is down or up.

   This extends past what the type system alone can prove: a panicking or
   hanging `observe` implementation is the same customer-visible failure —
   a delayed or missing alert — by a different route. `AnalystRunner` in
   `beacon_core::intelligence` isolates both (`catch_unwind` plus a bounded
   await); `tests/broken_analyst_cannot_affect_verdicts.rs` proves it holds
   for this template's analyst specifically, not just in the abstract.

3. **No metric may log or transmit a target URL without `redacted_url`.** A
   target's URL can carry basic-auth credentials or a secret query
   parameter. `beacon_core::domain::redacted_url` strips username,
   password, query and fragment while keeping host and path — use it in
   every `tracing::warn!`/`error!` and every payload a metric builds. See
   `crates/plugin-web-vitals/src/metrics/uptime.rs`'s `tls_payload_never_contains_the_target_url`
   test for what this actually protects against: an error chain's *text*
   can embed the raw URL even when no field of your own does.

4. **Nothing is silently ignored.** Unknown config keys, unparseable
   settings blocks, skipped targets — each gets a `tracing::warn!` naming
   what was ignored and why. `ExampleMetric::config_for` is the template of
   this: a malformed `[target.settings.template.example]` block warns and
   falls back to defaults rather than failing the probe or silently keeping
   stale values. One operator typo must never look like a healthy, unwatched
   silence.

5. **A test that asserts a precondition is not a test of the behaviour.**
   It is tempting to write a settings test that starts from an *empty*
   settings block and asserts the metric falls back to defaults, or a
   cascade-delete test in an environment where the pragma happens to be
   forced on regardless of what `open` does — both versions of this bug
   actually shipped once in this plan, and neither could ever have failed,
   because each only proved its own setup, not the thing it claimed to test.
   The fix is to assert the *customer-visible* outcome, driven by a
   realistic input: a settings test must supply a genuinely malformed value
   (wrong type, not just "absent") and assert the fallback actually
   happened, the way `config_for_falls_back_to_defaults_on_malformed_settings`
   in `src/metrics/example.rs` does. More generally: don't assert that a
   flag was left unset, a field was defaulted, or a mock was called — assert
   that the customer *receives* the alert, sees the correct `DownReason`, or
   gets the state transition they'd actually observe. This template's own
   tests in `tests/` try to hold this line; when you adapt them, keep
   checking that each one still could fail if the behaviour it names were
   broken, not just if its setup were broken.

## The five mandatory tests

Four have a working copy in `tests/`, written against this template's own
`ExampleMetric`/`BaselineAnalyst`. Adapt them to your metric and analyst —
do not delete them and assume coverage elsewhere covers your plugin too.

1. **Two metrics on one target keep independent state and neither flaps the
   other.** (`tests/two_metrics_keep_independent_state.rs`) This is the
   composite-key regression: a wrong `TargetKey` corrupts state silently,
   and the symptom — two metrics flapping each other — shows up far from the
   cause. The design plan's self-review notes call this out as the single
   place a subtle bug in a new plugin is most likely to hide.

2. **An unknown plugin or metric id is skipped with a clear error, never a
   panic.** (`tests/unknown_plugin_id_is_skipped_not_a_panic.rs`) Mirrors
   `plugin_for` in `crates/beacon/src/wiring.rs`: a typo'd id in that `match`
   must fall into the `None` arm and be warned about, not panic the whole
   daemon over one bad id.

3. **Failure classification driven against real failures** — a closed port,
   an expired certificate, an unresolvable host — **not mocks.**
   (`tests/failure_classification_against_real_failures.rs`) v0's HTTP
   collector passed every unit test while reporting DNS failures as
   timeouts, telling customers the wrong layer had failed. It was caught
   only by probing a closed port and an unresolvable host with the real
   collector, not a mock. If your plugin's equivalent needs actual network
   egress to prove (a real expired certificate, a specific upstream error,
   as `crates/plugin-web-vitals/tests/tls_classifies_real_certificates.rs`
   does), mark it `#[ignore]` — but it must still run in CI
   (`cargo test -- --ignored`), never be skipped because it needs egress.
   That is exactly the coverage that caught the v0 bug.

4. **Every declared metric has a metric view.** Nothing in either
   compiler connects a Rust `Metric::id()` to a TypeScript view, so this
   one lives outside the crate and has no copy in `tests/`:
   `crates/beacon/tests/metric_ids_are_current.rs` writes every configured
   metric to `ui/src/generated/metrics.json`, and
   `ui/src/panels/panels.test.ts` fails the UI build unless `METRIC_VIEWS`
   matches that file both ways. It sees your plugin only once it is copied
   into `crates/plugin-<name>/` and its id is in `CONFIGURED_PLUGIN_IDS`,
   so run both (see the checklist) before calling the plugin done.

5. **An analyst that returns garbage, panics or hangs cannot change a
   `HealthState`, block a probe, or delay an alert.**
   (`tests/broken_analyst_cannot_affect_verdicts.rs`) The trait shape
   prevents "returns a verdict"; this test proves the isolation layer
   (`AnalystRunner`) actually prevents "crashes or stalls the pipeline that
   feeds it," which is the same failure by a different route.
