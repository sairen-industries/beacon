// @vitest-environment happy-dom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MetricStatus } from "../../src/api";
import { metricDisplay } from "../../src/lib/metrics";
import { METRIC_VIEWS } from "../../src/panels/registry";
import { contentView, dnsView, domainExpiryView, headersView, perfView, tlsView, uptimeView } from "./views";

const NOW = Date.parse("2026-09-24T12:00:00Z");

/// `seconds` before NOW, as RFC 3339.
function ago(seconds: number): string {
  return new Date(NOW - seconds * 1000).toISOString();
}

/// A full web-vitals `MetricStatus`, every field of the generated type set,
/// with `overrides` on top.
function metric(overrides: Partial<MetricStatus> = {}): MetricStatus {
  return {
    plugin: "web-vitals",
    metric: "uptime",
    state: "up",
    since: ago(21 * 60),
    last_probe_at: ago(8),
    last_outcome: "up",
    last_latency_ms: 172,
    samples: {},
    last_reason: null,
    beacon_fault_since: null,
    declared_samples: [],
    ...overrides,
  };
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
});

afterEach(() => {
  vi.useRealTimers();
});

const ALL_VIEWS = {
  uptime: uptimeView,
  tls: tlsView,
  perf: perfView,
  headers: headersView,
  dns: dnsView,
  content: contentView,
  domain_expiry: domainExpiryView,
};

/// The views whose skipped probe reads as core's fallback ("no response"):
/// their Skipped means the site gave nothing to measure. content and
/// domain_expiry say "Not checked" with the reason instead, since theirs is
/// a deliberate skip (an error page is uptime's; a TLD without RDAP).
const { content: _content, domain_expiry: _domainExpiry, ...NO_RESPONSE_VIEWS } = ALL_VIEWS;

describe("uptime view", () => {
  it("reads an up metric's latency and how long it has been up", () => {
    expect(uptimeView().card(metric({ state: "up", last_latency_ms: 172 }))).toEqual({
      headline: "172 ms",
      sub: "up for 21m",
    });
  });

  it("reads a degraded metric's latency and how long it has been degraded", () => {
    const m = metric({ state: "degraded", last_outcome: "degraded", last_latency_ms: 950, since: ago(180) });
    expect(uptimeView().card(m)).toEqual({ headline: "950 ms", sub: "degraded for 3m" });
  });

  it("reads a down metric as down with its reason", () => {
    const m = metric({
      state: "down",
      last_outcome: "down",
      last_latency_ms: null,
      last_reason: "connection refused",
    });
    expect(uptimeView().card(m)).toEqual({ headline: "down", sub: "connection refused" });
  });

  it("never prints a missing down reason", () => {
    const m = metric({ state: "down", last_outcome: "down", last_latency_ms: null, last_reason: null });
    expect(uptimeView().card(m)).toEqual({ headline: "down" });
  });

  it("has no detail", () => {
    expect(uptimeView().detail).toBeUndefined();
  });
});

describe("tls view", () => {
  const tls = (overrides: Partial<MetricStatus>) => metric({ metric: "tls", last_latency_ms: null, ...overrides });

  it("reads the days left, rounded down, and when it was checked", () => {
    expect(tlsView().card(tls({ samples: { days_remaining: 32.7 } }))).toEqual({
      headline: "32 days left",
      sub: "checked 8s ago",
    });
  });

  it("reads one day in the singular", () => {
    expect(tlsView().card(tls({ samples: { days_remaining: 1 } })).headline).toBe("1 day left");
  });

  it("reads an expired certificate as expired, never as days left", () => {
    const m = tls({ state: "down", last_outcome: "down", samples: { days_remaining: -3 } });
    expect(tlsView().card(m).headline).toBe("expired 3 days ago");
  });

  it("reads a failed check as down with its reason", () => {
    const m = tls({ state: "down", last_outcome: "down", last_reason: "certificate chain untrusted" });
    expect(tlsView().card(m)).toEqual({ headline: "down", sub: "certificate chain untrusted" });
  });

  it("has no detail", () => {
    expect(tlsView().detail).toBeUndefined();
  });
});

describe("perf view", () => {
  const timings = { dns_ms: 12, connect_ms: 20, tls_ms: 30, ttfb_ms: 65.2, transfer_ms: 105, total_ms: 232.4, bytes: 512 };
  const perf = (overrides: Partial<MetricStatus>) => metric({ metric: "perf", ...overrides });

  it("reads the first byte, the total and the size", () => {
    expect(perfView().card(perf({ samples: timings }))).toEqual({
      headline: "TTFB 65 ms",
      sub: "total 232 ms · 512 B",
    });
  });

  it("reads a degraded metric's timings the same way", () => {
    const m = perf({ state: "degraded", last_outcome: "degraded", samples: timings });
    expect(perfView().card(m).headline).toBe("TTFB 65 ms");
  });

  it("reads a down probe with no timings as down with its reason", () => {
    const m = perf({ state: "down", last_outcome: "down", last_reason: "timed out after 10 s", samples: {} });
    expect(perfView().card(m)).toEqual({ headline: "down", sub: "timed out after 10 s" });
  });

  it("details the phase bar, naming each phase in its label", () => {
    const view = perfView();
    expect(view.detail).toBeDefined();
    const el = view.detail!(perf({ samples: timings }));
    const bar = el.classList.contains("phase-bar") ? el : el.querySelector(".phase-bar");
    expect(bar).not.toBeNull();
    const label = bar!.getAttribute("aria-label") ?? "";
    for (const phase of ["DNS 12 ms", "connect 20 ms", "TLS 30 ms", "first byte 65 ms", "transfer 105 ms"]) {
      expect(label).toContain(phase);
    }
  });

  it("details the phase bar with its legend beneath it", () => {
    const el = perfView().detail!(perf({ samples: timings }));
    const bar = el.querySelector(".phase-bar");
    const legend = el.querySelector("ul.phase-legend");
    expect(bar).not.toBeNull();
    expect(legend, "a phase legend").not.toBeNull();
    expect(bar!.compareDocumentPosition(legend!) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(Array.from(legend!.querySelectorAll("li")).map((li) => li.textContent)).toEqual([
      "DNS 12 ms",
      "connect 20 ms",
      "TLS 30 ms",
      "first byte 65 ms",
      "transfer 105 ms",
    ]);
  });

  it("details a probe with no timings as text, not an empty bar", () => {
    const view = perfView();
    expect(view.detail).toBeDefined();
    const el = view.detail!(perf({ last_probe_at: null, samples: {} }));
    expect(el.querySelector(".phase-bar")).toBeNull();
    expect(el.classList.contains("phase-bar")).toBe(false);
    expect(el.textContent).toBe("Not measured yet");
  });

  it("details a not-running perf check with its reason, not 'Not measured yet'", () => {
    const el = perfView().detail!(
      perf({
        state: "unknown",
        since: null,
        last_probe_at: null,
        last_outcome: "unmeasured",
        last_reason: "not running: could not prepare web-vitals/perf: bad setting",
        samples: {},
      }),
    );
    expect(el.textContent).toBe("could not prepare web-vitals/perf: bad setting");
  });
});

describe("headers view", () => {
  const allPass = { hsts: 1, csp: 1, nosniff: 1, referrer_policy: 1, frame_options: 1, secure_cookies: 1, score: 100 };
  const headers = (overrides: Partial<MetricStatus>) =>
    metric({ metric: "headers", last_latency_ms: null, ...overrides });

  it("counts the present checks and names the missing one", () => {
    const m = headers({ state: "degraded", last_outcome: "degraded", samples: { ...allPass, hsts: 0, score: 83 } });
    expect(headersView().card(m)).toEqual({ headline: "5 of 6 present", sub: "missing: hsts" });
  });

  it("names every missing check", () => {
    const m = headers({ samples: { ...allPass, hsts: 0, csp: 0, score: 67 } });
    expect(headersView().card(m)).toEqual({ headline: "4 of 6 present", sub: "missing: hsts, csp" });
  });

  it("counts only the checks that apply", () => {
    const { hsts: _hsts, ...plainHttp } = allPass;
    expect(headersView().card(headers({ samples: plainHttp }))).toEqual({
      headline: "5 of 5 present",
      sub: "all present",
    });
  });

  it("details a not-running metric's reason, not 'Not checked yet'", () => {
    const el = headersView().detail!(
      metric({
        metric: "headers",
        state: "unknown",
        since: null,
        last_probe_at: null,
        last_outcome: "unmeasured",
        last_reason: "not running: could not prepare web-vitals/headers: bad setting",
      }),
    );
    expect(el.textContent).toContain("could not prepare web-vitals/headers: bad setting");
    expect(el.textContent).not.toContain("Not checked yet");
  });

  it("details exactly the failing checks", () => {
    const view = headersView();
    expect(view.detail).toBeDefined();
    const el = view.detail!(headers({ samples: { ...allPass, hsts: 0, secure_cookies: 0, score: 67 } }));
    const items = Array.from(el.querySelectorAll("li")).map((li) => li.textContent);
    expect(items).toEqual(["hsts", "secure_cookies"]);
    expect(el.querySelector("h3")?.textContent).toBe("Failing checks");
  });

  // The metric's own declarations, as /api/status carries them.
  const declared: MetricStatus["declared_samples"] = [
    { name: "hsts", unit: "check", label: "Strict-Transport-Security" },
    { name: "csp", unit: "check", label: "Content-Security-Policy" },
    { name: "nosniff", unit: "check", label: "X-Content-Type-Options" },
    { name: "referrer_policy", unit: "check", label: "Referrer-Policy" },
    { name: "frame_options", unit: "check", label: "X-Frame-Options" },
    { name: "secure_cookies", unit: "check", label: "Secure cookies" },
    { name: "score", unit: "percent", label: "Score" },
  ];

  it("the_card_names_missing_headers", () => {
    const m = headers({
      declared_samples: declared,
      samples: { ...allPass, hsts: 0, frame_options: 0, score: 67 },
    });
    expect(headersView().card(m).sub).toBe("missing: Strict-Transport-Security, X-Frame-Options");
  });

  it("failing_checks_list_headers", () => {
    const view = headersView();
    expect(view.detail).toBeDefined();
    const el = view.detail!(
      headers({ declared_samples: declared, samples: { ...allPass, csp: 0, secure_cookies: 0, score: 67 } }),
    );
    const items = Array.from(el.querySelectorAll("li")).map((li) => li.textContent);
    expect(items).toEqual(["Content-Security-Policy", "Secure cookies"]);
  });

  it("details a clean result as all checks passing", () => {
    const view = headersView();
    expect(view.detail).toBeDefined();
    const el = view.detail!(headers({ samples: allPass }));
    expect(el.querySelectorAll("li").length).toBe(0);
    expect(el.textContent).toBe("All checks pass");
  });

  it("never details an unchecked target as passing", () => {
    const view = headersView();
    expect(view.detail).toBeDefined();
    const skipped = view.detail!(headers({ last_outcome: "skipped", samples: {} }));
    expect(skipped.textContent).not.toContain("All checks pass");
    const never = view.detail!(headers({ last_probe_at: null, samples: {} }));
    expect(never.textContent).not.toContain("All checks pass");
  });
});

describe("dns view", () => {
  const dns = (overrides: Partial<MetricStatus>) => metric({ metric: "dns", last_latency_ms: null, ...overrides });

  it("reads the address count, the resolve time and the TTL", () => {
    expect(dnsView().card(dns({ samples: { address_count: 4, resolve_ms: 28.4, ttl_s: 10 } }))).toEqual({
      headline: "4 addresses",
      sub: "resolved in 28 ms · TTL 10s",
    });
  });

  it("reads one address in the singular", () => {
    expect(dnsView().card(dns({ samples: { address_count: 1, resolve_ms: 3, ttl_s: 300 } })).headline).toBe(
      "1 address",
    );
  });

  it("reads a failed lookup as down with its reason", () => {
    const m = dns({ state: "down", last_outcome: "down", last_reason: "dns resolution failed", samples: {} });
    expect(dnsView().card(m)).toEqual({ headline: "down", sub: "dns resolution failed" });
  });

  it("reads a mismatched answer's reason even though the lookup recorded samples", () => {
    // dns.rs records address_count, resolve_ms and ttl_s before giving
    // Down(DnsMismatch), so the samples alone would hide why the card is red.
    const reason = "dns answer mismatch: resolved 203.0.113.9, expected 198.51.100.7";
    const m = dns({
      state: "down",
      last_outcome: "down",
      last_reason: reason,
      samples: { address_count: 4, resolve_ms: 28.4, ttl_s: 10 },
    });
    expect(dnsView().card(m)).toEqual({ headline: "4 addresses", sub: reason });
  });

  it("reads an empty answer's reason even though it recorded zero addresses", () => {
    const m = dns({
      state: "down",
      last_outcome: "down",
      last_reason: "dns resolution failed",
      samples: { address_count: 0, resolve_ms: 3 },
    });
    expect(dnsView().card(m)).toEqual({ headline: "0 addresses", sub: "dns resolution failed" });
  });

  it("has no detail", () => {
    expect(dnsView().detail).toBeUndefined();
  });
});

describe("content view", () => {
  const content = (overrides: Partial<MetricStatus>) =>
    metric({ metric: "content", last_latency_ms: null, samples: { matched: 1, bytes: 5120 }, ...overrides });
  const missing = (reason: string) =>
    content({ state: "down", last_outcome: "down", last_reason: reason, samples: { matched: 0, bytes: 5120 } });

  it("reads an up entry as found, and when it was checked", () => {
    expect(contentView().card(content({}))).toEqual({ headline: "Found", sub: "checked 8s ago" });
  });

  it("names the missing phrase for a down entry", () => {
    expect(contentView().card(missing('page does not contain "Add to basket"'))).toEqual({
      headline: 'Missing "Add to basket"',
      sub: "checked 8s ago",
    });
  });

  it("says a phrase missing from a capped body was looked for in its first 5 MiB only", () => {
    expect(contentView().card(missing('page does not contain "Add to basket" in its first 5 MiB'))).toEqual({
      headline: 'Missing "Add to basket"',
      sub: "in its first 5 MiB · checked 8s ago",
    });
  });

  it("names the forbidden phrase the page contains", () => {
    expect(contentView().card(missing('page contains "Fatal error"'))).toEqual({
      headline: 'Contains "Fatal error"',
      sub: "checked 8s ago",
    });
  });

  it("reads a skipped entry as not checked, with its reason", () => {
    const m = content({ last_outcome: "skipped", last_reason: "status 503: uptime reports it", samples: {} });
    expect(contentView().card(m)).toEqual({ headline: "Not checked", sub: "status 503: uptime reports it" });
  });

  it("reads a down entry it cannot parse as down with its reason", () => {
    const m = content({ state: "down", last_outcome: "down", last_reason: "page went sideways", samples: {} });
    expect(contentView().card(m)).toEqual({ headline: "down", sub: "page went sideways" });
  });

  it("has no detail", () => {
    expect(contentView().detail).toBeUndefined();
  });
});

describe("domain_expiry view", () => {
  const expiry = (overrides: Partial<MetricStatus>) =>
    metric({ metric: "domain_expiry", last_latency_ms: null, ...overrides });

  it("reads the days left, and when it was checked", () => {
    const m = expiry({ state: "degraded", last_outcome: "degraded", samples: { days_remaining: 20 } });
    expect(domainExpiryView().card(m)).toEqual({ headline: "20 days left", sub: "checked 8s ago" });
  });

  it("reads an expired registration as expired, never as days left", () => {
    const m = expiry({ state: "down", last_outcome: "down", samples: { days_remaining: -3 } });
    expect(domainExpiryView().card(m).headline).toBe("expired 3 days ago");
  });

  it("reads a skipped entry as not checked, with its reason", () => {
    const m = expiry({ last_outcome: "skipped", last_reason: "no RDAP service for .de", samples: {} });
    expect(domainExpiryView().card(m)).toEqual({ headline: "Not checked", sub: "no RDAP service for .de" });
  });

  it("reads a registration the registry does not know as down with its reason", () => {
    const reason = "domain example.test has no registration";
    const m = expiry({ state: "down", last_outcome: "down", last_reason: reason, samples: {} });
    expect(domainExpiryView().card(m)).toEqual({ headline: "down", sub: reason });
  });

  it("has no detail", () => {
    expect(domainExpiryView().detail).toBeUndefined();
  });
});

describe("every web-vitals view", () => {
  it("reads an unmeasured latest probe as metricDisplay's label and detail", () => {
    for (const [name, view] of Object.entries(ALL_VIEWS)) {
      const m = metric({
        metric: name,
        state: "up",
        last_outcome: "unmeasured",
        last_reason: "DNS resolver unreachable",
        samples: { latency_ms: 172, days_remaining: 30, ttfb_ms: 65, total_ms: 232, address_count: 4, hsts: 1 },
      });
      const display = metricDisplay(m);
      expect(view().card(m), name).toEqual({ headline: display.label, sub: display.detail });
      expect(view().card(m).headline, name).toBe("not measured");
    }
  });

  it("reads a skipped latest probe as metricDisplay's label and detail", () => {
    for (const [name, view] of Object.entries(NO_RESPONSE_VIEWS)) {
      const m = metric({ metric: name, state: "up", last_outcome: "skipped", last_reason: null, samples: {} });
      expect(view().card(m), name).toEqual({
        headline: "no response",
        sub: "no response to measure · last confirmed: up",
      });
    }
  });

  it("every_view_reads_well_before_the_first_probe", () => {
    for (const [key, view] of Object.entries(METRIC_VIEWS)) {
      const c = view().card(metric({ last_probe_at: null, samples: {} }));
      expect(c.headline, key).toBe("not measured yet");
      expect(`${c.headline} ${c.sub ?? ""}`, key).not.toMatch(/undefined|NaN|null/);
    }
  });

  it("is registered under web-vitals/<metric>", () => {
    for (const [name, view] of Object.entries(ALL_VIEWS)) {
      expect(METRIC_VIEWS[`web-vitals/${name}`], name).toBe(view);
    }
  });
});
