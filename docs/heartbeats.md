# Heartbeats (cron jobs and backups)

A nightly backup, a cron job or a queue worker has nothing for BEACON to
probe, so when one silently stops running nothing notices until the day
its output is needed. A **heartbeat target** turns that around: BEACON
gives the target a secret URL, the job calls it each time it runs, and
the `heartbeat` plugin's one metric, `checkin`, reports the target Down
when the calls stop arriving or when the job reports its own failure.
Alerts, silences, incidents and reports then work as for every other
target. No `web-vitals` or `network` metric runs on a heartbeat target,
and `checkin` runs on nothing else. The `heartbeat` plugin has no
analysts.

## Creating one

In the GUI, add a target and choose the **Heartbeat** kind: it has no
address to fill in. BEACON mints a random token when you save, and the
target's page shows a **Ping URL** card with the full URL, a Copy button
and the `curl` lines below, ready to paste into the job. The URL is the
page's own origin plus `/ping/<token>`, so behind a reverse proxy it is
the address you reach BEACON by.

In `beacon.toml`, set `heartbeat` to a token of your own in place of `url`
or `host`:

```toml
[[target]]
name      = "nightly-backup"
heartbeat = "q3M1x0y7Vb2dQeFhK9sTzA"

[target.settings.heartbeat.checkin]
period = "1d"
grace  = "1h"
```

The token is 22 to 64 characters of `A-Z`, `a-z`, `0-9`, `-` and `_`.
`openssl rand -base64 16 | tr '+/' '-_' | tr -d '='` prints a random
22-character one, the same length and strength as the ones BEACON mints
(128 bits). Each of these skips its target with a warning while the other
targets load, as for a host target (see "[Host targets](network.md#host-targets)"); the API's
own messages are in "[API](api.md)":

| Mistake | Message |
|---|---|
| a token too short, too long or with another character | `heartbeat token must be 22-64 characters of A-Z, a-z, 0-9, - and _` |
| `port` beside `heartbeat` | `port applies to a host` |
| `heartbeat` beside `url` or `host` | `set only one of url, host and heartbeat` |
| a token another target already uses | `heartbeat token already used by target "<name>"` (the first in file order keeps it) |

No message, log line or alert ever prints the token itself.

Renaming a heartbeat target, or editing its settings, keeps its token, so
the job's URL and its recorded check-ins carry on. Removing a target and
adding it again through the GUI mints a new token: update the job. Through
the API a heartbeat target is `heartbeat: true` (see "[API](api.md)").

## The two URLs

| URL | Records |
|---|---|
| `/ping/<token>` | the job ran and succeeded |
| `/ping/<token>/fail` | the job ran and failed; a `POST` body is the reason |

Each accepts `GET`, `POST` and `HEAD`, and ignores a query string and a
trailing slash (`/ping/<token>/`, `/ping/<token>?rid=42`), so a job can use
whichever its tooling makes easiest. A recorded check-in answers `200`
with `OK` (no body for `HEAD`). A token no target holds, or any other path
under `/ping/` (`/ping/<token>/start`, a typo), is an empty `404` that
records nothing, so it never reads as a check-in to `curl -f`. Any other
method on the two URLs (`PUT`, `DELETE` and so on) is an empty `405` that
records nothing. Both answers are the same whether or not a target holds
the token, so they tell a guesser nothing. A store
that cannot record the check-in is a `503` with `store unavailable`, so
the job's `curl -f` sees the error. BEACON still counts that check-in
while it keeps running, so the heartbeat does not read Down for it, but a
restart loses it (see "[When the database cannot be
written](monitoring-beacon.md#when-the-database-cannot-be-written)").

Check in at the end of the job:

```sh
curl -fsS -m 10 --retry 3 --retry-connrefused https://beacon.example.com/ping/<token>
```

Or report both outcomes:

```sh
./backup.sh && curl -fsS -m 10 --retry 3 --retry-connrefused https://beacon.example.com/ping/<token> \
  || curl -fsS -m 10 --retry 3 --retry-connrefused https://beacon.example.com/ping/<token>/fail
```

`-f` makes `curl` fail on an error status, `-sS` keeps it quiet except for
errors and `-m 10` bounds the call. `--retry 3` tries three more times,
waiting 1, 2 and then 4 s, after a timeout or a `408`, `429`, `500`,
`502`, `503` or `504`, and `--retry-connrefused` counts a refused
connection, which is what a restarting BEACON answers, as one of those
too. Together they ride out a few seconds of outage, no more.

**The `/fail` body is the reason** shown in the alert and on the target's
page, so a job can say why it failed:

```sh
if ! out=$(./backup.sh 2>&1); then
  printf '%s' "$out" | tail -c 1000 |
    curl -fsS -m 10 --retry 3 --retry-connrefused --data-binary @- https://beacon.example.com/ping/<token>/fail
fi
```

BEACON reads the body as UTF-8 (invalid bytes become `�`), turns newlines,
tabs, escape sequences and other control characters into spaces, collapses
runs of spaces, trims it and keeps the first 1,024 bytes, so the reason is
always one line of plain text: a multi-line error or colour codes cannot
split or forge an email subject or a webhook headline. An empty body, or a
`GET`, means no reason. A body over 10 KB is refused with `413` and records
nothing.

## `period` and `grace`

Settings, under `[target.settings.heartbeat.checkin]`:

- `period` -- how often the job runs, default `"1d"`. Must be more than
  zero.
- `grace` -- how late a check-in may be before the target is Down, default
  `"1h"`. May be `"0s"`.
- `interval` -- how often BEACON looks at the recorded check-ins, default
  `"30s"`.

A settings block that does not parse (an unknown key such as a misspelt
`perod`, or a value that is not a duration) or a zero `period` fails the
target with an error naming `[target.settings.heartbeat.checkin]`, rather
than judging the job against a period you did not ask for.

On each tick, `checkin` judges what the job last reported against BEACON's
clock, taking the first row that matches:

| Case | Outcome |
|---|---|
| BEACON could not read the check-ins | Unmeasured, with the error |
| The latest `/fail` is newer than the latest check-in, or there is only a `/fail` | Down: `the job reported a failure: <reason>`, or `the job reported a failure` with no reason |
| The latest check-in is no older than `period` + `grace` | Up |
| The latest check-in is older than that, and this run of BEACON has neither listened right through a time the next check-in was due in, nor listened for `period` + `grace` | Skipped: `BEACON restarted; waiting for the next check-in` |
| The latest check-in is older than that, otherwise | Down: `no check-in for 1d 2h 5m (expected every 1d, grace 1h)` |
| No check-in yet, and the later of when BEACON first saw the target and when BEACON started is no longer ago than `period` + `grace` | Skipped: `waiting for the first check-in` |
| No check-in yet, otherwise | Down: `no check-in since the target was added` |

- **A `/fail` stays Down until the next plain check-in.** Neither URL
  clears the other: the newer one wins, to the millisecond, so a job that
  reports `/fail` and then succeeds on a retry within the same second is
  Up, and the reverse order is Down.
- **Waiting is not an outage.** A new heartbeat target waits for its first
  check-in until `period` + `grace` after BEACON first saw it, or after
  BEACON started if that is later, and that wait is Skipped: it raises no
  alert, is not a BEACON fault, and on the dashboard reads "not yet known",
  not as a problem. After that, a job that never ran is Down.
- **A restart excuses only a check-in BEACON could have missed.** BEACON
  stores only the check-ins it receives, and it cannot tell a check-in
  sent while it was stopped or restarting from a job that never ran. So
  it asks whether it was listening when the check-in was due.

  The next check-in is due one `period` after the last one BEACON
  received, give or take `grace`. With `period = "1d"`, `grace = "2h"`
  and a last check-in at 02:35 on Monday, that is 00:35 to 04:35 on
  Tuesday.

  If this run of BEACON started at least 5 minutes before that time
  began, it listened right through it. A job that sent nothing is Down at
  its end, exactly when it would be had BEACON never restarted.
  Restarting BEACON at 10:00 or 22:00 does not hold back the alarm for a
  02:35 job.

  If BEACON started inside that time, or in the 5 minutes before it, the
  check-in may have been lost: the target is Skipped with `BEACON
  restarted; waiting for the next check-in`. BEACON then watches the time
  the following check-in is due in (two periods after the last one
  received, give or take two graces: 22:35 Tuesday to 06:35 Wednesday),
  then the one after, and so on. The target is Down at the end of the
  first one BEACON listened right through, or once BEACON has listened
  for a whole `period` + `grace`, whichever comes first.

  A target already Down stays Down through a restart, and its reminders
  continue, until a check-in arrives.

  Upgrade BEACON away from the hours a job checks in. A restart inside
  every one of those times still hides a stopped job until one run of
  BEACON has lasted `period` + `grace`.

  This trusts `grace` both ways: a check-in is expected no more than
  `grace` early, as well as no more than `grace` late. The one case it
  gets wrong: a job that checks in more than `grace` early at a moment
  BEACON is down (a moved schedule, a manual run at an odd hour), and
  then not again inside the time it was due, reads Down until its next
  check-in.

  With a `grace` as long as the `period`, or longer, only the whole
  `period` + `grace` of listening counts. A `/fail` is not held: it is
  Down at once, restart or not. A heartbeat that has never checked in
  still waits `period` + `grace` from BEACON's latest start.
- **A check-in stamped ahead of BEACON's clock** (after the clock steps
  back) counts as just now: Up, never a negative age.
- **Timing.** A check-in is seen on the next tick, up to one `interval`
  late, and the target's `failure_threshold` and `recovery_threshold` apply
  as for every metric, so at the defaults (a 30 s tick and a threshold of
  3) a missed deadline or a `/fail` alerts about a minute after the first
  tick that sees it, within a minute and a half of it happening.
- **Unmeasured** is only for a check-in read that failed, BEACON's own
  fault. As with any unmeasured probe, a run of them opens a BEACON fault
  (see "[Alerting behavior](alerting.md)").

Samples: `since_checkin_seconds` (absent before the first check-in) and
`period_seconds`. Latency is always empty and the metric is never
Degraded. The target page's card reads `checked in 3h ago` with `next due
in 21h`, or `overdue by 20m` while inside the grace, the reason when Down,
and the wait's reason while Skipped (`waiting for the first check-in`
before the first, `BEACON restarted; waiting for the next check-in` after
a restart). The headlines read
`nightly-backup reported a failure: disk full`, `nightly-backup: no
check-in for 1d 1h`, `nightly-backup: no check-in since it was added` and
`nightly-backup checked in again`. The dashboard, every alert and the
webhook's `address` show a heartbeat target's address as `heartbeat`, and
no alert, history, incident, report or `/metrics` line carries its token.

## The token is the secret

`/ping/*` needs no API token: a cron job does not hold one, and it should
not, since the API token can rewrite BEACON's configuration. The
heartbeat token in the path is the credential instead, and it can do one
thing, record check-ins for its own target. Treat the ping URL like a
password: anyone holding it can mark that job as run, or as failed.
BEACON never compares raw tokens (it looks a check-in up by the token's
SHA-256 hash), never stores the token outside `beacon.toml`, and returns it
in only one API response, `GET /api/targets/{name}/config`, behind the API
token. To replace a leaked token, edit `heartbeat = …` in `beacon.toml`
and update the job; the new token takes effect at the next reload or
restart, and starts with no check-ins (it waits for its first, as a new
target does).

`/ping/*` is not backed off as `/api/*` and `/metrics` are: a wrong
heartbeat token is never counted, and a check-in is never refused.

- A heartbeat token cannot be short. BEACON accepts only 22 to 64
  characters, and one it generates is 128 random bits, so guessing at full
  speed is hopeless and there is nothing to slow.
- A refused check-in is a missed check-in, which would become a false Down
  for a job that ran.
- The `curl --retry 3` above waits 1, 2 and 4 seconds, far short of a
  one-minute refusal.

**Jobs on other machines need BEACON listening beyond loopback.** Without
`BEACON_API_TOKEN`, BEACON binds loopback only (inside its container, when
it runs in one), so only a job that can reach that loopback can check in.
To take check-ins from other machines, set `BEACON_API_TOKEN` so BEACON
binds `0.0.0.0:8080` (or a `BEACON_LISTEN` address), as described in "[Web
interface](web-interface.md)". The listen rule is unchanged: a non-loopback address
without an API token is still refused, and `/api/*` still needs the token,
while `/ping/*` does not. Put BEACON behind a TLS-terminating reverse proxy
before jobs call it across a network you do not trust, so the token in the
URL is not sent in the clear.
