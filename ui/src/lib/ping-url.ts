// A heartbeat target's ping URL, and the `curl` lines that call it.
//
// Rationale: the API gives only the path (`/ping/<token>`), because BEACON
// may sit behind a proxy and cannot know the address the operator's jobs
// reach it by; the browser's own origin is that address. Joining the two and
// writing the examples is pure text, so it lives here with unit tests, and
// the target page in ../targets.ts only draws it.

/// The full ping URL: `origin` (the page's own, since BEACON may sit behind
/// a proxy) plus `pingPath`, with no double slash.
export function pingUrl(origin: string, pingPath: string): string {
  const base = origin.replace(/\/+$/, "");
  const path = pingPath.startsWith("/") ? pingPath : `/${pingPath}`;
  return `${base}${path}`;
}

/// The `curl` call a job makes: fail on an HTTP error, stay quiet but show
/// errors, give up after 10 s, and retry a transient failure three times.
/// `--retry` alone skips a refused connection, which is what a restarting
/// BEACON answers, so `--retry-connrefused` counts that as transient too.
const CURL = "curl -fsS -m 10 --retry 3 --retry-connrefused";

/// The two example lines the card shows, for `url`:
///   curl -fsS -m 10 --retry 3 --retry-connrefused <url>
///   ./backup.sh && curl -fsS -m 10 --retry 3 --retry-connrefused <url> || curl -fsS -m 10 --retry 3 --retry-connrefused <url>/fail
export function curlExamples(url: string): [string, string] {
  return [`${CURL} ${url}`, `./backup.sh && ${CURL} ${url} || ${CURL} ${url}/fail`];
}
