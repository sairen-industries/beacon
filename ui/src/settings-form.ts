// Schema-driven settings form: renders SettingsField[] as inputs, validates
// them per FieldKind, and collects the values the target PUT sends.
//
// Rationale (design spec, "Settings are schema-driven rather than
// hand-written forms" -- docs/superpowers/specs/
// 2026-09-22-beacon-plugin-architecture-design.md:332-334): a plugin
// describes its fields once in Rust; this module is the one place that
// knowledge turns into DOM. Without it, every new plugin needs a bespoke
// hand-written form before an operator can configure it through the GUI at
// all, which is the exact gap this module closes.
//
// On the edit form each field pre-fills from the target's configured value.
// A blank field uses the default, which its placeholder shows (the
// manifest's `SettingsField.default`, else the kind hint); emptying a
// configured field removes it on save (`nulls()`, decided by
// lib/target-form.ts's `blankRule`). A bool is a three-way select,
// "Default (on|off)", "On" and "Off", since a checkbox cannot say "use the
// default". A field the operator leaves as loaded collects its loaded value
// unchanged, so ../lib/settings-patch.ts can drop it rather than resend an
// array or number re-read from text.

import type { FieldKind, SettingsField } from "./api";
import { fieldError, showFieldError } from "./components/field-error";
import { fieldText, untouchedValue } from "./lib/settings-patch";
import { blankRule, defaultPlaceholder } from "./lib/target-form";

/// One rendered field: its wrapping element plus enough to read/validate/
/// pack its current value.
interface RenderedField {
  field: SettingsField;
  wrapper: HTMLDivElement;
  control: HTMLInputElement | HTMLSelectElement;
  errorEl: HTMLElement;
  /// The configured value, `undefined` when the key is not set.
  loaded: unknown;
}

function kindLabel(kind: FieldKind): string {
  if (kind === "duration") return "duration, e.g. \"1h\" or \"90s\"";
  if (kind === "text") return "text";
  if (kind === "bool") return "true or false";
  if (typeof kind === "object" && "integer" in kind) {
    return `whole number from ${kind.integer.min} to ${kind.integer.max}`;
  }
  return "value";
}

/// Human duration syntax accepted by Rust's `humantime` crate on the server:
/// one or more "<number><unit>" pairs, e.g. "90s", "1h", "1h30m". Validated
/// client-side only to catch an obvious typo before a round trip; the server
/// remains the authority (see api.ts's ApiError path for what happens when
/// this check passes something the server still rejects).
const DURATION_RE = /^(\d+(ns|us|µs|ms|s|m|h|d|w|y))+$/;

/// The first option of a bool's select: "Default (on)", "Default (off)",
/// or "Default" when the field declares none.
function boolDefaultText(value: string | null): string {
  if (value === "true") return "Default (on)";
  if (value === "false") return "Default (off)";
  return "Default";
}

/// A bool field's select: "" (the default), "true" and "false", on the
/// configured choice when there is one.
function boolSelect(field: SettingsField, currentValue: unknown): HTMLSelectElement {
  const select = document.createElement("select");
  for (const [value, text] of [
    ["", boolDefaultText(field.default)],
    ["true", "On"],
    ["false", "Off"],
  ]) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = text;
    select.appendChild(option);
  }
  select.value = currentValue === true ? "true" : currentValue === false ? "false" : "";
  return select;
}

/// Build one labeled control for a settings field, matching the existing
/// field/field-row/input DOM shape from targets.ts and settings.ts so it
/// picks up the same CSS.
function renderField(field: SettingsField, currentValue: unknown): RenderedField {
  const wrapper = document.createElement("div");
  wrapper.className = "field";

  const labelEl = document.createElement("label");
  const inputId = `settings-schema-field-${field.metric_id}-${field.key}`;
  labelEl.textContent = field.label;
  labelEl.htmlFor = inputId;
  wrapper.appendChild(labelEl);

  const row = document.createElement("div");
  row.className = "field-row";

  let control: HTMLInputElement | HTMLSelectElement;
  if (field.kind === "bool") {
    control = boolSelect(field, currentValue);
  } else {
    const input = document.createElement("input");
    if (typeof field.kind === "object" && "integer" in field.kind) {
      input.type = "number";
      input.min = String(field.kind.integer.min);
      input.max = String(field.kind.integer.max);
      input.step = "1";
    } else {
      input.type = "text";
    }
    input.value = fieldText(currentValue);
    input.placeholder = defaultPlaceholder(field.default, kindLabel(field.kind));
    control = input;
  }
  control.id = inputId;
  control.name = `${field.metric_id}.${field.key}`;
  row.appendChild(control);
  wrapper.appendChild(row);

  if (field.help) {
    const help = document.createElement("p");
    help.className = "note";
    help.textContent = field.help;
    wrapper.appendChild(help);
  }

  // The field's error sits under it and is announced when it appears.
  const errorEl = fieldError(inputId);
  wrapper.appendChild(errorEl);

  return { field, wrapper, control, errorEl, loaded: currentValue };
}

/// A rendered settings form for one plugin's `settings_schema` (or part of
/// it).
export interface SettingsFormHandle {
  /// The form section's root element; append this into the caller's form.
  element: HTMLElement;
  /// Validate every field per its `FieldKind` and, if all pass, return the
  /// values packed as `{ [metricId]: { [key]: value } }`. Returns `null` and
  /// shows inline errors when validation fails -- the caller should not
  /// submit in that case. A blank field is not collected.
  collect(): Record<string, Record<string, unknown>> | null;
  /// The `[pluginId, metricId, key]` of every blank field that `blankRule`
  /// removes: one with a configured value.
  nulls(): Array<[string, string, string]>;
  /// Take the form out of use (`false`) or back into it. A disabled input
  /// is barred from the browser's constraint validation, so a hidden form's
  /// invalid value can never silently block the enclosing form's submit.
  setEnabled(enabled: boolean): void;
}

/// How `renderSettingsForm` heads each metric's group: `headingLevel` is the
/// heading's level below its caller's own heading, and `idPrefix` keeps the
/// heading ids of two forms for the same plugin apart.
export interface SettingsFormOptions {
  headingLevel: 3 | 4;
  idPrefix: "main" | "advanced";
}

/// `fields` split by `metric_id`, in the order each metric first appears;
/// a metric's fields keep their schema order.
function groupByMetric(fields: SettingsField[]): { metric: string; fields: SettingsField[] }[] {
  const groups: { metric: string; fields: SettingsField[] }[] = [];
  for (const f of fields) {
    const group = groups.find((g) => g.metric === f.metric_id);
    if (group) group.fields.push(f);
    else groups.push({ metric: f.metric_id, fields: [f] });
  }
  return groups;
}

/// Render `fields` (plugin `pluginId`'s `settings_schema`, or part of it)
/// as a form section, each metric's fields under that metric's name,
/// "<plugin> / <metric>", as its card is titled on the target page. Only
/// where each field sits changes: `collect` and `nulls` read the fields in
/// schema order, so what is saved is the same. `currentValues` is that plugin's configured
/// settings, `{ [metricId]: { [key]: value } }` from `GET
/// /api/targets/{id}/config`, used to pre-fill; pass `{}` when unknown,
/// which also means no blank field sends `null`.
export function renderSettingsForm(
  pluginId: string,
  fields: SettingsField[],
  currentValues: Record<string, Record<string, unknown>>,
  options: SettingsFormOptions = { headingLevel: 3, idPrefix: "main" },
): SettingsFormHandle {
  const element = document.createElement("div");

  if (fields.length === 0) {
    const empty = document.createElement("p");
    empty.className = "empty-state";
    empty.textContent = "This plugin has no configurable settings.";
    element.appendChild(empty);
    return { element, collect: () => ({}), nulls: () => [], setEnabled: () => {} };
  }

  const rendered: RenderedField[] = fields.map((f) => renderField(f, currentValues[f.metric_id]?.[f.key]));
  for (const { metric, fields: inGroup } of groupByMetric(fields)) {
    const group = document.createElement("div");
    group.className = "metric-settings";
    group.setAttribute("role", "group");
    const heading = document.createElement(`h${options.headingLevel}`);
    heading.id = `metric-heading-${options.idPrefix}-${pluginId}-${metric}`;
    heading.textContent = `${pluginId} / ${metric}`;
    group.setAttribute("aria-labelledby", heading.id);
    group.appendChild(heading);
    for (const f of inGroup) group.appendChild(rendered[fields.indexOf(f)].wrapper);
    element.appendChild(group);
  }

  /// Show `text` under `r`'s control, or clear it when `text` is null.
  function showError(r: RenderedField, text: string | null): void {
    showFieldError(r.control, r.errorEl, text);
  }

  function collect(): Record<string, Record<string, unknown>> | null {
    const out: Record<string, Record<string, unknown>> = {};
    let ok = true;

    for (const r of rendered) {
      showError(r, null);

      const raw = r.control.value.trim();

      // A blank field uses the default: reported by `nulls()` when it was
      // configured, else left out, so the server keeps what is on disk.
      if (raw === "") continue;

      if (r.field.kind === "bool") {
        out[r.field.metric_id] ??= {};
        out[r.field.metric_id][r.field.key] = raw === "true";
        continue;
      }

      // Untouched since it was pre-filled: collect the configured value
      // itself, so an array or number shown as text comes back unchanged.
      const untouched = untouchedValue(r.loaded, raw);
      if (untouched !== undefined) {
        out[r.field.metric_id] ??= {};
        out[r.field.metric_id][r.field.key] = untouched;
        continue;
      }

      let value: unknown;
      if (typeof r.field.kind === "object" && "integer" in r.field.kind) {
        const n = Number(raw);
        if (!Number.isInteger(n)) {
          showError(r, "Must be a whole number.");
          ok = false;
          continue;
        }
        if (n < r.field.kind.integer.min || n > r.field.kind.integer.max) {
          showError(r, `Must be between ${r.field.kind.integer.min} and ${r.field.kind.integer.max}.`);
          ok = false;
          continue;
        }
        value = n;
      } else if (r.field.kind === "duration") {
        if (!DURATION_RE.test(String(raw))) {
          showError(r, "Must be a duration such as \"30s\" or \"1h\".");
          ok = false;
          continue;
        }
        value = raw;
      } else {
        value = raw;
      }

      out[r.field.metric_id] ??= {};
      out[r.field.metric_id][r.field.key] = value;
    }

    return ok ? out : null;
  }

  function nulls(): Array<[string, string, string]> {
    return rendered
      .filter((r) => blankRule(r.control.value, r.loaded, (s) => s) === null)
      .map((r): [string, string, string] => [pluginId, r.field.metric_id, r.field.key]);
  }

  function setEnabled(on: boolean): void {
    for (const r of rendered) r.control.disabled = !on;
  }

  return { element, collect, nulls, setEnabled };
}
