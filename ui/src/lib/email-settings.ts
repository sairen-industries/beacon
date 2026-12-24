// What the Settings screen's Email block shows and sends.
//
// Rationale: the email PUT has three meanings (absent leaves email alone, an
// object replaces it, `null` removes it) and a password the page never sees.
// A form that always sent its fields would turn a defaults-only save into an
// email the operator never asked for, and a blank password box into a wiped
// password. Pure here, the DOM in ../settings.ts, so those rules have tests.

import type { EmailInput, EmailView } from "../api";

/// The Email block's fields, as the inputs hold them.
export type EmailFormValues = {
  host: string;
  port: string;
  security: string;
  username: string;
  password: string;
  from: string;
  to: string;
};

/// The security a new email starts with, as the server defaults it.
export const DEFAULT_SECURITY = "starttls";

/// The form's starting values for `view`: every configured field, the
/// recipients joined with ", ", and never a password (the page has none).
export function emailFormValues(view: EmailView | null): EmailFormValues {
  if (view === null) {
    return { host: "", port: "", security: DEFAULT_SECURITY, username: "", password: "", from: "", to: "" };
  }
  return {
    host: view.host,
    port: String(view.port),
    security: view.security,
    username: view.username ?? "",
    password: "",
    from: view.from,
    to: view.to.join(", "),
  };
}

/// Each security's default port, as the server defaults it
/// (`Security::default_port` in crates/core/src/config/mod.rs).
const DEFAULT_PORTS: Record<string, string> = { starttls: "587", tls: "465", none: "25" };

/// The port box after the security select changes from `previous` to
/// `next`. The box is pre-filled with the server's effective port, which is
/// the security's default when none is configured, and a save writes it to
/// the file. Left alone, STARTTLS -> TLS would keep 587 and fail every
/// delivery. So a port that is `previous`'s default moves to `next`'s
/// default. A blank port stays blank (the server picks the default), and
/// any other port is the operator's choice and stays as typed.
export function portForSecurity(port: string, previous: string, next: string): string {
  const from = DEFAULT_PORTS[previous];
  const to = DEFAULT_PORTS[next];
  if (from === undefined || to === undefined) return port;
  return port.trim() === from ? to : port;
}

/// Recipients from the textarea: split on commas and newlines, trimmed,
/// empties dropped.
function recipients(text: string): string[] {
  return text
    .split(/[,\n]/)
    .map((s) => s.trim())
    .filter((s) => s !== "");
}

/// What the settings PUT sends as `email`. `undefined` (leave email as it
/// is) when every field is blank and nothing is configured; otherwise the
/// form as an `EmailInput`, for the server to validate. A blank port,
/// username or password is left out: the security's default port, no
/// username, and the stored password. The security select always holds a
/// value, so it does not count towards "every field is blank". `null`
/// (remove) comes only from the Remove button, never from here.
export function emailPayload(form: EmailFormValues, current: EmailView | null): EmailInput | null | undefined {
  const typed = [form.host, form.port, form.username, form.password, form.from, form.to];
  if (current === null && typed.every((v) => v.trim() === "")) return undefined;

  const payload: EmailInput = {
    host: form.host.trim(),
    security: form.security.trim() || DEFAULT_SECURITY,
    from: form.from.trim(),
    to: recipients(form.to),
  };
  if (form.port.trim() !== "") payload.port = Number(form.port.trim());
  if (form.username.trim() !== "") payload.username = form.username.trim();
  if (form.password.trim() !== "") payload.password = form.password;
  return payload;
}
