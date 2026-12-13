import { writable } from 'svelte/store';
import type { MetricsDto } from '$lib/bindings';

/** Latest metrics sample per host, keyed by host name (tech-gui.md §3.5). */
export const metrics = writable<Map<string, MetricsDto>>(new Map());

/**
 * Merge a metrics update into the previous sample. The core emits two shapes of
 * `MetricsUpdate` per host: the poller's full snapshot and discovery's
 * os-info-only partial (cpu/ram/disk left `None`). A plain replace would wipe
 * cpu/ram/disk on every connect — flapping the alert count — so each field
 * prefers the new value and falls back to the previous, mirroring the TUI's
 * `new.or(existing)` merge.
 */
export function mergeMetrics(prev: MetricsDto | undefined, next: MetricsDto): MetricsDto {
  if (!prev) return next;
  return {
    cpuPercent: next.cpuPercent ?? prev.cpuPercent,
    ramPercent: next.ramPercent ?? prev.ramPercent,
    diskPercent: next.diskPercent ?? prev.diskPercent,
    gpuPercent: next.gpuPercent ?? prev.gpuPercent,
    vramPercent: next.vramPercent ?? prev.vramPercent,
    uptime: next.uptime ?? prev.uptime,
    loadAvg: next.loadAvg ?? prev.loadAvg,
    osInfo: next.osInfo ?? prev.osInfo,
    // An empty list means "not in this update" (the core's `None`) — keep prior.
    topProcesses: next.topProcesses.length ? next.topProcesses : prev.topProcesses,
    ageSeconds: next.ageSeconds
  };
}

const MAX_HISTORY = 24;

/** Rolling per-host sparkline history keyed by host name -> metric label. */
export const metricHistory = writable<Map<string, Record<string, number[]>>>(new Map());

export function recordMetricHistory(hostName: string, sample: MetricsDto): void {
  const pairs: [string, number | null | undefined][] = [
    ['CPU', sample.cpuPercent],
    ['RAM', sample.ramPercent],
    ['Disk', sample.diskPercent],
    ['GPU', sample.gpuPercent],
    ['VRAM', sample.vramPercent]
  ];
  if (!pairs.some(([, val]) => val != null)) return;
  metricHistory.update((map) => {
    const nextMap = new Map(map);
    const prev = { ...(nextMap.get(hostName) ?? {}) };
    for (const [label, val] of pairs) {
      if (val == null) continue;
      const arr = [...(prev[label] ?? []), val];
      prev[label] = arr.length > MAX_HISTORY ? arr.slice(arr.length - MAX_HISTORY) : arr;
    }
    nextMap.set(hostName, prev);
    return nextMap;
  });
}
