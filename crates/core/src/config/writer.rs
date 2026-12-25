//! Atomic, comment-preserving writes to `beacon.toml`.
//!
//! Rationale: the config file is the source of truth and customers hand-edit
//! it and keep it in version control. A write must therefore preserve their
//! comments and ordering (hence `toml_edit` rather than re-serialising), and
//! must never leave a truncated file if the process dies mid-write (hence
//! write-temp-then-rename, which is atomic on POSIX).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use toml_edit::{value, DocumentMut, Item, Table, TableLike};

use crate::config::edit::{set_or_remove, toml_value_to_item, update_item_in_place};
use crate::config::{ConfigError, EmailSection, ScopeSection, TargetSection};

/// Proposed replacement values for `[defaults]`.
///
/// `interval` and `connect_timeout` are `None` when omitted (neither is read
/// by any active ticker/plugin under `[defaults]`), leaving those keys as they
/// are on disk without writing dead keys. See `WebhookWrite` for the other
/// field with its own "leave unchanged" contract.
#[derive(Debug, Clone)]
pub struct DefaultsWrite {
    pub interval: Option<Duration>,
    pub timeout: Duration,
    pub connect_timeout: Option<Duration>,
    pub failure_threshold: u32,
    pub recovery_threshold: u32,
    pub degraded_threshold: u32,
    pub alert_cooldown: Duration,
}

/// What a settings write does with the webhook notifier.
///
/// An empty/absent webhook field in a PUT means "leave it unchanged," not
/// "delete it": deleting a notifier is a real, alert-silencing action and
/// must be something the operator does on purpose, not a side effect of
/// editing the probe interval on the same screen.
#[derive(Debug, Clone)]
pub enum WebhookWrite {
    /// Leave whatever webhook (if any) is currently configured.
    Unchanged,
    /// Replace the (at most one, today) configured webhook with this URL,
    /// leaving `follow_ups` untouched.
    Replace(String),
    /// Update `url` and/or `follow_ups` on the first configured webhook.
    Update {
        url: Option<String>,
        follow_ups: Option<bool>,
    },
}

/// What a settings write does with `[notifier.email]`.
///
/// Unlike the webhook, email can be removed from the settings screen: the
/// form sends `null` only from its explicit "Remove email" button, so a
/// removal is always something the operator did on purpose.
#[derive(Debug, Clone)]
pub enum EmailWrite {
    /// Leave `[notifier.email]` (or its absence) as it is.
    Unchanged,
    /// Replace `[notifier.email]`. `password: None` keeps the stored one.
    Replace { section: EmailSection },
    /// Delete `[notifier.email]`.
    Remove,
}

/// Writes targets and settings back to the config file.
pub struct ConfigWriter {
    path: PathBuf,
    lock: tokio::sync::Mutex<()>,
}

/// Proof that the holder holds one `ConfigWriter`'s lock. Only
/// `ConfigWriter::lock` makes one. The type does not say which writer: it
/// excludes other editors only when it comes from the writer they share,
/// which for the API is `AppState::writer` (`state.writer.lock()`).
pub struct ConfigGuard<'a> {
    /// Held only for its `Drop`, which releases the lock.
    _held: tokio::sync::MutexGuard<'a, ()>,
}

impl ConfigWriter {
    /// Build a writer for one config path.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Wait for, then take, the config lock. Held from reading the config
    /// through writing it and reloading, so concurrent edits apply one after
    /// another.
    pub async fn lock(&self) -> ConfigGuard<'_> {
        ConfigGuard {
            _held: self.lock.lock().await,
        }
    }

    /// The file's current modification time, used to detect external edits.
    pub fn mtime(&self) -> Result<SystemTime, ConfigError> {
        std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .map_err(|e| ConfigError::Read(self.path.clone(), e.to_string()))
    }

    /// Add a target, or replace the existing one with the same name.
    pub fn upsert_target(
        &self,
        expected_mtime: SystemTime,
        section: &TargetSection,
    ) -> Result<(), ConfigError> {
        let path = self.path.clone();
        let section = section.clone();
        self.edit(expected_mtime, move |doc| {
            let targets = target_array(doc, &path)?;
            let existing = targets
                .iter_mut()
                .find(|t| t.get("name").and_then(|n| n.as_str()) == Some(&section.name));
            match existing {
                Some(table) => write_target_fields(table, &section),
                None => targets.push(section_table(&section)),
            }
            Ok(())
        })
    }

    /// Remove the target with this name.
    pub fn remove_target(&self, expected_mtime: SystemTime, name: &str) -> Result<(), ConfigError> {
        let missing = name.to_string();
        let path = self.path.clone();
        self.edit(expected_mtime, move |doc| {
            let targets = target_array(doc, &path)?;
            let found = targets
                .iter()
                .position(|t| t.get("name").and_then(|n| n.as_str()) == Some(&missing));
            match found {
                Some(i) => {
                    targets.remove(i);
                    Ok(())
                }
                None => Err(ConfigError::UnknownTarget(missing.clone())),
            }
        })
    }

    /// Rename the target named `old_name` to `section.name` and write
    /// `section`'s fields onto it, atomically and in place.
    ///
    /// A rename must land in a single atomic write: two writes would leave a
    /// window where a failure of the second loses or duplicates the target.
    /// The table is edited where it stands, so the target keeps its position
    /// and the comments and unknown keys the operator wrote on it.
    ///
    /// Every other target that names `old_name` as its scope's `exporter`
    /// is pointed at the new name in the same write.
    pub fn rename_target(
        &self,
        expected_mtime: SystemTime,
        old_name: &str,
        section: &TargetSection,
    ) -> Result<(), ConfigError> {
        let path = self.path.clone();
        let old = old_name.to_string();
        let new = section.clone();
        self.edit(expected_mtime, move |doc| {
            let targets = target_array(doc, &path)?;

            let name_of = |t: &Table| t.get("name").and_then(|n| n.as_str()).map(str::to_owned);
            let Some(i) = targets
                .iter()
                .position(|t| name_of(t).as_deref() == Some(old.as_str()))
            else {
                return Err(ConfigError::UnknownTarget(old.clone()));
            };

            // Reject a rename onto a name another target already has, before
            // anything is mutated, so the write cannot silently merge two
            // targets into one.
            if targets
                .iter()
                .enumerate()
                .any(|(j, t)| j != i && name_of(t).as_deref() == Some(new.name.as_str()))
            {
                return Err(ConfigError::Target(
                    new.name.clone(),
                    "a target with this name already exists".into(),
                ));
            }

            let table = targets.get_mut(i).ok_or_else(|| {
                ConfigError::Parse(path.clone(), "target vanished during a rename".into())
            })?;
            write_target_fields(table, &new);
            // The scopes that name it as their exporter follow it to its new
            // name, in this same write. Each value is replaced in place, so a
            // comment on its line stays.
            if old != new.name {
                for (j, t) in targets.iter_mut().enumerate() {
                    // So do the scopes that name it as their exporter:
                    // left alone, they would name a target that is gone
                    // and their units and containers would go unchecked.
                    if j != i && names_exporter(t, &old) {
                        if let Some(scope) = t.get_mut("scope").and_then(Item::as_table_like_mut) {
                            set_or_remove(
                                scope,
                                "exporter",
                                Some(toml::Value::String(new.name.clone())),
                            );
                        }
                    }
                }
            }
            Ok(())
        })
    }

    /// Replace `[defaults]`, and optionally the configured webhook and email.
    ///
    /// `webhook: WebhookWrite::Unchanged` leaves whatever webhook
    /// configuration is already on disk untouched, including leaving it
    /// absent if none was configured — this method never deletes a webhook.
    /// `Replace` sets `url` on the first `[[notifier.webhook]]` table in
    /// place (keeping its other keys and comments), or adds one table when
    /// there is none; today's config format supports at most one, matching
    /// what `/api/settings` GET reports.
    ///
    /// `email` works the same way, except that `EmailWrite::Remove` deletes
    /// `[notifier.email]` (see `EmailWrite`).
    pub fn upsert_settings(
        &self,
        expected_mtime: SystemTime,
        defaults: &DefaultsWrite,
        webhook: &WebhookWrite,
        email: &EmailWrite,
    ) -> Result<(), ConfigError> {
        let path = self.path.clone();
        let defaults = defaults.clone();
        let webhook = webhook.clone();
        let email = email.clone();
        self.edit(expected_mtime, move |doc| {
            // Each key is written in place, so an inline comment on its line
            // survives, and a duration equal to the one on disk keeps the
            // operator's spelling.
            let defaults_table = defaults_table(doc, &path)?;
            if let Some(interval) = defaults.interval {
                set_duration(defaults_table, "interval", Some(interval));
            }
            set_duration(defaults_table, "timeout", Some(defaults.timeout));
            if let Some(connect_timeout) = defaults.connect_timeout {
                set_duration(defaults_table, "connect_timeout", Some(connect_timeout));
            }
            let int = |n: u32| Some(toml::Value::Integer(i64::from(n)));
            set_or_remove(
                defaults_table,
                "failure_threshold",
                int(defaults.failure_threshold),
            );
            set_or_remove(
                defaults_table,
                "recovery_threshold",
                int(defaults.recovery_threshold),
            );
            set_or_remove(
                defaults_table,
                "degraded_threshold",
                int(defaults.degraded_threshold),
            );
            set_duration(
                defaults_table,
                "alert_cooldown",
                Some(defaults.alert_cooldown),
            );

            match webhook {
                WebhookWrite::Unchanged => {}
                WebhookWrite::Replace(url) => replace_webhook_url(doc, &path, url)?,
                WebhookWrite::Update { url, follow_ups } => {
                    if let Some(url) = url {
                        replace_webhook_url(doc, &path, url)?;
                    }
                    if let Some(follow_ups) = follow_ups {
                        set_webhook_follow_ups(doc, &path, follow_ups)?;
                    }
                }
            }

            match email {
                EmailWrite::Unchanged => {}
                EmailWrite::Replace { section } => write_email(doc, &path, &section)?,
                EmailWrite::Remove => {
                    if let Some(notifier) = doc
                        .as_table_mut()
                        .get_mut("notifier")
                        .and_then(Item::as_table_like_mut)
                    {
                        notifier.remove("email");
                    }
                }
            }

            Ok(())
        })
    }

    /// Read, mutate, and atomically replace the document.
    fn edit<F>(&self, expected_mtime: SystemTime, mutate: F) -> Result<(), ConfigError>
    where
        F: FnOnce(&mut DocumentMut) -> Result<(), ConfigError>,
    {
        let current = self.mtime()?;
        // Staleness is mtime equality, not a content hash. That is sufficient
        // because the API serialises writes and re-fetches mtime before each
        // edit; on a filesystem with 1-second mtime resolution two writes
        // within the same second would be indistinguishable, which a content
        // hash would catch.
        if current != expected_mtime {
            return Err(ConfigError::StaleFile(self.path.clone()));
        }

        let text = std::fs::read_to_string(&self.path)
            .map_err(|e| ConfigError::Read(self.path.clone(), e.to_string()))?;
        let mut doc: DocumentMut = text.parse().map_err(|e: toml_edit::TomlError| {
            ConfigError::Parse(self.path.clone(), e.to_string())
        })?;

        mutate(&mut doc)?;

        // Temp file in the same directory so the rename stays on one
        // filesystem and is therefore atomic.
        let dir = self
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let tmp = dir.join(format!(".beacon.toml.{}.tmp", std::process::id()));

        std::fs::write(&tmp, doc.to_string())
            .map_err(|e| ConfigError::Write(self.path.clone(), e.to_string()))?;
        std::fs::rename(&tmp, &self.path)
            .map_err(|e| ConfigError::Write(self.path.clone(), e.to_string()))?;

        Ok(())
    }
}

/// Whether `table`'s `scope.exporter` names `name`, ignoring surrounding
/// spaces as the loader does.
fn names_exporter(table: &Table, name: &str) -> bool {
    table
        .get("scope")
        .and_then(Item::as_table_like)
        .and_then(|scope| scope.get("exporter"))
        .and_then(Item::as_str)
        .is_some_and(|exporter| exporter.trim() == name)
}

/// Build a `[[target]]` table for a new target.
fn section_table(section: &TargetSection) -> Table {
    let mut table = Table::new();
    table["name"] = value(section.name.clone());
    if let Some(url) = &section.url {
        table["url"] = value(url.clone());
    }
    if let Some(host) = &section.host {
        table["host"] = value(host.clone());
    }
    if let Some(port) = section.port {
        table["port"] = value(i64::from(port));
    }
    if let Some(token) = &section.heartbeat {
        table["heartbeat"] = value(token.clone());
    }
    if let Some(d) = section.interval {
        table["interval"] = value(humantime::format_duration(d).to_string());
    }
    if let Some(d) = section.timeout {
        table["timeout"] = value(humantime::format_duration(d).to_string());
    }
    if let Some(d) = section.connect_timeout {
        table["connect_timeout"] = value(humantime::format_duration(d).to_string());
    }
    if let Some(d) = section.degraded_above {
        table["degraded_above"] = value(humantime::format_duration(d).to_string());
    }
    if let Some(d) = section.alert_cooldown {
        table["alert_cooldown"] = value(humantime::format_duration(d).to_string());
    }
    if let Some(s) = section.expect_status {
        table["expect_status"] = value(i64::from(s));
    }
    if let Some(n) = section.failure_threshold {
        table["failure_threshold"] = value(i64::from(n));
    }
    if let Some(n) = section.recovery_threshold {
        table["recovery_threshold"] = value(i64::from(n));
    }
    if let Some(n) = section.degraded_threshold {
        table["degraded_threshold"] = value(i64::from(n));
    }
    if !section.settings.is_empty() {
        table["settings"] = settings_item(&section.settings);
    }
    if let Some(scope) = section.scope.as_ref().and_then(scope_item) {
        table["scope"] = scope;
    }
    table
}

/// The keys a `[target.scope]` table is written with: only the ones that
/// are set, `guest` and `exporter` when `Some`, `units` and `containers`
/// when not empty.
fn scope_keys(scope: &ScopeSection) -> Vec<(&'static str, toml::Value)> {
    let names = |list: &[String]| {
        toml::Value::Array(list.iter().cloned().map(toml::Value::String).collect())
    };
    let mut keys = Vec::new();
    if let Some(guest) = &scope.guest {
        keys.push(("guest", toml::Value::String(guest.clone())));
    }
    if let Some(node) = &scope.node {
        keys.push(("node", toml::Value::String(node.clone())));
    }
    if let Some(exporter) = &scope.exporter {
        keys.push(("exporter", toml::Value::String(exporter.clone())));
    }
    if !scope.units.is_empty() {
        keys.push(("units", names(&scope.units)));
    }
    if !scope.containers.is_empty() {
        keys.push(("containers", names(&scope.containers)));
    }
    keys
}

/// The `scope` item for a target that has none yet: a `[target.scope]`
/// table of its own, as the operator would write it, not an inline one.
/// `None` when the scope sets no key, so no empty header is written.
fn scope_item(scope: &ScopeSection) -> Option<Item> {
    let keys = scope_keys(scope);
    if keys.is_empty() {
        return None;
    }
    let mut table = Table::new();
    for (key, value) in &keys {
        table[*key] = toml_value_to_item(value);
    }
    Some(Item::Table(table))
}

/// The `settings` item for a target that has none yet: implicit tables, so
/// no empty `[target.settings]` header is written.
fn settings_item(settings: &BTreeMap<String, BTreeMap<String, toml::Value>>) -> Item {
    let mut settings_table = Table::new();
    settings_table.set_implicit(true);
    for (plugin, metrics) in settings {
        let mut plugin_table = Table::new();
        plugin_table.set_implicit(true);
        for (metric, raw) in metrics {
            plugin_table[metric] = toml_value_to_item(raw);
        }
        settings_table[plugin] = Item::Table(plugin_table);
    }
    Item::Table(settings_table)
}

/// Write `section`'s fields onto an existing `[[target]]` table in place.
/// Known keys are set or removed; `settings` and `scope` go through
/// `update_item_in_place`; every other key is left alone.
///
/// Encodings match `section_table`'s. A duration already on disk that
/// parses to the same value is left as the operator spelt it (`"60s"` stays
/// `"60s"` rather than becoming the re-formatted equal `"1m"`).
fn write_target_fields(table: &mut Table, section: &TargetSection) {
    set_or_remove(
        table,
        "name",
        Some(toml::Value::String(section.name.clone())),
    );
    // The address keys the section does not set are removed, so a kind
    // switch (between url, host and heartbeat) leaves no key of the old
    // kind behind.
    let text = |s: &Option<String>| s.clone().map(toml::Value::String);
    set_or_remove(table, "url", text(&section.url));
    set_or_remove(table, "host", text(&section.host));
    set_or_remove(
        table,
        "port",
        section.port.map(|p| toml::Value::Integer(i64::from(p))),
    );
    set_or_remove(table, "heartbeat", text(&section.heartbeat));
    set_duration(table, "interval", section.interval);
    set_duration(table, "timeout", section.timeout);
    set_duration(table, "connect_timeout", section.connect_timeout);
    set_duration(table, "degraded_above", section.degraded_above);
    set_duration(table, "alert_cooldown", section.alert_cooldown);
    let int = |n: Option<i64>| n.map(toml::Value::Integer);
    set_or_remove(
        table,
        "expect_status",
        int(section.expect_status.map(i64::from)),
    );
    set_or_remove(
        table,
        "failure_threshold",
        int(section.failure_threshold.map(i64::from)),
    );
    set_or_remove(
        table,
        "recovery_threshold",
        int(section.recovery_threshold.map(i64::from)),
    );
    set_or_remove(
        table,
        "degraded_threshold",
        int(section.degraded_threshold.map(i64::from)),
    );

    if section.settings.is_empty() {
        table.remove("settings");
    } else if !table.contains_key("settings") {
        table["settings"] = settings_item(&section.settings);
    } else {
        let desired = toml::Value::Table(
            section
                .settings
                .iter()
                .map(|(plugin, metrics)| {
                    let metrics = metrics
                        .iter()
                        .map(|(metric, raw)| (metric.clone(), raw.clone()))
                        .collect();
                    (plugin.clone(), toml::Value::Table(metrics))
                })
                .collect(),
        );
        update_item_in_place(&mut table["settings"], &desired);
    }

    // `[target.scope]` holds no key BEACON does not model (the loader
    // refuses one), so the table is the section's scope and nothing else:
    // a key that did not change keeps its line and comment, and a key the
    // scope does not set is removed.
    match &section.scope {
        None => {
            table.remove("scope");
        }
        Some(scope) if table.contains_key("scope") => {
            let mut desired: toml::Table = scope_keys(scope)
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect();
            // A list written empty (`units = []`) loads as no list. It is
            // still the operator's line, so it stays while the list is
            // empty, and a save that leaves the scope alone changes nothing.
            for key in ["units", "containers"] {
                let written_empty = table["scope"]
                    .get(key)
                    .and_then(Item::as_array)
                    .is_some_and(toml_edit::Array::is_empty);
                if written_empty && !desired.contains_key(key) {
                    desired.insert(key.to_string(), toml::Value::Array(Vec::new()));
                }
            }
            update_item_in_place(&mut table["scope"], &toml::Value::Table(desired));
        }
        Some(scope) => {
            if let Some(item) = scope_item(scope) {
                table["scope"] = item;
            }
        }
    }
}

/// Set a humantime duration key, or remove it when `None`. An existing
/// value that already parses to `duration` is left untouched.
fn set_duration(table: &mut dyn TableLike, key: &str, duration: Option<Duration>) {
    let unchanged = match (table.get(key).and_then(Item::as_str), duration) {
        (Some(existing), Some(d)) => humantime::parse_duration(existing).ok() == Some(d),
        _ => false,
    };
    if unchanged {
        return;
    }
    set_or_remove(
        table,
        key,
        duration.map(|d| toml::Value::String(humantime::format_duration(d).to_string())),
    );
}

/// `defaults`, created as an empty `[defaults]` table if absent.
///
/// A `[defaults]` section and an inline `defaults = { ... }` are both edited
/// where they stand, so keys BEACON does not model survive either form. A
/// `defaults` that is not a table at all is refused rather than overwritten:
/// `Config::load` rejects such a file, and replacing it would destroy a line
/// the operator wrote.
fn defaults_table<'a>(
    doc: &'a mut DocumentMut,
    path: &Path,
) -> Result<&'a mut dyn TableLike, ConfigError> {
    if doc.as_table().get("defaults").is_none() {
        doc["defaults"] = Item::Table(Table::new());
    }
    doc.get_mut("defaults")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| {
            ConfigError::Parse(
                path.to_path_buf(),
                "`defaults` is not a table; write it as [defaults] before editing \
                 settings through the API"
                    .into(),
            )
        })
}

/// Set the first webhook's `url`, adding a webhook if none is configured.
///
/// Only `url` is BEACON's: the webhook's other keys (`follow_ups` among
/// them) and comments, and every other key under `notifier` (email among
/// them), stay as the operator wrote them. Each form `Config::load`
/// accepts is edited where it stands: a `[notifier]` table or an inline
/// `notifier = { ... }`, holding `[[notifier.webhook]]` tables or an inline
/// `webhook = [{ ... }]` list. A `notifier` or `webhook` of any other shape
/// is refused rather than overwritten.
fn replace_webhook_url(doc: &mut DocumentMut, path: &Path, url: String) -> Result<(), ConfigError> {
    let refused = |what: &str| {
        ConfigError::Parse(
            path.to_path_buf(),
            format!("{what}; fix it before editing the webhook through the API"),
        )
    };

    if doc.as_table().get("notifier").is_none() {
        let mut table = Table::new();
        table.set_implicit(true);
        doc["notifier"] = Item::Table(table);
    }
    // A `[notifier]` section takes `[[notifier.webhook]]` tables; an inline
    // table can only hold an inline list.
    let sectioned = doc.as_table().get("notifier").is_some_and(Item::is_table);
    let notifier = doc
        .get_mut("notifier")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| refused("`notifier` is not a table"))?;

    if notifier.get("webhook").is_none() {
        let empty = if sectioned {
            Item::ArrayOfTables(toml_edit::ArrayOfTables::new())
        } else {
            Item::Value(toml_edit::Value::Array(toml_edit::Array::new()))
        };
        notifier.insert("webhook", empty);
    }
    let url_value = Some(toml::Value::String(url.clone()));
    match notifier.get_mut("webhook") {
        Some(Item::ArrayOfTables(webhooks)) => match webhooks.get_mut(0) {
            Some(existing) => set_or_remove(existing, "url", url_value),
            None => {
                let mut table = Table::new();
                table["url"] = value(url);
                webhooks.push(table);
            }
        },
        Some(Item::Value(toml_edit::Value::Array(webhooks))) => match webhooks.get_mut(0) {
            Some(toml_edit::Value::InlineTable(existing)) => {
                set_or_remove(existing, "url", url_value);
            }
            Some(_) => return Err(refused("`notifier.webhook` is not a list of tables")),
            None => {
                let mut table = toml_edit::InlineTable::new();
                table.insert("url", url.into());
                webhooks.push(table);
            }
        },
        _ => return Err(refused("`notifier.webhook` is not a list of tables")),
    }
    Ok(())
}

/// Set `follow_ups` on the first configured webhook table in place.
/// No-op when no webhook is configured.
fn set_webhook_follow_ups(
    doc: &mut DocumentMut,
    path: &Path,
    follow_ups: bool,
) -> Result<(), ConfigError> {
    let refused = |what: &str| {
        ConfigError::Parse(
            path.to_path_buf(),
            format!("{what}; fix it before editing the webhook through the API"),
        )
    };
    let Some(notifier) = doc.get_mut("notifier") else {
        return Ok(());
    };
    let notifier = notifier
        .as_table_like_mut()
        .ok_or_else(|| refused("`notifier` is not a table"))?;
    let Some(webhook) = notifier.get_mut("webhook") else {
        return Ok(());
    };
    let val = Some(toml::Value::Boolean(follow_ups));
    match webhook {
        Item::ArrayOfTables(webhooks) => {
            if let Some(existing) = webhooks.get_mut(0) {
                set_or_remove(existing, "follow_ups", val);
            }
        }
        Item::Value(toml_edit::Value::Array(webhooks)) => match webhooks.get_mut(0) {
            Some(toml_edit::Value::InlineTable(existing)) => {
                set_or_remove(existing, "follow_ups", val);
            }
            Some(_) => return Err(refused("`notifier.webhook` is not a list of tables")),
            None => {}
        },
        _ => return Err(refused("`notifier.webhook` is not a list of tables")),
    }
    Ok(())
}

/// The `[notifier]` table, created (implicit, so no empty `[notifier]`
/// header is written) if absent.
///
/// A `notifier` that is present but not a `[notifier]` table (an inline
/// `notifier = { ... }`) is refused rather than overwritten, so writing
/// email can never drop a webhook configured beside it.
fn notifier_table<'a>(doc: &'a mut DocumentMut, path: &Path) -> Result<&'a mut Table, ConfigError> {
    if doc.as_table().get("notifier").is_none() {
        let mut table = Table::new();
        table.set_implicit(true);
        doc["notifier"] = Item::Table(table);
    }
    doc["notifier"].as_table_mut().ok_or_else(|| {
        ConfigError::Parse(
            path.to_path_buf(),
            "`notifier` is not a [notifier] table; write it as one before editing email \
             through the API"
                .into(),
        )
    })
}

/// Write `section` over `[notifier.email]`, in place when it exists so the
/// customer's comments and key order survive.
///
/// Every key is written except `port`, `username` and `password` when
/// `None`: `port` and `username` are then removed, while a `password` key
/// already in the file is kept as it was (`password: None` means "keep the
/// stored one", and it may be absent there because the environment supplies
/// it).
///
/// `follow_ups` is never written: the settings screen neither shows nor
/// sends it, so `section.follow_ups` is not the operator's choice, and the
/// key the file holds is left as it is.
fn write_email(
    doc: &mut DocumentMut,
    path: &Path,
    section: &EmailSection,
) -> Result<(), ConfigError> {
    let notifier = notifier_table(doc, path)?;
    if !matches!(notifier.get("email"), Some(item) if item.is_table_like()) {
        notifier["email"] = Item::Table(Table::new());
    }
    let email = notifier
        .get_mut("email")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| {
            ConfigError::Parse(path.to_path_buf(), "`notifier.email` is not a table".into())
        })?;

    email.insert("host", value(section.host.clone()));
    match section.port {
        Some(port) => {
            email.insert("port", value(i64::from(port)));
        }
        None => {
            email.remove("port");
        }
    }
    email.insert("security", value(section.security.tag()));
    match &section.username {
        Some(username) => {
            email.insert("username", value(username.clone()));
        }
        None => {
            email.remove("username");
        }
    }
    if let Some(password) = &section.password {
        email.insert("password", value(password.clone()));
    }
    email.insert("from", value(section.from.clone()));
    let mut to = toml_edit::Array::new();
    for address in &section.to {
        to.push(address.clone());
    }
    email.insert("to", value(to));
    Ok(())
}

/// The `[[target]]` array, created empty if absent.
///
/// Takes the config path so a malformed document names the file the operator
/// actually has to fix, rather than a hardcoded default.
fn target_array<'a>(
    doc: &'a mut DocumentMut,
    path: &Path,
) -> Result<&'a mut toml_edit::ArrayOfTables, ConfigError> {
    // `as_table().get` sees root-level value keys, which `contains_key` does
    // not. A root `target = "..."` must be refused rather than overwritten:
    // indexing it would panic, and assigning over it would destroy a line the
    // customer wrote. Note a `target` key appearing after a table header
    // belongs to that table, not the root, and is simply ignored by the loader.
    match doc.as_table().get("target") {
        Some(item) if !item.is_array_of_tables() => {
            return Err(ConfigError::Parse(
                path.to_path_buf(),
                "`target` is present at the top level but is not an array of \
                 [[target]] tables; fix or remove it before editing targets \
                 through the API"
                    .into(),
            ));
        }
        Some(_) => {}
        None => {
            doc["target"] = Item::ArrayOfTables(toml_edit::ArrayOfTables::new());
        }
    }

    doc["target"].as_array_of_tables_mut().ok_or_else(|| {
        ConfigError::Parse(
            path.to_path_buf(),
            "target is not an array of tables".into(),
        )
    })
}
