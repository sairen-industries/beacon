"""Tests for beacon-docker-facts.py, run on canned `docker inspect` and
`docker events` JSON through its --replay mode.

Rationale: BEACON's cause verifier trusts this file to say whether a
container was asked to stop before it died, and how it died. A stop
request that is lost makes a clean stop look like a crash; one that is
kept past the container's next start makes a later crash look like a
clean stop; a missing OOM flag hides the one cause that wins over every
other. And node_exporter must never read a half-written file.

Run from the repository root with:
    python3 -I -m unittest discover -s contrib/docker-facts -p 'test_*.py'
It needs Python 3.9 or later and nothing outside the standard library.
"""

import datetime
import importlib.util
import json
import os
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
SCRIPT = os.path.join(HERE, "beacon-docker-facts.py")

_spec = importlib.util.spec_from_file_location("beacon_docker_facts", SCRIPT)
facts = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(facts)

# 2026-11-03 06:00:00, 07:12:50, 07:12:51 and 07:13:10 UTC.
STARTED = 1793685600
REQUESTED = 1793689970
DIED = 1793689971
NOW = 1793689990

ID = "3f9c1e7b2a4d6c8e0f1a3b5c7d9e1f2a4b6c8d0e2f4a6b8c0d2e4f6a8b0c2d4e"


def rfc3339(t, nanos=0):
    """`t` (epoch seconds) as Docker writes it: 2026-11-03T06:00:00.000000123Z."""
    d = datetime.datetime.fromtimestamp(t, datetime.timezone.utc)
    return d.strftime("%Y-%m-%dT%H:%M:%S") + ".%09dZ" % nanos


def inspected(name="frigate", running=False, started=STARTED, finished=DIED,
              exit_code=143, oom=False, finished_nanos=203456789, stop_signal="SIGTERM"):
    """One container as `docker inspect` prints it, trimmed to what matters."""
    return {
        "Id": ID,
        "Name": "/" + name,
        "State": {
            "Status": "running" if running else "exited",
            "Running": running,
            "Paused": False,
            "Restarting": False,
            "OOMKilled": oom,
            "Dead": False,
            "Pid": 4242 if running else 0,
            "ExitCode": exit_code,
            "Error": "",
            "StartedAt": rfc3339(started, 412345678),
            "FinishedAt": (rfc3339(finished, finished_nanos) if finished
                           else "0001-01-01T00:00:00Z"),
        },
        "Config": {"Image": "ghcr.io/blakeblackshear/frigate:stable",
                   "StopSignal": stop_signal},
    }


def event(action, t, nanos=0, name="frigate", **attributes):
    """One line of `docker events --format '{{json .}}'`."""
    attrs = {"image": "ghcr.io/blakeblackshear/frigate:stable", "name": name}
    attrs.update(attributes)
    return {
        "status": action,
        "id": ID,
        "from": attrs["image"],
        "Type": "container",
        "Action": action,
        "Actor": {"ID": ID, "Attributes": attrs},
        "scope": "local",
        "time": t,
        "timeNano": t * 1000000000 + nanos,
    }


def filler(count, t, kind="container"):
    """`count` events about other things on the host, one every 10 ms from
    `t`: health checks of the crm container (exec_start, exec_die), or
    network connects. Docker keeps only its last 256 events of every kind."""
    out = []
    for i in range(count):
        at = t * 1000000000 + i * 10000000
        if kind == "container":
            action = "exec_start: /bin/sh -c healthcheck" if i % 2 == 0 else "exec_die"
            attrs = {"image": "crm:latest", "name": "crm", "execID": "e%d" % i}
        else:
            action = "connect"
            attrs = {"container": ID, "name": "bridge", "type": "bridge"}
        out.append({"Type": kind, "Action": action, "status": action,
                    "Actor": {"ID": "%064x" % i, "Attributes": attrs},
                    "scope": "local", "time": at // 1000000000, "timeNano": at})
    return out


class Run(unittest.TestCase):
    """Each test replays canned Docker output into a fresh temp directory."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.textfile_dir = os.path.join(self.tmp.name, "textfile")
        os.mkdir(self.textfile_dir)
        self.state = os.path.join(self.tmp.name, "state", "state.json")
        self.runs = 0

    def run_script(self, inspect, events, now=NOW, containers=("frigate",)):
        """Replay `inspect` and `events`, keeping state between calls, and
        return the written series as {line key: value}."""
        self.runs += 1
        replay = os.path.join(self.tmp.name, "replay%d" % self.runs)
        os.mkdir(replay)
        with open(os.path.join(replay, "inspect.json"), "w") as f:
            json.dump(inspect, f)
        with open(os.path.join(replay, "events.jsonl"), "w") as f:
            for e in events:
                f.write(json.dumps(e) + "\n")
        argv = ["--replay", replay, "--textfile-dir", self.textfile_dir,
                "--state", self.state, "--now", str(now)]
        for c in containers:
            argv += ["--container", c]
        self.assertEqual(facts.main(argv), 0, "the script succeeds")
        return self.series()

    def series(self):
        path = os.path.join(self.textfile_dir, "beacon_docker_facts.prom")
        self.assertTrue(os.path.exists(path), "the script wrote " + path)
        out = {}
        with open(path) as f:
            for line in f:
                line = line.strip()
                if not line or line.startswith("#"):
                    continue
                key, value = line.rsplit(" ", 1)
                out[key] = value
        return out

    def requests(self, series):
        return {k: v for k, v in series.items()
                if k.startswith("beacon_docker_stop_requested_seconds")}

    def test_docker_stop_records_a_stop_request(self):
        # `docker stop` with the stop event logged after the die (the order
        # this script was first written for). The kill is timed before the
        # exit; the stop is logged after it, so it is written at the time of
        # the kill that began it (the container's stop signal, SIGTERM).
        out = self.run_script([inspected()], [
            event("start", STARTED, 412345678),
            event("kill", REQUESTED, 102938475, signal="15"),
            event("die", DIED, 203456789, exitCode="143"),
            event("stop", DIED, 318274655),
        ])
        self.assertEqual(out["beacon_docker_facts_written_seconds"], str(NOW))
        self.assertEqual(out['beacon_docker_container_running{name="frigate"}'], "0")
        self.assertEqual(
            out['beacon_docker_container_started_seconds{name="frigate"}'],
            str(STARTED))
        self.assertEqual(
            out['beacon_docker_container_finished_seconds{name="frigate"}'],
            str(DIED))
        self.assertEqual(
            out['beacon_docker_container_exit_code{name="frigate"}'], "143")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

        # A stop event that comes before the exit is itself the request,
        # with no signal.
        out = self.run_script([inspected(started=DIED + 5, finished=DIED + 20)], [
            event("start", DIED + 5),
            event("stop", DIED + 19, 100),
            event("die", DIED + 20, 200, exitCode="0"),
        ], now=DIED + 30)
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(DIED + 19),
        })

    def test_docker_stop_in_current_dockers_order_keeps_no_request_after_the_exit(self):
        # Docker 29.5.2 logs `docker stop` as kill (the stop signal), a
        # second kill with signal 9 if the timeout runs out, then stop, then
        # die (`docker events` read back after `docker stop`s on the dev
        # Mac). The stop comes 51-68 ms after State.FinishedAt. Here the exit
        # is at 07:12:50.957 and the stop at 07:12:51.012: written as whole
        # seconds the stop would follow the exit, and BEACON would call a
        # clean stop a crash. The kill came first: it is a request, and the
        # stop is written at its time.
        out = self.run_script([inspected(finished=REQUESTED, finished_nanos=957314206)], [
            event("start", STARTED, 412345678),
            event("kill", REQUESTED, 102938475, signal="15"),
            event("stop", DIED, 12448190),
            event("die", DIED, 14302557, exitCode="143"),
        ])
        finished = int(out['beacon_docker_container_finished_seconds{name="frigate"}'])
        self.assertEqual(finished, REQUESTED)
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

        # The timeout runs out: kill 15, kill 9 ten seconds later, stop,
        # die. Both kills came before the exit; the stop came after it and
        # is written at the time of the kill with the stop signal.
        start = DIED + 5
        out = self.run_script(
            [inspected(started=start, finished=start + 20, finished_nanos=990000000,
                       exit_code=137)], [
            event("start", start),
            event("kill", start + 10, 500, signal="15"),
            event("kill", start + 20, 950000000, signal="9"),
            event("stop", start + 21, 40000000),
            event("die", start + 21, 42000000, exitCode="137"),
        ], now=start + 30)
        finished = int(out['beacon_docker_container_finished_seconds{name="frigate"}'])
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(start + 10),
            'beacon_docker_stop_requested_seconds{name="frigate",signal="9"}':
                str(start + 20),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(start + 10),
        })
        for key, at in self.requests(out).items():
            self.assertLessEqual(int(at), finished, key + " is not after the exit")

    def test_a_kill_stamped_a_hair_after_the_exit_is_still_the_request(self):
        # `docker kill` (SIGKILL): the process dies at once, and Docker
        # stamps the kill event after sending the signal, so the event can
        # fall either side of State.FinishedAt by well under a millisecond.
        # Seen on CT 109 (Docker 26.1) on 2026-11-10: the kill at
        # 13:14:37.376353 against FinishedAt 13:14:37.377051 was kept, and
        # the kill of 13:12:08 was dropped as "after the exit", so a `docker
        # kill` read as a crash. A kill within KILL_LAG after the exit is the
        # request that caused it, written at the exit's time so BEACON's
        # rule (the exit follows the request) accepts it.
        out = self.run_script([inspected(finished_nanos=203456789, exit_code=137)], [
            event("start", STARTED, 412345678),
            event("kill", DIED, 203900000, signal="9"),
            event("die", DIED, 310000000, exitCode="137"),
        ])
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="9"}':
                str(DIED),
        })

        # Across a second boundary: the exit at .9999, the kill event at
        # +1 s .0003. Written at the exit's second, not the next one.
        start = DIED + 5
        out = self.run_script(
            [inspected(started=start, finished=start + 20, finished_nanos=999900000,
                       exit_code=137)], [
            event("start", start),
            event("kill", start + 21, 300000, signal="9"),
            event("die", start + 21, 2000000, exitCode="137"),
        ], now=start + 30)
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="9"}':
                str(start + 20),
        })

        # A kill logged long after the exit (a kill of an already-exited
        # container, or one Docker refused) still stopped nothing.
        out = self.run_script(
            [inspected(started=start, finished=start + 20, finished_nanos=0,
                       exit_code=137)], [
            event("start", start),
            event("die", start + 20, 1000000, exitCode="137"),
            event("kill", start + 25, 0, signal="9"),
        ], now=start + 30)
        self.assertEqual(self.requests(out), {})

    def test_docker_kill_hup_records_its_signal(self):
        # `docker kill -s HUP` to reload config: still running. The signal
        # is recorded as Docker reports it, and BEACON decides it stops
        # nothing.
        out = self.run_script([inspected(running=True, finished=None, exit_code=0)], [
            event("start", STARTED),
            event("kill", REQUESTED, signal="1"),
        ])
        self.assertEqual(out['beacon_docker_container_running{name="frigate"}'], "1")
        self.assertNotIn(
            'beacon_docker_container_finished_seconds{name="frigate"}', out,
            "a container that never finished has no finish time")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="1"}':
                str(REQUESTED),
        })

    def test_a_die_with_no_request_records_none(self):
        # A segfault, or `kill -9 <pid>` from the host: a die and nothing
        # before it.
        out = self.run_script([inspected(exit_code=139)], [
            event("start", STARTED),
            event("die", DIED, exitCode="139"),
        ])
        self.assertEqual(out['beacon_docker_container_running{name="frigate"}'], "0")
        self.assertEqual(
            out['beacon_docker_container_exit_code{name="frigate"}'], "139")
        self.assertEqual(
            out['beacon_docker_container_oom_killed{name="frigate"}'], "0")
        self.assertEqual(self.requests(out), {})

    def test_oom_flag_is_written(self):
        out = self.run_script([inspected(exit_code=137, oom=True)], [
            event("start", STARTED),
            event("oom", DIED),
            event("die", DIED, exitCode="137"),
        ])
        self.assertEqual(
            out['beacon_docker_container_oom_killed{name="frigate"}'], "1")
        self.assertEqual(
            out['beacon_docker_container_exit_code{name="frigate"}'], "137")

    def test_a_request_before_the_last_start_is_forgotten(self):
        # Run 1: `docker stop`. The request is recorded and kept. Docker
        # sets FinishedAt before it logs the die, so the exit (150 ns)
        # comes before the die (200 ns) and the stop (300 ns).
        first = self.run_script([inspected(finished_nanos=150)], [
            event("start", STARTED),
            event("kill", REQUESTED, 100, signal="15"),
            event("die", DIED, 200, exitCode="143"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(len(self.requests(first)), 2, "the kill and the stop")

        # Run 2 reads no new events: the request is kept between runs.
        second = self.run_script([inspected(finished_nanos=150)], [], now=NOW + 30)
        self.assertEqual(self.requests(second), self.requests(first))

        # Run 3: it was started again. The old request explains nothing
        # about this run, so it is gone.
        restarted = DIED + 60
        third = self.run_script(
            [inspected(running=True, started=restarted, finished=DIED)],
            [event("start", restarted)], now=restarted + 10)
        self.assertEqual(self.requests(third), {})
        self.assertEqual(
            third['beacon_docker_container_started_seconds{name="frigate"}'],
            str(restarted))

        # The start event itself may be missed (the timer did not run); the
        # container's StartedAt forgets the request just the same. The kill
        # is made while it runs, since Docker refuses to kill a container
        # that is not running.
        kept = self.run_script([inspected(running=True, started=restarted, finished=DIED)], [
            event("kill", REQUESTED + 1000, signal="15"),
        ], now=restarted + 20)
        self.assertEqual(len(self.requests(kept)), 1)
        fourth = self.run_script(
            [inspected(running=True, started=REQUESTED + 2000, finished=DIED)],
            [], now=restarted + 30)
        self.assertEqual(self.requests(fourth), {})

    def test_a_stop_after_a_missed_start_is_kept(self):
        # Run 1 sees frigate start and crash (exit 1). It is started again
        # at 06:56:40, but that start is not in the events run 2 reads
        # (dockerd's history wrapped, or the timer did not run), and then
        # `docker stop`ped in Docker 29's order: kill 15, stop, die. The
        # old die is still in the state when the kill is read, and the kill
        # is the request all the same: without it a clean stop would read
        # as a crash whose exit was seen.
        crashed = STARTED + 1800
        restarted = STARTED + 3400
        self.run_script([inspected(finished=crashed, finished_nanos=100, exit_code=1)], [
            event("start", STARTED, 412345678),
            event("die", crashed, 200, exitCode="1"),
        ])
        out = self.run_script(
            [inspected(started=restarted, finished=REQUESTED, finished_nanos=957314206)], [
                event("kill", REQUESTED, 102938475, signal="15"),
                event("stop", DIED, 12448190),
                event("die", DIED, 14302557, exitCode="143"),
            ])
        self.assertEqual(
            out['beacon_docker_container_finished_seconds{name="frigate"}'], str(REQUESTED))
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

        # The same in older Docker's order (kill, die, then stop): the kill
        # is kept, and the stop, logged after the exit, is written at the
        # kill's time.
        os.remove(self.state)
        self.run_script([inspected(finished=crashed, finished_nanos=100, exit_code=1)], [
            event("start", STARTED, 412345678),
            event("die", crashed, 200, exitCode="1"),
        ])
        out = self.run_script([inspected(started=restarted, finished_nanos=150)], [
            event("kill", REQUESTED, 100, signal="15"),
            event("die", DIED, 200, exitCode="143"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

    def test_a_stop_whose_kill_was_lost_is_an_unseen_exit(self):
        # Docker keeps only its last 256 events, of every container on the
        # host. A busy host can push out the kill that began a `docker
        # stop` and keep the stop and the die, which come up to the stop
        # timeout later. Docker logs a stop only after it has sent that
        # kill, so a stop with no kill before it since the last start
        # means the request was lost. The stop itself, logged after the
        # exit, is no request, and "no request" would then call a clean
        # stop a crash. The exit is written as not seen.
        up = [inspected(running=True, finished=None, exit_code=0)]
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script([inspected(finished=REQUESTED, finished_nanos=957314206)], [
            event("stop", DIED, 12448190),
            event("die", DIED, 14302557, exitCode="143"),
        ])
        self.assertEqual(self.requests(out), {})
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "Docker 29's order (stop, die) with the kill lost")

        # Older Docker's order: die, then stop.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script([inspected(finished_nanos=150)], [
            event("die", DIED, 200, exitCode="143"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(self.requests(out), {})
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "older Docker's order (die, stop) with the kill lost")

        # `docker compose down` in older Docker's order, the kill lost: the
        # container is gone and its last run comes from the state.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script([], [
            event("die", DIED, 200, exitCode="0"),
            event("stop", DIED, 300),
            event("destroy", DIED, 900000000),
        ])
        self.assertEqual(self.requests(out), {})
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a compose down (die, stop, destroy) with the kill lost")

        # Positive control: the kill was read, so the exit was seen, the
        # kill is a request and the stop is written at its time.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script([inspected(finished_nanos=150)], [
            event("kill", REQUESTED, 100, signal="15"),
            event("die", DIED, 200, exitCode="143"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

    def test_a_docker_stop_with_its_own_stop_signal_is_a_stop_request(self):
        # A container's STOPSIGNAL need not be TERM: the official httpd
        # image sets SIGWINCH (28), and systemd images SIGRTMIN+3 (37 on
        # Linux). `docker stop` sends that signal, which BEACON's rules do
        # not count as stopping anything, and logs the stop after the exit.
        # The stop is the request, written at the time of the kill that
        # began it, so it comes before the exit whatever the signal.
        for stop_signal, number in (("SIGWINCH", "28"), ("SIGRTMIN+3", "37"),
                                    ("winch", "28"), ("28", "28")):
            # Docker 29's order: kill, stop, die.
            if os.path.exists(self.state):
                os.remove(self.state)
            out = self.run_script(
                [inspected(finished=REQUESTED, finished_nanos=957314206, exit_code=0,
                           stop_signal=stop_signal)], [
                    event("start", STARTED, 412345678),
                    event("kill", REQUESTED, 102938475, signal=number),
                    event("stop", DIED, 12448190),
                    event("die", DIED, 14302557, exitCode="0"),
                ])
            self.assertEqual(
                out['beacon_docker_container_exit_seen{name="frigate"}'], "1", stop_signal)
            self.assertEqual(self.requests(out), {
                'beacon_docker_stop_requested_seconds{name="frigate",signal="%s"}' % number:
                    str(REQUESTED),
                'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                    str(REQUESTED),
            }, stop_signal)

        # Older Docker's order (kill, die, stop), and a compose down of the
        # same container (kill, stop, die, destroy), whose stop signal the
        # script kept from an earlier `docker inspect`.
        os.remove(self.state)
        out = self.run_script([inspected(finished_nanos=150, exit_code=0,
                                         stop_signal="SIGWINCH")], [
            event("start", STARTED),
            event("kill", REQUESTED, 100, signal="28"),
            event("die", DIED, 200, exitCode="0"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(
            out.get('beacon_docker_stop_requested_seconds{name="frigate",signal=""}'),
            str(REQUESTED), "older Docker's order")
        os.remove(self.state)
        self.run_script([inspected(running=True, finished=None, exit_code=0,
                                   stop_signal="SIGWINCH")], [
            event("start", STARTED, 412345678),
        ])
        out = self.run_script([], [
            event("kill", REQUESTED, 102938475, signal="28"),
            event("stop", DIED, 12448190),
            event("die", DIED, 14302557, exitCode="0"),
            event("destroy", DIED, 900000000),
        ])
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(
            out.get('beacon_docker_stop_requested_seconds{name="frigate",signal=""}'),
            str(REQUESTED), "a compose down")

        # Control: a `docker kill` with the stop signal and no stop event
        # is a kill only, since nothing says a stop was asked for.
        os.remove(self.state)
        out = self.run_script([inspected(finished_nanos=150, exit_code=0,
                                         stop_signal="SIGWINCH")], [
            event("start", STARTED),
            event("kill", REQUESTED, 100, signal="28"),
            event("die", DIED, 200, exitCode="0"),
        ])
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="28"}':
                str(REQUESTED),
        })

    def test_a_stop_whose_own_kill_was_lost_after_another_kill_is_an_unseen_exit(self):
        # A stop's kill carries the container's stop signal (or 9, when the
        # timeout runs out). Here frigate was sent a HUP to reload its config
        # in run 1, and its stop's kill (15) was lost before run 2. The HUP
        # is no stop's kill, so the request is not known.
        up = [inspected(running=True, finished=None, exit_code=0)]
        self.run_script(up, [event("start", STARTED, 412345678),
                             event("kill", STARTED + 600, signal="1")])
        out = self.run_script([inspected(finished=REQUESTED, finished_nanos=957314206)], [
            event("stop", DIED, 12448190),
            event("die", DIED, 14302557, exitCode="143"),
        ])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "Docker 29's order, a HUP read and the stop's kill lost")

        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678),
                             event("kill", STARTED + 600, signal="1")])
        out = self.run_script([inspected(finished_nanos=150)], [
            event("die", DIED, 200, exitCode="143"),
            event("stop", DIED, 300),
        ])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "older Docker's order, a HUP read and the stop's kill lost")

        # A kill of a signal other than the container's stop signal is not
        # its stop's kill either (SIGWINCH here; `docker stop -s TERM` reads
        # as unknown, never as a crash).
        os.remove(self.state)
        winch = dict(stop_signal="SIGWINCH")
        self.run_script([inspected(running=True, finished=None, exit_code=0, **winch)],
                        [event("start", STARTED, 412345678)])
        out = self.run_script(
            [inspected(finished=REQUESTED, finished_nanos=957314206, exit_code=0, **winch)], [
                event("kill", REQUESTED, 102938475, signal="15"),
                event("stop", DIED, 12448190),
                event("die", DIED, 14302557, exitCode="0"),
            ])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a kill 15 is not the stop's kill when the stop signal is SIGWINCH")

        # Positive control: the stop signal's kill was lost but the kill 9
        # after the timeout was read. That is the stop's kill, and the stop
        # is written at its time.
        os.remove(self.state)
        self.run_script([inspected(running=True, finished=None, exit_code=0, **winch)],
                        [event("start", STARTED, 412345678)])
        out = self.run_script(
            [inspected(finished=DIED, finished_nanos=990000000, exit_code=137, **winch)], [
                event("kill", DIED, 950000000, signal="9"),
                event("stop", DIED + 1, 40000000),
                event("die", DIED + 1, 42000000, exitCode="137"),
            ])
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(
            out['beacon_docker_stop_requested_seconds{name="frigate",signal=""}'], str(DIED))

    def test_an_exit_read_from_a_full_event_history_is_unseen(self):
        # Docker keeps only its last 256 events, of every kind and every
        # container on the host. A read that returns 256 of them may have
        # lost the ones before: in Docker 29's order (kill, stop, die) the
        # kill and the stop can go and the die, 2 ms after the stop, stay.
        # The die alone would say "no request", so the exit is not seen.
        up = [inspected(running=True, finished=None, exit_code=0)]
        stopped = [inspected(finished=REQUESTED, finished_nanos=957314206)]
        die = event("die", DIED, 14302557, exitCode="143")
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script(stopped, filler(255, REQUESTED - 2) + [die])
        self.assertEqual(self.requests(out), {})
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "the kill and the stop lost from a full history")

        # Events of any kind fill the history: network events too.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script(stopped, filler(255, REQUESTED - 2, "network") + [die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a history full of network events")

        # The loss can come in an earlier read: a `docker kill -s TERM`
        # lost in run 2, and the container exits by run 3. A request sent
        # within an hour of an exit can have caused it.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        self.run_script(up, filler(256, REQUESTED - 600), now=REQUESTED - 590)
        out = self.run_script(stopped, [die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a die read ten minutes after a full history")

        # A stop whose kill was read before the loss is no help: the kill
        # of that stop may be the one lost.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678),
                             event("kill", STARTED + 600, signal="15")])
        self.run_script(up, filler(256, REQUESTED - 600), now=REQUESTED - 590)
        out = self.run_script(stopped, [event("stop", DIED, 12448190), die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a stop matched only to a kill from before the loss")

        # Positive controls. One event short of a full history loses nothing.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        out = self.run_script(stopped, filler(254, REQUESTED - 2) + [die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "1",
            "255 events read: nothing lost")

        # A stop read whole after the loss is known whatever was lost.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        self.run_script(up, filler(256, REQUESTED - 600), now=REQUESTED - 590)
        out = self.run_script(stopped, [
            event("kill", REQUESTED, 102938475, signal="15"),
            event("stop", DIED, 12448190),
            die,
        ])
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })

        # A loss more than an hour before the exit, or before the
        # container's last start, explains nothing about it.
        os.remove(self.state)
        self.run_script(up, [event("start", STARTED, 412345678)])
        self.run_script(up, filler(256, STARTED + 60), now=STARTED + 70)
        out = self.run_script(stopped, [die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "1",
            "a loss 70 minutes before the exit")
        os.remove(self.state)
        restarted = REQUESTED - 300
        self.run_script(up, filler(256, REQUESTED - 600), now=REQUESTED - 590)
        out = self.run_script(
            [inspected(started=restarted, finished=REQUESTED, finished_nanos=957314206)],
            [event("start", restarted), die])
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "1",
            "a loss before the last start")

    def test_docker_events_are_read_unfiltered(self):
        # Outside --replay: Docker's 256 kept events are of every kind, so
        # the read is not filtered to containers, or a full history would
        # not show. Here 255 network events and frigate's die fill it.
        lines = filler(255, REQUESTED - 2, "network") + [
            event("die", DIED, 14302557, exitCode="143")]
        calls = []

        def docker(args):
            calls.append(args)
            if args[0] == "events":
                return ("".join(json.dumps(e) + "\n" for e in lines), 0, "")
            return (json.dumps([inspected(finished=REQUESTED, finished_nanos=957314206)]),
                    0, "")

        argv = ["--textfile-dir", self.textfile_dir, "--state", self.state,
                "--container", "frigate", "--now", str(NOW)]
        with mock.patch.object(facts, "run_docker", side_effect=docker):
            self.assertEqual(facts.main(argv), 0)
        events_args = [a for a in calls if a[0] == "events"][0]
        self.assertNotIn("--filter", events_args, events_args)
        self.assertEqual(self.series()['beacon_docker_container_exit_seen{name="frigate"}'],
                         "0")

    def test_a_full_history_with_events_after_the_runs_start_is_noted(self):
        # Outside --replay. dockerd answers `docker events --since S --until
        # U` from its last 256 events, skipping (not stopping at) any newer
        # than U (moby's loadBufferedEvents: `continue`). Events land between
        # the moment the run takes as now and the read, so a read that ends
        # at now can return fewer than 256 from a full history, and the loss
        # goes unnoticed. Here frigate's kill and stop are gone, its die is
        # the oldest event kept, then 250 network events, then 5 more in the
        # 0.1 s after now.
        NS = 1000000000
        die = event("die", DIED, 14302557, exitCode="143")
        late = [dict(e, timeNano=e["timeNano"] + 50000000)
                for e in filler(5, NOW, "network")]
        stopped = [inspected(finished=REQUESTED, finished_nanos=957314206)]
        reads = []

        def dockerd(ring):
            def docker(args):
                if args[0] != "events":
                    return (json.dumps(stopped), 0, "")
                since = int(args[args.index("--since") + 1]) * NS
                until = int(args[args.index("--until") + 1]) * NS
                reads.append((since, until))
                kept = [e for e in ring[-256:]
                        if e["timeNano"] >= since and e["timeNano"] <= until]
                return ("".join(json.dumps(e) + "\n" for e in kept), 0, "")
            return docker

        def run(ring, now):
            argv = ["--textfile-dir", self.textfile_dir, "--state", self.state,
                    "--container", "frigate", "--now", str(now)]
            with mock.patch.object(facts, "run_docker", side_effect=dockerd(ring)):
                self.assertEqual(facts.main(argv), 0)
            return self.series()

        start = [event("start", STARTED, 412345678)]
        run(start, STARTED + 10)
        out = run([die] + filler(250, NOW - 3, "network") + late, NOW)
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "0",
            "a full history whose newest events came after the run began")
        self.assertEqual(self.requests(out), {})
        # Each read starts at the last run's now, before the streamed end
        # of the last read, so that end is read again from dockerd's kept
        # events (see the test below).
        self.assertEqual(reads[1][0], (STARTED + 10) * NS)

        # Positive control: 255 events, 5 of them after now, lose nothing.
        os.remove(self.state)
        reads.clear()
        run(start, STARTED + 10)
        out = run([die] + filler(249, NOW - 3, "network") + late, NOW)
        self.assertEqual(
            out['beacon_docker_container_exit_seen{name="frigate"}'], "1",
            "255 events read: nothing lost")

    def test_an_event_the_stream_dropped_is_read_again(self):
        # Outside --replay. A read ends READ_AHEAD past the run's now, so
        # dockerd streams its end: moby's getEvents returns on a timer at
        # --until, not at an event's time, and the publisher skips an event
        # a listener does not take within 100 ms. An event stamped just
        # before --until can miss that read. If the next read started at
        # --until, the event would be in neither, and no loss would be
        # noted. Here a `docker kill` (signal 9) is stamped 0.5 ms before
        # the first read's end and the stream drops it. The die comes 30 ms
        # after that end, and the next run, 30 s later, reads it.
        NS = 1000000000
        first = NOW - 30
        end = first + facts.READ_AHEAD
        kill = event("kill", end - 1, 999500000, signal="9")
        die = event("die", end, 30000000, exitCode="137")
        ring = [kill, die]
        up = [inspected(running=True, finished=None, exit_code=0)]
        killed = [inspected(finished=end, finished_nanos=30000000, exit_code=137)]
        reads = []

        def dockerd(inspect):
            def docker(args):
                if args[0] != "events":
                    return (json.dumps(inspect), 0, "")
                since = int(args[args.index("--since") + 1]) * NS
                until = int(args[args.index("--until") + 1]) * NS
                streamed = not reads
                reads.append((since, until))
                kept = [e for e in ring
                        if since <= e["timeNano"] <= until
                        and not (streamed and e is kill)]
                return ("".join(json.dumps(e) + "\n" for e in kept), 0, "")
            return docker

        def run(inspect, now):
            argv = ["--textfile-dir", self.textfile_dir, "--state", self.state,
                    "--container", "frigate", "--now", str(now)]
            with mock.patch.object(facts, "run_docker", side_effect=dockerd(inspect)):
                self.assertEqual(facts.main(argv), 0)
            return self.series()

        run(up, first)
        out = run(killed, NOW)
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="9"}':
                str(end - 1),
        }, "the kill the stream dropped, read again by the next run")
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertLessEqual(reads[1][0], kill["timeNano"], reads)

    def test_whether_the_exit_was_seen_is_written(self):
        # The die came through `docker events`: the exit was seen.
        out = self.run_script([inspected(exit_code=139)], [
            event("start", STARTED),
            event("die", DIED, exitCode="139"),
        ])
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        # Kept between runs that read no new events.
        out = self.run_script([inspected(exit_code=139)], [], now=NOW + 30)
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")

        # The state is lost (or dockerd restarted and lost its event
        # history, or it wrapped between runs): the container has exited
        # but no die was read. "No request" would then say nothing.
        os.remove(self.state)
        out = self.run_script([inspected(exit_code=139)], [], now=NOW + 60)
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "0")
        self.assertEqual(self.requests(out), {})

        # Started again: no exit since the last start, seen or not.
        restarted = NOW + 90
        out = self.run_script(
            [inspected(running=True, started=restarted, finished=DIED)],
            [event("start", restarted)], now=restarted + 10)
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "0")

    def test_docker_compose_down_is_reported_from_the_state(self):
        # Run 1: frigate is up.
        self.run_script([inspected(running=True, finished=None, exit_code=0)], [
            event("start", STARTED, 412345678),
        ])
        # `docker compose down` stops the container (kill, stop, die) and
        # removes it (destroy), so `docker inspect` no longer finds it. Its
        # last run comes from what the script kept: the start it saw, and
        # the die with its exit code. The kill came before the die, and the
        # stop is written at the kill's time.
        down = [
            event("kill", REQUESTED, 102938475, signal="15"),
            event("stop", DIED, 12448190),
            event("die", DIED, 14302557, exitCode="0"),
            event("destroy", DIED, 900000000),
        ]
        out = self.run_script([], down)
        self.assertEqual(out['beacon_docker_container_running{name="frigate"}'], "0")
        self.assertEqual(
            out['beacon_docker_container_started_seconds{name="frigate"}'], str(STARTED))
        self.assertEqual(
            out['beacon_docker_container_finished_seconds{name="frigate"}'], str(DIED))
        self.assertEqual(out['beacon_docker_container_exit_code{name="frigate"}'], "0")
        self.assertEqual(out['beacon_docker_container_oom_killed{name="frigate"}'], "0")
        self.assertEqual(out['beacon_docker_container_exit_seen{name="frigate"}'], "1")
        self.assertEqual(self.requests(out), {
            'beacon_docker_stop_requested_seconds{name="frigate",signal="15"}':
                str(REQUESTED),
            'beacon_docker_stop_requested_seconds{name="frigate",signal=""}':
                str(REQUESTED),
        })
        # Kept on later runs while it stays gone.
        later = self.run_script([], [], now=NOW + 30)
        self.assertEqual(
            {k: v for k, v in later.items() if "frigate" in k},
            {k: v for k, v in out.items() if "frigate" in k})

        # With nothing kept (a lost state), a gone container's last run is
        # not known, and nothing is written for it.
        os.remove(self.state)
        out = self.run_script([], down, now=NOW + 60)
        self.assertEqual([k for k in out if "frigate" in k], [])

    def test_a_removed_container_does_not_fail_the_run(self):
        # Outside --replay: `docker inspect` of a removed container prints
        # [] and exits 1 ("No such container"). That is an answer about the
        # container, not a Docker failure.
        def gone(args):
            if args[0] == "events":
                return ("", 0, "")
            return ("[]\n", 1, "Error response from daemon: No such container: frigate")

        argv = ["--textfile-dir", self.textfile_dir, "--state", self.state,
                "--container", "frigate", "--now", str(NOW)]
        with mock.patch.object(facts, "run_docker", side_effect=gone):
            self.assertEqual(facts.main(argv), 0, "a removed container is not a failed run")
        self.assertEqual(self.series()["beacon_docker_facts_written_seconds"], str(NOW))

        # Docker itself not answering still fails the run and writes
        # nothing, so the old file's old write time marks it stale.
        def down(args):
            if args[0] == "events":
                return ("", 0, "")
            return ("", 1, "Cannot connect to the Docker daemon at "
                           "unix:///var/run/docker.sock. Is the docker daemon running?")

        with mock.patch.object(facts, "run_docker", side_effect=down):
            self.assertEqual(facts.main(argv[:-1] + [str(NOW + 30)]), 1)
        self.assertEqual(self.series()["beacon_docker_facts_written_seconds"], str(NOW))

    def test_only_the_named_containers_are_kept(self):
        # `docker events` reports every container on the host. Only the
        # ones named with --container are kept in the state, and a name no
        # longer passed is dropped from it.
        self.run_script([inspected(), inspected(name="crm", running=True, finished=None)], [
            event("start", STARTED),
            event("start", STARTED, name="crm"),
            event("kill", REQUESTED, signal="1", name="crm"),
        ], containers=("frigate", "crm"))
        out = self.run_script([inspected()], [
            event("start", REQUESTED, name="beacon-dev"),
            event("kill", REQUESTED + 1, signal="15", name="beacon-dev"),
            event("die", REQUESTED + 2, exitCode="143", name="beacon-dev"),
        ], now=NOW + 30)
        with open(self.state) as f:
            kept = json.load(f)
        self.assertEqual(sorted(kept["containers"]), ["frigate"])
        self.assertFalse(any('"beacon-dev"' in k or '"crm"' in k for k in out), out)

    def test_write_atomically_creates_a_missing_directory(self):
        missing = os.path.join(self.tmp.name, "does", "not", "exist")
        target = os.path.join(missing, "beacon_docker_facts.prom")
        facts.write_atomically(target, "hello\n")
        with open(target) as f:
            self.assertEqual(f.read(), "hello\n")
        self.assertEqual(os.stat(target).st_mode & 0o777, 0o644)

    def test_output_is_written_atomically(self):
        target = os.path.join(self.textfile_dir, "beacon_docker_facts.prom")
        replaced = []
        real_replace = os.replace

        def spy(src, dst):
            # When the rename happens the whole file is already on disk,
            # under a name node_exporter does not read (only *.prom), in
            # the same directory so the rename cannot cross filesystems.
            with open(src) as f:
                body = f.read()
            replaced.append((src, dst, body))
            real_replace(src, dst)

        with mock.patch.object(facts.os, "replace", side_effect=spy):
            self.run_script([inspected()], [event("start", STARTED)])
        prom = [r for r in replaced if r[1] == target]
        self.assertEqual(len(prom), 1, "the .prom file is put in place by one rename")
        src, _, body = prom[0]
        self.assertEqual(os.path.dirname(src), self.textfile_dir)
        self.assertFalse(src.endswith(".prom"), src)
        self.assertIn("beacon_docker_facts_written_seconds", body)
        self.assertTrue(body.endswith("\n"))
        self.assertEqual(
            sorted(os.listdir(self.textfile_dir)), ["beacon_docker_facts.prom"],
            "no temp file is left behind")


if __name__ == "__main__":
    unittest.main()
