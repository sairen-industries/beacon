//! In-place edits of a `toml_edit` document.
//!
//! Rationale: a customer's beacon.toml is hand-written and version-controlled,
//! so a GUI edit must change only the values it was asked to, keeping every
//! comment, key order and key BEACON does not model.

use toml_edit::{Item, TableLike};

/// Write `new` over `item`, keeping formatting.
///
/// Both table-like (a `[table]`, an inline table, or dotted keys): recurse
/// key by key — keys in `new` are updated or inserted, keys absent from
/// `new` are removed. A value whose new value is equal to the old one is
/// left untouched. Otherwise: the value is replaced, and the old value's
/// decor (prefix whitespace, suffix comment) is carried onto the new one.
pub fn update_item_in_place(item: &mut Item, new: &toml::Value) {
    if let (Some(table), toml::Value::Table(new_table)) = (item.as_table_like_mut(), new) {
        let stale: Vec<String> = table
            .iter()
            .map(|(key, _)| key.to_string())
            .filter(|key| !new_table.contains_key(key))
            .collect();
        for key in stale {
            table.remove(&key);
        }
        for (key, value) in new_table {
            set_or_remove(table, key, Some(value.clone()));
        }
        return;
    }

    match item.as_value_mut() {
        Some(old) => {
            if value_eq(old, new) {
                return;
            }
            let mut replacement = toml_value_to_edit_value(new);
            *replacement.decor_mut() = old.decor().clone();
            *old = replacement;
        }
        // A table (or array of tables) replaced by a plain value: there is
        // no value decor to carry, so the item is simply replaced.
        None => *item = toml_value_to_item(new),
    }
}

/// Set `key` on `table` in place (keeping the old value's decor), or remove
/// it when `value` is `None`.
pub fn set_or_remove(table: &mut dyn TableLike, key: &str, value: Option<toml::Value>) {
    match value {
        None => {
            table.remove(key);
        }
        Some(value) => match table.get_mut(key) {
            Some(item) if !item.is_none() => update_item_in_place(item, &value),
            _ => {
                table.insert(key, toml_value_to_item(&value));
            }
        },
    }
}

/// Whether an existing document value already holds `new`.
///
/// Compared by meaning, not by text, so `0x10` and `16` are equal and the
/// operator's spelling is kept.
fn value_eq(old: &toml_edit::Value, new: &toml::Value) -> bool {
    match (old, new) {
        (toml_edit::Value::String(a), toml::Value::String(b)) => a.value() == b,
        (toml_edit::Value::Integer(a), toml::Value::Integer(b)) => a.value() == b,
        (toml_edit::Value::Float(a), toml::Value::Float(b)) => {
            a.value() == b || (a.value().is_nan() && b.is_nan())
        }
        (toml_edit::Value::Boolean(a), toml::Value::Boolean(b)) => a.value() == b,
        (toml_edit::Value::Datetime(a), toml::Value::Datetime(b)) => a.value() == b,
        (toml_edit::Value::Array(a), toml::Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| value_eq(x, y))
        }
        (toml_edit::Value::InlineTable(a), toml::Value::Table(b)) => {
            a.len() == b.len()
                && b.iter()
                    .all(|(k, y)| a.get(k).is_some_and(|x| value_eq(x, y)))
        }
        _ => false,
    }
}

/// Convert a parsed `toml::Value` into a `toml_edit` document item.
///
/// `settings` is read with the plain `toml` crate (it is opaque to the core,
/// deserialised only by the metric that owns it) but written back with
/// `toml_edit` (to preserve the rest of the document's comments and
/// formatting), so a value round-tripping through an API write has to cross
/// from one crate's value type to the other's by hand — there is no `From`
/// impl between them.
pub(crate) fn toml_value_to_item(value: &toml::Value) -> Item {
    Item::Value(toml_value_to_edit_value(value))
}

/// Convert a parsed `toml::Value` into a `toml_edit::Value`.
///
/// `Datetime` needs no conversion at all: `toml::Value::Datetime` and
/// `toml_edit::Value::Datetime` both wrap the exact same `toml_datetime::Datetime`
/// type (`toml_edit` re-exports it via `pub use toml_datetime::*;`, and the
/// lockfile pins one `toml_datetime` version for both), so a round-trip
/// through `.to_string().parse()` would be pure risk for no gain — including
/// the earlier version of this function, whose `unwrap_or` on a parse failure
/// would have silently written an empty datetime into a customer's config.
pub(crate) fn toml_value_to_edit_value(value: &toml::Value) -> toml_edit::Value {
    match value {
        toml::Value::String(s) => toml_edit::Value::from(s.clone()),
        toml::Value::Integer(i) => toml_edit::Value::from(*i),
        toml::Value::Float(f) => toml_edit::Value::from(*f),
        toml::Value::Boolean(b) => toml_edit::Value::from(*b),
        toml::Value::Datetime(d) => toml_edit::Value::from(*d),
        toml::Value::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for item in items {
                arr.push(toml_value_to_edit_value(item));
            }
            toml_edit::Value::Array(arr)
        }
        toml::Value::Table(map) => {
            let mut inline = toml_edit::InlineTable::new();
            for (k, v) in map {
                inline.insert(k, toml_value_to_edit_value(v));
            }
            toml_edit::Value::InlineTable(inline)
        }
    }
}
