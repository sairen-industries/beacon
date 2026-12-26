# Configuration

See `beacon.example.toml` for the full set of options (store path, per-metric
intervals, per-target timeouts, degraded threshold, alert cooldown, reminders, webhook and email notifiers).

**The target-wide `interval` has no effect.** `[[target]] interval`,
`[defaults] interval` and `BEACON__DEFAULTS__INTERVAL` still parse, and
the config view (`GET /api/targets/{name}/config`) and `GET /api/settings`
still report them, but nothing runs on them: each metric runs on its own
`interval` under `[target.settings.<plugin-id>.<metric-id>]`, or its
default when unset (see each metric's settings below). The target form
and the Settings page do not show them, and a save keeps them as they
are. They have no effect in the way the legacy `[[target]]` keys
`connect_timeout`, `degraded_above` and `expect_status` have none (see
"[Editing a target](web-interface.md#dashboard)").

`[store] retention` sets how long probe history, recorded state changes,
signals and analyst checkpoints are kept before an hourly background task prunes them -- a humantime duration such as `"90d"`
or `"720h"`, defaulting to 90 days when omitted:

```toml
[store]
path      = "/var/lib/beacon/beacon.db"
retention = "90d"
```

A `retention` under one day, zero included, is refused when BEACON starts,
since the hourly prune would delete the history the 24-hour views read. For
`"0s"` the message says what it would do:

```
[store] retention = "0s" would delete all history at every hourly prune; BEACON has no "keep forever" setting, so write how long to keep, such as "90d"
```

There is no "keep forever" value: write how long to keep, at least `"1d"`.

**Recorded state changes.** The home page's incidents and timeline are
built from the `state_changes` table, which the scheduler writes to as a
probe confirms something: one row whenever a metric's confirmed state
changes (including its first state out of "not yet known", with the reason
when the new state is down), and one when a BEACON fault opens (with its
reason) or resolves. A probe that confirms nothing writes nothing, so the
table grows with changes, not with probes. The rows are facts, not alerts:
they are written before silences, cooldowns or delivery are considered.
Times are whole Unix seconds; changes in the same second keep the order
they happened in. A change to down is dated at the first failing probe of
the run that confirmed it, and a recovery from down (to up or degraded) at
the first good probe of its run, capped so it never lands before the
change it follows; every other change is dated at the probe that
confirmed it. Rows written before this rule keep their times. A failed write is logged at `error` and changes nothing
else: the state is still saved and the alert still goes out. Incidents and
timelines are not stored: every `/api/incidents` and `/api/timeline`
request folds the rows afresh.

The hourly prune deletes `state_changes` rows older than `[store]
retention`, except the rows of an incident or BEACON fault that is still
open, from its opening row on: an outage that has lasted longer than the
retention period keeps its real start. A removed target's rows stay until
pruned but are never shown.

**Check-ins are not pruned.** The `checkins` table holds one row per
heartbeat token ever used: when BEACON first saw it, the job's latest
check-in and latest `/fail` (in milliseconds, so a failure and a retry's
success in the same second keep their order) and the `/fail` reason. The
prune never touches it: a heartbeat whose job has not run for longer than
`[store] retention` must keep its first-seen time, or it would go back to
"waiting for the first check-in" instead of Down. A row is a few hundred
bytes, and rows are keyed by a SHA-256 hash of the token, never the token
itself. See "[Heartbeats (cron jobs and backups)](heartbeats.md)".

**Edits through the web interface change only what you edited.** Editing
or renaming a target, saving the defaults and replacing the webhook URL
each write the changed values into `beacon.toml` where they stand. Your
comments, the order of keys and sections, and keys BEACON does not know are
kept, and a value you did not change keeps its spelling (a `"60s"` left alone
is not rewritten as `"1m"`). A settings block written as an inline table or
as dotted keys stays in that form. The exception is the `[notifier.email]`
table: while email is set up, every save from the Settings page, including
one that changes only the defaults, writes that table's email settings
(`host`, `port`, `security`, `username`, `from`, `to`, and `password` when
you type one) afresh. Comments on or above those lines are dropped and each
of those values is written in BEACON's own spelling (`'smtp.example.com'`
becomes `"smtp.example.com"`); other keys in that table are kept. A rename
changes the target's `name` in place, so the target keeps its position in
the file. Edits made at the same time, from two browser tabs or two API
clients, apply one after another in the order they arrive, each written and
reloaded before the next begins, so neither is lost.

**Keys BEACON does not know.** A key BEACON does not read is logged as a
warning, one line per key, naming its table and the key:

```
beacon.toml: [defaults] has an unknown key "remind_evry"; BEACON does not read it, so it has no effect (check the spelling)
```

The table reads `the top level`, `[store]`, `[defaults]`,
`[[target]] "shop"`, `[notifier]`, `[[notifier.webhook]] #1` or
`[notifier.email]`. The warning is logged when BEACON starts and again
after every save from the web interface, since each save reloads the file.
The key is kept, and BEACON still starts: a typo never stops it, but it
does nothing until it is spelt as BEACON reads it. A key of your own (say
`owner = "web-team"` on a target) is warned about the same way. Three
places check their own keys instead: a settings block (see below),
`[target.scope]`, which refuses an unknown key (see "[The cause
verifier](cause-verifier.md#targetscope-what-stands-behind-a-target)"),
and `[evidence.proxmox]` (see "[The Proxmox
source](cause-verifier.md#the-proxmox-source)").

`[target.scope]` accepts `guest = "<node>/<ct|vm>/<vmid>"` or `node = "<node>"`
(set only one of them), plus `exporter`, `units` and `containers`. A `guest`
or `node` scope also supplies live host `cpu`, `memory` and `disk_space`
telemetry from Proxmox when no `[target.settings.host.exporter] url` is set;
an exporter URL always takes precedence (see "[Host resources](host.md#zero-agent-proxmox-hosts--guests)").

Each metric can be tuned per target under `[target.settings.<plugin-id>.<metric-id>]`,
independent of that target's top-level fields. For example, `web-vitals`'s
`tls` metric reads its own thresholds this way:

```toml
[[target]]
name = "example"
url  = "https://example.com"

[target.settings.web-vitals.tls]
warn_days     = 21     # Degraded at or below this many days remaining
critical_days = 5      # Down at or below this many days remaining
interval      = "6h"   # how often to check the certificate
```

An unknown key or a value of the wrong type inside a settings block logs a
warning and that metric falls back to its defaults for the target -- it never
silently keeps a stale value or fails the whole target. The exceptions are
`dns`, `content`, `domain_expiry`, [`network.port`](network.md#networkport), [`network.ping`](network.md#networkping) and
every [`host`](host.md#settings) metric, below. A malformed block for any of these (an unknown
key, a value of the wrong type, for `domain_expiry` a `domain` that is not
a name with at least two labels, for `network.ping` a `count` or
`loss_degraded_pct` out of range, or for a `host` metric a threshold out
of range or a URL it refuses) fails the target instead, with an error
saying why: `dns`'s and `content`'s defaults check nothing, the network
metrics' defaults judge nothing slow, and a `host` metric's defaults are
not the limits you set, so falling back would silently stop or weaken the
check you asked for. A save from the dashboard or the API that would fail
the target this way is refused, and nothing is written; one written into
the file by hand leaves the target configured but not running (see
"[Monitoring BEACON](monitoring-beacon.md)"). See `docs/plugin-template/README.md` for the
pattern every metric follows to implement this (`config_for`), and to add
a new plugin with its own settings.

Every setting below is optional. Durations are humantime strings such as
`"800ms"`, `"2s"` or `"5m"`. `interval` sets how often that one metric runs
for the target.

## `web-vitals.uptime`

Whether the site answers with the status you expect, over a warm HTTP
client. Sample: `latency_ms`.

- `interval` -- default `"30s"`.
- `connect_timeout` -- deadline for the TCP connection, default `"5s"`.
- `expect_status` -- the exact status that counts as up. Unset (the
  default), any 2xx is up.
- `degraded_above` -- a response slower than this is Degraded. Unset by
  default; prefer `perf`'s `ttfb_budget` (see "Slowness" below).
- `follow_redirects` -- how many redirects to follow before judging the
  response, default `0`. With `n > 0` the final response is judged. If the
  site redirects more than `n` times, the last 3xx is judged as it stands,
  so it is Down unless `expect_status` names it.

Verdict: the expected status is Up, or Degraded when slower than
`degraded_above`. Any other status, and any failure to resolve, connect or
get a response within the target's `timeout`, is Down. A Down carries its
reason: `dns resolution failed`, `connection refused`, `connection timed
out`, `tls handshake failed: …`, `response timed out` or `unexpected
status 503`, and, for a failure that is none of those, `could not connect:
…` or `the request failed: …` with the underlying error (`the request
failed: connection closed before message completed`).

**Redirects.** A site that answers with a redirect, such as a bare domain
sending every visitor to `www.`, is Down under the default
`follow_redirects = 0`, because a 301 is not a 2xx. There are two ways to
watch it, depending on what you care about:

```toml
# The page visitors land on must be up: follow the redirect.
[target.settings.web-vitals.uptime]
follow_redirects = 1

# The redirect itself must stay in place: expect that exact 301.
[target.settings.web-vitals.uptime]
expect_status    = 301
follow_redirects = 0
```

## `web-vitals.tls`

Certificate expiry and chain validity, https targets only. Sample:
`days_remaining`.

- `interval` -- default `"1h"`.
- `warn_days` -- Degraded at or below this many days remaining, default `14`.
- `critical_days` -- Down at or below this many days remaining, default `3`.

Verdict: a certificate that fails verification, or a failed connection or
handshake, is Down; otherwise the days remaining decide between Up, Degraded
and Down.

When the name resolves to several addresses, each is tried in the
resolver's order until one accepts the connection, all within the target's
`timeout`: the time left is shared equally between the addresses not yet
tried, so one address that never answers does not use it all. The
certificate judged is that address's. A connection that fails on every
address is Down with one reason: `connection refused` if any address
refused, otherwise `connection timed out` if the time ran out, otherwise
`could not connect: …` in the operating system's words for the first
address's failure, such as `could not connect: No route to host (os error
113)` (the number differs between Linux and macOS). An address that fails
at once, such as an IPv6 address on a network with no IPv6 route, may say
only that BEACON's own network cannot reach it, so it never hides what
another address answered. The headline reads `TLS check for
shop.example.com failed: could not connect: No route to host (os error
113)`. `uptime` leaves this choice to its HTTP client, so when the
addresses fail in different ways its reason can name a different one.

## `web-vitals.perf`

How long a new visitor waits, and which layer the time goes to. Each probe
opens a fresh connection and times every phase itself. Samples: `dns_ms`,
`connect_ms`, `tls_ms` (https only), `ttfb_ms` (request sent until the
response head arrived), `transfer_ms` (the body, read up to 5 MB),
`total_ms`, `bytes` and `redirects`. Each phase is summed across the
redirects followed. When the name resolves to several addresses, each is
tried in order until one connects, the target's `timeout` shared between
them as for `tls`. `connect_ms` is the time of the attempt that connected,
and neither it nor `total_ms` includes time spent on an address that
failed.

- `interval` -- default `"60s"`.
- `ttfb_budget` -- time to first byte above which the target is Degraded.
  Unset by default.
- `ttfb_down` -- time to first byte above which the target is Down. Unset by
  default.
- `follow_redirects` -- as for `uptime`, default `0`: with `0`, `perf`
  measures the redirect response itself, not the page it points to.

Verdict: a time to first byte over `ttfb_down` is Down, over `ttfb_budget`
is Degraded, and otherwise Up. With neither set, any response is Up -- `perf`
measures until you give it a budget, and never judges the status code, which
is `uptime`'s job. A Down from `ttfb_down` carries the reason "response timed
out", since the response was too slow.
A site that gives no response is skipped (see "[No response to measure](alerting.md)"
under "[Alerting behavior](alerting.md)"), and the whole fetch is bounded by the target's
`timeout`. The skip's reason names the failure as `tls` does, after `no
response: `: `no response: connection refused`, `no response: connection
timed out` or `no response: could not connect: No route to host (os error
113)`.

**Slowness.** `perf` owns slowness verdicts. If a target sets both `perf`'s
`ttfb_budget` and `uptime`'s `degraded_above`, one slow response alerts
twice, and BEACON logs a warning naming the duplication.

## `web-vitals.headers`

Whether the response carries the security headers and cookie flags that a
deploy can silently drop. It judges the final response of **`perf`'s**
fetch, so it follows `perf`'s `follow_redirects` and has no redirect
setting of its own. While `perf` runs at least as often as `headers` (as
it does by default), `headers` makes no request of its own:
it reuses `perf`'s latest fetch if that is younger than `perf`'s interval
plus 10%, and fetches for itself only when there is none that recent (for
example before `perf`'s first fetch). If `perf`'s interval is set longer
than `headers`' own, `headers` reuses a fetch only within its own interval
plus 10%, so it never reports on a response older than that.

"https" below means the final response was served over https: with
`follow_redirects`, an http target that redirects to an https page has its
HSTS and cookie `Secure` flags checked there.

| Check | Passes when | Applies to |
|---|---|---|
| `hsts` | `Strict-Transport-Security` is present with `max-age` of at least 15552000 (180 days) | https only |
| `csp` | `Content-Security-Policy` is present | all |
| `nosniff` | `X-Content-Type-Options` is `nosniff` | all |
| `referrer_policy` | `Referrer-Policy` is present | all |
| `frame_options` | `X-Frame-Options` is present, or the CSP has `frame-ancestors` | all |
| `secure_cookies` | every `Set-Cookie` has `HttpOnly`, and `Secure` on https (passes with no cookies) | all |

Samples: one per applicable check, under its name (`1` passed, `0` failed),
plus `score`, the percentage of required, applicable checks that passed.
The names in the Check column are what `beacon.toml`, `required` and the
API use; the dashboard shows each check by the header it checks (`hsts`
as "Strict-Transport-Security", `csp` as "Content-Security-Policy",
`nosniff` as "X-Content-Type-Options", `referrer_policy` as
"Referrer-Policy", `frame_options` as "X-Frame-Options", and
`secure_cookies` as "Secure cookies").

- `interval` -- default `"1h"`.
- `required` -- the checks that count towards the score and the verdict, as
  one comma-separated string of the short names in the Check column, such
  as `"hsts,csp,nosniff"`. Default: all six on HTTPS responses; none
  (advisory-only, `score = 100`, `Outcome::Up`) on plain-HTTP responses
  unless explicitly set. An explicit value is enforced on both schemes,
  and `required = ""` means none required. An unknown name fails the target,
  with an error listing the valid names. The form's help lists each name
  with its header, such as `hsts (Strict-Transport-Security)`. For internal
  plain-HTTP services that do not send public web security headers (such as
  homelab apps behind a LAN), the default is already advisory-only; set
  `required` only when you want specific headers enforced.
- `down_below` -- a score (0-100) below which the target is Down. Unset by
  default.

Verdict: a score below `down_below` is Down; otherwise any required check
failing is Degraded; otherwise Up. A site that gives no response is
skipped, with the same reason as `perf`.
A Degraded reason names the failing required checks by their headers, in
the table's order: "required security headers failing:
Strict-Transport-Security, Content-Security-Policy". A Down from
`down_below` carries the reason "security header score 40 is under the
floor of 50". To see which checks failed, read the per-check samples
(0 means failing) or the failing headers listed under the `headers`
chart on the target's page.

## `web-vitals.dns`

Whether the target's host name resolves, how fast, with what TTL, and to the
addresses you expect. It applies only to a target named by host name, not
an IP address. It resolves through the container's resolver configuration
(`/etc/resolv.conf`, which under Docker is Docker's embedded DNS), so it sees
what BEACON's other metrics see, not what a particular public resolver
answers. Samples: `resolve_ms`, `ttl_s` (the lowest TTL among the records
returned) and `address_count`.

- `interval` -- default `"5m"`.
- `expected_addresses` -- the IP addresses the name may resolve to, as one
  comma-separated string such as `"192.0.2.10, 2001:db8::10"`. Unset (the
  default), answers are not compared. An entry that is not an IP address
  fails the target.
- `degraded_above` -- a lookup slower than this is Degraded. Unset by default.

Verdict: NXDOMAIN, no records, a server failure or a timeout is Down. With
`expected_addresses` set, any resolved address outside the set is Down,
even if every expected address is also present, and the reason lists both
sets sorted ("resolved ..., expected ..."). A lookup slower than
`degraded_above` is Degraded. Otherwise Up.

## `web-vitals.content`

Whether the page says what it should: a defaced page, an empty template or
an error page served with a 200 passes every other check, since `uptime`
sees a good status and `perf` a fast one. `content` is **opt-in**: it runs
for a target only once its block names at least one phrase in `expect` or
`forbid`, and is not listed for any other target. Like `headers`, it
judges the final response of **`perf`'s** fetch, following `perf`'s
`follow_redirects`: it reuses `perf`'s latest fetch if that is younger than
the shorter of `perf`'s and `content`'s interval plus 10%, and fetches for
itself only when there is none that recent, so while `perf` runs at least
as often as `content` (as it does by default) it asks the site for
nothing. Samples: `matched` (`1` when the page passed, `0` when it did not)
and `bytes` (the size of the body it read).

- `interval` -- default `"60s"`, `perf`'s default.
- `expect` -- phrases the page must contain, as one comma-separated string
  such as `"Add to basket, Checkout"`. Default: none.
- `forbid` -- phrases the page must not contain, in the same form, such as
  `"Fatal error, Database connection failed"`. Default: none.

```toml
[target.settings.web-vitals.content]
expect = "Add to basket, Checkout"
forbid = "Fatal error"
```

How phrases match:

- Commas separate phrases, so a phrase cannot contain a comma. Each phrase
  is trimmed, and an empty one (a trailing comma, say) is skipped.
- Matching is case-insensitive: `"add to basket"` finds "Add to Basket".
- Phrases are matched against the HTML exactly as the server sends it
  (read as UTF-8), not against the text a browser shows. HTML entities are
  not decoded, so write a phrase as the HTML writes it: `"Tom &amp; Jerry"`
  where the page's source has `Tom &amp; Jerry`. A phrase broken by markup
  in the source (`Add to <b>basket</b>`) is not found.
- Text drawn by JavaScript after the page loads is not seen: `content`
  reads the HTML the server sends and runs no scripts.
- The body is read up to 5 MiB, as for `perf`. On a larger page, a missing
  phrase's reason adds "in its first 5 MiB".

Verdict, in this order:

1. No response at all is skipped ("no response: uptime reports it"): that
   outage is `uptime`'s to report, and one cause pages once.
2. BEACON's own failure to fetch is unmeasured, never Down.
3. A final status outside 200-299 is skipped ("status 503: uptime reports
   it"), for the same reason: the error page is `uptime`'s.
4. A body the server compressed although BEACON never asked for it
   (`Content-Encoding: gzip`, `br` or any coding other than `identity`) is
   unmeasured ("the page arrived gzip-encoded, which BEACON does not
   decode"), never Down: every phrase would look missing.
5. The first `expect` phrase not found is Down (`page does not contain "Add
   to basket"`), then the first `forbid` phrase found is Down (`page
   contains "Fatal error"`), and otherwise Up. `content` is never Degraded.

A reason quotes the phrase, never the URL. The alert headline reads, for
example, `Page at shop.example.com: page does not contain "Add to basket"`,
and on recovery `Page at shop.example.com has the expected content again`.
The skipped cases show on the target's page as "Not checked", with the
reason.

## `web-vitals.domain_expiry`

When the domain's registration expires. A missed renewal takes the site,
its mail and every subdomain offline at once, and `tls` cannot see it
coming: it watches the certificate, not the registration. `domain_expiry`
asks the domain's registry over RDAP (WHOIS's structured successor: JSON
over HTTPS) and never contacts the target itself. It is **on by default**,
with no settings block, for every target whose URL names a host with at
least two labels (`shop.example.com`); it does not apply to an IP address
or a single-label name such as `localhost`. It does not apply either to a
name under a suffix no public registry holds: `alt`, `corp`, `example`,
`home`, `home.arpa`, `internal`, `invalid`, `lan`, `local`, `localhost`,
`onion` and `test` (`nas.home`, `printer.local`). Setting `domain` turns
the check on for such a target. A target that had the check before this
version simply stops listing it; its old "not checked" rows age out with
`[store] retention`. If its BEACON fault alert was open at the upgrade (the
RDAP bootstrap had been unreachable), no "resolved" notice is sent for it,
because the check is never probed again. Sample: `days_remaining`.

- `interval` -- default `"24h"`. A registration's expiry moves only on
  renewal, and registries rate-limit.
- `warn_days` -- Degraded at or below this many days remaining, default
  `30`.
- `critical_days` -- Down at or below this many days remaining, default
  `7`.
- `domain` -- the registered domain, such as `"example.co.uk"`, looked up
  directly instead of found by the walk below. Unset by default. A value
  that is not a name with at least two labels fails the target. Also the
  way to check a registration for a target named by a private name
  (`nas.home` served from `example.com`).

```toml
[target.settings.web-vitals.domain_expiry]
warn_days = 45
domain    = "example.co.uk"
```

**Finding the registration.** BEACON reads IANA's RDAP bootstrap file
(`https://data.iana.org/rdap/dns.json`), which names each TLD's RDAP
service. It fetches the file on first use and again every 24 hours, shared
by every target; after a failed refresh it keeps using the last good copy
and tries again an hour later. Then it walks the host name: it asks the
registry for the full name (`www.shop.example.co.uk`), and on a 404 drops
the leftmost label and asks again (`shop.example.co.uk`, then
`example.co.uk`), stopping at the first name the registry knows, and never
asking for fewer than two labels. Registries answer only for names they
hold, so the first one found is the registration, and no list of public
suffixes is needed. The host is lowercased and a trailing dot dropped
first, so `WWW.Example.COM.` finds the same registration as
`www.example.com`. The name found is remembered per target, so later
probes ask the registry one question; if the target's URL changes, the
walk starts over, and if the registry stops knowing the remembered name,
that probe is unmeasured and the next one walks again. With `domain` set,
BEACON asks for that name alone. Each request is bounded by the target's
`timeout` and follows at most 5 redirects, since registries redirect to
registrars. BEACON needs outbound HTTPS to `data.iana.org` and to each
registry.

Verdict: the days remaining (whole days, rounded down, negative once
expired) decide, with the same shape as `tls`: Down at or below
`critical_days` (`domain example.com expires in 5 days`, or `domain
example.com expired 3 days ago`), Degraded at or below `warn_days`, and
otherwise Up. The other cases:

| Case | Outcome |
|---|---|
| The TLD has no RDAP service in the bootstrap (some country-code TLDs) | Skipped: "not checked" ("no RDAP service for .de"), never an alert |
| The registration publishes no `expiration` date | Skipped: "not checked" ("the registry does not publish an expiry date") |
| The bootstrap cannot be fetched and there is no earlier copy | Unmeasured |
| The registry times out, cannot be reached, answers 429 or 5xx, or sends JSON BEACON cannot read (an unparseable date included) | Unmeasured ("RDAP lookup failed: ..."): a third party's trouble, not the site's |
| The walk reaches two labels without finding a registration | Unmeasured ("no RDAP registration found for www.example.com; set domain to the registered name"): not proof the domain is unregistered |
| `domain` is set and the registry answers 404 for it | Down ("domain example.com has no registration"): you named it, so that is a real finding |

A reason names the domain, never the URL. The alert headline reads, for
example, `Domain example.com: domain example.com expires in 5 days`,
`Domain example.com expires in 21 days` when it becomes Degraded, `Domain
example.com registration is valid again` on recovery and `Domain
example.com is no longer close to expiry` when it leaves Degraded.

Four values can be overridden from the environment, taking precedence over
the config file:

- `BEACON__STORE__PATH` -- path to the SQLite database file.
- `BEACON__DEFAULTS__INTERVAL` -- the `[defaults] interval`, which has no
  effect (see "The target-wide `interval` has no effect" above); it still
  parses.
- `BEACON__DEFAULTS__TIMEOUT` -- default probe timeout.
- `BEACON__NOTIFIER__EMAIL__PASSWORD` -- SMTP password for `[notifier.email]`
  (see "[Email](alerting.md#email)").

No other `BEACON__SECTION__KEY` variables are currently supported. Setting one
logs a warning at startup and the value is ignored -- edit `beacon.toml`
instead.

`RUST_LOG` controls log filtering (default `info`; see "[Logs](monitoring-beacon.md#logs)"); `BEACON_CONFIG` sets the
config path in place of `--config`; `BEACON_LISTEN` (`--listen`) overrides the bind address; `BEACON_API_TOKEN` (`--api-token`) gates the API and enables non-loopback listening;
`BEACON_METRICS_TOKEN` (`--metrics-token`) unlocks `/metrics` only; `BEACON_DISPLAY_TOKEN` (`--display-token`)
unlocks only the read-only `GET` endpoints used by `#/display` (see "[Always-on display](web-interface.md#always-on-display-display)");
and `BEACON_PROXMOX_TOKEN` (`--proxmox-token`) supplies the read-only `PVEAuditor` API token for `[evidence.proxmox]` (see "[The Proxmox source](cause-verifier.md#the-proxmox-source)").
