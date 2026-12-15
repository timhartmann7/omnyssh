import { describe, it, expect } from 'vitest';
import {
  DEFAULT_THRESHOLD,
  applyGlobalDefaults,
  evaluateMetricStatus,
  resolveThreshold
} from './metricThresholds';

describe('metricThresholds', () => {
  it('evaluates default thresholds matching core levels (Ok < 60 <= Warn <= 85 < Crit)', () => {
    expect(evaluateMetricStatus(59, DEFAULT_THRESHOLD)).toBe('ok');
    expect(evaluateMetricStatus(60, DEFAULT_THRESHOLD)).toBe('warn');
    expect(evaluateMetricStatus(85, DEFAULT_THRESHOLD)).toBe('warn');
    expect(evaluateMetricStatus(86, DEFAULT_THRESHOLD)).toBe('crit');
  });

  it('respects custom warn/crit thresholds', () => {
    const rule = resolveThreshold({ vram: { warn: 95, crit: 99, ignore: false } }, 'vram');
    expect(evaluateMetricStatus(94, rule)).toBe('ok');
    expect(evaluateMetricStatus(95, rule)).toBe('warn');
    expect(evaluateMetricStatus(99, rule)).toBe('warn');
    expect(evaluateMetricStatus(100, rule)).toBe('crit');
  });

  it('returns neutral unknown status when ignored', () => {
    const rule = resolveThreshold({ vram: { warn: 60, crit: 85, ignore: true } }, 'vram');
    expect(evaluateMetricStatus(99, rule)).toBe('unknown');
  });

  it('resolveThreshold falls back to the historic defaults before any override', () => {
    const rule = resolveThreshold(undefined, 'disk');
    expect(rule.warn).toBe(DEFAULT_THRESHOLD.warn);
    expect(rule.crit).toBe(DEFAULT_THRESHOLD.crit);
  });

  it('applyGlobalDefaults retunes the fallback used by hosts without a rule (issue #53)', () => {
    // The motivating omnyssh#160 case: a huge disk should not warn at 70 %.
    applyGlobalDefaults(80, 95);
    const rule = resolveThreshold(undefined, 'disk');
    expect(rule.warn).toBe(80);
    expect(rule.crit).toBe(95);
    expect(evaluateMetricStatus(70, rule)).toBe('ok');
    expect(evaluateMetricStatus(80, rule)).toBe('warn');
    expect(evaluateMetricStatus(96, rule)).toBe('crit');
    // Per-host rules still win over the global fallback.
    const hostRule = resolveThreshold({ disk: { warn: 40, crit: 70, ignore: false } }, 'disk');
    expect(evaluateMetricStatus(50, hostRule)).toBe('warn');
  });

  it('applyGlobalDefaults ignores out-of-range or inverted pairs', () => {
    // Other tests in this file may have retuned the fallback already (module state is
    // shared within a file), so assert "unchanged by an invalid call" rather than a value.
    const before = resolveThreshold(undefined, 'disk');
    applyGlobalDefaults(90, 70); // inverted: would render every metric as one level
    expect(resolveThreshold(undefined, 'disk')).toEqual(before);
    applyGlobalDefaults(0, 85); // below the inclusive bound
    expect(resolveThreshold(undefined, 'disk')).toEqual(before);
    applyGlobalDefaults(60, 100); // above the inclusive bound
    expect(resolveThreshold(undefined, 'disk')).toEqual(before);
    applyGlobalDefaults(Number.NaN, 85);
    expect(resolveThreshold(undefined, 'disk')).toEqual(before);
  });
});
