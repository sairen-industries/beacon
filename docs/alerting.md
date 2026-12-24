# Alerting behavior

Alerts fire only on *sustained* change: by default three consecutive failures
to report an outage, two consecutive successes to report recovery. A single
failed probe never alerts. This exists to avoid paging on a one-off network
blip; if your targets need a different threshold, set `failure_threshold` and
`recovery_threshold` per target or in `[defaults]` -- see
`beacon.example.toml`. A Down alarm that falls inside a target's
`alert_cooldown` of its last delivered Down alarm or recovery (a target
flapping at the threshold) is delayed, not dropped: it goes out once the
cooldown has passed if the target is still down. A degraded or improved
notice never starts the cooldown and is never held by it.

- **Not measured.** When BEACON itself cannot take a measurement (for
  example, it cannot load the system trust store), that probe is
  *unmeasured*. It never counts toward an outage or a recovery, and it never
  changes a target's state. The dashboard shows it in grey as "not measured",
  with the reason.
- **No response to measure.** `perf` and `headers` record a probe as
  *skipped* ("no response") when the site gives none: the name does not
  resolve, the connection is refused, reset, times out or cannot be made
  at all (no route to the host), or the certificate fails verification. A skipped probe raises no alert of its
  own, never changes a target's state and is not a BEACON fault, because `uptime`
  (and, for a certificate, `tls`) already reports that outage -- one cause
  pages once. Two notices can still go out on a skipped probe, because
  BEACON's own machinery worked: an open BEACON fault resolves, and a Down
  alarm the metric already owes (from its own budget, for example) is
  retried. Its card reads "no response" in grey, with the reason and the
  last confirmed state, and its status icon shows that confirmed state: a
  skipped probe is not "not measured", and it makes no problem card.
- **Not checked.** `content` and `domain_expiry` also skip on purpose when
  there is nothing for them to judge: `content` when the page answered
  with an error status or not at all (`uptime` reports that), and
  `domain_expiry` when the TLD has no RDAP service or the registry
  publishes no expiry date. Such a probe behaves as a "no response" skip
  above, and its card reads "Not checked" with the reason.
- **BEACON faults.** After `failure_threshold` unmeasured probes in a row,
  BEACON sends a `beacon_fault` alert through every configured notifier
  (webhook and email), and a second
  one when measuring works again if the opening alert reached you. Every webhook payload carries
  `"kind": "state_change"`, `"kind": "beacon_fault"`, `"kind": "reminder"`
  for a reminder (see "Reminders while still down"), `"kind": "follow_up"`
  for a cause follow-up (`docs/cause-verifier.md`) or, for a test alert,
  `"kind": "test"`. A fault looks like this:

  ```json
  {
    "kind": "beacon_fault",
    "status": "open",
    "target": "shop",
    "address": "https://shop.example.com/",
    "plugin": "web-vitals",
    "metric": "tls",
    "reason": "could not load the platform trust store: …",
    "since": "2026-09-23T10:00:00+00:00",
    "at": "2026-09-23T10:03:00+00:00",
    "last_confirmed": "up",
    "summary": "BEACON could not measure tls for shop: could not load the platform trust store: …. This is a BEACON problem, not a site problem: the site was last confirmed up, and BEACON cannot tell whether that has changed.",
    "headline": "BEACON cannot measure tls for shop (a BEACON problem, not the site)"
  }
  ```

  `last_confirmed` is the site's confirmed state when BEACON lost the
  ability to measure it: `up`, `degraded`, `down` or `unknown`. The summary
  names it, and for `unknown` says "the site's state had not been confirmed
  yet". A fault never tells you the site is fine: if it was last confirmed
  `down`, treat the outage as ongoing.

  When measuring works again, BEACON sends `"status": "resolved"` with
  `since` and `at`, and the summary "BEACON can measure tls for shop again."
  It sends a resolution only for an opening that was delivered, and does not
  retry one that fails; an undelivered opening is retried at the target's
  `alert_cooldown` pace while the fault lasts.
  A fault is BEACON's problem, not the site's: route `beacon_fault` alerts to
  whoever runs BEACON, not to whoever runs the site.
- **Down alarms while BEACON cannot measure.** If a Down alarm's delivery
  failed, BEACON keeps retrying it (see "When an alert cannot be delivered")
  even while its probes are unmeasured, so an outage still reaches you when
  BEACON itself has a problem. The retry carries the reason of the latest stored
  Down probe for that target and metric, or no reason if none is stored.
- **While the database cannot be written.** Probes keep running, and
  thresholds keep counting from each check's state BEACON holds in memory,
  so a Down alert and its recovery are each sent once, as they would be
  with a healthy database. See "[When the database cannot be
  written](monitoring-beacon.md#when-the-database-cannot-be-written)".
- **Plain-http targets** have no TLS metric: it is neither probed nor shown.
- **IP-address targets** (such as `https://192.0.2.10/`) have no DNS
  metric: there is no name to resolve.

## What an alert says

Every alert carries a **headline**: one line a person can act on, written
by the metric that raised it. For `web-vitals` that reads, for example,
`shop.example.com is not responding: connection refused`,
`TLS certificate for shop.example.com: certificate expires in 3 days` or
`shop.example.com is back up after 12m 30s`. A metric with nothing more
specific to say gets core's line: `<target>: <metric> is down: <reason>`,
`<target>: <metric> is back up after <duration>`, `<target>: <metric> is
degraded` or `<target>: <metric> is no longer degraded`. A BEACON fault reads
`BEACON cannot measure tls for shop (a BEACON problem, not the site)`, and
then `BEACON can measure tls for shop again`.

An alert also carries the **samples** of the probe that raised it (for
`tls`, `days_remaining`), and a recovery from Down carries the
**downtime**: from the outage's first failed probe to the first good probe
of the run that ended it. Durations read to the whole second (`12m 30s`).
For an outage already under way when you upgraded to this version, the
downtime counts from when the outage was confirmed, so it can be short by
up to `failure_threshold` probes.

The webhook payload gains these fields; every field it already had keeps
its name, type and presence rules, except that `url` is now `address`
(below):

- `headline` -- every kind.
- `samples` -- an object of sample name to number. Omitted when the probe
  had none, and on a Down alarm retried from a probe that was not itself
  Down (an unmeasured probe, say), whose samples say nothing about the
  outage.
- `down_since` (RFC 3339) and `down_for_secs` (whole seconds) -- on a
  recovery from Down and on a reminder. On a reminder the outage is still
  running, so `down_for_secs` is the time so far.
- `address` -- what the target points at, on every kind but `test`: a
  URL target's URL with credentials, query and fragment removed
  (`https://shop.example.com/`), a host target's host, with `:port`
  when it has one (`db.internal:5432`, `[2001:db8::1]:22`), or the
  literal `heartbeat` for a heartbeat target (never its token). It replaces
  the `url` field earlier versions sent, with no alias: update a receiver
  that reads `url`.

A recovery looks like this:

```json
{
  "kind": "state_change",
  "target": "shop",
  "address": "https://shop.example.com/",
  "plugin": "web-vitals",
  "metric": "uptime",
  "from": "down",
  "to": "up",
  "reason": null,
  "at": "2026-09-23T10:15:30+00:00",
  "headline": "shop.example.com is back up after 12m 30s",
  "samples": { "latency_ms": 182.4 },
  "down_since": "2026-09-23T10:03:00+00:00",
  "down_for_secs": 750
}
```

A test alert (see "Test alerts" below) has `"kind": "test"` and is about
no target, so it has no `address`, `plugin` or `metric`:

```json
{
  "kind": "test",
  "target": "BEACON",
  "reason": null,
  "at": "2026-09-23T10:20:00+00:00",
  "headline": "BEACON test alert: this channel works"
}
```

If your receiver pages on every payload, have it ignore or reroute
`"kind": "test"`.

## When an alert cannot be delivered

An alert is delivered when at least one webhook or email accepts it. Each
webhook and email is tried once per attempt.

- **A Down alarm nobody accepted** is tried again on the check's next
  probe, then at a gap that about doubles, up to the target's
  `alert_cooldown`. It is also tried once `alert_cooldown` has passed since
  it could first go, and every `alert_cooldown` after that. On a 30-second
  check with a 15-minute cooldown, the attempts fall at 30 s, 1 min, 2 min,
  4 min, 8 min, 15 min, 30 min, 45 min and so on after the first: the
  attempts every 15 minutes that BEACON always made, plus the early ones.
  A retry goes out on one of the check's own probes, so a check probed
  hourly retries hourly.
- **A retried alarm** is a `state_change` whose `from` and `to` are both
  `"down"`, as is one a silence or the cooldown held: a receiver must not
  require `from` to differ from `to`. Its `at` is the retry's time.
- **An alarm the cooldown deferred** starts its back-off when the cooldown
  ends. One a silence held, whose first attempt fails, may wait up to one
  `alert_cooldown` for its first retry.
- **A recovery from Down nobody accepted is owed.** BEACON keeps it and
  tries again on the check's next probe, then at the same growing gap, until
  it is delivered or the target goes down again. It is stored, so a restart
  does not lose it. If the database cannot be written at the time, BEACON
  holds the owed recovery in memory and sends it once the database can be
  written again (not before), unless BEACON restarts first.
- **The late recovery** is the `state_change` it would have been: `from` is
  `"down"`, `at` is when the target recovered (not when it was sent), and
  `down_since` and `down_for_secs` are the outage's. `to` is the check's
  state now (`up` or `degraded`), and `samples` are those of the probe that
  sent it, or absent when that probe measured nothing. A receiver that
  orders messages by `at` should expect one whose `at` is in the past.
  Delivering it late does not start the cooldown: the next outage's alarm
  waits no longer than it would had the recovery been lost.
- **An owed recovery is never sent beside a failed probe**, nor while
  failed probes are counting toward `failure_threshold`: after a failed
  probe it waits for one that succeeds. A check that is owed a recovery
  gets no reminders.
- **A fault opening and a reminder** nobody accepted are retried at the
  `alert_cooldown` pace, as before.
- **Sent once and not retried:** a degraded or improved notice, a fault
  resolution, a follow-up and a test alert.

An owed recovery lives in four new `target_state` columns (store
schema v12). The database is upgraded on first start, and an older BEACON
then refuses it, as after every schema change: take a backup before
upgrading (see "[Backup and restore](backup.md)").

## Email

Alerts can go by email as well as, or instead of, a webhook. Add one
`[notifier.email]` table to `beacon.toml`, or fill in the Email block on the
Settings screen:

```toml
[notifier.email]
host     = "smtp.example.com"
security = "starttls"
username = "beacon@example.com"
password = "..."                     # or BEACON__NOTIFIER__EMAIL__PASSWORD
from     = "BEACON <beacon@example.com>"
to       = ["ops@example.com", "oncall@example.com"]
```

| Key | Type | Notes |
|---|---|---|
| `host` | string | Required. The SMTP server. |
| `port` | integer | Optional. Defaults to 587 for `starttls`, 465 for `tls`, 25 for `none`. |
| `security` | string | `"starttls"` (the default), `"tls"` (TLS from the first byte) or `"none"`. |
| `username` | string | Optional. |
| `password` | string | Optional; needs a `username`. `BEACON__NOTIFIER__EMAIL__PASSWORD` overrides it. |
| `from` | string | Required. One mailbox, such as `beacon@example.com` or `BEACON <beacon@example.com>`. |
| `to` | array of strings | Required. At least one mailbox. |

`BEACON__NOTIFIER__EMAIL__PASSWORD` keeps the password out of the file. It
applies only when `beacon.toml` has a `[notifier.email]` table; without one
it is ignored with a warning. A username or password with
`security = "none"` is refused, since the password would cross the network
in clear text. At startup, an email table that fails these rules is skipped
with a warning naming the problem, and any webhook still works; through the
API it is a `400` and nothing is written.

On the Settings screen the Email block shows every field but the password.
Leave the password blank to keep the one in effect; **Remove email**
(click twice) removes the `[notifier.email]` table.

Each alert is one plain-text email to every address in `to`. The subject is
`[BEACON] DOWN shop: <headline>` (or `RECOVERED`, `DEGRADED`, `IMPROVED`),
`[BEACON problem] shop: <headline>` for a BEACON fault, and
`[BEACON] Test alert` for a test. The body is the headline, a blank line,
then one `Label: value` line each for the target, its `Address` (a URL
with credentials, query and fragment removed, or a host and port), the
metric (`web-vitals/tls`), the state (`up -> down`), the reason, each
sample (`days_remaining: 3`), `Down since` and `Down for` on a recovery,
the `Incident` a Down alert belongs to (`shop web-vitals/uptime, started
<RFC 3339>`, as a follow-up names it), and
the time in UTC; a fault adds its `Summary`. A line break in a target
name or headline becomes a space, so a subject is always one line.

A reminder (see "Reminders while still down") has the subject
`[BEACON] STILL DOWN shop: <headline>`. Its body has the `Reason`,
`Down since` and `Down for` lines, and no state line: a reminder is not a
change.

A send that fails -- the server cannot be reached, refuses the login or
refuses a recipient -- is a failed delivery, retried exactly as a failed
webhook is (see "When an alert cannot be delivered").

**Prove STARTTLS and TLS with the test button.** BEACON's automated tests
check email against a local SMTP server with `security = "none"`; STARTTLS
and implicit TLS are only ever exercised against a real provider. After
setting up email, send a test alert (below) and check that it arrives.

**Notifier changes apply on reload.** BEACON rebuilds its webhooks and
email from `beacon.toml` every time it reloads its configuration: on every
settings save and every target add, edit or delete, through the GUI or the
API. No restart is needed. A `[notifier]` change made to `beacon.toml` by
hand takes effect at the next such reload, or at the next restart.

## Test alerts

**Send test alert** on the Settings screen (`POST /api/notifiers/test`)
sends one test alert through every configured webhook and email, and lists
each one with ✓ or ✗ and the error. It tests the *saved* settings, so save
first. A test alert ignores silences and the cooldown and reads or writes
no state, so it can neither delay a real alert nor stand in for one. Its
error text never contains a webhook URL or the SMTP password. If BEACON
does not answer within 60 seconds (several channels that are each slow to
fail can take that long), the dashboard says the test may or may not have
been sent; check your channels before sending another.

## Silences

A **silence** holds alerts for one target, or for every target, from a
start time to an end time: for a planned deploy, say. On the dashboard,
each target page's header has a **Silence** menu (30m, 1h, 2h, 4h, or
Custom… with a start, an end and a reason), and the home page's header has
**Silence all** with the same menu. A silenced target shows a "Silenced
until 14:30" badge in its page header and on its home-page problem card, a
silence on every target shows a banner on the home page, and a list at the
top of the home page shows every active and upcoming silence with **End**
or **Cancel**. Times on the dashboard are your browser's local time; the
API speaks UTC.

A silence holds alarms; it never drops them:

- **Held until the silence ends:** a Down alarm (fresh or retried), a
  BEACON fault opening, and a change between Up and Degraded. Nothing is
  sent and nothing is recorded as sent, so when the silence ends, a target
  that is still Down gets its alarm on the first probe after the end, and a
  fault that is still open gets its opening. A held change between Up and
  Degraded is not sent afterwards: it is not an outage.
- **A reminder is held too** (see "Reminders while still down"). Nothing is
  sent and nothing is recorded, and it goes out on the first probe after
  the silence ends if it is still due. A silence ending never sends a held
  Down alarm and a reminder together: the alarm goes alone, and its first
  reminder is due a whole `remind_every` later.
- **Sent anyway:** a recovery whose outage's Down alarm was delivered,
  because whoever was paged needs the all-clear. A recovery of an outage
  whose alarm never went out (it began and ended inside the silence) is not
  sent. A recovery that is owed (see "When an alert cannot be delivered")
  follows the same rule on each retry: sent if its outage's alarm was
  delivered, held until the silence ends if not.
- A fault resolution keeps its own rule: it goes out only if the opening
  did. Test alerts ignore silences.
- A held alert is logged at info level, with the silence's id and end.
- If BEACON cannot look up silences, it sends the alert as if none were
  running: a sent alarm beats one held on a broken lookup.

A silence can last at most **7 days**: a forgotten silence quietly switches
monitoring off. Renaming a target through `PUT /api/targets/{name}` migrates
its silences to the new name along with its history and incidents. Ended
silences are pruned with the rest of the history after `[store] retention`.

## Reminders while still down

BEACON sends one Down alert and one recovery. A Down alert that was
delivered but missed (a phone on silent, nobody at the desk) is otherwise
the last word until the target recovers. With a reminder interval set,
BEACON says it again while the target stays down. Reminders are off until
you set `remind_every`:

```toml
[defaults]
remind_every = "4h"

[[target]]
name = "staging"
url  = "https://staging.example.com/"
remind_every = "0s"      # no reminders for this one
```

`[defaults]` sets the reminder interval for every target, and a
`[[target]]` may set its own. `"0s"` on a target switches reminders off for that target.

- **The rule.** A check that is confirmed Down, and whose Down alert was
  delivered, is reminded about each time `remind_every` has passed since
  the last notification about that outage (the Down alert, then each
  reminder), until it recovers. Never for Degraded, never for a heartbeat
  still waiting for its first check-in, and a BEACON fault alert is never
  repeated.
- **Per check, as alerts are.** A target with several checks down at once
  gets one reminder per check per interval, as it gets one first alert per
  check. Five targets down together get five reminders. A certificate
  inside its critical days is Down too, and is reminded about every
  interval until it is renewed. The setting is per target, so `"0s"`
  switches reminders off for every check of that target.
- **On the check's own probe.** A reminder goes out on one of the check's
  probes, so it can be late by up to that metric's interval (30 seconds
  for `uptime`, an hour for `tls`, a day for `domain_expiry`), and a
  `remind_every` shorter than the interval reminds once per probe.
- **Never beside a good probe.** A probe that succeeds sends no reminder,
  even one short of `recovery_threshold`. While BEACON cannot measure a
  check that was confirmed Down, reminders continue, with the last stored
  reason and no samples: you were told it is down and have not been told
  it recovered.
- **`alert_cooldown` is separate.** The cooldown does not hold a reminder
  back, and a reminder does not start a cooldown. A reminder that fails to
  deliver is retried at the `alert_cooldown` pace.
- **Not the retry of an undelivered alarm.** A Down alarm that reached
  nobody is still retried as a `state_change`, as before. Reminders start
  only once that alarm is delivered.
- **Switching it on while targets are down.** Each check whose Down alert
  is older than the interval is reminded about on its next probe.
- **Restarts.** The times are stored, so a restart neither repeats
  reminders nor skips one that fell due while BEACON was stopped.
- **A reminder that cannot be recorded is not sent.** If the database
  cannot be written (a full disk, say), BEACON logs `could not record
  reminder attempt time; reminder not sent` and sends nothing, instead of
  sending the same reminder on every probe. First alerts and recoveries are
  still sent, once each: see "[When the database cannot be
  written](monitoring-beacon.md#when-the-database-cannot-be-written)".

The headline is the Down alert's own, said again with the time so far,
counted from the outage's first failed probe:
`Reminder: shop.example.com is not responding: connection refused (down for 4h)`,
or, from a metric with nothing more specific to say,
`Reminder: shop: uptime is down: connection refused (down for 4h)`.

The webhook payload has `"kind": "reminder"`. It carries the same
`incident` as its Down alert, and no `from` or `to`, because a reminder is
not a change. `reason` is `null` when no reason is stored:

```json
{
  "kind": "reminder",
  "target": "shop",
  "address": "https://shop.example.com/",
  "plugin": "web-vitals",
  "metric": "uptime",
  "reason": "connection refused",
  "at": "2023-11-14T22:13:20+00:00",
  "headline": "Reminder: shop.example.com is not responding: connection refused (down for 4h)",
  "down_since": "2023-11-14T18:13:20+00:00",
  "down_for_secs": 14400,
  "incident": {
    "target_id": "shop",
    "plugin": "web-vitals",
    "metric": "uptime",
    "started_at": "2023-11-14T18:13:20+00:00"
  }
}
```

A webhook receiver that routes on `kind` needs to handle `"reminder"`
before the setting is switched on. One that tells a recovery by
`down_since` or `down_for_secs` being present needs changing too: a
reminder carries both. A receiver that pages on every payload
will page on a reminder, which is its purpose; one that should not can
ignore `"kind": "reminder"`.

The setting is not on the Settings screen or the target form. A save from
either keeps it as written in `beacon.toml`.

The times live in two new `target_state` columns (store schema v11). The
database is upgraded on first start, and an older BEACON then refuses it,
as after every schema change: take a backup before upgrading (see "[Backup
and restore](backup.md)").
