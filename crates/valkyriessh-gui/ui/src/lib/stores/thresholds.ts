import { get, writable } from "svelte/store";
import type { ThresholdConfigDto } from "#lib/bindings";
import { loadThresholdConfig } from "#lib/ipc/commands";
import { DEFAULT_THRESHOLD, applyGlobalDefaults } from "#lib/stores/metricThresholds";

// Global metric warning/critical thresholds (issue #53): the fallback for hosts
// without a per-host rule. Mirrors the confirmations store shape — one cached
// load, in-place set after a save. Both paths also retune `resolveThreshold`'s
// module-level default so metric colouring honours the shared config.
const config = writable<ThresholdConfigDto | null>(null);

let loading: Promise<ThresholdConfigDto> | null = null;

export const thresholdsStore = {
  subscribe: config.subscribe,

  get value(): ThresholdConfigDto | null {
    return get(config);
  },

  async load(): Promise<ThresholdConfigDto> {
    const current = get(config);
    if (current) return current;
    if (loading) return loading;

    loading = loadThresholdConfig();
    try {
      // The static-SPA preview (and any headless boot) has no Tauri backend: the
      // invoke resolves to null instead of a dto. Degrade to the historic 60/85
      // defaults rather than throwing during layout mount.
      const next = (await loading) ?? {
        warnPercent: DEFAULT_THRESHOLD.warn,
        critPercent: DEFAULT_THRESHOLD.crit
      };
      config.set(next);
      applyGlobalDefaults(next.warnPercent, next.critPercent);
      return next;
    } finally {
      loading = null;
    }
  },

  set(next: ThresholdConfigDto): void {
    config.set(next);
    applyGlobalDefaults(next.warnPercent, next.critPercent);
  },
};