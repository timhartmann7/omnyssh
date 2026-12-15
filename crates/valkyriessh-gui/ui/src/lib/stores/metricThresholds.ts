import { writable } from 'svelte/store';
import type { Status } from '#lib/theme';

// Per-host metric alert thresholds and ignore flags, persisted canonically via
// tauri-plugin-store (`settings.json`) and mirrored to localStorage for first paint.
const LOCAL_KEY = 'omnyssh-metric-thresholds';
const STORE_FILE = 'settings.json';
const STORE_KEY = 'metricThresholds';

export const METRIC_KEYS = ['cpu', 'ram', 'disk', 'gpu', 'vram'] as const;
export type MetricKey = (typeof METRIC_KEYS)[number];

export const METRIC_LABELS: Record<MetricKey, string> = {
  cpu: 'CPU',
  ram: 'RAM',
  disk: 'Disk',
  gpu: 'GPU',
  vram: 'VRAM'
};

export interface MetricThresholdRule {
  /** Warn at or above this percentage (default 60). */
  warn: number;
  /** Critical above this percentage (default 85). */
  crit: number;
  /** Ignore this metric for warning/critical colouring and alert counts. */
  ignore: boolean;
}

export type HostThresholds = Partial<Record<MetricKey, MetricThresholdRule>>;
export type MetricThresholdsMap = Record<string, HostThresholds>;

export const DEFAULT_THRESHOLD: MetricThresholdRule = {
  warn: 60,
  crit: 85,
  ignore: false
};

// Global fallback used when a host has no explicit rule for a metric (issue #53).
// Starts at the historic 60/85 pair; `applyGlobalDefaults` retunes it from the
// shared config's `[thresholds]` section once the settings screen hydrates.
let globalDefault: MetricThresholdRule = { ...DEFAULT_THRESHOLD };

/**
 * Retune the module-level fallback (issue #53). Values must sit in 1..=99 with
 * warn strictly below crit — anything else is ignored so a bad config read can
 * never make every metric render as one level. Vitest isolates modules per file,
 * so tests always start from the historic defaults.
 */
export function applyGlobalDefaults(warn: number, crit: number): void {
  const w = Math.round(warn);
  const c = Math.round(crit);
  if (!Number.isFinite(w) || !Number.isFinite(c)) return;
  if (w < 1 || w > 99 || c < 1 || c > 99 || w >= c) return;
  globalDefault = { warn: w, crit: c, ignore: false };
}

function clampPercent(value: unknown, fallback: number): number {
  if (typeof value !== 'number' || !Number.isFinite(value)) return fallback;
  return Math.max(0, Math.min(100, Math.round(value)));
}

function parseRule(raw: unknown): MetricThresholdRule | undefined {
  if (typeof raw !== 'object' || raw === null) return undefined;
  const r = raw as Record<string, unknown>;
  const warn = clampPercent(r.warn, DEFAULT_THRESHOLD.warn);
  const crit = Math.max(warn, clampPercent(r.crit, DEFAULT_THRESHOLD.crit));
  const ignore = typeof r.ignore === 'boolean' ? r.ignore : false;
  if (
    warn === DEFAULT_THRESHOLD.warn &&
    crit === DEFAULT_THRESHOLD.crit &&
    ignore === DEFAULT_THRESHOLD.ignore
  ) {
    return undefined;
  }
  return { warn, crit, ignore };
}

function parseMap(raw: unknown): MetricThresholdsMap {
  if (typeof raw !== 'object' || raw === null) return {};
  const out: MetricThresholdsMap = {};
  for (const [hostName, hostRaw] of Object.entries(raw as Record<string, unknown>)) {
    if (typeof hostRaw !== 'object' || hostRaw === null) continue;
    const hostRules: HostThresholds = {};
    let hasAny = false;
    for (const key of METRIC_KEYS) {
      const rule = parseRule((hostRaw as Record<string, unknown>)[key]);
      if (rule) {
        hostRules[key] = rule;
        hasAny = true;
      }
    }
    if (hasAny) out[hostName] = hostRules;
  }
  return out;
}

/** Resolve the effective threshold rule for a host's metric, falling back to defaults. */
export function resolveThreshold(
  thresholds: HostThresholds | undefined,
  metric: MetricKey
): MetricThresholdRule {
  return thresholds?.[metric] ?? globalDefault;
}

/** Evaluate a metric percentage against its resolved threshold rule. */
export function evaluateMetricStatus(percent: number, rule: MetricThresholdRule): Status {
  if (rule.ignore) return 'unknown';
  if (percent < rule.warn) return 'ok';
  if (percent <= rule.crit) return 'warn';
  return 'crit';
}

function mirroredMap(): MetricThresholdsMap {
  try {
    const raw = localStorage.getItem(LOCAL_KEY);
    return parseMap(raw ? JSON.parse(raw) : null);
  } catch {
    return {};
  }
}

function mirrorLocal(map: MetricThresholdsMap): void {
  try {
    localStorage.setItem(LOCAL_KEY, JSON.stringify(map));
  } catch {
    // localStorage unavailable: tauri-plugin-store is canonical.
  }
}

async function persistStore(map: MetricThresholdsMap): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(STORE_KEY, map);
    await store.save();
  } catch {
    // Not under Tauri (tests, vite preview).
  }
}

function createMetricThresholds() {
  const initial = mirroredMap();
  const { subscribe, set: setStore } = writable<MetricThresholdsMap>(initial);
  let current = initial;
  let interacted = false;

  function apply(next: MetricThresholdsMap, user: boolean): void {
    current = next;
    setStore(next);
    mirrorLocal(next);
    if (user) {
      interacted = true;
      void persistStore(next);
    }
  }

  return {
    subscribe,

    setHostThresholds(hostName: string, rules: HostThresholds): void {
      const next: MetricThresholdsMap = { ...current };
      const cleaned: HostThresholds = {};
      let hasAny = false;
      for (const key of METRIC_KEYS) {
        const parsed = parseRule(rules[key]);
        if (parsed) {
          cleaned[key] = parsed;
          hasAny = true;
        }
      }
      if (hasAny) next[hostName] = cleaned;
      else delete next[hostName];
      apply(next, true);
    },

    resetHostThresholds(hostName: string): void {
      if (!(hostName in current)) return;
      const next: MetricThresholdsMap = { ...current };
      delete next[hostName];
      apply(next, true);
    },

    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const store = await load(STORE_FILE);
        const saved = await store.get<unknown>(STORE_KEY);
        if (!interacted && saved !== undefined && saved !== null) {
          apply(parseMap(saved), false);
        }
      } catch {
        // Not under Tauri.
      }
    }
  };
}

export const metricThresholds = createMetricThresholds();
