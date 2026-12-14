// Frontend-derived status-bar summary (tech-gui.md §4.1). No wire DTO crosses the
// boundary — the counts come from `hosts` + `statuses` + `metrics`.

import { derived } from 'svelte/store';
import type { ConnectionStatusDto, HostDto, MetricsDto } from '#lib/bindings';
import { hosts } from './hosts';
import { statuses } from './statuses';
import { metrics } from './metrics';
import {
  metricThresholds,
  resolveThreshold,
  type HostThresholds,
  type MetricKey,
  type MetricThresholdsMap
} from './metricThresholds';

export type HostSummary = { total: number; online: number; alert: number; offline: number };

/** A connected host is in alert when any non-ignored metric is at or above its warn threshold. */
function isBreaching(m: MetricsDto | undefined, thresholds?: HostThresholds): boolean {
  if (!m) return false;
  const checks: Array<[MetricKey, number | null | undefined]> = [
    ['cpu', m.cpuPercent],
    ['ram', m.ramPercent],
    ['disk', m.diskPercent],
    ['gpu', m.gpuPercent],
    ['vram', m.vramPercent]
  ];
  return checks.some(([key, value]) => {
    if (value == null) return false;
    const rule = resolveThreshold(thresholds, key);
    return !rule.ignore && value >= rule.warn;
  });
}

/**
 * Bucket every host into exactly one of online / alert / offline, so the three
 * counts partition the host list and always sum to `total` (tech-gui.md §7, 1.2):
 * - `online`  — connected and healthy.
 * - `alert`   — connected but a metric is over its threshold (§4.1).
 * - `offline` — anything not connected: failed (§4.1), plus not-yet-probed
 *   (unknown) and connecting, which are not up so they count as offline.
 */
export function deriveHostSummary(
  hostList: HostDto[],
  statusMap: Map<string, ConnectionStatusDto>,
  metricMap: Map<string, MetricsDto>,
  thresholdsMap?: MetricThresholdsMap
): HostSummary {
  let online = 0;
  let alert = 0;
  let offline = 0;
  for (const host of hostList) {
    if (statusMap.get(host.name)?.kind === 'connected') {
      // A reachability host never refreshes metrics; a sample left over from
      // before the switch would pin it in `alert` until the app restarts.
      const sample = host.monitoring === 'ssh' ? metricMap.get(host.name) : undefined;
      if (isBreaching(sample, thresholdsMap?.[host.name])) alert++;
      else online++;
    } else {
      offline++;
    }
  }
  return { total: hostList.length, online, alert, offline };
}

/** Live status-bar summary; recomputes as hosts, statuses and metrics change. */
export const hostSummary = derived(
  [hosts, statuses, metrics, metricThresholds],
  ([$hosts, $statuses, $metrics, $metricThresholds]) =>
    deriveHostSummary($hosts, $statuses, $metrics, $metricThresholds)
);
