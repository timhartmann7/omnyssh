// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { terminalColors } from '$lib/theme/terminalTheme';

// A fake Tauri store: Vitest has no runtime. A fresh module per test resets the
// singleton's `interacted` flag.
const backend = { get: vi.fn(), set: vi.fn(), save: vi.fn() };
vi.mock('@tauri-apps/plugin-store', () => ({ load: vi.fn(async () => backend) }));

async function fresh() {
  vi.resetModules();
  return import('./hostTerminalStyle');
}

beforeEach(() => {
  localStorage.clear();
  backend.get.mockReset();
  backend.set.mockReset().mockResolvedValue(undefined);
  backend.save.mockReset().mockResolvedValue(undefined);
});

describe('cleaning stored styles', () => {
  it('keeps valid fields and drops junk ones', async () => {
    const { cleanStyle } = await fresh();
    expect(cleanStyle({ scheme: 'green', fontSize: 18 })).toEqual({ scheme: 'green', fontSize: 18 });
    expect(cleanStyle({ scheme: 'nope', fontSize: 18 })).toEqual({ fontSize: 18 });
    expect(cleanStyle({ scheme: 'amber', fontSize: 999 })).toEqual({ scheme: 'amber' });
    expect(cleanStyle({ scheme: 'nope', fontSize: 'big' })).toBeUndefined();
    expect(cleanStyle({})).toBeUndefined();
    expect(cleanStyle(null)).toBeUndefined();
    expect(cleanStyle('green')).toBeUndefined();
  });

  it('drops entries with nothing valid in them, and non-object maps', async () => {
    const { cleanStyles } = await fresh();
    expect(cleanStyles({ 'web-1': { scheme: 'green' }, 'db-1': { scheme: 'x' }, '': { fontSize: 14 } })).toEqual({
      'web-1': { scheme: 'green' }
    });
    expect(cleanStyles(null)).toEqual({});
    expect(cleanStyles([{ scheme: 'green' }])).toEqual({});
    expect(cleanStyles('junk')).toEqual({});
  });
});

describe('what a host terminal uses', () => {
  it('a host setting wins over the app setting', async () => {
    const { hostColors, hostFontSize } = await fresh();
    expect(hostColors({ scheme: 'green' }, 'amber', 'dark')).toEqual(terminalColors('green', 'dark'));
    expect(hostFontSize({ fontSize: 18 }, 13)).toBe(18);
  });

  it('an unset field follows the app setting', async () => {
    const { hostColors, hostFontSize } = await fresh();
    expect(hostColors(undefined, 'amber', 'dark')).toEqual(terminalColors('amber', 'dark'));
    expect(hostColors({ fontSize: 18 }, 'default', 'light')).toEqual(terminalColors('default', 'light'));
    expect(hostFontSize(undefined, 14)).toBe(14);
    expect(hostFontSize({ scheme: 'green' }, 14)).toBe(14);
  });

  it('a host can pick Default to follow the theme even when the app has a scheme', async () => {
    const { hostColors } = await fresh();
    expect(hostColors({ scheme: 'default' }, 'green', 'light')).toEqual(terminalColors('default', 'light'));
  });
});

describe('hostTerminalStyles persistence', () => {
  it('starts empty, or from the mirror with junk dropped', async () => {
    expect(get((await fresh()).hostTerminalStyles)).toEqual({});
    localStorage.setItem(
      'omnyssh-host-terminal-styles',
      JSON.stringify({ 'web-1': { scheme: 'green' }, bad: { scheme: 'x' } })
    );
    expect(get((await fresh()).hostTerminalStyles)).toEqual({ 'web-1': { scheme: 'green' } });
    localStorage.setItem('omnyssh-host-terminal-styles', '{not json');
    expect(get((await fresh()).hostTerminalStyles)).toEqual({});
  });

  it('setHost saves to the canonical store and the mirror', async () => {
    const { hostTerminalStyles } = await fresh();
    hostTerminalStyles.setHost('web-1', { scheme: 'green', fontSize: 16 });
    const expected = { 'web-1': { scheme: 'green', fontSize: 16 } };
    expect(get(hostTerminalStyles)).toEqual(expected);
    expect(JSON.parse(localStorage.getItem('omnyssh-host-terminal-styles')!)).toEqual(expected);
    await vi.waitFor(() => {
      expect(backend.set).toHaveBeenCalledWith('hostTerminalStyles', expected);
      expect(backend.save).toHaveBeenCalled();
    });
  });

  it('setHost with nothing set, and remove, drop the entry and leave others alone', async () => {
    const { hostTerminalStyles } = await fresh();
    hostTerminalStyles.setHost('web-1', { scheme: 'green' });
    hostTerminalStyles.setHost('db-1', { fontSize: 18 });
    hostTerminalStyles.setHost('web-1', {});
    expect(get(hostTerminalStyles)).toEqual({ 'db-1': { fontSize: 18 } });
    hostTerminalStyles.remove('db-1');
    expect(get(hostTerminalStyles)).toEqual({});
  });

  it('hydrate applies the saved map, cleaned', async () => {
    backend.get.mockResolvedValue({ 'web-1': { scheme: 'paper', fontSize: 11 }, x: 5 });
    const { hostTerminalStyles } = await fresh();
    await hostTerminalStyles.hydrate();
    expect(get(hostTerminalStyles)).toEqual({ 'web-1': { scheme: 'paper', fontSize: 11 } });
  });

  it('hydrate does not clobber a fresh user change', async () => {
    backend.get.mockResolvedValue({ 'web-1': { scheme: 'paper' } });
    const { hostTerminalStyles } = await fresh();
    hostTerminalStyles.setHost('web-1', { scheme: 'green' });
    await hostTerminalStyles.hydrate();
    expect(get(hostTerminalStyles)).toEqual({ 'web-1': { scheme: 'green' } });
  });
});
