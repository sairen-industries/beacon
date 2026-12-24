#!/usr/bin/env python3
"""beacon-docker-facts: what Docker knows about how a container ended, as
node_exporter textfile metrics for BEACON's cause verifier.

Rationale: when a container goes down, BEACON asks "did someone ask for
this?" and "how did it end?". Docker answers both, but only through its
socket, and the socket gives full control of the host. So this script
holds the socket on its own host, run as root by a systemd timer, and
BEACON reads only what it writes: one .prom file in node_exporter's
textfile directory, scraped with the host's other metrics. It runs two
read-only Docker commands, `docker events` and `docker inspect`, and
nothing else. It opens no port.

For each container named with --container it writes whether it is
running, when it last started and finished, its exit code, whether it was
OOM-killed, whether its exit was seen in `docker events` (without that,
no request is no evidence; a stop whose kill was not read, or an exit
within an hour after events were lost, counts as not seen), and the stop
and kill requests made through the Docker API
since its last start: the latest of each signal, and empty for a stop.
Docker logs `docker stop` as a kill with the stop signal (and a second
with signal 9 when the timeout runs out), then a stop event and a die.
Docker 29 logs the stop 50-70 ms after State.FinishedAt, and older Docker
after the die. A request logged after the exit stopped nothing, so a
request later than FinishedAt (compared in nanoseconds, before either is
rounded to whole seconds) is not written, except a kill stamped within
KILL_LAG of the exit: SIGKILL ends the process before Docker stamps the
event, so that kill is the request, written at the exit's time. The kill
that came first is a
request, and the stop is written at that kill's time: the kill carries
the container's own stop signal (SIGWINCH for httpd), which BEACON need
not count as stopping anything, and the stop says it was one. A request
at or before the container's last start explains
nothing about the current run and is forgotten, whether the start was
seen as an event or only in `docker inspect`.

`docker compose down` and `docker rm` remove the container, and `docker
inspect` then says "No such container". That fails no run: the removed
container's last run is written from what the script kept, the start it
saw and the die (its time and exitCode), so a compose down still reads as
a clean stop. If the script never saw both, nothing is written for it.

dockerd keeps only its last 256 events, of every kind and every container
on the host, so `docker events` is read unfiltered: a read of 256 or more
may have lost the events before its oldest, and an exit after such a loss,
within an hour of it and since the container's last start, is written as
not seen, unless the kill that began its stop was read after the loss.

Between runs it keeps, in --state (default
/var/lib/beacon-docker-facts/state.json), where the last `docker events`
read ended, when the latest loss of event history ended, and each
container's last start, requests, stop signal, exit, exit code, OOM kill
and the loss before its exit, in nanoseconds. The .prom file and the
state are each written to a temp file and renamed into place, so
node_exporter never reads a half-written file.

--replay DIR reads DIR/inspect.json and DIR/events.jsonl instead of
calling Docker, for tests. Python 3.9 or later, standard library only.
"""

import argparse
import calendar
import json
import os
import re
import subprocess
import sys
import tempfile
import time

STATE_PATH = "/var/lib/beacon-docker-facts/state.json"
PROM_NAME = "beacon_docker_facts.prom"

# How far back the first run reads `docker events`. Docker keeps only its
# last 256 events in memory, and a request older than the container's last
# start is forgotten anyway.
FIRST_LOOKBACK = 3600

# How many events dockerd keeps in memory, of every kind and every
# container on the host together (moby's eventsLimit). A `docker events`
# read that returns this many may have lost the ones before them.
EVENTS_KEPT = 256

# How far past the run's now `docker events` reads, in seconds. dockerd
# skips (does not stop at) kept events newer than --until, so a read
# ending at now would leave out any event logged between now and the read,
# and a full history would come back short of EVENTS_KEPT. Ending the read
# this far ahead covers every event dockerd holds when the read starts (it
# starts within a second of now) and streams the newer ones until then.
# The stream ends on dockerd's clock, and dockerd skips an event a reader
# does not take within 100 ms, so an event stamped just before --until can
# miss the read. The next read therefore starts at this run's now, not at
# --until: the streamed seconds are read again from dockerd's kept events,
# where a loss shows as a full history (note_loss). An event read twice
# folds to the same state, except that a die read again takes any loss
# noted since, which can only write its exit as unseen.
READ_AHEAD = 2

# How long one Docker command may take before the run gives up.
DOCKER_TIMEOUT = 20

RFC3339 = re.compile(
    r"^(\d{4})-(\d\d)-(\d\d)T(\d\d):(\d\d):(\d\d)(?:\.(\d+))?(Z|[+-]\d\d:\d\d)$")

NS = 1000000000

# How long before an exit a request can have caused it, as far as the
# script answers for, in nanoseconds. A lost request older than this
# explains nothing: it is as far back as the first run reads, and well
# past BEACON's default 10 min evidence window.
REQUEST_REACH = FIRST_LOOKBACK * NS

# How long after State.FinishedAt a kill event can be stamped and still be
# the request that caused the exit, in nanoseconds. `docker kill` (SIGKILL)
# ends the process at once, and Docker stamps the kill event after sending
# the signal, so the two fall either side of each other by well under a
# millisecond (seen 0.7 ms before and a hair after on Docker 26.1). Such a
# kill is written at the exit's time. A stop event is never a kill, and a
# kill logged seconds after the exit stopped nothing.
KILL_LAG = 2 * NS

# What `docker inspect` says on stderr for a name it does not know, such as
# a container `docker compose down` or `docker rm` removed.
NO_SUCH = re.compile(r"No such (container|object)")
STATE_VERSION = 2

# Linux's signal numbers, as `docker events` reports a kill's signal, by
# the names a container's Config.StopSignal may use. The script runs on
# the Docker host, but its tests may not run on Linux, so Python's own
# `signal` module (which numbers USR1 30 on macOS) is not used.
LINUX_SIGNALS = {
    "HUP": 1, "INT": 2, "QUIT": 3, "ILL": 4, "TRAP": 5, "ABRT": 6, "IOT": 6,
    "BUS": 7, "FPE": 8, "KILL": 9, "USR1": 10, "SEGV": 11, "USR2": 12,
    "PIPE": 13, "ALRM": 14, "TERM": 15, "STKFLT": 16, "CHLD": 17, "CLD": 17,
    "CONT": 18, "STOP": 19, "TSTP": 20, "TTIN": 21, "TTOU": 22, "URG": 23,
    "XCPU": 24, "XFSZ": 25, "VTALRM": 26, "PROF": 27, "WINCH": 28, "IO": 29,
    "POLL": 29, "PWR": 30, "SYS": 31, "RTMIN": 34, "RTMAX": 64,
}
REALTIME = re.compile(r"^(RTMIN|RTMAX)([+-])(\d+)$")

# Docker's stop signal when a container sets none.
DEFAULT_STOP_SIGNAL = "15"


class Failed(Exception):
    """A Docker command or a replay file could not be read."""


def parse_args(argv):
    p = argparse.ArgumentParser(
        prog="beacon-docker-facts",
        description="Write Docker container facts for BEACON as textfile metrics.")
    p.add_argument("--textfile-dir", required=True,
                   help="node_exporter's --collector.textfile.directory")
    p.add_argument("--container", action="append", required=True, metavar="NAME",
                   help="a container to report, by name (repeat for more)")
    p.add_argument("--state", default=None,
                   help="bookkeeping file (default %s; none with --replay)" % STATE_PATH)
    p.add_argument("--replay", metavar="DIR",
                   help="read DIR/inspect.json and DIR/events.jsonl instead of Docker")
    p.add_argument("--now", type=int, default=None,
                   help="the current time in epoch seconds (for tests)")
    return p.parse_args(argv)


def epoch_nanos(text):
    """Docker's RFC 3339 time (2026-11-03T06:00:00.412345678Z) as epoch
    nanoseconds, or None for Docker's zero time (0001-01-01) or anything
    else."""
    if not isinstance(text, str):
        return None
    m = RFC3339.match(text)
    if not m:
        return None
    year, month, day, hour, minute, second = (int(g) for g in m.groups()[:6])
    if year < 1970:
        return None
    t = calendar.timegm((year, month, day, hour, minute, second, 0, 0, 0))
    zone = m.group(8)
    if zone != "Z":
        sign = 1 if zone[0] == "+" else -1
        t -= sign * (int(zone[1:3]) * 3600 + int(zone[4:6]) * 60)
    fraction = int(((m.group(7) or "") + "000000000")[:9])
    return t * NS + fraction


def signal_number(text):
    """A container's Config.StopSignal (SIGWINCH, WINCH, 28, SIGRTMIN+3) as
    the number `docker events` gives a kill's signal ("28"). Docker's own
    signal, 15, when none is set. A name Linux does not know is kept as it
    is, so no kill's signal matches it."""
    if not isinstance(text, str) or not text.strip():
        return DEFAULT_STOP_SIGNAL
    name = text.strip().upper()
    if name.isdigit():
        return str(int(name))
    if name.startswith("SIG"):
        name = name[3:]
    if name in LINUX_SIGNALS:
        return str(LINUX_SIGNALS[name])
    m = REALTIME.match(name)
    if m:
        base = LINUX_SIGNALS[m.group(1)]
        offset = int(m.group(3)) * (1 if m.group(2) == "+" else -1)
        if LINUX_SIGNALS["RTMIN"] <= base + offset <= LINUX_SIGNALS["RTMAX"]:
            return str(base + offset)
    return text.strip()


def seconds(nanos):
    """Epoch nanoseconds as whole epoch seconds, as the .prom file has them."""
    return nanos // NS


def run_docker(args):
    """`docker <args>`'s stdout, exit status and stderr. Only `events` and
    `inspect` are ever run."""
    if args[0] not in ("events", "inspect"):
        raise Failed("refusing to run docker %s" % args[0])
    try:
        done = subprocess.run(["docker"] + args, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, timeout=DOCKER_TIMEOUT,
                              check=False)
    except (OSError, subprocess.TimeoutExpired) as e:
        raise Failed("docker %s: %s" % (args[0], e))
    return (done.stdout.decode("utf-8", "replace"), done.returncode,
            done.stderr.decode("utf-8", "replace").strip())


def parse_events(text):
    events = []
    for n, line in enumerate(text.splitlines(), 1):
        line = line.strip()
        if not line:
            continue
        try:
            events.append(json.loads(line))
        except ValueError as e:
            raise Failed("event line %d is not JSON: %s" % (n, e))
    return events


def docker_events(since, until):
    # Not filtered to containers: dockerd's EVENTS_KEPT are of every kind,
    # so only an unfiltered read shows whether the history was full.
    # `apply_events` keeps the container events.
    out, status, err = run_docker([
        "events", "--since", str(since), "--until", str(until),
        "--format", "{{json .}}"])
    if status != 0:
        raise Failed("docker events exited %d: %s" % (status, err))
    return parse_events(out)


def docker_inspect(names):
    # A name Docker does not know (a removed container) makes `inspect` exit
    # 1, print the others (or `[]`), and say "No such container" on stderr.
    # That is an answer about the container, reported from the state. Any
    # other failure is Docker not answering, and fails the run.
    out, status, err = run_docker(["inspect", "--type", "container"] + list(names))
    complaints = [line for line in err.splitlines() if line.strip()]
    if status != 0 and (not complaints
                        or not all(NO_SUCH.search(line) for line in complaints)):
        raise Failed("docker inspect exited %d: %s" % (status, err))
    try:
        found = json.loads(out) if out.strip() else []
    except ValueError:
        raise Failed("docker inspect exited %d and printed no JSON: %s" % (status, err))
    if not isinstance(found, list):
        raise Failed("docker inspect did not print a list")
    for line in complaints:
        print("beacon-docker-facts: %s" % line, file=sys.stderr)
    return found


def read_replay(directory):
    try:
        with open(os.path.join(directory, "inspect.json")) as f:
            inspected = json.load(f)
        with open(os.path.join(directory, "events.jsonl")) as f:
            events = parse_events(f.read())
    except (OSError, ValueError) as e:
        raise Failed("replay %s: %s" % (directory, e))
    return inspected, events


def empty_state():
    return {"version": STATE_VERSION, "since": None, "lost": None, "containers": {}}


def load_state(path):
    if path is None or not os.path.exists(path):
        return empty_state()
    try:
        with open(path) as f:
            state = json.load(f)
    except (OSError, ValueError) as e:
        # A damaged state file costs the remembered requests, never a run.
        print("beacon-docker-facts: starting afresh, %s unreadable: %s" % (path, e),
              file=sys.stderr)
        return empty_state()
    if (not isinstance(state, dict) or state.get("version") != STATE_VERSION
            or not isinstance(state.get("containers"), dict)):
        return empty_state()
    return state


def container_state(state, name):
    """A container's bookkeeping, times in nanoseconds: its last start, its
    latest request of each signal ("" for a stop), its stop signal as
    `docker inspect` last gave it, and, if seen since that start, its exit,
    the exit code, an OOM kill, and when the latest loss of event history
    before that exit ended. Enough to report its last run when
    `docker compose down` or `docker rm` has removed it."""
    c = state["containers"].setdefault(name, {})
    for key, empty in (("started", None), ("requests", {}), ("stop_signal", None),
                       ("died", None), ("exit_code", None), ("oom", None),
                       ("lost", None)):
        c.setdefault(key, empty)
    return c


def event_nanos(event):
    nano = event.get("timeNano")
    if isinstance(nano, int):
        return nano
    return int(event.get("time", 0)) * NS


def note_start(c, started):
    """A start at `started` makes every request at or before it, and any
    exit or OOM kill before it, about an earlier run."""
    if c["started"] is None or started > c["started"]:
        c["started"] = started
    c["requests"] = {signal: at for signal, at in c["requests"].items() if at > started}
    if c["died"] is not None and c["died"] < started:
        c["died"] = None
        c["exit_code"] = None
        c["lost"] = None
    if c["oom"] is not None and c["oom"] < started:
        c["oom"] = None


def exit_code(attributes):
    """The die event's exitCode attribute as a number, or None."""
    try:
        return int(attributes.get("exitCode"))
    except (TypeError, ValueError):
        return None


def keep_only(state, names):
    """Drop the bookkeeping of every container not named with --container."""
    state["containers"] = {
        name: c for name, c in state["containers"].items() if name in names}


def apply_events(state, events, names):
    """Fold `docker events` lines, oldest first, into each named container's
    requests and whether it has died since its last start. Events about
    other containers on the host are skipped."""
    for event in sorted(events, key=event_nanos):
        if event.get("Type") != "container":
            continue
        attributes = (event.get("Actor") or {}).get("Attributes") or {}
        name = attributes.get("name")
        if name not in names:
            continue
        at = event_nanos(event)
        action = event.get("Action") or event.get("status") or ""
        c = container_state(state, name)
        if action == "start":
            note_start(c, at)
        elif action == "die":
            c["died"] = at
            c["exit_code"] = exit_code(attributes)
            # Every loss the script knows of came before this die.
            c["lost"] = state.get("lost")
        elif action == "oom":
            c["oom"] = at
        elif action in ("stop", "kill"):
            # Kept even when a die is already held: that die may be from a
            # run whose next start was missed. `render` drops a request
            # logged after the exit, and a later start forgets it.
            signal = attributes.get("signal", "") if action == "kill" else ""
            c["requests"][str(signal)] = at


def note_loss(state, events):
    """A read of EVENTS_KEPT or more events may have lost the events before
    its oldest one. Keep the latest such time, for the dies that follow.
    The read covers all dockerd held when it began (see READ_AHEAD), plus
    the events streamed after, and again the last run's streamed seconds:
    those can make a read that lost nothing count EVENTS_KEPT, which
    writes exits as unseen (unknown), never as a crash."""
    if len(events) < EVENTS_KEPT:
        return
    oldest = min(event_nanos(e) for e in events)
    if state.get("lost") is None or oldest > state["lost"]:
        state["lost"] = oldest


def by_name(inspected, names):
    """The named containers `docker inspect` reported, by name."""
    out = {}
    for entry in inspected:
        if isinstance(entry, dict):
            name = (entry.get("Name") or "").lstrip("/")
            if name in names:
                out[name] = entry
    return out


def apply_inspect(state, containers):
    """Keep each container's stop signal, and forget what a start makes
    stale, when Docker reports the start but its event was missed."""
    for name, entry in containers.items():
        c = container_state(state, name)
        c["stop_signal"] = signal_number((entry.get("Config") or {}).get("StopSignal"))
        started = epoch_nanos((entry.get("State") or {}).get("StartedAt"))
        if started is None:
            continue
        note_start(c, started)


def stop_began(c):
    """When the held stop's kill was sent: the latest kill at or before the
    stop with the container's stop signal, else with signal 9 (the kill
    after the stop timeout). None when no stop is held or its kill was not
    read. Docker sends a stop's kill before it logs the stop, so a kill of
    any other signal is not that stop's."""
    stop = c["requests"].get("")
    if stop is None:
        return None
    for signal in (c["stop_signal"] or DEFAULT_STOP_SIGNAL, "9"):
        at = c["requests"].get(signal)
        if at is not None and at <= stop:
            return at
    return None


def label(value):
    return str(value).replace("\\", "\\\\").replace('"', '\\"').replace("\n", "\\n")


FAMILIES = [
    ("beacon_docker_container_running", "1 if the container is running, else 0."),
    ("beacon_docker_container_started_seconds", "When the container last started."),
    ("beacon_docker_container_finished_seconds", "When the container last exited."),
    ("beacon_docker_container_exit_code", "The container's last exit code."),
    ("beacon_docker_container_oom_killed", "1 if the container's last exit was an OOM kill."),
    ("beacon_docker_container_exit_seen",
     "1 if the container has exited since its last start and its die event was read "
     "(with, for a stop, the kill that began it)."),
    ("beacon_docker_stop_requested_seconds",
     "The latest stop or kill request of each signal through the Docker API since the "
     "last start and not after the exit, signal empty for a stop."),
]


def last_run(entry, c):
    """(running, started, finished, exit code, OOM-killed) for one
    container, times in nanoseconds: from `docker inspect` when it still
    exists, else from the state when the script saw it start and then die
    (a container `docker compose down` or `docker rm` removed). None when
    neither knows its last run."""
    if entry is not None:
        s = entry.get("State") or {}
        code = s["ExitCode"] if isinstance(s.get("ExitCode"), int) else None
        return (bool(s.get("Running")), epoch_nanos(s.get("StartedAt")),
                epoch_nanos(s.get("FinishedAt")), code, bool(s.get("OOMKilled")))
    if c["started"] is None or c["died"] is None:
        return None
    return (False, c["started"], c["died"], c["exit_code"], c["oom"] is not None)


def render(state, containers, names, now):
    """The .prom file: each family's samples together, as the text format
    requires."""
    samples = {family: [] for family, _ in FAMILIES}
    for name in names:
        c = container_state(state, name)
        last = last_run(containers.get(name), c)
        if last is None:
            continue
        running, started, finished, code, oom = last
        n = 'name="%s"' % label(name)
        samples["beacon_docker_container_running"].append((n, 1 if running else 0))
        if started is not None:
            samples["beacon_docker_container_started_seconds"].append((n, seconds(started)))
        if finished is not None:
            samples["beacon_docker_container_finished_seconds"].append(
                (n, seconds(finished)))
        if code is not None:
            samples["beacon_docker_container_exit_code"].append((n, code))
        samples["beacon_docker_container_oom_killed"].append((n, 1 if oom else 0))
        exited = (not running and finished is not None
                  and (started is None or finished > started))
        # Without the die, the events read missed the exit (dockerd
        # restarted, its history wrapped between runs, or the state was
        # lost), and an absent request then says nothing.
        seen = exited and c["died"] is not None
        stop = c["requests"].get("")
        began = stop_began(c)
        if seen and stop is not None and stop > finished and began is None:
            # Docker logs a stop only after it has sent that stop's kill,
            # with the container's stop signal (or 9). A stop with no such
            # kill before it since the last start means the kill was lost
            # (dockerd keeps only its last 256 events, of every container
            # on the host). The stop, logged after the exit, is not
            # written, so the request is not known and the exit is written
            # as not seen. Another kill, such as a HUP, is not the stop's.
            seen = False
        lost = c["lost"]
        if (seen and lost is not None
                and lost > max(started or 0, finished - REQUEST_REACH)
                and not (began is not None and lost <= began <= finished)):
            # Events were lost after the last start and within the reach of
            # the exit (dockerd's history was full when read): a request
            # that caused it may be among them. Only a stop whose kill was
            # read after the loss is known whatever was lost.
            seen = False
        samples["beacon_docker_container_exit_seen"].append((n, 1 if seen else 0))
        for signal, at in sorted(c["requests"].items()):
            if signal == "" and began is not None:
                # A stop is written at the time of the kill that began it.
                # Docker logs the stop after the exit, and the kill's signal
                # (the container's stop signal: SIGWINCH for httpd) may be
                # one that BEACON does not count as stopping anything, so
                # the stop is what says this exit was asked for.
                at = began
            if exited and at > finished:
                if signal != "" and at - finished <= KILL_LAG:
                    # A kill stamped just after the exit it caused (see
                    # KILL_LAG): written at the exit's time, so BEACON's
                    # rule that the exit follows the request holds.
                    at = finished
                else:
                    # Logged after the exit, so it stopped nothing.
                    continue
            samples["beacon_docker_stop_requested_seconds"].append(
                ('%s,signal="%s"' % (n, label(signal)), seconds(at)))

    lines = [
        "# HELP beacon_docker_facts_written_seconds When beacon-docker-facts last wrote this file.",
        "# TYPE beacon_docker_facts_written_seconds gauge",
        "beacon_docker_facts_written_seconds %d" % now,
    ]
    for family, help_text in FAMILIES:
        if not samples[family]:
            continue
        lines.append("# HELP %s %s" % (family, help_text))
        lines.append("# TYPE %s gauge" % family)
        for labels, value in samples[family]:
            lines.append("%s{%s} %d" % (family, labels, value))
    return "\n".join(lines) + "\n"


def write_atomically(path, text, mode=0o644):
    """Write `text` to a temp file beside `path` (not named *.prom, which
    node_exporter would read) and rename it into place."""
    directory = os.path.dirname(path) or "."
    os.makedirs(directory, exist_ok=True)
    fd, tmp = tempfile.mkstemp(dir=directory, prefix=".beacon-docker-facts.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w") as f:
            f.write(text)
            f.flush()
            os.fsync(f.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    except BaseException:
        try:
            os.unlink(tmp)
        except OSError:
            pass
        raise


def main(argv):
    args = parse_args(argv)
    now = args.now if args.now is not None else int(time.time())
    state_path = args.state
    if state_path is None and not args.replay:
        state_path = STATE_PATH
    state = load_state(state_path)
    names = list(dict.fromkeys(args.container))

    until = now + READ_AHEAD
    try:
        if args.replay:
            inspected, events = read_replay(args.replay)
        else:
            since = state.get("since")
            if not isinstance(since, int):
                since = now - FIRST_LOOKBACK
            events = docker_events(since, until)
            inspected = docker_inspect(names)
    except Failed as e:
        # Nothing is written: the old file keeps its old write time, which
        # BEACON reads as facts from before the incident.
        print("beacon-docker-facts: %s" % e, file=sys.stderr)
        return 1

    keep_only(state, names)
    note_loss(state, events)
    apply_events(state, events, names)
    containers = by_name(inspected, names)
    apply_inspect(state, containers)
    for name in names:
        if name in containers:
            continue
        if last_run(None, container_state(state, name)):
            print("beacon-docker-facts: container %s is gone; its last run is reported "
                  "from the state" % name, file=sys.stderr)
        else:
            print("beacon-docker-facts: no container %s, and no start and exit of it "
                  "seen; nothing is reported for it" % name, file=sys.stderr)

    write_atomically(os.path.join(args.textfile_dir, PROM_NAME),
                     render(state, containers, names, now))
    if state_path is not None:
        # Not `until`: the end of this read was streamed and may have
        # missed an event (see READ_AHEAD).
        state["since"] = now
        os.makedirs(os.path.dirname(state_path) or ".", exist_ok=True)
        write_atomically(state_path, json.dumps(state, indent=1, sort_keys=True) + "\n",
                         mode=0o600)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
