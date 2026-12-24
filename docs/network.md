# Hosts and network checks

A database, a mail server, an SSH port, a router or a printer has no web
page, so a target can name a machine instead of a URL: a **host target**.
The `network` plugin checks host targets, and only host targets, with two
metrics: `port` (does a TCP port accept a connection?) and `ping` (does
the host answer ICMP echo, how fast, and how many are lost?). No
`web-vitals` metric runs on a host target, and no `network` metric runs
on a URL target. The `network` plugin has no analysts yet.

## Host targets

A `[[target]]` sets exactly one of `url`, `host` and `heartbeat` (see
"[Heartbeats (cron jobs and backups)](heartbeats.md)"):

```toml
[[target]]
name = "orders-db"
host = "db.internal"   # a DNS name, an IPv4 address, or IPv6 bare or in brackets
port = 5432            # optional, 1-65535

[[target]]
name = "core-switch"
host = "10.0.0.1"      # no port: ping only
```

`port` runs when the target has a port, and `ping` runs on every host
target. A target has at most one port, so two services on one machine are
two targets. `host = "2001:db8::1"` and `host = "[2001:db8::1]"` are the
same target. A host target's address, as the dashboard, the API and every
alert show it, is its host, with `:port` when it has one: `db.internal`,
`db.internal:5432`, `[2001:db8::1]:22`.

Each of these skips its target with a warning, `target '<name>' is
invalid: <message>`, while the other targets load, as a bad URL does:

| Mistake | Message |
|---|---|
| more than one of `url`, `host` and `heartbeat` | `set only one of url, host and heartbeat` |
| none of `url`, `host` and `heartbeat` | `set url, host or heartbeat` |
| `port` beside `url` | `port applies to a host; a url carries its own port` |
| a port written into `host` (`host = "db.internal:5432"`) | `put the port in port = …, not in host` |
| a scheme in `host` (`host = "https://db.internal"`) | `host is a name or address, not a url` |
| a path or a space in `host` | `host must not contain / or spaces` |
| an empty `host` | `host must not be empty` |
| a `host` that is not a valid name or address | `invalid host: <why>` |
| `port = 0` | `port must be 1-65535` |

A `port` over 65535, or one that is not a whole number, is a TOML type
error, and like any type error it stops the whole file from loading. The
API gives the same messages as `400`s (see "[API](api.md)").

Name resolution goes through the system resolver, so `/etc/hosts` and the
machine's search domains apply as for any other tool; an IP address is used
as is and never looked up. A name that resolves to nothing is Down with
`dns resolution failed`.

## `network.port`

Resolves the host, then connects to each address it resolved to, in the
resolver's order, until one accepts, with the whole probe (resolution
included) bounded by the target's `timeout`. The connection is closed as
soon as it opens and nothing is sent, so the service sees no request to
log as garbage. Trying every address matters when a name resolves to IPv6
first on a network with no IPv6 route: the next address is tried rather
than the port reported Down. Sample: `connect_ms`.

- `interval` -- default `"30s"`.
- `degraded_above` -- a connect slower than this is Degraded. Unset by
  default: connect time is measured but never judged slow.

Verdict:

| Case | Outcome |
|---|---|
| An address accepted the connection | Up, with the connect time as latency |
| ... slower than `degraded_above` | Degraded |
| The name resolved to no address, or not before the `timeout` | Down: `dns resolution failed` |
| No address accepted, and one refused the connection | Down: `connection refused` |
| No address accepted or refused, and the `timeout` passed (or the operating system gave up waiting) | Down: `connection timed out` |
| Every address failed at once some other way (no route to the host, network unreachable) | Down: `could not connect: …` with the operating system's words for the first address's failure, such as `could not connect: No route to host (os error 113)` |

When addresses fail differently, a refusal outranks a timeout, and a
timeout outranks a failure that came at once: an address that fails at
once (an IPv6 address on a network with no IPv6 route) may say only that
BEACON's own network cannot reach it, so it never hides what another
address answered. Among failures of the same kind the first address's, in
the resolver's order, is the reason, as for `ping`. The number after `os
error` differs between Linux and macOS.
The headlines read `Port 5432 on db.internal: connection refused`, `Port
5432 on db.internal: could not connect: No route to host (os error 113)`,
`Port 5432 on db.internal is open again`, `Port 5432 on db.internal is slow to
connect (812 ms)` and `Port 5432 on db.internal connects quickly again`.
The target page's card reads `12 ms to connect`, or the reason when down.

A settings block that does not parse (an unknown key such as a misspelt
`degraded_abve`, or a value of the wrong type) fails the target with an
error naming `[target.settings.network.port]`, rather than falling back to
defaults that judge nothing slow.

## `network.ping`

Sends `count` ICMP echo requests, 200 ms apart, to the host's address
(an IP address as is) and waits for replies. When the name resolves to
several addresses, each is pinged in the resolver's order until one
replies. The target's `timeout`, counted from the first send, is shared:
before each address the time left is divided equally among the addresses
not yet tried, so a host with one address is given all of it, as before,
and a host with two gives the first half: a reply slower than that is not
waited for.
The samples are those of the address that replied. As for `port`, a host
with one dead address of two reads Up. A reply counts only when its
sequence number was sent in this run and it echoes this run's random
payload back, so another pinger on the same machine, or another of
BEACON's own targets, cannot be counted as this host's reply. Samples:
`rtt_ms` (the average round trip of the replies), `rtt_max_ms` and
`loss_pct`; with no reply at all, only `loss_pct` (100).

- `interval` -- default `"30s"`.
- `count` -- echo requests per check, default `5`, 1 to 20.
- `loss_degraded_pct` -- loss, in percent of requests unanswered, at or
  over which the host is Degraded, default `40`, 1 to 100.
- `degraded_above` -- an average round trip slower than this is Degraded.
  Unset by default: round trips are measured but never judged slow.

```toml
[target.settings.network.ping]
count             = 10
loss_degraded_pct = 20
degraded_above    = "150ms"
```

Verdict:

| Case | Outcome |
|---|---|
| Replies, with loss under `loss_degraded_pct` and the average under `degraded_above` | Up, with the average round trip as latency |
| Loss at or over `loss_degraded_pct`, or the average over `degraded_above` | Degraded |
| No reply at all from any address | Down: `no reply to 5 pings` (the count used) |
| No address replied, and BEACON could not ping the first one | Unmeasured, with the error |
| The name resolved to no address | Down: `dns resolution failed` |
| BEACON may not open an ICMP socket (below) | Unmeasured, naming `net.ipv4.ping_group_range` |
| Any other socket error | Unmeasured, with the error |

Loss is judged, not only silence: one reply in five is a failing link, not
a healthy host, so it is Degraded; only no reply at all is Down. The
headlines read `No reply from router.local to 5 pings`, `router.local is
losing 40% of pings` or `router.local answers pings slowly (312 ms)`,
whichever made it Degraded, `router.local answers pings again` and
`router.local answers pings normally again`. The target page's card reads
`18 ms · 0% loss`, or `no reply`.

A settings block that does not parse, or a `count` or `loss_degraded_pct`
out of range, fails the target with an error naming
`[target.settings.network.ping]`.

**A host that drops ICMP reads as Down on `ping`.** Many firewalls and
cloud security groups drop echo requests by default, and some routers
rate-limit their replies, which shows as loss. `ping` then reports Down
(or Degraded) while the host serves perfectly well. Allow ICMP echo from
BEACON to the host, or, where ping is not an option, give the target the
port of the service it runs and rely on `port`, which checks the service
itself. BEACON has no switch to turn one metric off, so `ping` keeps
reporting on such a host until ICMP is allowed.

## ICMP without privileges

`ping` uses an unprivileged **datagram ICMP socket** (`SOCK_DGRAM` with
`IPPROTO_ICMP`, or `IPPROTO_ICMPV6` for an IPv6 address), not a raw
socket. It needs no `CAP_NET_RAW` and no root, which is why the shipped
image, distroless and running as `nonroot` (uid and gid 65532), can ping
with no extra capability.

- **macOS** always allows these sockets.
- **Linux** allows them for the groups in the sysctl
  `net.ipv4.ping_group_range` (a range of group ids, `min max`).
  - **Docker 20.10 and later** set it to every group (`0 2147483647`)
    inside each container that has its own network namespace, so the
    shipped image pings out of the box. A container on `--network host`
    shares the host's network namespace, and so the host's value.
  - **systemd distributions** (systemd 243 and later, which covers
    current Debian, Ubuntu, Fedora and RHEL) set it to every group on the
    host.
  - The kernel's own default, `1 0`, allows no group. Check with
    `sysctl net.ipv4.ping_group_range`.

Where it is not allowed, open it for every group:

```bash
# On the host, now:
sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"
# and across reboots:
echo 'net.ipv4.ping_group_range = 0 2147483647' | sudo tee /etc/sysctl.d/60-ping.conf

# Or for the BEACON container only:
docker run --sysctl net.ipv4.ping_group_range="0 2147483647" ...
```

In Compose, put the same key under the service's `sysctls:`. In
Kubernetes, set it in the pod's `securityContext.sysctls`; it is one of
Kubernetes' safe sysctls, which a pod may set without the cluster allowing
unsafe ones. It only needs to include BEACON's group (65532 in the shipped
image), so `"65532 65532"` is enough if you would rather not open it to
every group.

> **Unprivileged LXC / user-namespace Docker (e.g. Proxmox LXC):**
> Inside an unprivileged container whose user namespace only maps 65,536 gids
> (`0..65535`), `sysctl -w net.ipv4.ping_group_range="0 2147483647"` fails with
> `Invalid argument`, and Docker may default the container's range to
> `65534 65534`. Set the range to BEACON's gid (`65532`) in `docker-compose.yml`
> instead:
>
> ```yaml
> services:
>   beacon:
>     sysctls:
>       net.ipv4.ping_group_range: "65532 65532"
> ```

**Where the socket is refused**, with `EACCES`, `EPERM` or, on a kernel
without datagram ICMP, `EPROTONOSUPPORT`, every `ping` probe is
Unmeasured, never Down: `ICMP is not permitted for BEACON's group; see
net.ipv4.ping_group_range`, with the OS's error. It is BEACON's own limit,
not the host's outage, so it never pages as one. As with any unmeasured
probe, after `failure_threshold` of them in a row BEACON sends a
`beacon_fault` alert (see "[Alerting behavior](alerting.md)"), which tells whoever runs
BEACON to allow the sysctl. `port` is unaffected: it needs no privilege.
