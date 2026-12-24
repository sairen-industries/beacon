// Settings screen: editable defaults, a write-only webhook field, the Email
// block, and a "Send test alert" button.
//
// Rationale: webhook URLs are write-only on the server (src/api/settings.rs)
// -- this screen never has one to render and must not imply it could show
// one. Only kind/configured/host are ever available from GET. The webhook
// input on this form is always blank on load; submitting it blank leaves the
// server's current webhook (if any) unchanged, matching the PUT contract.
// The SMTP password is the same: GET says only whether one is set, the box
// is always blank, and a blank box keeps the stored one. What the save sends
// as `email` is decided by lib/email-settings.ts. Removing email is its own
// two-click button, so an emptied form is never read as "delete my alerts".
// The test button tests what is saved, not what is typed, and says so.
//
// When no webhook and no email is saved, a warning banner at the top says
// alerts go nowhere (lib/notifiers.ts's alertsGoNowhere) and points at the
// form below; a save re-renders the screen from the saved settings, so the
// banner goes once a channel is saved. A failed read shows no banner: the
// error banner says the settings could not be loaded.
//
// Layout: four cards (Defaults, Notifiers, Email, Test alert), each field's
// label above it and its error under it. The first three cards are one form
// with one Save, as before; the test alert sits outside it. A rejected save
// whose message names a field (`target '<field>' is invalid: <reason>`, the
// server's ConfigError::Target) shows the reason under that field as well as
// in the banner; any other message stays in the banner alone.

import {
  api,
  ApiError,
  UNANSWERED_TEST_ALERT,
  UnansweredWriteError,
  type SettingsInput,
  type SettingsResponse,
} from "./api";
import { appPollerIfAny } from "./app";
import { withAuth } from "./auth";
import { banner as bannerEl, saveBanner } from "./components/banner";
import { button } from "./components/button";
import { card } from "./components/card";
import { emptyState } from "./components/empty-state";
import { fieldError, showFieldError } from "./components/field-error";
import { pageHeader } from "./components/page-header";
import {
  DEFAULT_SECURITY,
  emailFormValues,
  emailPayload,
  portForSecurity,
  type EmailFormValues,
} from "./lib/email-settings";
import { alertsGoNowhere, notifierLines } from "./lib/notifiers";
import { onRecovery } from "./lib/poll";
import { testResultLines } from "./lib/test-alert";

function notifiersList(settings: SettingsResponse): HTMLElement {
  const lines = notifierLines(settings);
  if (lines.length === 0) return emptyState("No notifiers configured.");

  const ul = document.createElement("ul");
  ul.className = "notifier-list";
  for (const line of lines) {
    const li = document.createElement("li");
    li.textContent = line;
    ul.appendChild(li);
  }
  return ul;
}

/// One labelled settings input: its wrapper, the input, and the error line
/// under it.
interface Field {
  wrapper: HTMLDivElement;
  input: HTMLInputElement;
  error: HTMLParagraphElement;
}

/// The field a rejected save names and the reason, from the server's
/// `target '<field>' is invalid: <reason>`; null for any other message.
function namedFieldError(message: string): { name: string; reason: string } | null {
  const m = /^target '([^']+)' is invalid: ([\s\S]+)$/.exec(message);
  return m ? { name: m[1], reason: m[2] } : null;
}

/// True when `value`, a duration the server has parsed, is zero: every
/// number in it is 0 ("0s", "0ms", "0h 0m").
function isZeroDuration(value: string): boolean {
  const numbers = value.match(/\d+/g);
  return numbers !== null && numbers.every((n) => Number(n) === 0);
}

/// Rules the server reports under one field name although they cover several
/// (`api/settings.rs::put`): each covered field, with whether the value sent
/// breaks the rule.
const SHARED_RULES: {
  name: string;
  reason: string;
  covers: [string, (body: SettingsInput) => boolean][];
}[] = [
  {
    name: "timeout",
    reason: "timeout and connect_timeout must be greater than zero",
    covers: [["timeout", (b) => isZeroDuration(b.timeout)]],
  },
  {
    name: "failure_threshold",
    reason: "thresholds must be at least 1",
    covers: [
      ["failure_threshold", (b) => b.failure_threshold === 0],
      ["recovery_threshold", (b) => b.recovery_threshold === 0],
      ["degraded_threshold", (b) => b.degraded_threshold === 0],
    ],
  },
];

/// The fields a rejected save's error belongs under. A shared rule's error
/// goes under each field it covers whose sent value breaks it, and under
/// none when no such field is visible, so it never marks a field that is
/// right; any other error goes under the field it names.
function fieldsInError(error: { name: string; reason: string }, body: SettingsInput): string[] {
  const rule = SHARED_RULES.find((r) => r.name === error.name && r.reason === error.reason);
  if (rule === undefined) return [error.name];
  return rule.covers.filter(([, breaks]) => breaks(body)).map(([name]) => name);
}

/// A card headed by an h2 reading `title`.
function section(title: string, className: string): HTMLElement {
  const el = card({ className: `settings-card ${className}` });
  const heading = document.createElement("h2");
  heading.textContent = title;
  el.appendChild(heading);
  return el;
}

/// Build one labeled input for the settings form.
function field(
  label: string,
  name: string,
  opts: { type?: string; value?: string; placeholder?: string } = {},
): Field {
  const wrapper = document.createElement("div");
  wrapper.className = "field";

  const labelEl = document.createElement("label");
  labelEl.textContent = label;
  labelEl.htmlFor = `settings-field-${name}`;
  wrapper.appendChild(labelEl);

  const input = document.createElement("input");
  input.id = `settings-field-${name}`;
  input.name = name;
  input.type = opts.type ?? "text";
  input.required = true;
  if (opts.value !== undefined) input.value = opts.value;
  if (opts.placeholder) input.placeholder = opts.placeholder;
  wrapper.appendChild(input);

  const error = fieldError(input.id);
  wrapper.appendChild(error);

  return { wrapper, input, error };
}

/// The security choices, as the server names them.
const SECURITY_OPTIONS: [string, string][] = [
  ["starttls", "STARTTLS (port 587)"],
  ["tls", "TLS (port 465)"],
  ["none", "None (port 25, no credentials)"],
];

/// The Email card, pre-filled from `settings.email`. `values()` reads the
/// inputs back as `EmailFormValues`.
function emailCard(settings: SettingsResponse): {
  element: HTMLElement;
  values: () => EmailFormValues;
} {
  const initial = emailFormValues(settings.email);

  const element = section("Email", "email-settings");

  const optional = (f: { input: HTMLInputElement }): void => {
    f.input.required = false;
  };

  const host = field("SMTP host", "email_host", { value: initial.host, placeholder: "smtp.example.com" });
  optional(host);
  const port = field("Port", "email_port", {
    type: "number",
    value: initial.port,
    placeholder: "leave blank for the security's default",
  });
  optional(port);
  port.input.min = "1";
  port.input.max = "65535";
  port.input.step = "1";

  const securityWrapper = document.createElement("div");
  securityWrapper.className = "field";
  const securityLabel = document.createElement("label");
  securityLabel.textContent = "Security";
  securityLabel.htmlFor = "settings-field-email_security";
  const security = document.createElement("select");
  security.id = "settings-field-email_security";
  security.name = "email_security";
  for (const [value, label] of SECURITY_OPTIONS) {
    const option = document.createElement("option");
    option.value = value;
    option.textContent = label;
    security.appendChild(option);
  }
  security.value = initial.security || DEFAULT_SECURITY;
  securityWrapper.append(securityLabel, security);
  // A port that is the old security's default follows the new security.
  let previousSecurity = security.value;
  security.addEventListener("change", () => {
    port.input.value = portForSecurity(port.input.value, previousSecurity, security.value);
    previousSecurity = security.value;
  });

  const username = field("Username", "email_username", { value: initial.username });
  optional(username);
  username.input.autocomplete = "off";
  const password = field("Password", "email_password", {
    type: "password",
    placeholder: settings.email?.password_set ? "leave blank to keep the current password" : "",
  });
  optional(password);
  password.input.autocomplete = "new-password";
  const from = field("From", "email_from", { value: initial.from, placeholder: "beacon@example.com" });
  optional(from);

  const toWrapper = document.createElement("div");
  toWrapper.className = "field";
  const toLabel = document.createElement("label");
  toLabel.textContent = "To";
  toLabel.htmlFor = "settings-field-email_to";
  const to = document.createElement("textarea");
  to.id = "settings-field-email_to";
  to.name = "email_to";
  to.rows = 3;
  to.value = initial.to;
  to.placeholder = "one address per line, or separated by commas";
  toWrapper.append(toLabel, to);

  element.append(
    host.wrapper,
    port.wrapper,
    securityWrapper,
    username.wrapper,
    password.wrapper,
    from.wrapper,
    toWrapper,
  );

  const note = document.createElement("p");
  note.className = "note";
  note.textContent = settings.email
    ? "The password is never sent to this page. Leave it blank to keep the current one."
    : "Leave every field blank to keep email off.";
  element.appendChild(note);

  return {
    element,
    values: () => ({
      host: host.input.value,
      port: port.input.value,
      security: security.value,
      username: username.input.value,
      password: password.input.value,
      from: from.input.value,
      to: to.value,
    }),
  };
}

/// The saved defaults as a PUT body, for a request that changes only one
/// notifier (Remove email) and must not save half-edited defaults with it.
/// `interval` is left out, which keeps the configured one: no ticker reads
/// it.
function savedDefaults(settings: SettingsResponse): SettingsInput {
  const d = settings.defaults;
  return {
    timeout: d.timeout,
    failure_threshold: d.failure_threshold,
    recovery_threshold: d.recovery_threshold,
    degraded_threshold: d.degraded_threshold,
    alert_cooldown: d.alert_cooldown,
  };
}

/// "Remove email": the first click arms it ("Click again to remove"), the
/// second sends `email: null`. Leaving the button disarms it.
function removeEmailButton(
  root: HTMLElement,
  settings: SettingsResponse,
  banner: HTMLElement,
  clearOthers: () => void,
): HTMLButtonElement {
  const label = "Remove email";
  const remove = button(label, "danger");
  let armed = false;
  const disarm = (): void => {
    armed = false;
    remove.textContent = label;
  };
  remove.addEventListener("blur", disarm);
  remove.addEventListener("click", () => {
    if (!armed) {
      armed = true;
      remove.textContent = "Click again to remove";
      return;
    }
    disarm();
    remove.disabled = true;
    // A new attempt: no older failure stays on the page.
    clearOthers();
    banner.textContent = "";
    banner.hidden = true;
    void (async () => {
      try {
        const result = await withAuth(
          root,
          () => api.updateSettings({ ...savedDefaults(settings), email: null }),
          () => renderSettings(root),
        );
        if (result === null) return; // withAuth is showing the token prompt.
        renderSettings(root);
      } catch (e) {
        const message = e instanceof ApiError ? e.message : "unknown error";
        // No answer in time: it may have been removed, so not "Could not".
        banner.textContent = e instanceof UnansweredWriteError ? message : `Could not remove email: ${message}`;
        banner.hidden = false;
        banner.scrollIntoView?.({ block: "nearest" });
        remove.disabled = false;
      }
    })();
  });
  return remove;
}

/// The "Send test alert" section: a button, the note that it tests the
/// saved settings, and one ✓ or ✗ line per channel.
function testAlertSection(root: HTMLElement): HTMLElement {
  const element = section("Test alert", "test-alert");

  const note = document.createElement("p");
  note.className = "note";
  note.textContent = "Tests the saved settings: save first.";
  element.appendChild(note);

  // A message after the operator's press: announced.
  const banner = bannerEl("error");
  banner.setAttribute("role", "alert");

  const send = button("Send test alert", "secondary");

  const list = document.createElement("ul");
  list.className = "test-results";
  list.setAttribute("aria-live", "polite");

  send.addEventListener("click", () => {
    send.disabled = true;
    banner.hidden = true;
    list.innerHTML = "";
    void (async () => {
      try {
        const results = await withAuth(root, () => api.sendTestAlert(), () => renderSettings(root));
        if (results === null) return; // withAuth is showing the token prompt.
        for (const line of testResultLines(results)) {
          const li = document.createElement("li");
          li.className = line.ok ? "test-ok" : "test-failed";
          const mark = document.createElement("span");
          mark.className = "test-mark";
          mark.textContent = line.ok ? "✓" : "✗";
          mark.setAttribute("aria-label", line.ok ? "sent" : "failed");
          li.append(mark, ` ${line.text}`);
          list.appendChild(li);
        }
      } catch (e) {
        const message = e instanceof ApiError ? e.message : "unknown error";
        banner.textContent =
          e instanceof UnansweredWriteError ? UNANSWERED_TEST_ALERT : `Could not send a test alert: ${message}`;
        banner.hidden = false;
      } finally {
        send.disabled = false;
      }
    })();
  });

  element.append(banner, send, list);
  return element;
}

/// Render the settings screen into `root`.
export function renderSettings(root: HTMLElement, opts?: { saved?: boolean }): void {
  root.innerHTML = "";

  root.appendChild(pageHeader("Settings"));

  const savedBanner = bannerEl("info");
  savedBanner.setAttribute("role", "status");
  if (opts?.saved) {
    savedBanner.textContent = "Settings saved.";
    savedBanner.hidden = false;
  }
  root.appendChild(savedBanner);

  const alertsBanner = bannerEl("warning");
  root.appendChild(alertsBanner);

  const banner = bannerEl("error");
  root.appendChild(banner);

  const content = document.createElement("div");
  content.className = "settings";
  root.appendChild(content);

  void (async () => {
    let settings: SettingsResponse | null;
    try {
      settings = await withAuth(root, () => api.settings(), () => renderSettings(root));
    } catch (e) {
      const message = e instanceof ApiError ? e.message : "unknown error";
      banner.textContent = `Could not load settings: ${message}`;
      banner.hidden = false;
      // Read once more when the poll answers after failing, while this
      // page is still the one on screen; never a poll of its own.
      const poller = appPollerIfAny();
      if (poller !== null) onRecovery(poller, () => banner.isConnected, () => renderSettings(root));
      return;
    }
    if (settings === null) return; // withAuth is showing the token prompt.

    if (alertsGoNowhere(settings)) {
      alertsBanner.textContent = "Alerts go nowhere: no email or webhook is set up. Add one below.";
      alertsBanner.hidden = false;
    }

    const form = document.createElement("form");
    form.className = "settings-form";

    // A failed save shows above the Save button, and a failed removal under
    // its own button; each is cleared when any new attempt starts.
    const formBanner = saveBanner();
    const removeBanner = saveBanner();

    const defaultsCard = section("Defaults", "defaults");
    form.appendChild(defaultsCard);

    const timeoutField = field("Timeout", "timeout", { value: settings.defaults.timeout });
    const alertCooldownField = field("Alert cooldown", "alert_cooldown", {
      value: settings.defaults.alert_cooldown,
    });
    const failureThresholdField = field("Failure threshold", "failure_threshold", {
      type: "number",
      value: String(settings.defaults.failure_threshold),
    });
    const recoveryThresholdField = field("Recovery threshold", "recovery_threshold", {
      type: "number",
      value: String(settings.defaults.recovery_threshold),
    });
    const degradedThresholdField = field("Degraded threshold", "degraded_threshold", {
      type: "number",
      value: String(settings.defaults.degraded_threshold),
    });

    // No Probe interval or Connect timeout: neither has an effect on any
    // ticker, so the page neither shows nor sends them.
    const defaultsGrid = document.createElement("div");
    defaultsGrid.className = "form-grid-2";
    for (const f of [
      timeoutField,
      alertCooldownField,
      failureThresholdField,
      recoveryThresholdField,
      degradedThresholdField,
    ]) {
      defaultsGrid.appendChild(f.wrapper);
    }
    defaultsCard.appendChild(defaultsGrid);

    const notifiersCard = section("Notifiers", "notifiers");
    form.appendChild(notifiersCard);
    notifiersCard.appendChild(notifiersList(settings));

    // Write-only webhook field: always blank on load, regardless of whether
    // one is already configured -- see the module doc comment. `type
    // "password"` keeps it out of on-screen autocomplete history and shoulder
    // views the same way a real secret field would be, on top of the server
    // never sending the value to mask in the first place.
    const webhookField = field("Webhook URL", "webhook_url", {
      type: "password",
      placeholder: "leave blank to keep the current webhook unchanged",
    });
    webhookField.input.required = false;
    webhookField.input.autocomplete = "off";
    notifiersCard.appendChild(webhookField.wrapper);

    const webhookNote = document.createElement("p");
    webhookNote.className = "note";
    webhookNote.textContent =
      "This field is write-only: the current webhook URL, if any, is never sent to " +
      "this page. Leave it blank to keep it unchanged, or enter a full URL to " +
      "replace it.";
    notifiersCard.appendChild(webhookNote);

    const hasSavedWebhook = settings.notifiers.some((n) => n.kind === "webhook" && n.configured);
    const followUpsWrap = document.createElement("div");
    followUpsWrap.className = "field field-toggle";
    const followUpsRow = document.createElement("div");
    followUpsRow.className = "toggle-row";
    const followUpsInput = document.createElement("input");
    followUpsInput.type = "checkbox";
    followUpsInput.id = "settings-field-webhook_follow_ups";
    followUpsInput.name = "webhook_follow_ups";
    followUpsInput.className = "toggle-input";
    followUpsInput.checked = settings.webhook_follow_ups;
    const followUpsLabel = document.createElement("label");
    followUpsLabel.htmlFor = followUpsInput.id;
    followUpsLabel.className = "toggle-label";
    followUpsLabel.textContent = "Cause Verifier follow-ups";
    followUpsRow.append(followUpsInput, followUpsLabel);
    const followUpsHelp = document.createElement("p");
    followUpsHelp.className = "note";
    followUpsHelp.id = "settings-field-webhook_follow_ups-note";
    followUpsHelp.textContent =
      "Send one follow-up per confirmed outage with Proxmox/systemd/Docker cause and a 'Planned?' prompt for clean stops.";
    followUpsInput.setAttribute("aria-describedby", followUpsHelp.id);
    followUpsWrap.append(followUpsRow, followUpsHelp);
    notifiersCard.appendChild(followUpsWrap);

    const syncFollowUpsEnabled = (): void => {
      const active = hasSavedWebhook || webhookField.input.value.trim().length > 0;
      followUpsInput.disabled = !active;
      followUpsWrap.classList.toggle("field-disabled", !active);
    };
    syncFollowUpsEnabled();
    webhookField.input.addEventListener("input", syncFollowUpsEnabled);

    const email = emailCard(settings);
    form.appendChild(email.element);
    if (settings.email !== null) {
      email.element.appendChild(
        removeEmailButton(root, settings, removeBanner, () => {
          formBanner.textContent = "";
          formBanner.hidden = true;
        }),
      );
      email.element.appendChild(removeBanner);
    }

    // The fields a rejected save can name, by the server's field name.
    const named = new Map<string, Field>([
      ["timeout", timeoutField],
      ["failure_threshold", failureThresholdField],
      ["recovery_threshold", recoveryThresholdField],
      ["degraded_threshold", degradedThresholdField],
      ["alert_cooldown", alertCooldownField],
      ["webhook_url", webhookField],
    ]);

    form.appendChild(formBanner);

    const actions = document.createElement("div");
    actions.className = "form-actions";
    // The form's own submit button: Enter in any field saves.
    const submit = button("Save", "primary");
    submit.type = "submit";
    actions.appendChild(submit);
    form.appendChild(actions);

    form.addEventListener("submit", (event) => {
      event.preventDefault();
      // A save in flight: Save is off, and Enter in a field sends nothing.
      if (submit.disabled) return;
      for (const f of named.values()) showFieldError(f.input, f.error, null);
      for (const b of [formBanner, removeBanner]) {
        b.textContent = "";
        b.hidden = true;
      }
      void (async () => {
        const body: SettingsInput = {
          timeout: timeoutField.input.value.trim(),
          failure_threshold: Number(failureThresholdField.input.value.trim()),
          recovery_threshold: Number(recoveryThresholdField.input.value.trim()),
          degraded_threshold: Number(degradedThresholdField.input.value.trim()),
          alert_cooldown: alertCooldownField.input.value.trim(),
        };
        if (webhookField.input.value.trim()) {
          body.webhook_url = webhookField.input.value.trim();
        }
        if (!followUpsInput.disabled) {
          body.webhook_follow_ups = followUpsInput.checked;
        }
        const emailBody = emailPayload(email.values(), settings.email);
        if (emailBody !== undefined) body.email = emailBody;

        // Off while the write is in flight, until it ends or its 60 s pass.
        submit.disabled = true;
        try {
          const result = await withAuth(
            root,
            () => api.updateSettings(body),
            () => renderSettings(root),
          );
          if (result === null) return; // withAuth is showing the token prompt.
          renderSettings(root, { saved: true }); // Re-render with the saved values and confirmation.
        } catch (e) {
          const message = e instanceof ApiError ? e.message : "unknown error";
          // No answer in time: it may have been saved, so not "Could not",
          // and no field is wrong.
          const unanswered = e instanceof UnansweredWriteError;
          formBanner.textContent = unanswered ? message : `Could not save settings: ${message}`;
          formBanner.hidden = false;
          formBanner.scrollIntoView?.({ block: "nearest" });
          const rejected = e instanceof ApiError && !unanswered ? namedFieldError(message) : null;
          if (rejected) {
            for (const name of fieldsInError(rejected, body)) {
              const target = named.get(name);
              if (target) showFieldError(target.input, target.error, rejected.reason);
            }
          }
        } finally {
          submit.disabled = false;
        }
      })();
    });

    content.appendChild(form);
    content.appendChild(testAlertSection(root));
  })();
}
