// Generated from BEACON's Rust API types by crates/core/tests/generated_types_are_current.rs. Do not edit.
// Regenerate: BEACON_WRITE_GENERATED=1 cargo test -p beacon-core --test generated_types_are_current

/**
 * What one analyst is doing for one target, as an operator reads it.
 *
 * An empty signals list looks the same whether an analyst is learning,
 * broken or simply has nothing to say; this tells them apart. Advisory
 * like everything an analyst produces: never a health verdict.
 */
export type AnalystStatus = { "state": "learning", seen: number, needed: number, } | { "state": "ready" } | { "state": "not_applicable", missing: Array<string>, } | { "state": "disabled", reason: string, };

/**
 * One analyst's status for one target, as `GET /api/targets/{id}/analysts`
 * returns it.
 */
export type AnalystStatusEntry = { 
/**
 * The plugin that declared the analyst.
 */
plugin: string, 
/**
 * The analyst's id within that plugin.
 */
analyst: string, 
/**
 * What it is doing for this target.
 */
status: AnalystStatus, };

/**
 * An answer to a clean stop's "Planned?", naming its incident the way the
 * alert's `incident` object does.
 */
export type AnswerInput = { 
/**
 * Target id.
 */
target_id: string, 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * The incident's start, RFC 3339 with any offset.
 */
started_at: string, 
/**
 * "planned" | "not_planned"
 */
answer: string, 
/**
 * Who answered ("ops, mobile"): 1 to 64 characters, stored as
 * given. BEACON has one shared token, so it cannot tell callers apart.
 */
answered_by: string, };

/**
 * An answer, who gave it and when.
 */
export type AnswerView = { 
/**
 * "planned" | "not_planned"
 */
answer: string, 
/**
 * The `answered_by` the caller gave, as given.
 */
by: string, 
/**
 * RFC 3339.
 */
at: string, };

/**
 * One change event behind a diagnosis.
 *
 * `action` and `actor` are part of the HTTP contract for any client of the
 * API. The bundled GUI does not read them: its change line draws `at`,
 * `source` and `summary`, and a summary already names who asked where the
 * source knows.
 */
export type ChangeEventView = { 
/**
 * RFC 3339.
 */
at: string, 
/**
 * Which source saw it ("proxmox", "docker").
 */
source: string, 
/**
 * "start" | "stop" | "shutdown" | "reboot" | "migrate" | "kill:<signal>"
 */
action: string, 
/**
 * Who asked, when the source knows.
 */
actor: string | null, 
/**
 * One line for a person to read.
 */
summary: string, };

/**
 * Default thresholds and timings.
 */
export type DefaultsView = { 
/**
 * Legacy `[defaults] interval`, as a human duration. It has no effect:
 * each metric runs on its own `interval` setting, or its default.
 * Reported so an API client can see it; the Settings page does not
 * show it.
 */
interval: string, 
/**
 * Total request timeout.
 */
timeout: string, 
/**
 * Fallback TCP connect deadline, as a human duration.
 */
connect_timeout: string, 
/**
 * Consecutive failures before alarming.
 */
failure_threshold: number, 
/**
 * Consecutive successes before reporting recovery.
 */
recovery_threshold: number, 
/**
 * Consecutive samples required to cross the Up/Degraded latency line.
 */
degraded_threshold: number, 
/**
 * Minimum gap between alarms for one target.
 */
alert_cooldown: string, };

/**
 * Which Prometheus exporter answered on a host.
 */
export type DetectedExporterPlatform = "node_exporter" | "windows_exporter";

/**
 * Email settings as the form submits them.
 */
export type EmailInput = { 
/**
 * SMTP server host name.
 */
host: string, 
/**
 * SMTP port; the security's default when absent.
 */
port?: number, 
/**
 * "starttls", "tls" or "none".
 */
security: string, 
/**
 * SMTP username. Blank or absent means none.
 */
username?: string, 
/**
 * Blank or absent keeps the stored password.
 */
password?: string, 
/**
 * The mailbox alerts come from.
 */
from: string, 
/**
 * Every mailbox alerts go to.
 */
to: Array<string>, };

/**
 * Email settings without the password.
 */
export type EmailView = { 
/**
 * SMTP server host name.
 */
host: string, 
/**
 * SMTP port: the configured one, or the security's default.
 */
port: number, 
/**
 * "starttls", "tls" or "none".
 */
security: string, 
/**
 * SMTP username, when one is configured.
 */
username: string | null, 
/**
 * The mailbox alerts come from.
 */
from: string, 
/**
 * Every mailbox alerts go to.
 */
to: Array<string>, 
/**
 * Whether a password is in effect, from the file or the environment.
 */
password_set: boolean, };

/**
 * What `POST /api/targets/probe-exporter` found on a host.
 */
export type ExporterProbeResponse = { found: boolean, url: string | null, platform: DetectedExporterPlatform | null, has_services: boolean, };

/**
 * What kind of input a settings field needs.
 */
export type FieldKind = "duration" | { "integer": { min: number, max: number, } } | "text" | "bool";

/**
 * One historical probe.
 */
export type HistoryEntry = { 
/**
 * When the probe completed, RFC 3339.
 */
at: string, 
/**
 * Outcome tag.
 */
outcome: string, 
/**
 * HTTP status, absent for a transport failure or an unmeasured or
 * skipped probe.
 */
status: number | null, 
/**
 * Why it was down, degraded, unmeasured or skipped, as readable text
 * (a stored `DownReason` is rendered as `last_reason` renders it);
 * absent when the probe gave none.
 */
reason: string | null, 
/**
 * Round-trip latency.
 */
latency_ms: number | null, 
/**
 * Samples recorded with this probe, keyed by name.
 */
samples: { [key in string]: number }, };

/**
 * What the cause verifier found about one incident.
 */
export type IncidentCauseView = { 
/**
 * "crash" | "clean_stop" | "planned" | "unknown"; "unknown" while
 * `pending`.
 */
cause: string, 
/**
 * True while the diagnosis is still being made.
 */
pending: boolean, 
/**
 * One line per piece of evidence, for a person to read.
 */
evidence: Array<string>, 
/**
 * The change event that explains the incident, plus the change events
 * in the target's scope within the evidence window before it began,
 * oldest first.
 */
changes: Array<ChangeEventView>, 
/**
 * The names of other targets that went down with it.
 */
also_down: Array<string>, 
/**
 * The operator's answer to a clean stop's "Planned?", the latest one
 * given; null until answered.
 */
answer: AnswerView | null, };

/**
 * One incident or BEACON fault for one (target, plugin, metric).
 */
export type IncidentView = { 
/**
 * "incident" or "beacon_fault".
 */
kind: string, 
/**
 * Target id.
 */
target: string, 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * RFC 3339.
 */
started_at: string, 
/**
 * RFC 3339; null while ongoing.
 */
ended_at: string | null, 
/**
 * Always "down" for an incident; null for a BEACON fault.
 */
worst: string | null, 
/**
 * Readable, as `/api/status`'s `last_reason`.
 */
reason: string | null, 
/**
 * The cause verifier's diagnosis; null when the incident has none (a
 * BEACON fault never has one).
 */
cause: IncidentCauseView | null, };

/**
 * One metric's confirmed state and latest probe, for one target.
 */
export type MetricStatus = { 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * Confirmed health state tag; "unknown" if never evaluated.
 */
state: string, 
/**
 * When the metric entered that state, RFC 3339. A Down counts from the
 * first failing probe of its current down run, as its alert does (after
 * Down, Degraded and Down again, later than its incident's start); any
 * other state from the probe that confirmed it.
 */
since: string | null, 
/**
 * When the most recent probe completed, RFC 3339.
 */
last_probe_at: string | null, 
/**
 * Most recent outcome tag.
 */
last_outcome: string | null, 
/**
 * Most recent round-trip latency.
 */
last_latency_ms: number | null, 
/**
 * Samples from the most recent probe, keyed by name. A `BTreeMap` so key
 * order is stable between polls.
 */
samples: { [key in string]: number }, 
/**
 * Why the latest probe was down, unmeasured or skipped, readable;
 * `None` after a success.
 */
last_reason: string | null, 
/**
 * When the open BEACON fault began, RFC 3339; `None` when none is open.
 * A BEACON fault is BEACON's own inability to measure, never the site's
 * state.
 */
beacon_fault_since: string | null, 
/**
 * The metric's declared samples, in declared order, each with its unit
 * and label. The dashboard's chart opens on the first of them present
 * in `samples` (the latest probe), else on the first declared;
 * `samples` above is a sorted map and cannot carry this order.
 */
declared_samples: Array<SampleView>, };

/**
 * A notifier without its secret.
 */
export type NotifierSummary = { 
/**
 * Notifier kind, e.g. "webhook".
 */
kind: string, 
/**
 * Whether one is configured.
 */
configured: boolean, 
/**
 * Host only, so the user can tell which endpoint it is.
 */
host: string | null, };

/**
 * One metric's report line.
 */
export type ReportMetric = { 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * Percent of measured time not down; null when nothing was measured.
 */
uptime_pct: number | null, 
/**
 * Seconds measured: the window minus unknown, BEACON fault and pruned
 * time.
 */
measured_secs: number, 
/**
 * Seconds down.
 */
down_secs: number, 
/**
 * Incidents that started in the window.
 */
incidents: number, 
/**
 * Of those, the ones whose worst state was down.
 */
down_incidents: number, 
/**
 * Mean duration of incidents that ended in the window; null if none did.
 */
mttr_secs: number | null, 
/**
 * Longest incident overlapping the window, an ongoing one measured to
 * `to`; null if none overlapped.
 */
longest_secs: number | null, };

/**
 * Every configured target's report over one window.
 */
export type ReportResponse = { 
/**
 * Window start as served, RFC 3339 UTC.
 */
from: string, 
/**
 * Window end as served (clipped to now), RFC 3339 UTC.
 */
to: string, 
/**
 * One entry per configured target, in `/api/status` order.
 */
targets: Array<ReportTarget>, };

/**
 * One target's report: its headline, then one line per metric.
 */
export type ReportTarget = { 
/**
 * Target name, which is also its id.
 */
name: string, 
/**
 * Percent of measured time not down; null when nothing was measured.
 */
uptime_pct: number | null, 
/**
 * Seconds measured: time any of its metrics was measured (the union of
 * its metric lines' measured time), so one metric's unknown or fault
 * time counts while another metric was measured.
 */
measured_secs: number, 
/**
 * Seconds down; two metrics down at once count once.
 */
down_secs: number, 
/**
 * Incidents that started in the window.
 */
incidents: number, 
/**
 * Of those, the ones whose worst state was down.
 */
down_incidents: number, 
/**
 * Mean duration of incidents that ended in the window; null if none did.
 */
mttr_secs: number | null, 
/**
 * Longest incident overlapping the window, an ongoing one measured to
 * `to`; null if none overlapped.
 */
longest_secs: number | null, 
/**
 * One entry per applicable (plugin, metric), in `/api/status` order.
 */
metrics: Array<ReportMetric>, };

/**
 * One declared sample as the dashboard reads it: the stored name, its unit
 * and the name a person reads.
 */
export type SampleView = { 
/**
 * Stored name, the key in `samples` and in history rows.
 */
name: string, 
/**
 * What the number measures.
 */
unit: Unit, 
/**
 * The name a person reads.
 */
label: string, };

/**
 * `[target.scope]` as the API shows and takes it: the five keys the
 * config accepts, and no other.
 */
export type ScopeFields = { 
/**
 * A Proxmox guest, `<node>/<ct|vm>/<vmid>`, as in "pve1/ct/101".
 */
guest: string | null, 
/**
 * A Proxmox node name, as in "pve1".
 */
node: string | null, 
/**
 * The name of the host target whose exporter reports `units` and
 * `containers`.
 */
exporter: string | null, 
/**
 * systemd units on that host.
 */
units: Array<string>, 
/**
 * Docker containers on that host.
 */
containers: Array<string>, };

/**
 * One bucket of a series.
 */
export type SeriesPointView = { 
/**
 * Bucket start, RFC 3339, a multiple of `bucket_secs` since the epoch.
 */
at: string, 
/**
 * Smallest reading in the bucket.
 */
min: number, 
/**
 * Mean of the bucket's readings.
 */
avg: number, 
/**
 * Largest reading in the bucket.
 */
max: number, 
/**
 * How many readings the bucket holds.
 */
count: number, };

/**
 * One sample's readings over a range, bucketed for a chart.
 */
export type SeriesResponse = { 
/**
 * The range served: `24h`, `7d` or `30d`.
 */
range: string, 
/**
 * Width of each bucket, in seconds.
 */
bucket_secs: number, 
/**
 * Buckets with at least one reading, oldest first.
 */
points: Array<SeriesPointView>, };

/**
 * One configurable field, rendered and validated by the shell.
 *
 * `metric_id` names which metric's `[target.settings.<plugin>.<metric>]`
 * block this field writes into. Without it the shell would have to guess
 * which of a plugin's several metrics a given key belongs to -- and a wrong
 * guess writes the operator's value to a TOML table the metric never reads,
 * which is a silent no-op, not a loud error. Added alongside the
 * schema-driven settings form (Task 9) that is this field's only consumer.
 */
export type SettingsField = { key: string, label: string, kind: FieldKind, help: string | null, metric_id: string, 
/**
 * The default as a person would type it (`"30s"`, `"90"`, `"true"`);
 * None when the setting has none. The target form shows it as the
 * placeholder of a blank field, since a blank field uses it.
 */
default: string | null, };

/**
 * Settings as the GUI submits them.
 *
 * The webhook field is write-only in both directions (see the module
 * doc comment): absent or empty means "leave the configured webhook, if
 * any, unchanged" -- never "delete it." Deleting a notifier is a real,
 * alert-silencing action and must not be a side effect of an operator
 * saving the probe interval on the same form.
 */
export type SettingsInput = { 
/**
 * Fallback probe interval, as a human duration such as "30s". Absent
 * keeps the configured `[defaults] interval`, or its absence: no
 * ticker reads it, so the Settings page need not send it.
 */
interval?: string, 
/**
 * Fallback total request timeout.
 */
timeout: string, 
/**
 * Legacy fallback TCP connect timeout. Absent or blank leaves the key
 * untouched without writing a dead `connect_timeout` under `[defaults]`.
 */
connect_timeout?: string, 
/**
 * Fallback consecutive-failure threshold.
 */
failure_threshold: number, 
/**
 * Fallback consecutive-recovery threshold.
 */
recovery_threshold: number, 
/**
 * Fallback consecutive-degraded-sample threshold.
 */
degraded_threshold: number, 
/**
 * Fallback minimum gap between alerts.
 */
alert_cooldown: string, 
/**
 * Replacement webhook URL. Absent or blank means "leave unchanged."
 */
webhook_url?: string, 
/**
 * Enable or disable cause-verifier follow-ups on the first configured
 * webhook. Absent leaves the configured `follow_ups` value unchanged.
 */
webhook_follow_ups?: boolean, 
/**
 * Absent: unchanged. Object: replace. `null`: remove.
 */
email?: EmailInput | null, };

/**
 * The settings screen's payload.
 */
export type SettingsResponse = { 
/**
 * Fallbacks applied to targets that omit a value.
 */
defaults: DefaultsView, 
/**
 * Configured webhooks, without their URLs. Email is `email`.
 */
notifiers: Array<NotifierSummary>, 
/**
 * Whether the first configured webhook sends cause-verifier follow-ups.
 * `false` when no webhook is configured.
 */
webhook_follow_ups: boolean, 
/**
 * `[notifier.email]` without its password; `null` when not configured.
 */
email: EmailView | null, };

/**
 * One episode of advisory signals. Informs; never a verdict.
 */
export type SignalEntry = { 
/**
 * Target the episode is about.
 */
target: string, 
/**
 * When the episode's first signal was observed, RFC 3339.
 */
first_at: string, 
/**
 * When the episode's latest signal was observed, RFC 3339.
 */
last_at: string, 
/**
 * How many signals the episode holds.
 */
count: number, 
/**
 * Plugin whose analyst produced it.
 */
plugin: string, 
/**
 * Analyst id within that plugin.
 */
analyst: string, 
/**
 * "info", "warning" or "critical".
 */
severity: string, 
/**
 * One-line summary.
 */
summary: string, 
/**
 * Optional longer explanation.
 */
detail: string | null, };

/**
 * A silence as the GUI submits it.
 */
export type SilenceInput = { 
/**
 * Target name; null or absent silences every target.
 */
target?: string, 
/**
 * RFC 3339 with any offset; absent means now.
 */
starts_at?: string, 
/**
 * RFC 3339 with any offset. Give this or `duration`, not both.
 */
ends_at?: string, 
/**
 * A humantime duration such as "1h"; used when `ends_at` is absent.
 */
duration?: string, 
/**
 * Why; at most 200 characters.
 */
reason?: string, };

/**
 * A silence as the API reports it.
 */
export type SilenceView = { 
/**
 * Row id, for `DELETE /api/silences/{id}`.
 */
id: number, 
/**
 * Target name, or null for every target.
 */
target: string | null, 
/**
 * RFC 3339, UTC.
 */
starts_at: string, 
/**
 * RFC 3339, UTC; exclusive.
 */
ends_at: string, 
/**
 * Why, as given by whoever created it.
 */
reason: string | null, 
/**
 * "active" or "upcoming".
 */
status: string, };

/**
 * A target's configuration as the GUI sees it: identity plus resolved tuning.
 *
 * These are the resolved values (after `[defaults]`), which is what
 * `to_section` on the write side treats as "the current configuration" when
 * merging an edit that omitted a field — so the edit form (via
 * `GET /api/targets`) and the dashboard report identical values.
 */
export type TargetConfig = { 
/**
 * Target name, which is also its id.
 */
name: string, 
/**
 * What the target points at (`Address::display`): a URL with
 * credentials removed, `host` / `host:port`, or the literal
 * `heartbeat` (never the token).
 */
address: string, 
/**
 * The address kind: `"url"`, `"host"` or `"heartbeat"`.
 */
kind: string, 
/**
 * Resolved probe interval, as a human duration.
 */
interval: string, 
/**
 * Resolved total request timeout, as a human duration.
 */
timeout: string, 
/**
 * Resolved consecutive-failure threshold.
 */
failure_threshold: number, 
/**
 * Resolved consecutive-recovery threshold.
 */
recovery_threshold: number, 
/**
 * Resolved consecutive-degraded-sample threshold.
 */
degraded_threshold: number, 
/**
 * Resolved minimum gap between alerts, as a human duration.
 */
alert_cooldown: string, };

/**
 * A target as configured in its own `[[target]]` section, for the edit form.
 *
 * Not resolved against `[defaults]`: an override the section does not set
 * is `null`, so the form can tell "not set" from "set to the default".
 */
export type TargetConfigView = { 
/**
 * The target's name; also its id.
 */
name: string, 
/**
 * The configured URL with userinfo, query and fragment removed; `""`
 * for a host or heartbeat target.
 */
url: string, 
/**
 * True when `url` is not the configured URL: something was hidden.
 * Always false for a host or heartbeat target.
 */
url_redacted: boolean, 
/**
 * The address kind, as `Address::kind` names it: `"url"`, `"host"`
 * or `"heartbeat"`. A section the daemon skips reads as `"host"` with
 * a `host` and no `url`, as `"heartbeat"` with a `heartbeat` and
 * neither, else as `"url"`.
 */
kind: string, 
/**
 * The configured host, as written; `None` for a URL target, even one
 * whose section also carries a stray `host` (a URL names its host).
 */
host: string | null, 
/**
 * The configured port; `None` when unset and for a URL target, even
 * one whose section also carries a stray `port` (a URL carries its
 * own port; a save from the form drops the stray key).
 */
port: number | null, 
/**
 * `"/ping/<token>"` when the section has a valid heartbeat address,
 * else `None`. A section the daemon skips for another reason (a
 * duplicate name or token, a zero interval, timeout or threshold)
 * still shows its path, but that path does not check this target in
 * until the section is fixed; `/api/status` lists only the targets
 * that run. The only API response that carries a token (behind the
 * API token): the operator copies it into the job.
 */
ping_path: string | null, 
/**
 * Legacy target-wide probe interval, as humantime text such as "30s".
 * It has no effect: each metric runs on its own `interval` setting, or
 * its default. Reported so an API client can see it; the edit form
 * does not show it, and a save keeps it.
 */
interval: string | null, 
/**
 * Per-target total request timeout override, as humantime text.
 */
timeout: string | null, 
/**
 * Legacy `[[target]]` TCP connect timeout, as humantime text. It has
 * no effect: the live value is `settings.web-vitals.uptime`'s (see
 * `Config::into_targets`). Reported so an API client can see it; the
 * edit form does not show it, and a save keeps it.
 */
connect_timeout: string | null, 
/**
 * Legacy `[[target]]` degraded-latency threshold, as humantime text.
 * No effect, like `connect_timeout`; the live value is a plugin
 * setting.
 */
degraded_above: string | null, 
/**
 * Legacy `[[target]]` expected status code. No effect, like
 * `connect_timeout`; the live value is a plugin setting.
 */
expect_status: number | null, 
/**
 * Per-target consecutive-failure threshold override.
 */
failure_threshold: number | null, 
/**
 * Per-target consecutive-recovery threshold override.
 */
recovery_threshold: number | null, 
/**
 * Per-target consecutive-degraded-sample threshold override.
 */
degraded_threshold: number | null, 
/**
 * Per-target minimum gap between alerts override, as humantime text.
 */
alert_cooldown: string | null, 
/**
 * `[target.scope]` as written: what stands behind the target, for the
 * cause verifier. `None` when the section has no such table. One the
 * daemon reports (see `Config::into_targets`) still shows here, so the
 * form can show what the file says.
 */
scope: ScopeFields | null, 
/**
 * `plugin_id -> metric_id -> {field: value}`, converted from TOML.
 *
 * No settings field is secret today. A secret field kind added later
 * must be redacted here, as `/api/settings` treats webhook URLs.
 */
settings: Record<string, Record<string, Record<string, unknown>>>, };

/**
 * A target as the GUI submits it.
 */
export type TargetInput = { 
/**
 * Unique, non-empty name; also the target's id.
 */
name: string, 
/**
 * Endpoint to probe.
 *
 * A create gives exactly one of `url`, `host` and `heartbeat: true`
 * (none is a 400, `give a url, a host or heartbeat`; more than one is
 * a 400, `give a url, a host or heartbeat, not more than one`). On an
 * edit, a `url` makes the target a URL target. Omitted with `host`
 * and `heartbeat` also omitted means "keep the configured address":
 * the config view redacts credentials and query, so the form cannot
 * send the URL back and only sends one the operator typed. That holds
 * across a rename.
 */
url?: string, 
/**
 * Machine to check, by DNS name or IP address (IPv6 bare or in
 * brackets), with no scheme, path or port. On an edit it makes the
 * target a host target, with the port as `port` says.
 */
host?: string, 
/**
 * TCP port on the host, 1-65535. Only beside a host: a number with a
 * `url` or `heartbeat` is a 400, and `null` there is ignored.
 *
 * On an edit of a host target, with or without `host` sent, a number
 * sets the port, `null` removes it, and absent keeps the configured
 * one. A `host` sent to a URL or heartbeat target starts with no
 * port unless a number is sent.
 */
port?: number | null, 
/**
 * True makes this a heartbeat target: a create mints its token, an
 * edit of a heartbeat target keeps it, an edit of a URL or host target
 * mints one, replacing any stray `heartbeat` key its section carries.
 * With `url` or `host`: 400. False counts as not given.
 */
heartbeat?: boolean, 
/**
 * Legacy target-wide probe interval, as a human duration such as
 * "30s". It has no effect: each metric runs on its own `interval`
 * setting, or its default. Accepted and stored so an API client can
 * still set it; absent keeps the configured value.
 */
interval?: string, 
/**
 * Optional per-target total request timeout override. Here and in the
 * thresholds and `alert_cooldown` below, absent keeps the configured
 * value and `null` removes it, so the default applies.
 */
timeout?: string | null, 
/**
 * Optional per-target TCP connect timeout override.
 */
connect_timeout?: string, 
/**
 * Optional per-target degraded-latency threshold override.
 */
degraded_above?: string, 
/**
 * Optional exact status code expected.
 */
expect_status?: number, 
/**
 * Optional per-target consecutive-failure threshold override.
 */
failure_threshold?: number | null, 
/**
 * Optional per-target consecutive-recovery threshold override.
 */
recovery_threshold?: number | null, 
/**
 * Optional per-target consecutive-degraded-sample threshold override.
 */
degraded_threshold?: number | null, 
/**
 * Optional per-target minimum gap between alerts override, as a human
 * duration such as "1h".
 */
alert_cooldown?: string | null, 
/**
 * `[target.scope]`: what stands behind the target, for the cause
 * verifier. Absent keeps the configured table, `null` removes it, and
 * an object replaces the whole table. Every name is trimmed and blank
 * ones are dropped first; a scope that then names nothing removes the
 * table, as `null` does. A scope the daemon would report or ignore is
 * a 400 whose message has `[target.scope]` in it: a `guest` that is
 * not `<node>/<ct|vm>/<vmid>`, a `node` with `/` or empty, both `guest`
 * and `node`, `units` or `containers` with no
 * `exporter`, an `exporter` with neither, or an `exporter` that is not
 * a running target. A key other than the five is a 422.
 */
scope?: ScopeFields | null, 
/**
 * Per-metric settings, keyed `plugin_id -> metric_id -> field -> value`.
 *
 * This is what the schema-driven settings form submits: the shell
 * renders `UiManifest::settings_schema` as form fields and packs the
 * result into this shape before PUTting it here. Omitted means
 * unchanged at every level: a plugin, a metric or a field the
 * submission does not name keeps whatever is on disk (see
 * `merge_with_existing`), so editing one plugin's settings can never
 * silently wipe another plugin's hand-written config.
 *
 * A field sent as JSON `null` is cleared: the key is removed from
 * `beacon.toml`, and a metric table or plugin block left empty by that
 * is removed too. `null` for a field that is not set is a no-op.
 */
settings?: Record<string, Record<string, Record<string, unknown | null>>>, };

/**
 * One target as the dashboard sees it: its config plus every metric's state.
 *
 * Deliberately has no target-level state: an "overall" rollup would force an
 * arbitrary choice between metrics, and each metric view reads its own.
 */
export type TargetStatus = { 
/**
 * One entry per applicable (plugin, metric), in registry order.
 */
metrics: Array<MetricStatus>, 
/**
 * Target name, which is also its id.
 */
name: string, 
/**
 * What the target points at (`Address::display`): a URL with
 * credentials removed, `host` / `host:port`, or the literal
 * `heartbeat` (never the token).
 */
address: string, 
/**
 * The address kind: `"url"`, `"host"` or `"heartbeat"`.
 */
kind: string, 
/**
 * Resolved probe interval, as a human duration.
 */
interval: string, 
/**
 * Resolved total request timeout, as a human duration.
 */
timeout: string, 
/**
 * Resolved consecutive-failure threshold.
 */
failure_threshold: number, 
/**
 * Resolved consecutive-recovery threshold.
 */
recovery_threshold: number, 
/**
 * Resolved consecutive-degraded-sample threshold.
 */
degraded_threshold: number, 
/**
 * Resolved minimum gap between alerts, as a human duration.
 */
alert_cooldown: string, };

/**
 * A target's uptime over the last 24 hours, 7 days and 30 days.
 */
export type TargetUptime = { 
/**
 * Keyed "24h", "7d" and "30d".
 */
windows: { [key in string]: UptimeSpan }, };

/**
 * One notifier's result for a test alert.
 */
export type TestResult = { 
/**
 * The notifier's kind, e.g. "webhook" or "email".
 */
kind: string, 
/**
 * The host it delivers to, so the user can tell which one it is.
 */
host: string | null, 
/**
 * Whether the test alert was delivered.
 */
ok: boolean, 
/**
 * The delivery error, when `ok` is false. Never contains a secret:
 * `NotifyError`'s text names the notifier and the transport problem.
 */
error: string | null, };

/**
 * One incident on a metric's timeline, with its cause.
 */
export type TimelineIncident = { 
/**
 * RFC 3339.
 */
started_at: string, 
/**
 * The cause verifier's category; null with no finished diagnosis.
 */
cause: string | null, };

/**
 * One metric's timeline.
 */
export type TimelineMetric = { 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * State segments covering exactly `from`..`to`, oldest first.
 */
segments: Array<TimelineSegment>, 
/**
 * BEACON fault intervals, clipped to the window.
 */
faults: Array<TimelineSpan>, 
/**
 * Incidents overlapping the window (ongoing ones always), oldest
 * first. BEACON faults are in `faults`, never here. Part of the HTTP
 * contract (the spec has `/api/timeline` carry the category) for any
 * client of the API; the bundled home page does not draw it.
 */
incidents: Array<TimelineIncident>, };

/**
 * Every configured target's per-metric timeline over one window.
 *
 * `range`, and each metric's `plugin` and `metric`, are part of the HTTP
 * contract (spec section 4) for any client of the API. The bundled home
 * page does not read them: it draws one rolled-up bar per target within
 * `from`..`to`, and it asked for the range itself.
 */
export type TimelineResponse = { 
/**
 * The range served: `24h`, `7d` or `30d`.
 */
range: string, 
/**
 * Window start, RFC 3339.
 */
from: string, 
/**
 * Window end, RFC 3339.
 */
to: string, 
/**
 * One entry per configured target, in `/api/status` order.
 */
targets: Array<TimelineTarget>, };

/**
 * One stretch of a metric's timeline in a single state.
 */
export type TimelineSegment = { 
/**
 * RFC 3339.
 */
from: string, 
/**
 * RFC 3339.
 */
to: string, 
/**
 * "up" | "degraded" | "down" | "unknown"
 */
state: string, };

/**
 * One interval, from and to in RFC 3339.
 */
export type TimelineSpan = { 
/**
 * RFC 3339.
 */
from: string, 
/**
 * RFC 3339.
 */
to: string, };

/**
 * One target's timeline.
 */
export type TimelineTarget = { 
/**
 * Target name, which is also its id.
 */
name: string, 
/**
 * One entry per applicable (plugin, metric), in `/api/status` order.
 */
metrics: Array<TimelineMetric>, };

/**
 * What a plugin contributes to the dashboard: its nav label, its settings
 * form and the address kinds that form applies to. Its metrics are drawn
 * on the target page by the UI's metric views (`METRIC_VIEWS`), not by
 * panels declared here.
 */
export type UiManifest = { plugin_id: string, 
/**
 * Label for the plugin's nav entry.
 */
nav_label: string, settings_schema: Array<SettingsField>, 
/**
 * The address kinds (`Address::kind`) this plugin's metrics can apply
 * to. The target form shows a plugin's settings only for these kinds.
 */
target_kinds: Array<string>, };

/**
 * What a sample's number measures, so the dashboard can print it with its
 * unit instead of guessing from the sample's name.
 */
export type Unit = "ms" | "seconds" | "hours" | "bytes" | "percent" | "per_second" | "days" | "count" | "check";

/**
 * Uptime for one (target, plugin, metric) over the last day, week and month.
 */
export type UptimeEntry = { 
/**
 * Target id.
 */
target: string, 
/**
 * Plugin that owns the metric.
 */
plugin: string, 
/**
 * Metric id, unique within its plugin.
 */
metric: string, 
/**
 * One window per range.
 */
windows: UptimeWindows, };

/**
 * One window's roll-up, as `/api/reports` gives it for the same window.
 */
export type UptimeSpan = { 
/**
 * Percentage of measured time the target had no check Down; null when
 * nothing was measured.
 */
pct: number | null, 
/**
 * Seconds any of its checks was measured.
 */
measured_secs: number, 
/**
 * Seconds any of its checks was Down; two at once count once.
 */
down_secs: number, };

/**
 * Counted probes in one window.
 */
export type UptimeWindow = { 
/**
 * Probes that were up or degraded.
 */
up: number, 
/**
 * Probes that were up, degraded or down.
 */
counted: number, 
/**
 * `up / counted * 100`, or `None` when nothing was counted.
 */
pct: number | null, };

/**
 * The three uptime windows, keyed as the dashboard's range buttons are.
 */
export type UptimeWindows = { 
/**
 * The last 24 hours.
 */
"24h": UptimeWindow, 
/**
 * The last 7 days.
 */
"7d": UptimeWindow, 
/**
 * The last 30 days.
 */
"30d": UptimeWindow, };

/**
 * What `POST /api/targets/probe-url` found on the first hop.
 */
export type UrlProbeResponse = { 
/**
 * HTTP status code returned by the first hop, if reachable.
 */
status: number | null, 
/**
 * True when the first hop returned a 3xx redirect with a valid http(s) Location.
 */
redirected: boolean, 
/**
 * Resolved redirect target URL (credentials redacted), when `redirected` is true.
 */
location: string | null, 
/**
 * True when redirecting from `http://` to `https://`.
 */
scheme_upgrade: boolean, };
