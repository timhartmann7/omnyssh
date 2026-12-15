// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';

// A fresh module graph per test isolates the store singleton and its localStorage read.
async function freshI18n(browserLanguage: string) {
  vi.resetModules();
  vi.stubGlobal('navigator', { language: browserLanguage });
  return import('./i18n');
}

beforeEach(() => {
  localStorage.clear();
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.resetModules();
});

describe('language detection', () => {
  it('defaults to English for a non-Chinese browser language', async () => {
    const i18n = await freshI18n('en-US');
    expect(get(i18n.lang)).toBe('en');
  });

  it('selects Simplified Chinese for any zh* browser locale', async () => {
    const i18n = await freshI18n('zh-Hans-CN');
    expect(get(i18n.lang)).toBe('zhCN');
    expect(get(i18n.t)('settings.heading')).toBe('设置');
  });
});

describe('translation lookup', () => {
  it('resolves ids against the English pivot', async () => {
    const i18n = await freshI18n('en-US');
    expect(get(i18n.t)('nav.dashboard')).toBe('Dashboard');
  });

  it('falls back to English for keys missing in the active dictionary', async () => {
    const i18n = await freshI18n('zh-CN');
    // Mutate the shared zh-CN object: i18n captured the same reference.
    const { zhCN } = await import('./dicts/zh-CN');
    delete (zhCN as Partial<Record<string, string>>)['nav.dashboard'];
    expect(get(i18n.t)('nav.dashboard')).toBe('Dashboard');
  });

  it('returns the key itself for an unknown id', async () => {
    const i18n = await freshI18n('en-US');
    expect(get(i18n.t)('does.not.exist' as never)).toBe('does.not.exist');
  });
});

describe('manual override persistence', () => {
  it('persists the choice to localStorage under vsk.lang', async () => {
    const i18n = await freshI18n('en-US');
    i18n.setLang('zhCN');
    expect(localStorage.getItem('vsk.lang')).toBe('zhCN');
    expect(get(i18n.lang)).toBe('zhCN');
  });

  it('a stored override wins over browser detection on the next boot', async () => {
    const first = await freshI18n('en-US');
    first.setLang('zhCN');
    const second = await freshI18n('en-US'); // English browser, Chinese override.
    expect(get(second.lang)).toBe('zhCN');
  });

  it('ignores a corrupt stored value and falls back to detection', async () => {
    localStorage.setItem('vsk.lang', 'klingon');
    const i18n = await freshI18n('zh-CN');
    expect(get(i18n.lang)).toBe('zhCN'); // detection, not the garbage value
  });
});