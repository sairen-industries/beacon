import { describe, expect, it } from "vitest";
import type { EmailView } from "../api";
import { emailFormValues, emailPayload, portForSecurity, type EmailFormValues } from "./email-settings";

const view: EmailView = {
  host: "smtp.example.com",
  port: 587,
  security: "starttls",
  username: "alerts",
  from: "beacon@example.com",
  to: ["ops@example.com", "oncall@example.com"],
  password_set: true,
};

const blank: EmailFormValues = {
  host: "",
  port: "",
  security: "starttls",
  username: "",
  password: "",
  from: "",
  to: "",
};

const filled: EmailFormValues = {
  host: "smtp.example.com",
  port: "465",
  security: "tls",
  username: "alerts",
  password: "hunter2",
  from: "beacon@example.com",
  to: "ops@example.com",
};

describe("emailFormValues", () => {
  it("pre-fills from the view, joining recipients and never a password", () => {
    expect(emailFormValues(view)).toEqual({
      host: "smtp.example.com",
      port: "587",
      security: "starttls",
      username: "alerts",
      password: "",
      from: "beacon@example.com",
      to: "ops@example.com, oncall@example.com",
    });
  });
  it("shows a missing username as blank", () => {
    expect(emailFormValues({ ...view, username: null }).username).toBe("");
  });
  it("starts blank with the default security when nothing is configured", () => {
    expect(emailFormValues(null)).toEqual(blank);
  });
});

describe("emailPayload", () => {
  it("leaves email unchanged when the form is blank and nothing is configured", () => {
    expect(emailPayload(blank, null)).toBeUndefined();
  });
  it("sends every filled field", () => {
    expect(emailPayload(filled, null)).toEqual({
      host: "smtp.example.com",
      port: 465,
      security: "tls",
      username: "alerts",
      password: "hunter2",
      from: "beacon@example.com",
      to: ["ops@example.com"],
    });
  });
  it("keeps a blank password out, so the stored one is kept", () => {
    const payload = emailPayload({ ...emailFormValues(view) }, view);
    expect(payload).toBeDefined();
    expect(payload).not.toBeNull();
    expect(payload).not.toHaveProperty("password");
  });
  it("sends the configured email back on a defaults-only save", () => {
    expect(emailPayload(emailFormValues(view), view)).toEqual({
      host: "smtp.example.com",
      port: 587,
      security: "starttls",
      username: "alerts",
      from: "beacon@example.com",
      to: ["ops@example.com", "oncall@example.com"],
    });
  });
  it("splits recipients on commas and newlines, trimmed, empties dropped", () => {
    const payload = emailPayload({ ...filled, to: "a@x.com,\n b@x.com" }, null);
    expect(payload?.to).toEqual(["a@x.com", "b@x.com"]);
    const messy = emailPayload({ ...filled, to: " a@x.com ,, \n\n b@x.com,\n" }, null);
    expect(messy?.to).toEqual(["a@x.com", "b@x.com"]);
  });
  it("omits a blank port and a blank username", () => {
    const payload = emailPayload({ ...filled, port: " ", username: "  " }, null);
    expect(payload).toBeDefined();
    expect(payload).not.toHaveProperty("port");
    expect(payload).not.toHaveProperty("username");
  });
  it("trims the host, sender and username", () => {
    const payload = emailPayload(
      { ...filled, host: " smtp.example.com ", from: " beacon@example.com ", username: " alerts " },
      null,
    );
    expect(payload).toMatchObject({ host: "smtp.example.com", from: "beacon@example.com", username: "alerts" });
  });
  it("sends a blanked form for a configured email, so the server says what is missing", () => {
    // Blanking every field is not a removal: that is the Remove button's job.
    const payload = emailPayload(blank, view);
    expect(payload).toEqual({ host: "", security: "starttls", from: "", to: [] });
  });
  it("sends a partly filled form so the server can say what is missing", () => {
    expect(emailPayload({ ...blank, host: "smtp.example.com" }, null)).toEqual({
      host: "smtp.example.com",
      security: "starttls",
      from: "",
      to: [],
    });
  });
  it("never produces null", () => {
    for (const [form, current] of [
      [blank, null],
      [blank, view],
      [filled, null],
      [filled, view],
    ] as const) {
      expect(emailPayload(form, current)).not.toBeNull();
    }
  });
});

describe("portForSecurity", () => {
  it("moves the old security's default port to the new one's", () => {
    expect(portForSecurity("587", "starttls", "tls")).toBe("465");
    expect(portForSecurity("465", "tls", "none")).toBe("25");
    expect(portForSecurity("25", "none", "starttls")).toBe("587");
    expect(portForSecurity(" 587 ", "starttls", "tls")).toBe("465");
  });
  it("keeps a blank port blank, so it still follows the security", () => {
    expect(portForSecurity("", "starttls", "tls")).toBe("");
    expect(portForSecurity("  ", "tls", "none")).toBe("  ");
  });
  it("keeps a port the operator chose", () => {
    expect(portForSecurity("2525", "starttls", "tls")).toBe("2525");
    expect(portForSecurity("465", "starttls", "tls")).toBe("465");
  });
  it("keeps the port when either security is unknown", () => {
    expect(portForSecurity("587", "starttls", "bogus")).toBe("587");
    expect(portForSecurity("587", "bogus", "tls")).toBe("587");
  });
});
