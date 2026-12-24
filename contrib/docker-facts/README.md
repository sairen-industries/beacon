# beacon-docker-facts

When a container BEACON watches goes down, BEACON's cause verifier asks
two questions: did someone ask for this, and how did it end? Docker knows
both answers, but only through its socket, and that socket gives full
control of the host. So BEACON never gets it. This script runs on each
Docker host instead, as root, from a systemd timer every 30 s. It writes
what Docker knows into one file in node_exporter's textfile directory, and
BEACON reads that file through the scrape it already makes of the host.

The script runs two read-only Docker commands, `docker events` (not
filtered, so it can tell when dockerd's history was full) and `docker
inspect`, and nothing else. It opens no port. It needs Python 3.9
or later and nothing outside the standard library.

## What it writes

The file is `beacon_docker_facts.prom`. Times are whole epoch seconds,
and `name` is the container name without its leading `/`.

| Series | Meaning |
|---|---|
| `beacon_docker_facts_written_seconds` | When the script last wrote the file. BEACON treats facts written before an incident began as missing. |
| `beacon_docker_container_running{name}` | 1 if the container is running, else 0. |
| `beacon_docker_container_started_seconds{name}` | When it last started (`State.StartedAt`). |
| `beacon_docker_container_finished_seconds{name}` | When it last exited (`State.FinishedAt`). Not written for a container that has never exited. |
| `beacon_docker_container_exit_code{name}` | Its last exit code. |
| `beacon_docker_container_oom_killed{name}` | 1 if its last exit was an out-of-memory kill. |
| `beacon_docker_container_exit_seen{name}` | 1 if it has exited since its last start and the script read that exit's `die` event, else 0. Without the `die` (dockerd restarted and lost its event history, the history wrapped between runs, or the state file was lost), having no request says nothing, so BEACON reads a stopped container with 0 here as missing evidence. It is 0 too when the script read a `stop` but not the kill that began it, or when dockerd's event history was full within the hour before the exit (see below). |
| `beacon_docker_stop_requested_seconds{name,signal}` | The stop and kill requests made through the Docker API since its last start and not after its exit: the latest of each signal. `signal` is the kill's signal as Docker reports it (`15`), or empty for a stop. Not written when there was none. |

How a request is chosen:

- Docker logs `docker stop` as a kill with the container's stop signal
  (and a second kill with signal 9 if the container outlives the
  timeout), then a `stop` event and the `die`. Docker 29 logs the `stop`
  50-70 ms after the exit (`State.FinishedAt`), and older Docker after
  the `die`. A request logged after the exit stopped nothing, so a
  request later than `FinishedAt` is not written. The two are compared
  in nanoseconds, before either is rounded to whole seconds, so a stop
  that falls in the second after the exit is never written as coming
  first. One exception: a `kill` stamped within 2 s after the exit is
  the request that caused it (`docker kill` with SIGKILL ends the
  process before Docker stamps the event, by under a millisecond either
  way), and is written at the exit's time. The kill that began the stop is a request, and the `stop` is
  written at that kill's time, so it comes before the exit. The kill
  carries the container's own stop signal (`Config.StopSignal`: SIGWINCH
  for the official `httpd` image, SIGRTMIN+3 for systemd images), which
  BEACON does not count as stopping anything; the `stop` says it was a
  stop. The stop's kill is the latest kill with that signal before the
  `stop`, or else the kill with signal 9 Docker sends when the timeout
  runs out. The script keeps each container's stop signal from `docker
  inspect`, so a compose down is matched the same way.
- A request at or before the container's last start explains nothing
  about the current run, so it is forgotten. That holds even when the
  start event was missed, because `docker inspect` still reports
  `StartedAt`. A missed start never loses the request that follows it:
  a kill read while the script still holds an earlier run's `die` is
  kept, and only the exit time decides whether it is written.
- `docker compose down` and `docker rm` remove the container, so `docker
  inspect` no longer finds it. The script then writes the container's
  last run from what it kept: the start it saw, the `die` as the finish
  time, and the `die` event's exit code. A compose down therefore still
  reads as a clean stop. If the script did not see both the start and the
  `die`, it writes nothing for the container, and BEACON reports missing
  evidence. "No such container" never fails the run.
- dockerd keeps only its last 256 events in memory, for every container
  on the host together, and `docker events --since` reads only those. On
  a busy host, or with the timer stopped for a while, the history can
  lose the kill that began a `docker stop` and still hold the `stop` and
  the `die`, which come up to the stop timeout later. Docker logs a `stop`
  only after it has sent that stop's kill, so a `stop` with no kill
  before it since the last start shows the kill was lost. The `stop` is
  logged after the exit and is not written, so the request is not known:
  the script writes `exit_seen` 0, and BEACON reports missing evidence
  rather than a crash. Only a kill with the container's stop signal, or
  9, is a stop's kill: a HUP sent earlier to reload a config is not.
- The history can also lose the kill and the `stop` together and keep
  only the `die`. So the script reads `docker events` unfiltered, every
  kind of event, and when a read returns 256 or more it notes that the
  events before the oldest one may be lost. An exit after such a loss,
  since the container's last start and within an hour of it, is written
  with `exit_seen` 0, unless the kill that began its `stop` was read after
  the loss. A request more than an hour before an exit is not one the
  script answers for (BEACON's evidence window is 10 minutes by default).
  dockerd leaves out of a read any kept event newer than its `--until`,
  without stopping there, so a read ending at the run's start would come
  back short of 256 from a full history whenever an event landed just
  after that start. Each read therefore ends 2 s after the run's start:
  dockerd returns all it holds when the read begins and streams the rest
  until then, so a run takes about 2 s. That stream ends on dockerd's
  clock, and dockerd skips an event a reader does not take within 100 ms,
  so an event logged just before the end can miss the read. The next
  read therefore starts at this run's start, not at the end of its read:
  those 2 s are read again from the kept events, where a loss shows as a
  full history. An event read twice changes nothing, except that a
  `die` read again takes any loss noted since. Events streamed in
  those 2 s, or read again, can make a read that lost nothing count 256;
  the exit is then written as not seen, never as a crash.
- A kill that does not stop a container, such as `docker kill -s HUP` to
  reload its config, is still written with its signal. BEACON's rules
  decide that it stopped nothing.

BEACON reads these series only for the containers a target names in its
`[target.scope]`. A missing series becomes missing evidence, and the
cause is then `unknown`. It is never read as "nothing happened".

## Install

On the Docker host:

1. Create the textfile directory and turn on node_exporter's textfile
   collector, if it is not on already:

   ```sh
   sudo mkdir -p /var/lib/node_exporter/textfile_collector
   ```

   Start node_exporter with
   `--collector.textfile.directory=/var/lib/node_exporter/textfile_collector`.
   On Debian and Ubuntu, the `prometheus-node-exporter` package already
   enables `--collector.textfile.directory=/var/lib/prometheus/node-exporter`
   by default — you can set `TEXTFILE_DIR=/var/lib/prometheus/node-exporter`
   below instead.
2. Copy the script and the units into place:

   ```sh
   sudo install -m 0755 beacon-docker-facts.py /usr/local/bin/
   sudo install -m 0644 beacon-docker-facts.service beacon-docker-facts.timer /etc/systemd/system/
   ```

3. Name the textfile directory and the containers in
   `/etc/default/beacon-docker-facts`:

   ```sh
   TEXTFILE_DIR=/var/lib/node_exporter/textfile_collector
   CONTAINERS=--container media --container app02
   ```

   The script reports only the containers named here. Listing every
   container would need `docker ps`, which the script does not run.

4. Start the timer:

   ```sh
   sudo systemctl daemon-reload
   sudo systemctl enable --now beacon-docker-facts.timer
   ```

5. Check the output:

   ```sh
   systemctl status beacon-docker-facts.service
   cat /var/lib/node_exporter/textfile_collector/beacon_docker_facts.prom
   ```

The script keeps its bookkeeping in
`/var/lib/beacon-docker-facts/state.json`: where its last `docker events`
read ended, when the latest loss of event history ended, and each
container's last start, requests, stop signal, exit, exit code and OOM
kill. If that file is lost, the next run reads the last hour of events
again, and a container that exited before that hour is reported with
`exit_seen` 0. If Docker cannot be
read, the run fails and leaves the old file in place. Its old write time
tells BEACON that those facts are stale.

Because the timer runs every 30 s (~32 s including the 2 s event read), a
fast probe interval can confirm Down before the timer writes fresh facts.
When BEACON sees container facts older than `started_at`, it schedules one
bounded delayed re-check (~35 s later, off the alarm path) so the next timer
tick can land before the diagnosis settles as `unknown`.

## Test

From the repository root:

```sh
python3 -I -m unittest discover -s contrib/docker-facts -p 'test_*.py'
```

The tests run the script's `--replay DIR` mode. That mode reads
`DIR/inspect.json` (what `docker inspect` prints) and `DIR/events.jsonl`
(what `docker events --format '{{json .}}'` prints) instead of calling
Docker. `cargo test -p beacon-plugin-host` runs these tests too, and it
also reads the script's output back through BEACON
(`crates/plugin-host/tests/the_docker_facts_script_feeds_host_evidence.rs`).
