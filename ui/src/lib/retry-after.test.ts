import { describe, expect, it } from "vitest";
import { retryAfterSecs, secsLeft, waitLeftText, waitText } from "./retry-after";

describe("retryAfterSecs", () => {
  it("whole_seconds_are_read", () => {
    expect(retryAfterSecs("42")).toBe(42);
    expect(retryAfterSecs("1")).toBe(1);
    expect(retryAfterSecs("0")).toBe(0);
  });

  it("anything_else_is_null", () => {
    for (const header of [null, "", "abc", "1.5", "-5", "Wed, 21 Oct 2026 07:28:00 GMT"]) {
      expect(retryAfterSecs(header), String(header)).toBeNull();
    }
  });
});

describe("waitText", () => {
  it("the_wait_reads_as_a_sentence", () => {
    expect(waitText(42)).toBe("Wait 42 seconds, then try again.");
    expect(waitText(1)).toBe("Wait 1 second, then try again.");
    expect(waitText(null)).toBe("Wait a minute, then try again.");
  });
});

describe("secsLeft", () => {
  it("secs_left_rounds_up_and_never_goes_below_zero", () => {
    expect(secsLeft(10_000, 0)).toBe(10);
    expect(secsLeft(10_000, 9_001)).toBe(1);
    expect(secsLeft(10_000, 10_000)).toBe(0);
    expect(secsLeft(10_000, 20_000)).toBe(0);
  });
});

describe("waitLeftText", () => {
  it("wait_left_text_says_it_can_be_tried_at_zero", () => {
    expect(waitLeftText(42)).toBe("Wait 42 seconds, then try again.");
    expect(waitLeftText(1)).toBe("Wait 1 second, then try again.");
    expect(waitLeftText(0)).toBe("You can try again now.");
  });
});
