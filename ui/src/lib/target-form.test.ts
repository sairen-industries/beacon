import { describe, expect, it } from "vitest";
import type { ScopeFields } from "../api";
import {
  advancedOpen,
  blankRule,
  coreFieldsFor,
  defaultPlaceholder,
  scopeNames,
  scopeRefusal,
  scopeText,
  scopeToSend,
} from "./target-form";

describe("coreFieldsFor", () => {
  it("heartbeat_hides_timeout_and_degraded_threshold", () => {
    // A heartbeat never fetches anything and is never Degraded.
    expect(coreFieldsFor("heartbeat")).toEqual(["failure_threshold", "recovery_threshold", "alert_cooldown"]);
    const all = ["timeout", "failure_threshold", "recovery_threshold", "degraded_threshold", "alert_cooldown"];
    expect(coreFieldsFor("url")).toEqual(all);
    expect(coreFieldsFor("host")).toEqual(all);
  });
});

describe("blankRule", () => {
  it("sends the typed value, trimmed and parsed, whatever was configured", () => {
    expect(blankRule(" 20s ", "10s", (s) => s)).toBe("20s");
    expect(blankRule("5", null, Number)).toBe(5);
    expect(blankRule("5", undefined, Number)).toBe(5);
  });

  it("sends null for a blank field that was configured, so the default applies", () => {
    expect(blankRule("", "20s", (s) => s)).toBeNull();
    expect(blankRule("   ", 5432, Number)).toBeNull();
    expect(blankRule("", 0, Number), "a configured zero is still configured").toBeNull();
  });

  it("omits a blank field that was not configured, or whose config never loaded", () => {
    // `null`: the key is not set, or the load failed. `undefined`: nothing
    // was loaded at all (the add form).
    expect(blankRule("", null, (s) => s)).toBeUndefined();
    expect(blankRule("  ", undefined, Number)).toBeUndefined();
  });
});

describe("advancedOpen", () => {
  it("opens when any field inside has a configured value", () => {
    expect(advancedOpen([null, undefined, "20s"])).toBe(true);
    expect(advancedOpen([0])).toBe(true);
    expect(advancedOpen([false])).toBe(true);
  });

  it("stays closed when nothing inside is configured", () => {
    expect(advancedOpen([])).toBe(false);
    expect(advancedOpen([null, undefined])).toBe(false);
  });
});

describe("defaultPlaceholder", () => {
  it("shows a known default as the placeholder", () => {
    expect(defaultPlaceholder("30s", "duration")).toBe("30s (default)");
    expect(defaultPlaceholder(3, "whole number")).toBe("3 (default)");
  });

  it("falls back to the kind hint when the default is unknown", () => {
    expect(defaultPlaceholder(null, "duration, e.g. 30s")).toBe("duration, e.g. 30s");
  });
});

/// media's scope as `GET /api/targets/media/config` shows it.
const FRIGATE_SCOPE: ScopeFields = {
  guest: "pve1/ct/102",
  node: null,
  exporter: "media-ct",
  units: ["media.service", "mosquitto.service"],
  containers: ["media"],
};

describe("the scope fields", () => {
  it("scope_text_joins_lists_and_is_blank_for_none", () => {
    expect(scopeText(FRIGATE_SCOPE)).toEqual({
      guest: "pve1/ct/102",
      node: "",
      exporter: "media-ct",
      units: "media.service, mosquitto.service",
      containers: "media",
    });
    expect(scopeText(null)).toEqual({ guest: "", node: "", exporter: "", units: "", containers: "" });
    expect(scopeText({ guest: null, node: null, exporter: null, units: [], containers: [] })).toEqual({
      guest: "",
      node: "",
      exporter: "",
      units: "",
      containers: "",
    });
  });

  it("scope_names_split_on_commas_and_lines_and_drop_blanks", () => {
    expect(scopeNames("media.service, mosquitto.service")).toEqual(["media.service", "mosquitto.service"]);
    expect(scopeNames(" media ,\n go2rtc\r\n,, ")).toEqual(["media", "go2rtc"]);
    expect(scopeNames("  ")).toEqual([]);
    // Neither kind of name can hold a space, so a list typed with spaces
    // is a list, not one long name the exporter will never report.
    expect(scopeNames("media.service mosquitto.service")).toEqual(["media.service", "mosquitto.service"]);
    expect(scopeNames("media\tgo2rtc ,  mqtt")).toEqual(["media", "go2rtc", "mqtt"]);
  });

  it("an_untouched_scope_is_not_sent", () => {
    expect(scopeToSend(scopeText(FRIGATE_SCOPE), FRIGATE_SCOPE)).toBeUndefined();
    // Positive control: the same fields with one changed are sent.
    expect(scopeToSend({ ...scopeText(FRIGATE_SCOPE), containers: "media, go2rtc" }, FRIGATE_SCOPE)).toEqual({
      ...FRIGATE_SCOPE,
      containers: ["media", "go2rtc"],
    });
  });

  it("a_blanked_scope_sends_null_and_a_never_set_one_is_omitted", () => {
    const blank = { guest: "", node: "", exporter: " ", units: "", containers: " , " };
    expect(scopeToSend(blank, FRIGATE_SCOPE)).toBeNull();
    expect(scopeToSend(blank, null)).toBeUndefined();
    expect(scopeToSend(scopeText(null), null)).toBeUndefined();
  });

  it("a_typed_scope_sends_all_five_fields", () => {
    expect(scopeToSend({ ...scopeText(null), guest: " pve1/ct/101 " }, null)).toEqual({
      guest: "pve1/ct/101",
      node: null,
      exporter: null,
      units: [],
      containers: [],
    });
    expect(
      scopeToSend({ guest: "", node: "", exporter: "media-ct", units: "media.service", containers: "media,go2rtc" }, FRIGATE_SCOPE),
    ).toEqual({ guest: null, node: null, exporter: "media-ct", units: ["media.service"], containers: ["media", "go2rtc"] });
  });

  it("a_scope_whose_config_never_loaded_is_never_sent", () => {
    // After a failed load the form shows five blank fields it never
    // filled: sending them, or `null`, would replace a table it never saw.
    expect(scopeToSend(scopeText(null), undefined)).toBeUndefined();
    expect(scopeToSend({ ...scopeText(null), guest: "pve1/ct/101" }, undefined)).toBeUndefined();
    expect(scopeToSend({ ...scopeText(null), node: " pve1 " }, null)).toEqual({
      guest: null,
      node: "pve1",
      exporter: null,
      units: [],
      containers: [],
    });
  });

  it("a_scope_refusal_names_its_field", () => {
    // The server's four messages, as
    // crates/core/tests/api_targets_say_what_stands_behind_them.rs pins
    // them (`a_scope_the_daemon_would_report_or_ignore_is_refused`).
    const refused = (words: string) => scopeRefusal(`target 'app02' is invalid: [target.scope] ${words}`);
    const guest = 'guest "pve/105" is not <node>/<ct|vm>/<vmid>, as in "pve1/ct/101"';
    const node = 'node "pve/1" is not a Proxmox node name without \'/\'';
    const noExporter = "lists units or containers but names no exporter (the host target whose exporter reports them)";
    const nothingListed = "names an exporter but lists no units or containers";
    const notRunning = 'exporter "app01" is not a running target';
    expect(refused(guest)).toEqual({ field: "guest", text: guest });
    expect(refused(node)).toEqual({ field: "node", text: node });
    expect(refused(noExporter)).toEqual({ field: "exporter", text: noExporter });
    expect(refused(nothingListed)).toEqual({ field: "exporter", text: nothingListed });
    expect(refused(notRunning)).toEqual({ field: "exporter", text: notRunning });
    // Another field's refusal is not the scope's.
    expect(scopeRefusal(`target 'app02': invalid url`)).toBeNull();
  });
});
