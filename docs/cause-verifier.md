# The cause verifier: why a target went down

When an availability check is confirmed Down, BEACON reads what Proxmox,
systemd and Docker know about the target, puts the incident in a **cause
category**, stores it on the incident, and sends one follow-up after the
first alert. For a clean stop nobody declared, the follow-up asks
"Planned?". It also keeps outages out of what the analysts learn.

The verifier is code reading facts. There is no LLM, and it never acts on
anything: every source it uses is read-only.

## The first alert never waits

The first Down alert goes out exactly when, and with exactly what, it
would without the verifier. The only addition is an `incident` object
(`target_id`, `plugin`, `metric`, `started_at`) that names the incident
the way the answer endpoint does; email shows it as an `Incident:` line,
written as the follow-up's are. The diagnosis runs off the alarm path,
after the Down is recorded: the scheduler hands it an event without
waiting, and drops the event if the diagnosis queue is full. A source that
fails, hangs or panics, and a diagnosis that errors, all end as `unknown`
and are logged as BEACON's own fault, never as an outage of the target.
Silences work as before: a silence holds the alert, and the follow-up
waits until that alert has been delivered.

## Which outages are diagnosed

Only **availability** checks: web `uptime`, network `port` and `ping`, and
host `service`. TLS, DNS, perf, headers, content, domain expiry, CPU,
memory, disk and heartbeats are not diagnosed, and they never open an
analyst exclusion window.

## The categories

| Category | What it means | The follow-up |
|---|---|---|
| `crash` | It died without being asked to: an OOM kill, a container that exited with no stop request, a systemd unit in `failed`, or a guest that is off with no Proxmox task explaining it. | "media crashed: " and the first evidence line. |
| `clean_stop` | Someone asked for it to stop: a Proxmox stop or shutdown task, or a Docker stop or kill request followed by the container's exit. No plan was declared. | "app was stopped cleanly at 23:16 by root@pam. Planned?", with **Planned** and **Not planned** answers. |
| `planned` | A clean stop while a silence **on that target** was already active. A global silence (no target) still holds alerts but declares no plan. | Goes out when the held alert goes out, after the silence ends: "stopped as planned at 23:16; the silence ended at 01:00 and it is still down". |
| `unknown` | Anything else: no scope configured, a source that did not answer, evidence that conflicts, or nothing found. | None, unless other targets went down with it (below). The first alert already said all BEACON knows. |

Times in follow-ups are `HH:MM` UTC, like every other alert time.

Beside the category, an incident lists the **other targets that went down
within 90 seconds of it** ("Also down: worker-01, cache").
That links incidents and says nothing about which caused which. A target's own other checks (a host's `ping` and `port`) never count as "also
down" beside it. Correlated outages are kept beside the category, whatever the
category is: an incident that is `unknown` on its own but went down with other
targets still gets a follow-up, saying "the cause is unknown. Also down: ...".

The link goes both ways. When two targets go down together, the one
diagnosed first cannot see the other yet; when the second is diagnosed,
the first's stored diagnosis gains it, as a later update. If the first
had no follow-up yet (it was `unknown` on its own), it gets one then. If
its follow-up has already gone, nothing more is sent: the incident shows
the other target.

**Only positive evidence makes an incident sound less serious.** A stop
request counts only when it came after the last start of that guest or
container, within 10 minutes before the incident began (or during the
failing probes before the Down was confirmed), and actually stopped the
thing. A `docker kill -s HUP` that reloads a config is not a stop. An exit
code alone is never trusted. A systemd unit that is `inactive` is no
evidence either way: only `failed` counts, as a crash. A clean stop must
come from Proxmox or Docker.

**One stop, one question.** A single stop can open several incidents (a
host's `ping` and `port`, and a web target on the same guest). They are
grouped when they share a cause and either are explained by the same
change event or belong to one target and opened within 90 s of each
other. A group sends one follow-up, and one answer applies to every
incident in it. An incident that joins a group whose follow-up has
already gone sends nothing new.

**Answers.** "Planned" or "Not planned" is recorded on the incident with
who answered and when. "Planned" does not create a silence. An unanswered
clean stop stays "unconfirmed clean stop" and is never asked about again.
In the GUI, each incident shows its cause ("Crash", "Unconfirmed clean
stop", "Clean stop, planned", "Planned", "Cause unknown", or "Checking…"
while the diagnosis runs), with the evidence, the change events and the
answer under **Details**, and the two answer buttons on an unanswered
clean stop. A "Cause unknown" incident whose target had no
`[target.scope]` when it was diagnosed also says "Nothing was checked"
under its label, with a link to the target's edit form, where the scope
is set. The line stays on that incident after the scope is set, because
the evidence is stored with the incident.

## `[target.scope]`: what stands behind a target

BEACON never guesses what runs behind a target. A target with no
`[target.scope]` is monitored exactly as before, and its incidents are
always `unknown`.

| Key | Value | Read through |
|---|---|---|
| `guest` | A Proxmox guest as `"<node>/<ct\|vm>/<vmid>"`, such as `"pve1/ct/101"`. | `[evidence.proxmox]` |
| `node` | A Proxmox hypervisor node name, such as `"pve1"` (host CPU/RAM/disk telemetry only; outage cause verification uses `guest`). Set either `guest` or `node`, never both. | `[evidence.proxmox]` |
| `exporter` | The **name** of the host target whose exporter reports `units` and `containers`. That target needs `[target.settings.host.exporter] url`. | the host plugin's own scrape |
| `units` | systemd units on that host, as the `service` check names them (`"media.service"`). | node_exporter started with `--collector.systemd` |
| `containers` | Docker containers on that host, by name. | the Docker facts script (below) |

The target's edit form sets the same five keys: open **Advanced** and
fill in **What stands behind it** (the two lists are typed separated by
commas). Emptying all five fields removes the table. The form is shown
for a website and a host target.

A saved scope applies from the next outage, with no restart. The check
keeps running, so its progress toward its thresholds is kept: a scope edit
does not restart it. An outage already diagnosed keeps the
verdict it was given.

Unknown keys are refused. Setting both `guest` and `node` is a config error
that names the target. `units` or `containers` without `exporter` is a
config error that names the target. The target is still monitored, with
no scope, and a GUI save of that target is refused until it is fixed. An
`exporter` that names no target, or a target with no exporter URL, is
logged as a warning at start; those units and containers then have no
evidence, and their incidents are `unknown`.

A save from the form or the API is stricter than loading the file. It
also refuses an `exporter` with no `units` and no `containers` (loaded
from a file, such a table reads as if the exporter were not there) and an
`exporter` that names no running target, and it says which under the
field. These apply to whatever scope the save would leave, so a target
whose hand-written scope has any of these mistakes cannot be saved until
the scope is corrected, which the form can now do: fix the field, or
empty all five. A heartbeat target is the exception: it is never
diagnosed and its form has no such group, so these two checks are not
applied to it and a scope it carries is kept as written. Renaming a target updates `exporter` in every scope that
names it. Deleting a target leaves the scopes that name it as written,
since the lists of units and containers cannot be rebuilt; the next save
of such a target is refused until its exporter is changed. A save does
not check that the Proxmox source is configured or that the exporter
target has an exporter URL: such a scope is saved, and each item BEACON
cannot read adds its own line to the incident's evidence.

A `guest` or `node` scope also supplies live `cpu`, `memory` and `disk_space`
telemetry for that target when no `[target.settings.host.exporter] url` is
set (see "[Host resources](host.md#zero-agent-proxmox-hosts--guests)").
`node_exporter` always takes precedence when configured. Note that `node`
supplies host telemetry only and does not verify outage causes (an outage on a
`node`-only target stays `unknown` unless `units`/`containers` are also
configured via an exporter).

### Example: a container shut down from Proxmox (the app)

The app runs in CT 101 on `pve1`. A Proxmox shutdown of the guest is
recorded as a task with its user and time, which is all the verifier needs:

```toml
[[target]]
name = "app"
url  = "https://app.example.com/"

[target.scope]
guest = "pve1/ct/101"
```

Shut down from the Proxmox GUI by `root@pam` at 23:16, this incident
comes out `clean_stop`: "app was stopped cleanly at 23:16 by root@pam.
Planned?". It works for a Down BEACON never saw begin as well (a guest
already off when BEACON started), because Proxmox keeps the task history
back to the guest's last start.

### Example: a Docker app inside a guest (media)

Media runs as the Docker container `media`, started by the systemd
unit `media.service`, inside CT 102. Proxmox sees nothing inside the
guest, so a deploy (`systemctl stop`) or a segfault is only visible
through the guest's own node_exporter. Give the guest a host target with
its exporter, then scope the web target to all three:

```toml
[[target]]
name = "media-ct"
host = "media.example.com"

[target.settings.host.exporter]
url = "http://media.example.com:9100/metrics"

[[target]]
name = "media"
url  = "https://media.example.com:8971/"

[target.scope]
guest      = "pve1/ct/102"
exporter   = "media-ct"
units      = ["media.service"]
containers = ["media"]
```

- The container exiting 139 after a segfault, with no stop request:
  `crash`, with the evidence line "docker: container media-ct/media
  exited 139 at 2026-11-02 07:12:51 UTC, no stop requested".
- A deploy that runs `docker compose down` or `docker stop`: `clean_stop`.
- `systemctl stop media.service` with nothing from Docker or Proxmox:
  `unknown`, since `inactive` does not say who asked.
- An OOM kill: `crash`, whatever else holds.

## The Proxmox source

The source reads guest task history and status through a **read-only**
API token. It makes GET requests only.

### The token (on pve1, by the operator)

Run on pve1 as root:

```sh
pveum user add beacon@pve
pveum user token add beacon@pve diag --privsep 0
pveum acl modify / --users beacon@pve --roles PVEAuditor
```

`pveum user token add` prints the secret once. The token BEACON takes is
`beacon@pve!diag=<secret>`. `PVEAuditor` can read tasks and guest status
and change nothing.

### Where Proxmox is, and the token

Copy pve1's root CA to BEACON's config folder, so BEACON trusts the
certificate Proxmox serves without trusting anything else (if you started with
the Quick Start's named `beacon-config` volume, see
"[Migrating from the `beacon-config` volume to `./config`](../README.md#migrating-from-the-beacon-config-volume-to-config)"
first):

```sh
scp root@pve1:/etc/pve/pve-root-ca.pem ./config/pve-root-ca.pem
sudo chown 65532:65532 ./config/pve-root-ca.pem
```

Then, in `beacon.toml`:

```toml
[evidence.proxmox]
url     = "https://pve1.example.com:8006"
ca_file = "/etc/beacon/pve-root-ca.pem"   # the path inside the container
# timeout = "4s"                          # the default; keep it under the 5 s diagnosis deadline
```

The URL's host must be a name or address the certificate names (on pve1,
`openssl x509 -in /etc/pve/local/pve-ssl.pem -noout -ext subjectAltName`
lists them). When `ca_file` is set it is the only CA trusted. There is no
option to skip certificate checks.

Put the token in BEACON's environment as `BEACON_PROXMOX_TOKEN`, like
`BEACON_API_TOKEN`: `-e BEACON_PROXMOX_TOKEN=...` for `docker run`, or an
`environment:` or `env_file:` entry in `docker-compose.yml`. **Never put
it in `beacon.toml`.** BEACON never logs it, prints it, stores it or sends
it. After adding `[evidence.proxmox]` and `BEACON_PROXMOX_TOKEN`, restart the
container (`docker compose up -d`) so BEACON picks up the new environment
variable and CA file.

Both halves are needed. With only `[evidence.proxmox]`, only the token, a
token not shaped `user@realm!tokenid=secret`, or a `ca_file` that cannot
be read, BEACON logs a warning at start and runs without Proxmox
evidence. A refused or broken answer from Proxmox (401, 403, malformed
JSON, a TLS failure) is missing evidence for that diagnosis, logged as
BEACON's own problem. It is never an outage of the target, and never a
`crash`.

## The Docker facts script

BEACON never gets the Docker socket, which would give it full control of
the host. Instead `contrib/docker-facts/beacon-docker-facts.py` runs on
each Docker host as root from a systemd timer every 30 s. It runs only
`docker events` and `docker inspect`, writes one file,
`beacon_docker_facts.prom`, into node_exporter's textfile directory, and
opens no port. BEACON reads that file through the scrape it already makes
of the host target. It needs Python 3.9 or later and nothing outside the
standard library.

To install it on a Docker host:

1. Create the textfile collector directory and point node_exporter at it:

   ```sh
   sudo mkdir -p /var/lib/node_exporter/textfile_collector
   ```

   Start node_exporter with
   `--collector.textfile.directory=/var/lib/node_exporter/textfile_collector`
   (add `--collector.systemd` too if the scope names `units`).
   On Debian and Ubuntu, the `prometheus-node-exporter` package already
   enables `--collector.textfile.directory=/var/lib/prometheus/node-exporter`
   by default — you can point `TEXTFILE_DIR` there instead of creating a new
   directory.
2. Download `beacon-docker-facts.py`, `beacon-docker-facts.service`, and
   `beacon-docker-facts.timer` from [`contrib/docker-facts/`](../contrib/docker-facts/)
   in this repository, then install them:

   ```sh
   sudo install -m 0755 beacon-docker-facts.py /usr/local/bin/
   sudo install -m 0644 beacon-docker-facts.service beacon-docker-facts.timer /etc/systemd/system/
   ```

3. Name the folder and the containers in `/etc/default/beacon-docker-facts`:

   ```sh
   TEXTFILE_DIR=/var/lib/node_exporter/textfile_collector
   CONTAINERS=--container media
   ```

4. Start the timer:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now beacon-docker-facts.timer
   ```

5. Check `cat /var/lib/node_exporter/textfile_collector/beacon_docker_facts.prom`.

`contrib/docker-facts/README.md` lists every series the script writes and
how it handles dockerd's 256-event history, removed containers and lost
state. A missing series, or facts written before the incident began, is
missing evidence, so the cause is `unknown`, never "nothing happened".
Because the systemd timer runs every 30 s (~32 s including the script's
2 s event read), a fast probe interval can confirm Down before the next
facts write. When BEACON sees Docker facts older than the incident's start,
it keeps the initial Down alert immediate and schedules one bounded delayed
re-check (~35 s later) before finalizing `unknown`.

## Follow-ups: `follow_ups = true`, per notifier

Each notifier sends follow-ups only when its own switch is on. The switch
is off by default:

```toml
[[notifier.webhook]]
url        = "https://hooks.example.com/beacon"
follow_ups = true

[notifier.email]
# ...
follow_ups = true
```

Webhook follow-ups can also be toggled from **Settings → Cause Verifier
follow-ups** in the web dashboard, or through `PUT /api/settings`
(`"webhook_follow_ups": true`), without hand-editing `beacon.toml` or leaving
the named `beacon-config` volume. Omitting `webhook_follow_ups` on a settings
save keeps the configured value as written; email's `follow_ups` is set in
`beacon.toml` and preserved across settings saves.

A follow-up reaches only the notifiers that accepted that incident's Down
alert, are still configured, and have the switch on. It never arrives
before its alert. It goes out once per group, even across restarts, and
a send that fails is logged and not retried: the incident still shows the
diagnosis. Nothing is sent for `unknown`, unless other targets went down
with it. If the target has recovered by
then, the follow-up still goes and says so.

The webhook's follow-up has `"kind": "follow_up"`, a `headline`, the
`incident` and every `incidents` of the group, `cause`, `evidence`,
`also_down`, `recovered`, and for a clean stop `answers`: the answer
endpoint's path and the two choices with their labels. It carries no
`reason` or `at`, and never a credential. Email sends the same headline
in its subject ("[BEACON] Follow-up media: ..."), with the evidence in
the body.

Reminders ([docs/alerting.md](alerting.md#reminders-while-still-down), "Reminders while still down") are sent per check by the
scheduler and know nothing of groups. A group still gets its one
follow-up, each check in it gets its own reminders, and every reminder
carries the same `incident` object as its Down alert, so a receiver can
match them.

**Why `follow_ups` is off by default.** A webhook receiver that treats an
unknown `kind` as a new alert would replace the Down notification with the
follow-up. Keep `follow_ups` off on such a receiver until it handles
`follow_up`. A reminder is a new `kind` too (`"reminder"`), so that receiver
will show a reminder in place of the Down notification, which is what a
reminder is for; nothing is sent until `remind_every` is set.

### Answering

```
POST /api/incidents/answer
Authorization: Bearer <BEACON_API_TOKEN>
Content-Type: application/json

{"target_id": "app", "plugin": "web-vitals", "metric": "uptime",
 "started_at": "2026-11-01T23:16:40Z", "answer": "planned",
 "answered_by": "ops, mobile"}
```

The incident fields are the alert's `incident` object, copied. `answer`
is `planned` or `not_planned`. `answered_by` is 1 to 64 characters,
stored as given: BEACON has one shared token and cannot tell callers
apart. The answer applies to the incident's whole group and replaces an
earlier one. It returns 200 with the incident's cause as it now stands,
400 for a bad time, answer or `answered_by`, 404 when the incident has no
diagnosis, and 409 when its cause is not `clean_stop`. `GET
/api/incidents` shows each incident's `cause`: the category, `pending`,
the `evidence` lines, the `changes` behind it, `also_down` and the
`answer`.

## Outages are kept out of learning

The analysts no longer learn from outages. Per target, a window opens at
the first failing probe of any availability check, whether or not the
failure is ever confirmed. It closes 25 minutes after every availability
check of that target is back to Up or Degraded. Every probe of that
target inside the window, on any metric, is kept from the analysts: they
neither learn from it nor raise signals on it. This depends only on probe
outcomes, never on the cause.

The 25 minutes are the measured maximum plus a margin: `beacon replay
--recoveries` (below) measured from real recovery logs (81 recoveries:
median 1 s, maximum 1171 s). The number lives in `crates/core/src/exclusion.rs`
with those figures, and changes only with a new measurement.

### `beacon replay`

Replay applies the same window, so its false-positive numbers are
comparable with what the daemon does live. Two flags are new:

- `--no-exclusion` replays every probe, outages included, as before. Run
  replay with and without it on the same database to see what the
  exclusion changed.
- `--recoveries` ends the report with how long the availability metrics'
  samples took to come back to normal after each recovery: "12
  recoveries: back to normal after median 60 s, maximum 240 s; 1 never
  measured". Normal is the 90th percentile of the sample's learned values
  before the outage, and back means three good probes in a row at or
  below it. This is what the settling period
  is measured from.

Each analyst's line is followed by "episodes by cause: clean_stop 1,
crash 1, uncategorised 3": every episode counted by the cause of the
nearest diagnosed incident of its target. History from before the
verifier has no diagnosis and stays `uncategorised`. Replay never infers a
cause.

Replay reads only databases at the current schema version (12). Measure a
copy of a live database migrated by this build, never the live file.
