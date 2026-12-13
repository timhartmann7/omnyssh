import { describe, expect, it } from 'vitest';
import {
  evaluateMetricTransition,
  filterTimeRange,
  summarizeSeries,
  type AlertPrefs
} from './metricAlerts';

const BASE_PREFS: AlertPrefs = {
  enabled: true,
  cooldownSeconds: 300,
  notifyRecovery: true,
  mutedHosts: []
};

describe('filterTimeRange & summarizeSeries', () => {
  it('returns null summary when no samples exist (never fabricates zero)', () => {
    expect(summarizeSeries([])).toBeNull();
    expect(summarizeSeries(undefined)).toBeNull();
  });

  it('filters samples by 1h / 24h / 7d and computes min/avg/max/latest', () => {
    const now = 1_700_000_000_000;
    const samples = [
      { ts: now - 3 * 24 * 60 * 60 * 1000, value: 10 }, // 3 days ago
      { ts: now - 30 * 60 * 1000, value: 40 }, // 30m ago
      { ts: now - 5 * 60 * 1000, value: 80 } // 5m ago
    ];
    const hour = filterTimeRange(samples, '1h', now);
    expect(hour).toHaveLength(2);
    expect(summarizeSeries(hour)).toEqual({
      min: 40,
      avg: 60,
      max: 80,
      latest: 80,
      count: 2
    });
    expect(filterTimeRange(samples, '7d', now)).toHaveLength(3);
  });
});

describe('evaluateMetricTransition', () => {
  const rule = { warn: 60, crit: 85, ignore: false };

  it('triggers warn -> crit -> hysteresis -> recovery deterministically', () => {
    const t0 = 1_000_000;
    // Crosses warn threshold
    const d1 = evaluateMetricTransition('web-1', 'cpu', 65, rule, undefined, BASE_PREFS, t0);
    expect(d1.event?.severity).toBe('warn');
    expect(d1.nextTrack.state).toBe('warn');

    // Escalates to crit even within cooldown
    const d2 = evaluateMetricTransition('web-1', 'cpu', 92, rule, d1.nextTrack, BASE_PREFS, t0 + 10_000);
    expect(d2.event?.severity).toBe('crit');
    expect(d2.nextTrack.state).toBe('crit');

    // Drops just below warn (59%) -> hysteresis holds crit/active state (no recovery spam)
    const d3 = evaluateMetricTransition('web-1', 'cpu', 59, rule, d2.nextTrack, BASE_PREFS, t0 + 20_000);
    expect(d3.event).toBeNull();
    expect(d3.nextTrack.state).toBe('crit');

    // Drops below warn - HYSTERESIS_MARGIN (57%) -> emits recovery
    const d4 = evaluateMetricTransition('web-1', 'cpu', 55, rule, d3.nextTrack, BASE_PREFS, t0 + 30_000);
    expect(d4.event?.severity).toBe('recovered');
    expect(d4.nextTrack.state).toBe('ok');

    // Immediate re-spike within cooldown is suppressed
    const d5 = evaluateMetricTransition('web-1', 'cpu', 70, rule, d4.nextTrack, BASE_PREFS, t0 + 40_000);
    expect(d5.event).toBeNull();

    // After cooldown expires, alert fires again
    const d6 = evaluateMetricTransition('web-1', 'cpu', 70, rule, d4.nextTrack, BASE_PREFS, t0 + 320_000);
    expect(d6.event?.severity).toBe('warn');
  });

  it('respects ignored metrics, global disable, and per-host mute', () => {
    const t0 = 1_000_000;
    expect(
      evaluateMetricTransition('web-1', 'vram', 96, { warn: 60, crit: 85, ignore: true }, undefined, BASE_PREFS, t0).event
    ).toBeNull();
    expect(
      evaluateMetricTransition('web-1', 'cpu', 96, rule, undefined, { ...BASE_PREFS, enabled: false }, t0).event
    ).toBeNull();
    expect(
      evaluateMetricTransition('web-1', 'cpu', 96, rule, undefined, { ...BASE_PREFS, mutedHosts: ['web-1'] }, t0).event
    ).toBeNull();
  });
});
