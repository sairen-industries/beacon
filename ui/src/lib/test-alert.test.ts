import { describe, expect, it } from "vitest";
import { testResultLines } from "./test-alert";

describe("testResultLines", () => {
  it("names each channel by kind and host, with its result", () => {
    expect(
      testResultLines([
        { kind: "email", host: "smtp.example.com", ok: true, error: null },
        { kind: "webhook", host: "hooks.example.com", ok: false, error: "HTTP 500" },
      ]),
    ).toEqual([
      { ok: true, text: "email (smtp.example.com): sent" },
      { ok: false, text: "webhook (hooks.example.com): failed: HTTP 500" },
    ]);
  });
  it("leaves the host out when there is none", () => {
    expect(testResultLines([{ kind: "email", host: null, ok: true, error: null }])).toEqual([
      { ok: true, text: "email: sent" },
    ]);
  });
  it("says a failure without an error failed", () => {
    expect(testResultLines([{ kind: "webhook", host: null, ok: false, error: null }])).toEqual([
      { ok: false, text: "webhook: failed" },
    ]);
  });
  it("says so when no channel is configured, as a failure", () => {
    expect(testResultLines([])).toEqual([{ ok: false, text: "No channels are configured." }]);
  });
});
