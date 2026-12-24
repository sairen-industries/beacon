import { describe, expect, it } from "vitest";
import type { EmailView } from "../api";
import { alertsGoNowhere, notifierLines } from "./notifiers";

const email: EmailView = {
  host: "smtp.example.com",
  port: 587,
  security: "starttls",
  username: null,
  from: "beacon@example.com",
  to: ["ops@example.com"],
  password_set: false,
};

describe("notifierLines", () => {
  it("lists an email-only setup as a configured channel", () => {
    expect(notifierLines({ notifiers: [], email })).toEqual([
      "email: configured (smtp.example.com)",
    ]);
  });
  it("lists webhooks first, then email", () => {
    expect(
      notifierLines({
        notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
        email,
      }),
    ).toEqual(["webhook: configured (hooks.example.com)", "email: configured (smtp.example.com)"]);
  });
  it("lists webhooks alone when email is not configured", () => {
    expect(
      notifierLines({
        notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
        email: null,
      }),
    ).toEqual(["webhook: configured (hooks.example.com)"]);
  });
  it("is empty when nothing is configured", () => {
    expect(notifierLines({ notifiers: [], email: null })).toEqual([]);
  });
});

describe("alertsGoNowhere", () => {
  it("is true with no webhook and no email", () => {
    expect(alertsGoNowhere({ notifiers: [], email: null })).toBe(true);
  });
  it("is false with a webhook only", () => {
    expect(
      alertsGoNowhere({
        notifiers: [{ kind: "webhook", configured: true, host: "hooks.example.com" }],
        email: null,
      }),
    ).toBe(false);
  });
  it("is false with email only", () => {
    expect(alertsGoNowhere({ notifiers: [], email })).toBe(false);
  });
});
