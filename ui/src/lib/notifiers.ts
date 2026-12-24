// The "Notifiers" list on the Settings screen.
//
// Rationale: `GET /api/settings` reports webhooks in `notifiers` and email
// in its own `email` field, but the operator asks one question here: where
// do my alerts go? So every configured channel is one line, and "No
// notifiers configured." is said only when neither is set: an email-only
// setup must not read as silence. The same question, asked of the whole
// setup, is `alertsGoNowhere`: true only when neither a webhook nor email
// is configured, so the overview and Settings can warn that every alert is
// dropped. Pure here, the DOM in ../settings.ts and ../home.ts.

import type { SettingsResponse } from "../api";

/// One line per configured channel, webhooks first then email:
/// `"webhook: configured (hooks.example.com)"`,
/// `"email: configured (smtp.example.com)"`. Empty when none is configured.
export function notifierLines(settings: Pick<SettingsResponse, "notifiers" | "email">): string[] {
  const lines = settings.notifiers.map((n) => {
    const status = n.configured ? "configured" : "not configured";
    const host = n.host ? ` (${n.host})` : "";
    return `${n.kind}: ${status}${host}`;
  });
  if (settings.email) lines.push(`email: configured (${settings.email.host})`);
  return lines;
}

/// True when no webhook and no email is configured: every alert goes nowhere.
export function alertsGoNowhere(settings: Pick<SettingsResponse, "notifiers" | "email">): boolean {
  return !settings.notifiers.some((n) => n.configured) && settings.email === null;
}
