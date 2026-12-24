// Maps "<plugin>/<metric>" to that metric's card and detail on the target
// page.
//
// Rationale: the Rust/TypeScript pairing is by convention, so it is checked
// at build time by panels.test.ts (run by `npm run build`), which compares
// every key both ways with ui/src/generated/metrics.json. The binary's
// metric_ids_are_current test writes that file from the configured plugins
// (BEACON_WRITE_GENERATED=1) and fails when it is stale. A metric with no
// view still gets core's fallback card, never a blank one.

import type { MetricView } from "./types";
import {
  contentView,
  dnsView,
  domainExpiryView,
  headersView,
  perfView,
  tlsView,
  uptimeView,
} from "../../plugins/web-vitals/views";
import { pingView, portView } from "../../plugins/network/views";
import { checkinView } from "../../plugins/heartbeat/views";
import {
  cpuView,
  diskIoView,
  diskSpaceView,
  exporterView,
  memoryView,
  serviceView,
  trafficView,
} from "../../plugins/host/views";

export const METRIC_VIEWS: Record<string, () => MetricView> = {
  "web-vitals/uptime": uptimeView,
  "web-vitals/tls": tlsView,
  "web-vitals/perf": perfView,
  "web-vitals/headers": headersView,
  "web-vitals/dns": dnsView,
  "web-vitals/content": contentView,
  "web-vitals/domain_expiry": domainExpiryView,
  "network/port": portView,
  "network/ping": pingView,
  "heartbeat/checkin": checkinView,
  "host/exporter": exporterView,
  "host/cpu": cpuView,
  "host/memory": memoryView,
  "host/disk_space": diskSpaceView,
  "host/disk_io": diskIoView,
  "host/service": serviceView,
  "host/traffic": trafficView,
};
