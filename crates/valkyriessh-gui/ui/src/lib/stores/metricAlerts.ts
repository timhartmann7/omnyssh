import { get, writable } from 'svelte/store';
import type { ConnectionStatusDto, MetricsDto } from '#lib/bindings';
import {
  METRIC_KEYS,
  METRIC_LABELS,
  evaluateMetricStatus,
  metricThresholds,
  resolveThreshold,
  type MetricKey,
  type MetricThresholdRule
} from './metricThresholds';

// Bounded local time-series + deterministic threshold/reachability alert engine (issue 14).
// All data stays local; no telemetry or remote upload.

export type TimeRange = '1h' | '24h' | '7d';

export interface MetricSamplePoint {
  ts: number;
  value: number;
}

export interface SeriesSummary {
  min: number;
  avg: number;
  max: number;
  latest: number;
  count: number;
}

export type AlertSeverity = 'warn' | 'crit' | 'recovered';

export interface AlertEvent {
  id: number;
  ts: number;
  hostName: string;
  metric: MetricKey | 'reachability';
  severity: AlertSeverity;
  value?: number;
  threshold?: number;
  message: string;
}

export interface AlertPrefs {
  /** Master switch for desktop notifications and alert recording. */
  enabled: boolean;
  /** Minimum seconds between repeated alerts for the same (host, metric). */
  cooldownSeconds: number;
  /** Emit a recovery event when a metric or host returns to normal. */
  notifyRecovery: boolean;
  /** Hosts with alerts muted. */
  mutedHosts: string[];
}

export const RANGE_MS: Record<TimeRange, number> = {
  '1h': 60 * 60 * 1000,
  '24h': 24 * 60 * 60 * 1000,
  '7d': 7 * 24 * 60 * 60 * 1000
};

export const HYSTERESIS_MARGIN = 3;
const MAX_POINTS_PER_SERIES = 500;
const MAX_ALERT_HISTORY = 100;

const PREFS_LOCAL_KEY = 'valkyriessh-alert-prefs';
const STORE_FILE = 'settings.json';
const PREFS_STORE_KEY = 'metricAlertPrefs';

const DEFAULT_PREFS: AlertPrefs = {
  enabled: true,
  cooldownSeconds: 300,
  notifyRecovery: true,
  mutedHosts: []
};

function parsePrefs(raw: unknown): AlertPrefs {
  const v = (typeof raw === 'object' && raw !== null ? raw : {}) as Record<string, unknown>;
  const cooldown =
    typeof v.cooldownSeconds === 'number' && Number.isFinite(v.cooldownSeconds)
      ? Math.max(10, Math.min(86400, Math.round(v.cooldownSeconds)))
      : DEFAULT_PREFS.cooldownSeconds;
  const mutedHosts = Array.isArray(v.mutedHosts)
    ? [...new Set(v.mutedHosts.filter((h): h is string => typeof h === 'string'))]
    : [];
  return {
    enabled: typeof v.enabled === 'boolean' ? v.enabled : DEFAULT_PREFS.enabled,
    cooldownSeconds: cooldown,
    notifyRecovery:
      typeof v.notifyRecovery === 'boolean' ? v.notifyRecovery : DEFAULT_PREFS.notifyRecovery,
    mutedHosts
  };
}

function readLocalPrefs(): AlertPrefs {
  try {
    const raw = localStorage.getItem(PREFS_LOCAL_KEY);
    return parsePrefs(raw ? JSON.parse(raw) : null);
  } catch {
    return { ...DEFAULT_PREFS };
  }
}

function mirrorLocalPrefs(prefs: AlertPrefs): void {
  try {
    localStorage.setItem(PREFS_LOCAL_KEY, JSON.stringify(prefs));
  } catch {
    // localStorage unavailable
  }
}

async function persistPrefs(prefs: AlertPrefs): Promise<void> {
  try {
    const { load } = await import('@tauri-apps/plugin-store');
    const store = await load(STORE_FILE);
    await store.set(PREFS_STORE_KEY, prefs);
    await store.save();
  } catch {
    // Not under Tauri
  }
}

/** Bounded local time-series per host -> metric key -> timestamped samples. */
export const metricSeries = writable<Map<string, Partial<Record<MetricKey, MetricSamplePoint[]>>>>(
  new Map()
);

/** Bounded alert history (newest first). */
export const alertHistory = writable<AlertEvent[]>([]);

function createAlertPrefs() {
  const initial = readLocalPrefs();
  const store = writable<AlertPrefs>(initial);
  let interacted = false;

  function apply(next: AlertPrefs, user: boolean): void {
    store.set(next);
    mirrorLocalPrefs(next);
    if (user) {
      interacted = true;
      void persistPrefs(next);
    }
  }

  return {
    subscribe: store.subscribe,
    get: (): AlertPrefs => get(store),
    setEnabled(enabled: boolean): void {
      apply({ ...get(store), enabled }, true);
    },
    setNotifyRecovery(notifyRecovery: boolean): void {
      apply({ ...get(store), notifyRecovery }, true);
    },
    setCooldownSeconds(seconds: number): void {
      const clamped = Math.max(10, Math.min(86400, Math.round(seconds)));
      apply({ ...get(store), cooldownSeconds: clamped }, true);
    },
    toggleHostMuted(hostName: string): void {
      const cur = get(store);
      const muted = cur.mutedHosts.includes(hostName)
        ? cur.mutedHosts.filter((h) => h !== hostName)
        : [...cur.mutedHosts, hostName];
      apply({ ...cur, mutedHosts: muted }, true);
    },
    async hydrate(): Promise<void> {
      try {
        const { load } = await import('@tauri-apps/plugin-store');
        const handle = await load(STORE_FILE);
        const stored = await handle.get<unknown>(PREFS_STORE_KEY);
        if (stored !== undefined && stored !== null && !interacted) {
          apply(parsePrefs(stored), false);
        }
      } catch {
        // Not under Tauri
      }
    }
  };
}

export const alertPrefs = createAlertPrefs();

/** Filter samples to a requested time range relative to `nowMs`. */
export function filterTimeRange(
  points: readonly MetricSamplePoint[] | undefined,
  range: TimeRange,
  nowMs = Date.now()
): MetricSamplePoint[] {
  if (!points || points.length === 0) return [];
  const cutoff = nowMs - RANGE_MS[range];
  return points.filter((p) => p.ts >= cutoff);
}

/** Summarize a series; returns `null` when unavailable (never fabricates 0). */
export function summarizeSeries(
  points: readonly MetricSamplePoint[] | undefined
): SeriesSummary | null {
  if (!points || points.length === 0) return null;
  let min = Infinity;
  let max = -Infinity;
  let sum = 0;
  for (const p of points) {
    if (p.value < min) min = p.value;
    if (p.value > max) max = p.value;
    sum += p.value;
  }
  return {
    min,
    avg: sum / points.length,
    max,
    latest: points[points.length - 1].value,
    count: points.length
  };
}

// ── Deterministic alert transition machine ─────────────────────────────────────

export interface MetricAlertTrack {
  state: 'ok' | 'warn' | 'crit';
  lastAlertTs: number;
}

export interface TransitionDecision {
  nextTrack: MetricAlertTrack;
  event: Omit<AlertEvent, 'id'> | null;
}

/**
 * Pure state-transition evaluator with hysteresis and cooldown.
 * - Escalation (`ok -> warn`, `ok -> crit`, `warn -> crit`) fires immediately if outside cooldown
 *   (or immediately on escalation from `warn` to `crit`).
 * - Recovery (`warn/crit -> ok`) only triggers once `value <= rule.warn - HYSTERESIS_MARGIN`
 *   to prevent alert spam when a metric hovers right around the threshold.
 */
export function evaluateMetricTransition(
  hostName: string,
  metric: MetricKey,
  value: number,
  rule: MetricThresholdRule,
  prev: MetricAlertTrack | undefined,
  prefs: AlertPrefs,
  nowMs: number
): TransitionDecision {
  const track: MetricAlertTrack = prev ?? { state: 'ok', lastAlertTs: 0 };
  if (rule.ignore || !prefs.enabled || prefs.mutedHosts.includes(hostName)) {
    return { nextTrack: track, event: null };
  }

  const rawStatus = evaluateMetricStatus(value, rule);
  const label = METRIC_LABELS[metric];
  const cooldownMs = prefs.cooldownSeconds * 1000;
  const rounded = Math.round(value);

  if (rawStatus === 'crit') {
    const escalating = track.state !== 'crit';
    const pastCooldown = nowMs - track.lastAlertTs >= cooldownMs;
    if (escalating && (track.state === 'warn' || pastCooldown)) {
      return {
        nextTrack: { state: 'crit', lastAlertTs: nowMs },
        event: {
          ts: nowMs,
          hostName,
          metric,
          severity: 'crit',
          value: rounded,
          threshold: rule.crit,
          message: `${hostName} ${label} critical (${rounded}% > ${rule.crit}%)`
        }
      };
    }
    return { nextTrack: { ...track, state: 'crit' }, event: null };
  }

  if (rawStatus === 'warn') {
    if (track.state === 'ok' && nowMs - track.lastAlertTs >= cooldownMs) {
      return {
        nextTrack: { state: 'warn', lastAlertTs: nowMs },
        event: {
          ts: nowMs,
          hostName,
          metric,
          severity: 'warn',
          value: rounded,
          threshold: rule.warn,
          message: `${hostName} ${label} high (${rounded}% >= ${rule.warn}%)`
        }
      };
    }
    return { nextTrack: track.state === 'crit' ? track : { ...track, state: 'warn' }, event: null };
  }

  // Value is below warn threshold — apply hysteresis before recovering.
  const recoveryFloor = Math.max(0, rule.warn - HYSTERESIS_MARGIN);
  if (track.state !== 'ok' && value <= recoveryFloor) {
    return {
      nextTrack: { state: 'ok', lastAlertTs: track.lastAlertTs },
      event: prefs.notifyRecovery
        ? {
            ts: nowMs,
            hostName,
            metric,
            severity: 'recovered',
            value: rounded,
            threshold: rule.warn,
            message: `${hostName} ${label} recovered (${rounded}%)`
          }
        : null
    };
  }

  return { nextTrack: track, event: null };
}

let nextAlertId = 1;
const tracks = new Map<string, MetricAlertTrack>();
const reachabilityState = new Map<string, 'up' | 'down'>();

function notifyDesktop(event: AlertEvent): void {
  try {
    if (typeof Notification !== 'undefined' && Notification.permission === 'granted') {
      new Notification('ValkyrieSSH Alert', { body: event.message });
    }
  } catch {
    // Webview notifications unavailable or denied
  }
}

function pushAlert(raw: Omit<AlertEvent, 'id'>): void {
  const event: AlertEvent = { id: nextAlertId++, ...raw };
  alertHistory.update((list) => [event, ...list].slice(0, MAX_ALERT_HISTORY));
  notifyDesktop(event);
}

export function clearAlertHistory(): void {
  alertHistory.set([]);
}

/** Append timestamped samples and evaluate threshold alert transitions for `hostName`. */
export function recordMetricSample(
  hostName: string,
  sample: MetricsDto,
  nowMs = Date.now()
): void {
  const values: Record<MetricKey, number | null | undefined> = {
    cpu: sample.cpuPercent,
    ram: sample.ramPercent,
    disk: sample.diskPercent,
    gpu: sample.gpuPercent,
    vram: sample.vramPercent
  };

  let anyPresent = false;
  for (const key of METRIC_KEYS) {
    if (values[key] != null) {
      anyPresent = true;
      break;
    }
  }
  if (!anyPresent) return;

  const cutoff = nowMs - RANGE_MS['7d'];
  metricSeries.update((map) => {
    const nextMap = new Map(map);
    const prevHost = { ...(nextMap.get(hostName) ?? {}) };
    for (const key of METRIC_KEYS) {
      const val = values[key];
      if (val == null) continue;
      const existing = prevHost[key] ?? [];
      const pruned = existing.filter((p) => p.ts >= cutoff);
      pruned.push({ ts: nowMs, value: val });
      prevHost[key] =
        pruned.length > MAX_POINTS_PER_SERIES
          ? pruned.slice(pruned.length - MAX_POINTS_PER_SERIES)
          : pruned;
    }
    nextMap.set(hostName, prevHost);
    return nextMap;
  });

  const prefs = alertPrefs.get();
  const hostRules = get(metricThresholds)[hostName];
  for (const key of METRIC_KEYS) {
    const val = values[key];
    if (val == null) continue;
    const rule = resolveThreshold(hostRules, key);
    const trackKey = `${hostName}:${key}`;
    const decision = evaluateMetricTransition(
      hostName,
      key,
      val,
      rule,
      tracks.get(trackKey),
      prefs,
      nowMs
    );
    tracks.set(trackKey, decision.nextTrack);
    if (decision.event) pushAlert(decision.event);
  }
}

/** Track host reachability transitions (`connected` -> `failed` -> `connected`). */
export function evaluateReachabilityAlert(
  hostName: string,
  status: ConnectionStatusDto,
  nowMs = Date.now()
): void {
  const prefs = alertPrefs.get();
  const prev = reachabilityState.get(hostName);
  if (status.kind === 'failed') {
    reachabilityState.set(hostName, 'down');
    if (prev === 'up' && prefs.enabled && !prefs.mutedHosts.includes(hostName)) {
      pushAlert({
        ts: nowMs,
        hostName,
        metric: 'reachability',
        severity: 'crit',
        message: `${hostName} became unreachable: ${status.message}`
      });
    }
  } else if (status.kind === 'connected') {
    reachabilityState.set(hostName, 'up');
    if (
      prev === 'down' &&
      prefs.enabled &&
      prefs.notifyRecovery &&
      !prefs.mutedHosts.includes(hostName)
    ) {
      pushAlert({
        ts: nowMs,
        hostName,
        metric: 'reachability',
        severity: 'recovered',
        message: `${hostName} is reachable again`
      });
    }
  }
}
