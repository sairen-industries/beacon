// What the edit form sends for a target's plugin settings and URL.
//
// Rationale: the edit form pre-fills what is configured, so a naive submit
// would resend every loaded value. That rewrites values the operator never
// touched, and a value the form shows as text (an array, a number) can come
// back as a string and change its TOML type. So only a value whose JSON
// differs from the loaded one is sent, a blanked key goes as `null`, and an
// untouched URL is left out: the loaded URL is redacted, and sending it back
// would drop the credentials and query the server kept. Pure here, the form
// in ../targets.ts and ../settings-form.ts, so those cases have unit tests.

import type { TargetKind } from "./target-kind";

/// A target's plugin settings: plugin id -> metric id -> field -> value.
export type SettingsValues = Record<string, Record<string, Record<string, unknown>>>;

function own<T>(obj: Record<string, T> | undefined, key: string): T | undefined {
  return obj !== undefined && Object.prototype.hasOwnProperty.call(obj, key) ? obj[key] : undefined;
}

function loadedValue(loaded: SettingsValues, plugin: string, metric: string, key: string): unknown {
  return own(own(own(loaded, plugin), metric), key);
}

/// The settings to submit for an edit, or `null` when there is nothing to
/// send. `edited` is what the form collected; `nulls` lists the
/// `[plugin, metric, key]` fields left blank that ../lib/target-form.ts's
/// `blankRule` removes.
export function settingsPatch(
  loaded: SettingsValues,
  edited: SettingsValues,
  nulls: Array<[string, string, string]>,
): Record<string, Record<string, Record<string, unknown>>> | null {
  const out: Record<string, Record<string, Record<string, unknown>>> = {};
  let any = false;
  const put = (plugin: string, metric: string, key: string, value: unknown): void => {
    out[plugin] ??= {};
    out[plugin][metric] ??= {};
    out[plugin][metric][key] = value;
    any = true;
  };

  for (const [plugin, metrics] of Object.entries(edited)) {
    for (const [metric, keys] of Object.entries(metrics)) {
      for (const [key, value] of Object.entries(keys)) {
        const before = loadedValue(loaded, plugin, metric, key);
        if (before !== undefined && JSON.stringify(before) === JSON.stringify(value)) continue;
        put(plugin, metric, key, value);
      }
    }
  }

  // A key that was never set has nothing to remove; `null` for it would be
  // a no-op on the server, so it is not sent at all.
  for (const [plugin, metric, key] of nulls) {
    if (loadedValue(loaded, plugin, metric, key) === undefined) continue;
    put(plugin, metric, key, null);
  }

  return any ? out : null;
}

/// A configured value as the text its input is pre-filled with. An array
/// (a hand-written TOML list) shows comma-separated; an unset key is blank.
export function fieldText(value: unknown): string {
  if (value == null) return "";
  if (Array.isArray(value)) return value.map(String).join(", ");
  return String(value);
}

/// The configured value to collect for a field whose text is `raw`, or
/// `undefined` when the field was edited or nothing was loaded. While the
/// text still equals what `fieldText` pre-filled, the loaded value itself
/// comes back, so an array or number shown as text keeps its type and
/// `settingsPatch` drops it as unchanged.
export function untouchedValue(loaded: unknown, raw: string): unknown {
  if (loaded === undefined) return undefined;
  return raw.trim() === fieldText(loaded).trim() ? loaded : undefined;
}

/// The URL to submit for an edit: `undefined` (leave it out, keeping the
/// configured URL) when the field still holds the loaded text, or is blank:
/// a blank URL keeps the configured one, as every other blank field does.
/// `loaded` is `null` when the target's config could not be loaded.
export function urlToSend(loaded: string | null, current: string): string | undefined {
  const typed = current.trim();
  if (typed === "") return undefined;
  return typed === loaded ? undefined : typed;
}

/// Whether the URL input is required: for the Website kind only, and then
/// on the add form, or on an edit of a target configured with no URL (a
/// host or heartbeat target, `configuredKind` "host" or "heartbeat",
/// switching to Website: a blank URL would leave it what it was). Any other
/// edit keeps the configured URL when the field is left blank, so the
/// browser must not refuse a blank one before `urlToSend` sees it; and a
/// hidden URL field must never block a Host or Heartbeat save.
export function urlRequired(
  existingName: string | undefined,
  kind: TargetKind,
  configuredKind?: string,
): boolean {
  return kind === "url" && (!existingName || configuredKind === "host" || configuredKind === "heartbeat");
}
