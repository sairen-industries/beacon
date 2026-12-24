# Intelligence (advisory)

Analysts read a target's samples and raise *signals* when something looks
unusual. They are advisory only: a signal never changes a target's state,
never counts toward an outage or a recovery, and never sends an alert. An
immature or misbehaving model must never be able to tell you a site is down,
or that it is fine.

## Built-in analysts

`web-vitals` ships one analyst, and each target gets its own instance:

- **`baseline`** flags a latency (`uptime`'s `latency_ms`) above the 90th
  percentile of that target's own recent history. It is ready after 50
  samples. It stays quiet unless the jump is real both ways: at least
  50 ms above that 90th percentile *and* at least 50% above it. So a fast
  site's 1 ms wobble (7 ms over 6 ms) and a slow site's few percent
  (260 ms over 200 ms) raise nothing, while 400 ms over 120 ms does. The
  two floors are fixed (`MIN_JUMP_MS` and `MIN_JUMP_PCT`), not settings.
  A signal also needs two samples in a row over both floors
  (`PERSIST_SAMPLES`, fixed as well). So one slow response among fast ones
  raises nothing, and a slowdown is first reported at its second sample,
  30 s later at the default interval.

Signals raised before these rules stay listed until `[store] retention`
prunes them (90 days by default). Nothing removes them sooner.

## Episodes

An analyst that notices one unusual hour says so on every probe of that
hour. Repeats from the same analyst about the same target extend one entry,
an *episode*, until the analyst has been quiet for 15 minutes; the next
signal after that opens a new one. An episode records when it began, when
its latest signal came, how many signals it holds, the worst severity seen
and the latest signal's words. The target page and the home page's signals
section list episodes, not raw signals.

A single unusual sample opens no episode. An analyst speaks from the second
sample of a run, so that is where an episode begins: a slowdown of three
probes is one episode of two signals, starting at the second probe.

## Learning status

An empty signals list looks the same whether an analyst is learning,
broken or simply has nothing to say. The target page shows one status line
per analyst, under the **Details** disclosure at the end of its signals
card, and `GET /api/targets/{name}/analysts` returns the same, sorted by
plugin then analyst:

```json
[
  { "plugin": "web-vitals", "analyst": "baseline", "status": { "state": "learning", "seen": 12, "needed": 50 } }
]
```

| `state` | Meaning |
|---|---|
| `learning` | Still warming up: it has learned from `seen` of the `needed` samples and says nothing until it has them all. |
| `ready` | Warmed up and observing. An empty signals list now means nothing unusual. |
| `not_applicable` | The target's metrics do not emit every input it needs, listed in `missing` (for `baseline` on a host or heartbeat target, `["latency_ms"]`; the dashboard names each by its sample's label where one of the target's metrics declares it). It does not run for this target. Editing a target so that an input disappears drops the analyst and shows this. |
| `disabled` | A call to it panicked or hung, so it no longer runs for this target; `reason` says which. Monitoring and alerting are unaffected. |

A target that is not configured is a `404`, not an empty list.

## Checkpoints

A model that needs hundreds of samples to warm up would otherwise go silent
for hours after every restart. So each analyst's learned state for each
target is saved to the `analyst_state` table every 10 minutes, when an edit
removes the analyst or the target, and on graceful shutdown (bounded to 5
seconds, so shutdown cannot hang). On start it is restored before the
analyst sees its first sample, so the status line shows its saved progress
rather than starting over. A crash loses at most 10 minutes of learning.
Checkpoints older than `[store] retention` are pruned with the rest, so a
removed target's state ages out.

A checkpoint the analyst cannot use (written by an incompatible build, or
unreadable) is logged as a warning and the analyst starts fresh; it never
blocks a target from starting. `beacon-core` supports checkpointing for
stateful custom or plugin analysts; the built-in `baseline` does not save
checkpoints and relearns its 50 samples after a restart.

## `beacon replay`

`beacon replay` measures analysts against recorded history before you trust
them. It feeds each target's stored probes, in recorded order, through fresh
analysts built exactly as the daemon builds them (no checkpoint is
restored), and folds their signals into episodes the same way the daemon
does.

Replay runs the analysts themselves, so the floors above (a real slowdown,
twice in a row) apply exactly as in the daemon, and the episodes it reports
are the ones the dashboard would list.

```bash
docker exec <container> /usr/local/bin/beacon replay --db /var/lib/beacon/beacon.db
```

- `--db <path>` -- the BEACON database. Required.
- `--target <name>` -- only this target.
- `--analyst <id>` -- only analysts with this id, such as `baseline`.
- `--inject latency-step` -- also run a second pass in which latency
  triples for 30 minutes (`baseline` observes `latency_ms`).
- `--inject ttfb-drift` -- also run a second pass in which TTFB ramps to
  double over an hour, then holds for 30 minutes.
- `--no-exclusion` -- replay every probe, outages included. By default
  replay keeps outages out of learning as the daemon does
  ([docs/cause-verifier.md](cause-verifier.md)).
- `--recoveries` -- end the report with how long the availability checks'
  samples took to come back to normal after each recovery.
- `--json` -- print the report as JSON instead of text.

**It only reads the database.** The file is opened read-only and never
migrated, so it is safe to point at the database a running BEACON has open.
A database of another schema version, an unknown target or an unknown
analyst is an error, with the message on stderr and a non-zero exit.

The text report names the database's schema version, then has one block
per target and one line per analyst:

```
database schema version 4
== shop ==
web-vitals/baseline: 5210 samples from 2026-09-22 00:00:12 UTC to 2026-09-24 16:43:50 UTC, warm-up ended 2026-09-23 12:41:07 UTC, 3 episodes (1.10 episodes/day), 2 explained, 1 false-positive candidate(s)
    2026-09-24 03:12:40 UTC – 2026-09-24 03:20:10 UTC ×4 latency 152ms is above the 90th percentile of recent history (3ms)
  injected 5 faults: 4 detected (80%), median delay 95 s
```

- **samples** -- how many aligned sample vectors the analyst observed, and
  the span from the first to the last.
- **warm-up ended** -- when it first reported `ready`, or "still warming
  up" if it never did in the history available.
- **episodes** and **episodes/day** -- how often it spoke over the span of
  the history.
- **explained** -- episodes with a `down` or `degraded` probe of the same
  target, on any metric, within 30 minutes either side. BEACON stores no
  verdict history, so a stored probe outcome is the closest evidence of a
  real incident. `unmeasured` and `skipped` probes never explain anything.
- **false-positive candidates** -- the unexplained episodes, each listed
  below the line with its span, signal count and latest summary, and any
  latest detail beneath it. These are what to read before trusting the
  analyst.
- **injected faults** (with `--inject`) -- five synthetic faults spaced
  evenly through the history after warm-up. A fault is detected when an
  episode overlaps it with a signal while it lasts: one that opens during
  the fault, or one already open that the fault's signals keep open. The
  delay runs from the fault's start to the first such signal. With no warm-up in the history, no fault is
  injected and the line is omitted.
  A fault that stays under the floors is not detected: tripling a 3 ms
  latency is a 6 ms change, which no analyst shows.

A target whose recorded metrics lack an analyst's input shows that analyst
as `not applicable: needs ...`.
