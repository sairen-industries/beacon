// What the target form checks for each address kind, before a round trip.
//
// Rationale: a target is a website (a URL), a host (a name or address
// with an optional port) or a heartbeat (a job that checks in, with no
// address to type: BEACON mints its token), and the form asks which. The commonest mistakes
// in a Host field -- the port written into it, or a whole URL pasted in --
// get a field error saying what to write instead: the server's checks
// (config::parse_host), worded for the form, so the operator is not sent
// round the daemon for a typo. The server stays the authority: these
// checks only catch what it would reject anyway. The form also shows only the plugins
// whose settings can apply to the chosen kind (UiManifest.target_kinds).

import type { UiManifest } from "../api";

/// The address kinds the target form offers, as `Address::kind` names them.
export type TargetKind = "url" | "host" | "heartbeat";

/// An IPv6 address as the URL parser accepts one in brackets. Tried only
/// on text of hex digits, colons and dots, so nothing else can smuggle
/// through the brackets.
function isIpv6(text: string): boolean {
  if (!text.includes(":") || !/^[0-9a-fA-F:.]+$/.test(text)) return false;
  try {
    new URL(`http://[${text}]/`);
    return true;
  } catch {
    return false;
  }
}

/// `name:digits` (one colon, so not a bare IPv6 address) or
/// `[ipv6]:digits`, as the server's `has_port_suffix`.
function hasPortSuffix(host: string): boolean {
  const colon = host.lastIndexOf(":");
  if (colon < 0) return false;
  const before = host.slice(0, colon);
  const port = host.slice(colon + 1);
  const bracketed = before.startsWith("[") && before.endsWith("]");
  return /^\d+$/.test(port) && (!before.includes(":") || bracketed);
}

/// The field error for a host as typed; null when fine.
///
/// The server's checks (config::parse_host, spec §2) in its order, worded
/// for the form (the port goes in the Port field, not `port = …`): an IP
/// address (IPv6 bare or bracketed) is fine; then a scheme, a path or
/// whitespace, and a port are each named; then anything that is not a
/// host is invalid. The browser's URL parser reads `?`, `#`, `@`, `\` and
/// brackets as the end of a host or as userinfo where `url::Host::parse`
/// rejects them, so those are an invalid host before it is asked.
export function hostError(raw: string): string | null {
  const trimmed = raw.trim();
  const inner = trimmed.startsWith("[") && trimmed.endsWith("]") ? trimmed.slice(1, -1) : trimmed;
  if (inner === "") return "host must not be empty";
  if (isIpv6(inner)) return null;
  if (inner.includes("://")) return "host is a name or address, not a URL";
  if (inner.includes("/") || /\s/.test(inner)) return "host must not contain / or spaces";
  if (hasPortSuffix(inner)) return "put the port in the Port field, not in the host";
  if (/[?#@\\[\]]/.test(inner)) return "invalid host";
  try {
    new URL(`http://${inner}/`);
  } catch {
    return "invalid host";
  }
  return null;
}

/// The field error for a port as typed; null when fine, and when blank:
/// the port is optional.
export function portError(raw: string): string | null {
  const text = raw.trim();
  if (text === "") return null;
  const port = /^\d+$/.test(text) ? Number(text) : NaN;
  return port >= 1 && port <= 65535 ? null : "port must be 1-65535";
}

/// The manifests whose target_kinds include `kind`, in their order.
export function manifestsFor(kind: TargetKind, manifests: UiManifest[]): UiManifest[] {
  return manifests.filter((m) => m.target_kinds.includes(kind));
}
